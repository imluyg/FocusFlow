//! 每日 / 每小时的读数（含"这一轮没读全"的下界语义）与看板区间（从 `db/queries/mod.rs` 抽出，逻辑未改）。
//!
//! 这一族全是**窗口**读数：`DailyTotals` / `HourlyTotals` 带着 `unreadable`，读不全的时候
//! 交回的数只是下界而不是 0；面板与导出走带缺口的这一条，裸数组那几条只留给点名要数组的老调用方。
use super::*;

/// 每日趋势读数（含"这一轮没读全"）。`series` 在读不全时只是**下界**：
/// 没读出来的那一年，它那些天挂在 0 上。
#[derive(Debug, Clone, Default)]
pub struct DailyTotals {
    pub series: Vec<(String, i64)>,
    /// 每项形如「N 年库每日趋势读不出来: 原因」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// `daily_counts` 里那一趟窗口要读的那一列。
///
/// 只有两个取值，且刻意不做成"任意列名"的字符串参数：让调用方能传列名等于把 SQL 拼接
/// 开口留给外部数据，而这两列是产品自己要读的全部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DailyField {
    /// 按键次数（图与打卡条今天读的就是这一列）
    Count,
    /// 活跃秒数（看板的「活跃时长」读这一列；它**包含**没采到前台应用的那段，
    /// 与按应用秒数算出来的那一格不是同一个数，见方案里指标口径的第 3 条边界规则）
    Seconds,
}

/// 所选窗口内每小时合计的读数（长度 24）。同样：读不全时只是下界。
#[derive(Debug, Clone, Default)]
pub struct HourlyTotals {
    pub hours: Vec<i64>,
    pub unreadable: Vec<String>,
    /// 7×24 活跃节奏网格：行 = 周一..周日，列 = 0..23 点，值是窗口内的次数合计。
    ///
    /// 与 `hours` 出自**同一趟**窗口读（[`hourly_window_totals`]），不是另开一条查询：
    /// 同一份 `hourly_counts` 扫两遍只会让「小时合计」与「节奏网格」有机会对不上。
    /// 窗口外的日子、越界的小时值（历史上真存过）都不进格。
    pub rhythm: [[i64; 24]; 7],
}

/// 窗口内 `(第一列, 第二列)` 两段查询只差 SQL 一句，取行的错误处理完全一样：
/// 收成一个函数，免得一处补了另一处漏（这一轮之前两处都在 `rows.flatten()` 上把坏页折掉）。
fn read_pairs(
    conn: &Connection,
    sql: &str,
    start_dk: i64,
    end_dk: i64,
    why: &str,
) -> YearRead<Vec<(i64, i64)>> {
    let mapper = |r: &rusqlite::Row<'_>| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?));
    // `query_map` 借的是 `stmt`，所以这一步不能写成 `prepare(..).and_then(..)`（那要
    // 把借用带出闭包）；prepare 的错误与取行的错误在下面汇成同一个出口。
    let rows = match conn.prepare(sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params![start_dk, end_dk], mapper)
            .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
        Err(e) => Err(e),
    };
    match rows {
        Ok(list) => YearRead::Read(list),
        Err(e) => {
            tracing::error!("{why}（{sql}）: {e}");
            YearRead::Unreadable(format!("{why}: {e}"))
        }
    }
}

/// 单库读窗口内的每日计数 `(date_key, count)`；三种结局分开（理由同 [`query_stats_in_conn`]）。
pub(super) fn query_daily_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let sql = format!(
        "SELECT date_key, {POSITIVE_COUNT} AS cnt FROM daily_counts \
         WHERE date_key >= ?1 AND date_key <= ?2"
    );
    read_pairs(conn, &sql, start_dk, end_dk, "每日计数读不出来")
}

/// 单库读窗口内的每小时合计 `(hour, SUM(count))`。
pub(super) fn query_hourly_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "hourly_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let sql = format!(
        "SELECT hour, SUM({POSITIVE_COUNT}) AS cnt FROM hourly_counts \
         WHERE date_key >= ?1 AND date_key <= ?2 GROUP BY hour HAVING cnt > 0"
    );
    read_pairs(conn, &sql, start_dk, end_dk, "每小时计数读不出来")
}

/// 单库读窗口内的 `(date_key, hour, SUM(count))`：节奏网格要**按天**保留小时，
/// 才能在面板上把「周一 10 点」与「周三 10 点」分开。
///
/// 与 [`query_hourly_window_in_conn`] 是同一张表、同一个窗口、同一套三态，只是
/// `GROUP BY` 多了 `date_key` 一维；那一问仍留给区间查询（它只要一圈 24 格）。
pub(super) fn query_hourly_grid_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64, i64)>> {
    match connection::table_presence_cached(conn, "hourly_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let sql = format!(
        "SELECT date_key, hour, SUM({POSITIVE_COUNT}) AS cnt FROM hourly_counts \
         WHERE date_key >= ?1 AND date_key <= ?2 GROUP BY date_key, hour HAVING cnt > 0"
    );
    let mapper = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    };
    let rows = match conn.prepare(&sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params![start_dk, end_dk], mapper)
            .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
        Err(e) => Err(e),
    };
    match rows {
        Ok(list) => YearRead::Read(list),
        Err(e) => {
            tracing::error!("活跃节奏读不出来（{sql}）: {e}");
            YearRead::Unreadable(format!("活跃节奏读不出来: {e}"))
        }
    }
}

/// 单库读窗口内的每日活跃秒数 `(date_key, seconds)`。
///
/// 与 [`query_daily_window_in_conn`] 同一张表、同一个窗口、同一套三态，只是取另一列。
/// 这一列此前**没有任何窗口读者**：`daily_counts.seconds` 只在迁移与写侧的单日聚合里出现过，
/// 所以看板的「活跃时长」要么按应用秒数念（那是另一个口径：不含"没采到前台应用的时间"），
/// 要么新加这一条 —— 文档定的口径是 `daily_counts` 的 `seconds` 合计，就按它读。
pub(super) fn query_daily_seconds_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let sql = format!(
        "SELECT date_key, {POSITIVE_SECONDS} AS sec FROM daily_counts \
         WHERE date_key >= ?1 AND date_key <= ?2"
    );
    read_pairs(conn, &sql, start_dk, end_dk, "每日活跃秒数读不出来")
}

/// 一趟窗口读回来的缺读：`(哪一年, 那句点名的话)`。
///
/// 年份这一格不是装饰：[`read_daily_pair`] 要把一趟宽窗口的读数分给两段窗口，
/// 分头的依据就是"这一年属不属于那一段"。若交回来的只是一串句子，它就得回头去切
/// `{年} 年库…` 那个前缀 —— 同一件事第二把尺子（面板那边已经切过一次了）。
pub(super) type WindowGaps = Vec<(i32, String)>;

/// 逐年度库把窗口内的行读回来。`label` 只用于把 gap 说到"是哪个域的哪一年"。
///
/// 这一支以前有四道各自为政的折：`year_db_presence` 说不出在不在只留一行日志、
/// `with_ro_conn` 把"打不开"折成 `None`（连那句日志都不给调用方）、`table_exists` 把
/// "问不出有没有这张表"折成"没有"、`rows.flatten()` 把"读到一半坏页"折成"到这儿为止"。
/// 四道现在都落到 `unreadable`，交回的行只是**已读部分**。
///
/// ⚠ 交回的缺读带**年份整数**，不只带那句拼好的话：调用方里有一位要把一段宽窗口的
/// 缺读分给两个窄窗口（[`read_daily_pair`]），那必须按"哪一年"筛。若让它回头去切
/// `{年} 年库…` 那句字符串，同一件事就又有第二把尺子（面板那边已经切过一次了）。
///
/// 行类型是泛型的：每日／每小时的窗口行是二元组，节奏网格那一问是
/// `(date_key, hour, count)` 三元组。三种结局、年份分账、缺读点名只写这一遍 ——
/// 让第二问自己再抄一段 gate 循环，就是下次改口径时漏掉一处。
pub(super) fn read_window_years<T>(
    label: &str,
    years: &[i32],
    start_dk: i64,
    end_dk: i64,
    query: impl Fn(&Connection, i64, i64) -> YearRead<Vec<T>>,
) -> (Vec<T>, WindowGaps) {
    let mut pairs: Vec<T> = Vec::new();
    let mut gaps: WindowGaps = Vec::new();
    for y in years.iter().copied() {
        let path = paths::year_db_path(y);
        match gate_year(y, &path, label) {
            // 没有这一年的库文件是**正常答案**（那年没数据、或全新安装）：安静跳过，
            // 那些天留在初始化好的 0 上。
            YearGate::SkipAbsent => continue,
            YearGate::CannotTell(why) => {
                gaps.push((y, format!("{y} 年库{label}读不出来: {why}")));
                continue;
            }
            YearGate::Read => {}
        }
        match connection::with_ro_conn_why(&path, |conn| query(conn, start_dk, end_dk)) {
            Err(why) => gaps.push((y, format!("{y} 年库{label}读不出来: {why}"))),
            Ok(YearRead::Unreadable(why)) => {
                gaps.push((y, format!("{y} 年库{label}读不出来: {why}")))
            }
            // 没有这张表 = 这一年确实没有可汇总的数据；安静按 0 计
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(v)) => pairs.extend(v),
        }
    }
    (pairs, gaps)
}

/// 一次库上的读，交出**两段**每日序列：窄的那段与宽的那段（宽 ⊇ 窄）。
///
/// 为什么是一段读两段用：快照线程那一拍原来为每日趋势与"打卡条"各扫一遍
/// `daily_counts` —— 一道 `chart_window_days`（最多 30 天）、一道 `GOAL_LOOKBACK_DAYS`
/// （370 天）。宽的那段把窄的整个盖住，同一天在两段里必然同值，问两遍就是白问。
///
/// ⚠ 缺读按**各自窗口的年份清单**分头交回，不许把宽窗口点到的坏年份原样塞给窄的那段：
/// 图上只画了 2026 年那些天，面板却说"2025 年库每日趋势读不出来"，那是把不相干的一年
/// 算在这张图头上 —— 数字没错，指控错了人。两份年份清单都出自
/// [`window_start_and_years`] 同一把尺子，所以"窄窗口的年份 ⊆ 宽窗口的年份"是构造保证的，
/// 不是从切出来的日期反推的。
fn read_daily_pair(
    small_days: i64,
    wide_days: i64,
    year: Option<i32>,
) -> (DailyTotals, DailyTotals) {
    read_daily_pair_of(small_days, wide_days, year, DailyField::Count)
}

/// [`read_daily_pair`] 的全部机制，唯一区别是取 `daily_counts` 的哪一列。
///
/// 窗口算术、补零、缺读点名只有一份实现：第二列（活跃秒数）走的是同一段日期的同一批
/// 年度库，各写一遍就是"同一天在两个读数里可能是两个答案"的起点。
fn read_daily_pair_of(
    small_days: i64,
    wide_days: i64,
    year: Option<i32>,
    field: DailyField,
) -> (DailyTotals, DailyTotals) {
    let today = Local::now().date_naive();
    let small_days = clamp_query_days(small_days);
    // 宽的一段至少要把窄的盖住，否则"从一趟里切两段"这个前提就不成立了
    let wide_days = clamp_query_days(wide_days).max(small_days);
    // 窗口起止要一起按 `year` 收口：`year=Some(y)` 时终点是“那一年的最后一天”
    // （今年就是今天），起点再往前钳到该年 1-1。
    let (start, end) = years::window_bounds(today, wide_days, year);
    let (_, years_to_query, wide_list_gap) = window_start_and_years(today, wide_days, year);
    let start_dk = day_key_of_date(start);
    let end_dk = day_key_of_date(end);
    let span = (end_dk - start_dk + 1).max(0);

    // 初始化宽窗口里所有日期为 0（`day_key` 是连续的"历元第几天"，所以 +i 就是 +i 天）
    let mut daily_map: HashMap<i64, i64> = HashMap::new();
    for i in 0..span {
        daily_map.insert(start_dk + i, 0);
    }

    let (pairs, gaps) = match field {
        DailyField::Count => read_window_years(
            DOMAIN_DAILY,
            &years_to_query,
            start_dk,
            end_dk,
            query_daily_window_in_conn,
        ),
        DailyField::Seconds => read_window_years(
            DOMAIN_DAILY,
            &years_to_query,
            start_dk,
            end_dk,
            query_daily_seconds_window_in_conn,
        ),
    };
    for (dk, c) in pairs {
        if let Some(e) = daily_map.get_mut(&dk) {
            // 钳零在 SQL 里已经做了；这里再兜一次，任何新的读数入口都不能把负数带回序列。
            *e += c.max(0);
        }
    }

    let small_start_dk = day_key_of_date(years::window_bounds(today, small_days, year).0);
    let (_, small_years_list, small_list_gap) = window_start_and_years(today, small_days, year);
    let small_years: std::collections::HashSet<i32> = small_years_list.into_iter().collect();
    let mut small_series: Vec<(String, i64)> = Vec::with_capacity(small_days as usize);
    let mut wide_series: Vec<(String, i64)> = Vec::with_capacity(daily_map.len());
    for (dk, c) in daily_map {
        if let Some(d) = day_key_to_date(dk) {
            let row = (d.format("%Y-%m-%d").to_string(), c);
            if dk >= small_start_dk {
                small_series.push(row.clone());
            }
            wide_series.push(row);
        }
    }
    small_series.sort();
    wide_series.sort();
    let mut small_unreadable: Vec<String> = gaps
        .iter()
        .filter(|(y, _)| small_years.contains(y))
        .map(|(_, s)| s.clone())
        .collect();
    if let Some(gap) = small_list_gap {
        small_unreadable.push(gap);
    }
    let mut wide_unreadable: Vec<String> = gaps.into_iter().map(|(_, s)| s).collect();
    if let Some(gap) = wide_list_gap {
        wide_unreadable.push(gap);
    }
    (
        DailyTotals {
            series: small_series,
            unreadable: small_unreadable,
        },
        DailyTotals {
            series: wide_series,
            unreadable: wide_unreadable,
        },
    )
}

/// 查询最近 N 天每日按键数：[(YYYY-MM-DD, 次数)]，含"这一轮没读全"。
pub fn daily_counts_totals(days: i64, year: Option<i32>) -> DailyTotals {
    // 单窗口出口 = 两段同宽。窗口算术、补零、缺读点名都住在 `read_daily_pair`，
    // 这里不再自己走一遍（那正是"同一件事两份答案"当年长出来的地方）。
    read_daily_pair(days, days, year).0
}

/// 一趟查回快照线程那一拍要的两段每日序列：给图的 `chart_days`，与给打卡条的
/// `lookback_days`（打卡那条要用宽的那段；它的缺读**不进**图的那句点名，理由见
/// 本文件上面的 `read_daily_pair`）。
pub fn daily_counts_windows(chart_days: i64, lookback_days: i64) -> (DailyTotals, DailyTotals) {
    read_daily_pair(chart_days, lookback_days, None)
}

/// 查询最近 N 天每日按键数：返回 [(YYYY-MM-DD, 次数)]。
///
/// ⚠ 数组交不回"这一轮有没有读全"；面板与导出请走 [`daily_counts_totals`]。
/// 留给 Lua 宿主、打卡条那条（它上面另有 `check_daily_counts_readable` 那道闸）与 CLI。
pub fn get_daily_counts(days: i64, year: Option<i32>) -> Vec<(String, i64)> {
    daily_counts_totals(days, year).series
}

/// 顶部周期 → 该数几天。`-1` 今日 / `0` 总计 / 正整数 = 近 N 天 / 其余退回 7 天。
///
/// 尺子放在 core 是因为同一件事有三处在问：界面的趋势/小时/星期三张图、导出报告里那
/// 三段"时间切面"、以及 `focusflow-cli --hours`。各写一份就会出现"同一份库、
/// 屏幕上说是近 30 天、命令行里说是全部历史"。
///
/// `0`（「总计」）刻意是 30 而不是 `MAX_QUERY_DAYS`：图横跨全部历史就画不成（一天一根柱，
/// 几年下来几百根挤在一张卡上），而这三张切面各自数的是哪一段由调用方在屏上自己念出来
/// （`desktop-native/src/data.rs` 的 `window_text`，「总计」那一档念「近 30 天」）。
/// ⚠ 这一把尺子**不再**是卡片那句「日均」的分母：那一格在「总计」档吃的是全历史里记到过
/// 次数的天数（[`get_alltime_max_day`] 的 `active_days`）。旧注释写的"与卡片同一个分母"
/// 在 2026-10-29 那一笔之后就不成立了 —— 分子是整个周期，分母却按图上这一段数，
/// 「总计」那一档的日均因此被抬了十几倍，那才是先要修的地方。
pub fn chart_window_days(period: i64) -> i64 {
    match period {
        -1 => 1,
        0 => 30,
        n if n > 0 => n,
        _ => 7,
    }
}

/// 最近 N 天每日活跃秒数：[(YYYY-MM-DD, 秒)]，含"这一轮没读全"。
///
/// 与 [`daily_counts_totals`] 是同一趟窗口机制的另一列（都走 `read_daily_pair_of`），
/// 所以同一天在两列里的日期串、补零、缺读点名的口径完全一致。
/// 这一列是看板「活跃时长」的出处；它**含**没采到前台应用的那段时间，
/// 因此一定 ≥ 按应用秒数加总的排行那一格，两条读数不该互相校对。
pub fn daily_seconds_totals(days: i64, year: Option<i32>) -> DailyTotals {
    read_daily_pair_of(days, days, year, DailyField::Seconds).0
}

/// 看板那一页的时间范围（方案 3.2：固定这三档，只允许切范围，不做自定义看板）。
///
/// 缺省 `Week`（14 节第 3 项按默认执行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashRange {
    Today,
    Week,
    Month,
}

/// 默认「本周」（方案 14 节第 3 项按默认执行）。`ViewState` 那一类"一屏交互状态"
/// 要能 `Default`，它带的就是这一档 —— 缺省写在类型上，页面那边就不用各写一个初值。
impl Default for DashRange {
    fn default() -> Self {
        Self::Week
    }
}

impl DashRange {
    /// 页签上那两个字。
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Week => "本周",
            Self::Month => "本月",
        }
    }

    /// 这一档**含今天**一共几天，也就是既有窗口读数要的 `days` 参数。
    ///
    /// 为什么不新开一条 `(start, end)` 区间查询：整个查询层只认"从今天往前 N 天"或"某一天"
    /// （窗口那一段见 `read_window_years`），而日历范围的上界永远是今天 —— 本周/本月
    /// 恰好就等价于"含今天的 N 天"。另开一条区间 API 等于给同一件事第二把尺子，
    /// 而后头的补零、跨年合并、缺读点名都要再走一遍。
    ///
    /// `today` 是**参数**而不是内部取时钟：跨月那一拍（1 号）、跨年那一周、周一与周日
    /// 这两端都得能在用例里造出来，否则这条规则只能等日历自己走到那天才验得到。
    /// 周起点是周一（与 `aggregate_weekday` 那一把尺子同源：它的 0 就是周一），
    /// 周六周日不跳过（14 节第 2 项已确认）。
    pub fn days_including_today(self, today: chrono::NaiveDate) -> i64 {
        use chrono::Datelike;
        match self {
            Self::Today => 1,
            Self::Week => today.weekday().num_days_from_monday() as i64 + 1,
            Self::Month => today.day() as i64,
        }
    }
}

/// 指定日期每小时按键数（长度 24），含"这一轮没读全"。
///
/// 与 [`hourly_window_totals`] 是两件事：那一问跟着顶部周期把窗口内每天加总，这一问只看
/// 某一天几点多几点少。
///
/// ⚠ 现量（2026-10-29）：这一问在**生产端一个读者都没有**——唯一的引用是下面那个交数组的
/// 薄包装 [`get_hourly_stats`]，而那个包装也只剩测试与再导出在点名；周报正文里根本没有
/// 时段那一节（只有每日活跃／键鼠榜／应用／设备榜四节），Lua 宿主也没有 hourly 入口。
///
/// 这一支以前四道各自折：`with_ro_conn` 把打不开折成 `None`、`table_exists` 把问不出
/// 折成"没这张表"、`prepare`/`query_map` 的错误只写日志、取行用 `rows.flatten()`
/// 把"读到坏页"折成"就这几个小时有记录"。四道的结局都是 24 个 0 —— 于是周报把一份
/// 读不动的历史印成"这一周夜里什么都没发生"。
pub fn hourly_stats_totals(target_date: Option<chrono::NaiveDate>) -> HourlyTotals {
    let d = target_date.unwrap_or_else(|| Local::now().date_naive());
    let dk = day_key_of_date(d);
    let year = d.year();
    let path = paths::year_db_path(year);
    let gap_of = |why: String| format!("{year} 年库{DOMAIN_DAY_HOURS}读不出来: {why}");
    // 先过那道"在不在"的三态闸：没有这一年的库是答案（安静 24 个 0），
    // 说不出才要出声 —— 少了这一步，周报会把"没有 2020 年的库"讲成一份拒绝。
    let mut unreadable: Vec<String> = Vec::new();
    match gate_year(year, &path, DOMAIN_DAY_HOURS) {
        YearGate::SkipAbsent => {
            return HourlyTotals {
                hours: vec![0i64; 24],
                unreadable,
                rhythm: [[0i64; 24]; 7],
            }
        }
        YearGate::CannotTell(why) => {
            unreadable.push(gap_of(why));
            return HourlyTotals {
                hours: vec![0i64; 24],
                unreadable,
                rhythm: [[0i64; 24]; 7],
            };
        }
        YearGate::Read => {}
    }
    let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(i64, i64)>> {
        match connection::table_presence_cached(conn, "hourly_counts") {
            connection::Presence::No => return YearRead::NoTable,
            connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
            connection::Presence::Yes => {}
        }
        let rows = match conn.prepare("SELECT hour, count FROM hourly_counts WHERE date_key = ?1") {
            Ok(mut stmt) => stmt
                .query_map([dk], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
            Err(e) => Err(e),
        };
        match rows {
            Ok(list) => YearRead::Read(list),
            Err(e) => {
                tracing::error!("小时分布查询失败（{year} 年库）: {e}");
                YearRead::Unreadable(format!("{DOMAIN_DAY_HOURS}读不出来: {e}"))
            }
        }
    });
    let mut hours = vec![0i64; 24];
    let mut rhythm = [[0i64; 24]; 7];
    match got {
        Err(why) => unreadable.push(gap_of(why)),
        Ok(YearRead::Unreadable(why)) => unreadable.push(gap_of(why)),
        // 没有这张表 = 那一天确实没有按小时的记录；安静交回 24 个 0
        Ok(YearRead::NoTable) => {}
        Ok(YearRead::Read(list)) => {
            // 单日那一问也把节奏那一格填上：`HourlyTotals` 上这个字段的语义是
            // 「这一趟读回来的 7×24 网格」，不是「只有窗口那一问才填」。只填 `hours`
            // 而把网格留成全零，读的人会以为「这一天所有时段都没记录」。
            let wd = d.weekday().num_days_from_monday() as usize;
            for (h, c) in list {
                // 越界的小时值历史上真存过，这一问是承重的（与窗口那一问同一道闸）
                if (0..24).contains(&h) {
                    // 负数行只可能来自手改/坏导入/旧备份：与窗口那一问同一把钳零尺子。
                    let c = c.max(0);
                    hours[h as usize] += c;
                    rhythm[wd][h as usize] += c;
                }
            }
        }
    }
    HourlyTotals {
        hours,
        unreadable,
        rhythm,
    }
}

/// 查询指定日期每小时按键数（返回长度 24 的列表）。
///
/// ⚠ 同 [`get_daily_counts`]：24 个 0 说不出"那一天没记录"还是"这一年读不动"。
///
/// ⚠ 现量（2026-10-29）：生产端**没有调用方**——"只用数组的旧调用方"随旧前端一起删了，
/// 剩下的命中只有测试与 `db` 的再导出。要问每小时请走 [`hourly_window_totals`]（它交得回
/// "这一轮有没有读全"）。
pub fn get_hourly_stats(target_date: Option<chrono::NaiveDate>) -> Vec<i64> {
    hourly_stats_totals(target_date).hours
}

/// 所选窗口内每小时的合计键数（长度 24），含"这一轮没读全"。
///
/// 与 [`get_hourly_stats`]（只看某一天）不是一件事，两个都留着：周报的时段直方图问的就是
/// "那一天几点"，而分析页的每小时分布要跟顶部周期走 —— 把一头硬套成另一头，就会有一头
/// 说错话（旧写法是整页写死今日，顶部选了「近 1 年」图上的标题却还写着"今日"）。
/// ⚠ 那一天那一问（`get_hourly_stats`）现在只是它的薄包装：二元组交不回"这一轮有没有读全"。
/// 现量（2026-10-29）问这一条的只有两处——面板（`desktop-native/src/data.rs`）与 CLI
/// （`--hours`）；周报没有时段那一节，Lua 宿主也没有 hourly 入口，所以那一天那一问连同
/// 它的数组包装在生产端一个读者都没有。
///
/// 跨年份那套口径照 [`daily_counts_totals`]：某一年的库**问不出在不在**时跳过它并点名是哪一年、
/// 为什么，绝不折成"那一年每小时都是 0"。
pub fn hourly_window_totals(days: i64, year: Option<i32>) -> HourlyTotals {
    let today = Local::now().date_naive();
    let days = clamp_query_days(days);
    let (start, end) = years::window_bounds(today, days, year);
    let (_, years_to_query, list_gap) = window_start_and_years(today, days, year);
    let start_dk = day_key_of_date(start);
    let end_dk = day_key_of_date(end);
    let mut hours = vec![0i64; 24];
    let mut rhythm = [[0i64; 24]; 7];
    // 一次读回 `(date_key, hour, count)`：`hours` 由这些行加总，`rhythm` 按**本地日历**
    // 的星期几落格。两列出自同一批行，屏上「小时分布」与「节奏」不会一拍对不上。
    let (rows, gaps) = read_window_years(
        DOMAIN_HOURLY,
        &years_to_query,
        start_dk,
        end_dk,
        query_hourly_grid_in_conn,
    );
    for (dk, h, c) in rows {
        // 越界的小时值历史上真存过，这一问是承重的（与 `get_hourly_stats` 同一道闸）
        if !(0..24).contains(&h) {
            continue;
        }
        hours[h as usize] += c;
        if let Some(d) = day_key_to_date(dk) {
            let wd = d.weekday().num_days_from_monday() as usize;
            rhythm[wd][h as usize] += c;
        }
    }
    // 每小时图只有一段窗口，用不着按年份分头交回 ⇒ 把年份这一格就地抹掉
    let mut unreadable: Vec<String> = gaps.into_iter().map(|(_, s)| s).collect();
    if let Some(gap) = list_gap {
        unreadable.push(gap);
    }
    HourlyTotals {
        hours,
        unreadable,
        rhythm,
    }
}

/// 查询所选窗口内每小时的合计键数（返回长度 24 的列表）。
///
/// ⚠ 同 [`get_daily_counts`]：长度 24 的数组说不出"这一轮没读全"。面板与导出走
/// [`hourly_window_totals`]。
pub fn get_hourly_totals(days: i64, year: Option<i32>) -> Vec<i64> {
    hourly_window_totals(days, year).hours
}
