//! 单台设备的详情读数：身份→id、日期序列、周期排行与登记类型。
//! 从 `db/queries/mod.rs` 抽出（O1.2 生产段按域拆，逻辑未改）。

use super::*;

/// 单台设备在当前周期里的一行键名明细（一行 = 一个键名）。
///
/// 只记键名与次数：采集侧不记录输入内容与顺序，所以这张表能说「这只键盘今天按了哪些键」，
/// 说不出「你打了一句话」。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceKeyRow {
    /// 键名（如「鼠标左键」「空格」「其他按键」）
    pub name: String,
    /// 本周期内这个名字被记到的次数
    pub count: i64,
}

/// 单台设备的详情（点击「设备排行」某一行时按需查询）。
///
/// 给的是各周期次数、排名、占比、活跃天数、近 30 天分布，以及**当前周期的键名明细**
/// （`device_key_counts`，写侧与设备次数同源同口径，只是多带一个键名维度）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceDetail {
    /// 设备实例路径（Raw Input device_key）
    pub key: String,
    /// 展示名（别名优先）
    pub name: String,
    /// 自动解析名
    pub auto_name: String,
    pub has_alias: bool,
    /// mouse / keyboard / hybrid / unknown
    pub kind: String,
    /// 今日 / 近 7 天 / 近 30 天 / 全部 次数
    pub today: i64,
    pub week: i64,
    pub month: i64,
    pub all: i64,
    /// 所选周期：-1 今日 / 0 全部 / n 近 n 天
    pub period: i64,
    pub period_count: i64,
    /// 周期内全部设备次数（占比分母）
    pub period_total: i64,
    /// 周期内排名（1 起；周期内无数据为 0）
    pub rank: i64,
    /// 周期内设备总数
    pub device_count: i64,
    /// 同类型设备内的排名与数量
    pub kind_rank: i64,
    pub kind_count: i64,
    /// 有输入的天数
    pub active_days: i64,
    /// 活跃日均次数（活跃天数为 0 时为 0）
    pub avg_per_active_day: f64,
    /// 首次 / 最近使用日期（YYYY-MM-DD）
    pub first_date: String,
    pub last_date: String,
    /// 近 30 天每日次数（含无输入的 0，日期升序）
    pub trend: Vec<(String, i64)>,
    /// 这一轮没答上来的那些问（详情按年份库要问三趟：按天序列、排行、类型）。
    /// **非空时上面这一页所有数字都只是下界**，界面必须说出来，
    /// 否则"这一年读不动"会穿成"这台设备最近没怎么用"。空 = 读全了。
    ///
    /// ⚠ 键名明细在这一栏下方（`keys`）：2026-11-02 撤过一次（当时原生弹窗不画、CLI 也
    /// 没有出口，全仓零读者），2026-12-09 随弹窗里那张表一起补回来。**写入侧从来没停过**：
    /// `device_key_counts` 一直按设备 × 键名积累，所以补回来时历史数据是现成的。
    pub unreadable: Vec<String>,
    /// 当前周期的键名明细（次数降序；同数按键名升序）。
    ///
    /// 只含 `device_key_counts` 记到的那些事件。设备统计关过一阵、或某个键名走的是
    /// 「其他按键」兜底时，这里的总和会小于 `period_count` —— 两者**不是**同一个分母，
    /// 界面照实念「N 类 / M 次」，别拿它去补齐设备次数。
    pub keys: Vec<DeviceKeyRow>,
    /// `keys` 各行的次数之和（键名明细自己的分母）。
    pub key_total: i64,
}

/// 这台设备在**本库**里的所有 `devices.id`（按硬件身份段认，见
/// [`crate::device_alias::hardware_identity_key`]）。
///
/// `Err` = 这一问没答案，不是「没有登记行」—— 调用方得把这两件事分开说。
///
/// 为什么不写 `WHERE d.device_key = ?1`：`devices.device_key` 的形态不止一种 ——
/// 归组键迁移（`connection::migrate_device_identity_keys`）按库做，历史库被占用时
/// 只跳过（`maintenance::migrate_all_year_device_keys`），于是同一台设备在旧库里
/// 还是完整实例路径、在新库里是身份段。展示侧早就按身份段把它们并成一行
/// （`merge_device_rows`），而单设备查询按文本等值比 —— 两边口径一岔，就是
/// 「排行那一行 1000 次、点进详情只有 600 次」和「别名切个周期就不显示」。
///
/// 在 Rust 里归一而不是注册 SQL 函数：登记表一个库就几行，读全表的成本可以忽略，
/// 而口径与展示侧用的是同一份实现；rusqlite 的自定义函数还要另开 `functions` feature。
///
/// `db_year` 是本库文件的年份，用来接住**占位键**那台设备：它压根没有登记行
/// （排行靠 `query_devices_in_conn` 的 COALESCE 兜底才出现在界面上），光扫 `devices`
/// 永远扫不到 —— 不接住的话界面就是"排行有次数、点开详情全是 0"。键里就写着它的
/// 库内 id，直接解出来；只认与本库年份相符的那一个，别的库的同编号设备不算它
/// （那正是归档占位键要避免的形态）。
///
/// ⚠ 这一条原先配着一个吞错误的 `Vec` 版包装（把读失败折成空表），唯一的调用方
/// （`registered_kind`）改走三态之后它就没人用了，已删。别再造回那种形状：
/// 折成空表等于把「登记表读不动」念成「这台设备这一年没记录」，界面念的是"用得少了"。
pub(super) fn device_ids_of_identity_checked(
    conn: &Connection,
    device_key: &str,
    db_year: i32,
) -> Result<Vec<i64>, String> {
    // 传进来的可以是任意形态（`get_device_detail` 已经归一，直接调这些 helper 的
    // 用例与日后别的调用方未必）：归一是幂等的，这里再归一次不改变答案，
    // 却省掉了"helper 只收身份键"这种看不见的约定。
    let identity = crate::device_alias::hardware_identity_key(device_key);
    let mut ids: Vec<i64> = match conn.prepare("SELECT id, device_key FROM devices") {
        Ok(mut stmt) => {
            // 取行不许用 `rows.flatten()`：`Result` 自身是 `IntoIterator`，坏页那一项的
            // `Err` 会被丢掉 ⇒ 这台设备在这个库里的**一部分 id** 悄悄消失，
            // 后面按 id 查明细就少查几行，界面交出的是"这台设备用得少了"。
            match stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>())
            {
                Ok(list) => list
                    .into_iter()
                    .filter(|(_, key)| crate::device_alias::hardware_identity_key(key) == identity)
                    .map(|(id, _)| id)
                    .collect(),
                Err(e) => return Err(format!("读登记表失败: {e}")),
            }
        }
        Err(e) => return Err(format!("准备登记表的查询失败: {e}")),
    };
    if let Some(rest) = identity.strip_prefix(ARCHIVED_DEVICE_KEY_PREFIX) {
        // 现形 `<年份>:<库内 id>`；旧形是裸 id（那个库连占位登记都没写过），
        // 说的就是"本库的 n 号"。
        let (y, n) = match rest.split_once(':') {
            Some((y, n)) => (y.parse::<i32>().ok(), n.parse::<i64>().ok()),
            None => (None, rest.parse::<i64>().ok()),
        };
        let from_this_db = match y {
            Some(y) => y == db_year,
            None => true,
        };
        // 只有**登记表里一行都没扫到**时，键里的库内 id 才是它当年的 id。
        // 扫到了占位行时，那个数字是迁移前的旧编号：`migrate_device_identity_keys`
        // 会给整表重新下发 id，旧号 3 很可能已经属于另一台设备 —— 再并进去就是
        // 「排行那一行 40 次、点进详情 70 次」。
        if ids.is_empty() {
            if let (true, Some(n)) = (from_this_db, n) {
                ids.push(n);
            }
        }
    }
    Ok(ids)
}

/// `IN (?,?,…)` 的占位符串：只有 `?n`，值一律走绑定参数。
fn in_placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 把 id 列表铺成绑定参数（`&[&dyn ToSql]`）。
fn id_params(ids: &[i64]) -> Vec<&dyn rusqlite::ToSql> {
    ids.iter().map(|i| i as &dyn rusqlite::ToSql).collect()
}

/// 单设备按天次数序列（跨年度库合并，date_key 升序），连同"这一轮没答上来的那些问"。
///
/// 设备维度按年份分库存储，查询必须跨库合并 —— 与 `get_device_stats` 同理。
/// 四道折都收进 `gaps`（原先 `with_ro_conn` 把打不开折成 `None`、`table_exists` 把问不出
/// 折成"没这张表"、`prepare(..).ok()` 与 `rows.flatten()` 把坏页折成"就这些"）：这一栏读不
/// 全时界面念的是"活跃 N 天 / 首次与最近使用日期"，那都是关于**用户历史**的断言。
pub(super) fn device_date_series(identity: &str) -> (Vec<(i64, i64)>, Vec<String>) {
    let mut merged: HashMap<i64, i64> = HashMap::new();
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_DEVICES);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let gap_of = |why: String| format!("{year} 年库按天序列读不出来: {why}");
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(i64, i64)>> {
            match connection::table_presence_cached(conn, "device_counts") {
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let ids = match device_ids_of_identity_checked(conn, identity, year) {
                Ok(ids) => ids,
                Err(why) => return YearRead::Unreadable(why),
            };
            if ids.is_empty() {
                return YearRead::Read(Vec::new());
            }
            let sql = format!(
                "SELECT c.date_key, c.count FROM device_counts c \
                 WHERE c.device_id IN ({})",
                in_placeholders(ids.len())
            );
            let pv = id_params(&ids);
            let rows = match conn.prepare(&sql) {
                Ok(mut stmt) => stmt
                    .query_map(pv.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))
                    .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
                Err(e) => Err(e),
            };
            match rows {
                Ok(list) => YearRead::Read(list),
                Err(e) => {
                    tracing::error!("device_counts 查询失败（{year} 年库，{sql}）: {e}");
                    YearRead::Unreadable(format!("按天序列读不出来: {e}"))
                }
            }
        });
        match got {
            Err(why) => gaps.push(gap_of(why)),
            Ok(YearRead::Unreadable(why)) => gaps.push(gap_of(why)),
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(list)) => {
                for (dk, c) in list {
                    // 负数行是垃圾数据：逐行钳到 0（与 app_date_series 的 sec.max(0) 同一把尺子），
                    // 不能让它抵掉另一年里同一台设备的有效计数。
                    *merged.entry(dk).or_insert(0) += c.max(0);
                }
            }
        }
    }
    let mut series: Vec<(i64, i64)> = merged.into_iter().collect();
    series.sort_by_key(|(dk, _)| *dk);
    (series, gaps)
}

/// 查询单台设备详情。`period` 与统计视图一致：-1 今日 / 0 全部 / n 近 n 天。
///
/// 周期起点单独成一个函数：`period` 是外部输入（前端、CLI 都传），而
/// `today_key - (n - 1)` 在 `n = i64::MAX` 时下溢 —— debug 直接 panic、
/// release（`panic = "abort"`）连进程一起没，夹不住就别让它参与运算。
pub(super) fn period_start_key(today_key: i64, period: i64) -> i64 {
    match period {
        -1 => today_key,
        0 => i64::MIN,
        n => today_key - (n.clamp(1, MAX_QUERY_DAYS) - 1),
    }
}

pub fn get_device_detail(device_key: &str, period: i64) -> DeviceDetail {
    // 交进来的键先归一成身份段。排行行的 key 已经是身份形态，但这是个外部入口
    // （界面快照、CLI、手改的别名文件都可能递来历史形态的完整实例路径），
    // 不归一的话单设备查询与下面那句 `s.key == device_key` 都认不出同一台设备 ——
    // 表现就是「点进去数字比排行那一行小」和「弹窗里没名字」。
    let device_key = crate::device_alias::hardware_identity_key(device_key);
    // 周期也在这里归一：分子那一半（`period_start_key`）把非法负值都当「今日」，
    // 而分母那一半（`device_totals` 的入参）只认 `> 0` —— 传 -2 时分子是今日、
    // 分母与排名是全史，占比和名次当场失真。入口只收三种合法形态，其余按今日算，
    // 与 `period_start_key` 的既有约定一致（`is_valid_period` 只被 CLI 用过）。
    let period = if super::is_valid_period(period) {
        period
    } else {
        -1
    };
    let today_date = Local::now().date_naive();
    let today_key = day_key_of_date(today_date);
    let (mut series, mut gaps) = device_date_series(&device_key);
    // 未来日期的行不进详情：系统时钟被拨快后回拨、恢复旧备份都会留下这种行，而同一页的
    // 分母（`device_totals` 的 `[today-n+1, today]` 窗口）不含它 —— 分子带上会让占比
    // 超过 100%，「最后记录日期」还会显示明天。趋势/"活跃天数/日均"都是从这份序列推的，
    // 在这里一次剔干净。
    series.retain(|(dk, _)| *dk <= today_key);
    // 0 次的行不参与"活跃天数/首次最近"（与 app_detail 同一口径）：写入侧不会刻意
    // 写 0/负数，但导入的旧库、坏备份可能带；上面的合并已经把负数钳成 0。
    series.retain(|(_, c)| *c > 0);

    let from_key = period_start_key(today_key, period);
    let in_period = |dk: i64| dk >= from_key;
    let sum_where = |f: &dyn Fn(i64) -> bool| -> i64 {
        series
            .iter()
            .filter(|(dk, _)| f(*dk))
            .map(|(_, c)| *c)
            .sum()
    };
    let period_count = sum_where(&in_period);
    let today = sum_where(&|dk| dk == today_key);
    let week = sum_where(&|dk| dk >= today_key - 6);
    let month = sum_where(&|dk| dk >= today_key - 29);
    let all: i64 = series.iter().map(|(_, c)| *c).sum();
    let active_days = series.len() as i64;

    // 周期内的排名/占比/类型：复用「设备排行」同一套口径（含别名与同名去重）。
    // 走带缺口的读数：二元组包装会把"这一年 device_counts 没读出来"丢掉，于是排行、
    // 占比分母与台数一起变成静默的下界，而详情页那句「这一轮没读全」并不响。
    let (period_total, stats) = if period == -1 {
        let totals = device_totals_on(today_date);
        gaps.extend(totals.unreadable);
        (totals.total, totals.devices)
    } else if period == 0 {
        // 「全部」档的分母/排名也排除未来行：分子已剔除，分母若仍用含未来行的全史，
        // 同一张详情里占比会小于 100%，只存在于未来的设备还能排第一。
        let totals = device_totals_until(today_date);
        gaps.extend(totals.unreadable);
        (totals.total, totals.devices)
    } else {
        let totals = device_totals((period > 0).then_some(period), None);
        gaps.extend(totals.unreadable);
        (totals.total, totals.devices)
    };
    let idx = stats.iter().position(|s| s.key == device_key);

    // 名称与类型：优先取排行里的行（已套别名、已去重），否则按登记表/VID-PID 回退
    let (name, auto_name, has_alias, kind) = match idx {
        Some(i) => (
            stats[i].name.clone(),
            stats[i].auto_name.clone(),
            stats[i].has_alias,
            stats[i].kind.clone(),
        ),
        None => {
            let auto = fallback_device_name(&device_key);
            let alias = crate::device_alias::table()
                .resolve(&device_key)
                .map(|s| s.to_string());
            let (registered, kind_gaps) = registered_kind(&device_key);
            // 登记表那一问问不出的一句也进这一轮那份账：类型那格回退成 unknown 是显示层的
            // 事，但"哪几问没答上来"这一栏要如实带上它，不然这一格看着与"这台设备没登记"同形
            gaps.extend(kind_gaps);
            (
                alias.clone().unwrap_or_else(|| auto.clone()),
                auto,
                alias.is_some(),
                registered.unwrap_or_else(|| "unknown".to_string()),
            )
        }
    };
    let kind_count = stats.iter().filter(|s| s.kind == kind).count() as i64;
    let kind_rank = stats
        .iter()
        .filter(|s| s.kind == kind)
        .position(|s| s.key == device_key)
        .map(|i| i as i64 + 1)
        .unwrap_or(0);

    // 键名明细：与按天序列同一段窗口，未来日期的行不进（时钟回拨/旧备份留下的行）。
    // 它自己也会报缺读（某一年这张表读不动），与按天序列那份缺口并进同一个 unreadable。
    let (key_rows, key_gaps) = device_key_rows(&device_key, from_key, today_key);
    gaps.extend(key_gaps);
    let key_total: i64 = key_rows.iter().map(|(_, n)| *n).sum();
    let keys: Vec<DeviceKeyRow> = key_rows
        .into_iter()
        .map(|(name, count)| DeviceKeyRow { name, count })
        .collect();

    // 近 30 天分布（缺数据补 0，便于前端直接画柱）
    let date_str = |dk: i64| {
        day_key_to_date(dk)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let trend: Vec<(String, i64)> = (0..30)
        .map(|back| today_key - back)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|dk| {
            let c = series
                .iter()
                .find(|(k, _)| *k == dk)
                .map(|(_, c)| *c)
                .unwrap_or(0);
            (date_str(dk), c)
        })
        .collect();

    DeviceDetail {
        key: device_key.clone(),
        name,
        auto_name,
        has_alias,
        kind,
        today,
        week,
        month,
        all,
        period,
        period_count,
        period_total,
        rank: idx.map(|i| i as i64 + 1).unwrap_or(0),
        device_count: stats.len() as i64,
        kind_rank,
        kind_count,
        active_days,
        avg_per_active_day: if active_days > 0 {
            all as f64 / active_days as f64
        } else {
            0.0
        },
        first_date: series
            .first()
            .map(|(dk, _)| date_str(*dk))
            .unwrap_or_default(),
        last_date: series
            .last()
            .map(|(dk, _)| date_str(*dk))
            .unwrap_or_default(),
        trend,
        keys,
        key_total,
        unreadable: gaps,
    }
}

/// 单台设备在 [`from_key`, `to_key`] 窗口内的键名明细：跨年度库合并，次数降序。
///
/// 与 [`device_date_series`] 同形：按年度库逐个开只读连接；缺表当「这一年没这个维度」
/// （老库安静，不是问不出）；读不出来进 `gaps` —— 那一年这一格只是下界，界面要念出来，
/// 不许把「某年键名明细读不动」折成「这台设备那些键没按过」。
///
/// 成本（合成数据现量，见 `crates/core/tests/perf_probe.rs`）：本设备 3 年 16 万行、
/// 「总计」一档 GROUP BY 全量约 50ms，「今日 / 近 30 天」在 1ms 内。
pub(super) fn device_key_rows(
    identity: &str,
    from_key: i64,
    to_key: i64,
) -> (Vec<(String, i64)>, Vec<String>) {
    let mut merged: HashMap<String, i64> = HashMap::new();
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_DEVICES);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let gap_of = |why: String| format!("{year} 年库键名明细读不出来: {why}");
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(String, i64)>> {
            match connection::table_presence_cached(conn, "device_key_counts") {
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let ids = match device_ids_of_identity_checked(conn, identity, year) {
                Ok(ids) => ids,
                Err(why) => return YearRead::Unreadable(why),
            };
            if ids.is_empty() {
                return YearRead::Read(Vec::new());
            }
            let n = ids.len();
            let sql = format!(
                "SELECT key_name, SUM({POSITIVE_COUNT}) AS cnt FROM device_key_counts \
                 WHERE device_id IN ({}) AND date_key >= ?{} AND date_key <= ?{} \
                 GROUP BY key_name HAVING cnt > 0",
                in_placeholders(n),
                n + 1,
                n + 2
            );
            let mut params = id_params(&ids);
            params.push(&from_key);
            params.push(&to_key);
            let rows = match conn.prepare(&sql) {
                Ok(mut stmt) => stmt
                    .query_map(params.as_slice(), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
                Err(e) => Err(e),
            };
            match rows {
                Ok(list) => YearRead::Read(list),
                Err(e) => {
                    tracing::error!("device_key_counts 查询失败（{year} 年库，{sql}）: {e}");
                    YearRead::Unreadable(format!("键名明细读不出来: {e}"))
                }
            }
        });
        match got {
            Err(why) => gaps.push(gap_of(why)),
            Ok(YearRead::Unreadable(why)) => gaps.push(gap_of(why)),
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(list)) => {
                for (name, n) in list {
                    // SQL 已逐行钳零；这里再兜一次，负面行不能抵掉其他年份的有效键。
                    *merged.entry(name).or_insert(0) += n.max(0);
                }
            }
        }
    }
    let mut rows: Vec<(String, i64)> = merged.into_iter().collect();
    // 次数降序；同数按键名升序 —— 与设备榜同一把尺子（`format::cmp_rank_desc`），
    // 并列时谁在前不许由 HashMap 的遍历序决定。
    rows.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    (rows, gaps)
}

/// 读取设备登记表里的类型（用于周期内无数据、无法从排行取到类型的情况）。
///
/// 交回 `(类型, 这一轮没问出来的那几问)`。按身份段找（[`device_ids_of_identity_checked`]）：
/// 同一台设备在一个库里可能占着两种键形态的历史登记，随便取一条的类型即可。
///
/// 「那一格写 unknown」是显示层的决定，但**某一年问不出**不许再被折成「那一年没登记这台
/// 设备」而一个字都不留。这一支原先有四道各自为政的折：`with_ro_conn` 把打不开折成 `None`、
/// bool 的 `table_exists` 把问不出折成「没这张表」、`device_ids_of_identity` 把登记表读不动
/// 折成「这台设备在这个库没有 id」、`query_row(..).ok()` 把那一行读不动折成「没有类型」。
/// 后果只到"类型那格写着未知"（名称、次数、别名都不受影响，也不写任何东西），
/// 所以它排在同族最后一名 —— 但**判低不等于可以继续静默**：原因并进调用方
/// `get_device_detail` 已有的那份 `unreadable`，详情页那句"这一轮没读全"跟着念出来。
pub(super) fn registered_kind(identity: &str) -> (Option<String>, Vec<String>) {
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_DEVICES);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<String> {
            match connection::table_presence_cached(conn, "devices") {
                // 没有这张表＝这个库压根没登记过设备：安静（那是答案，不是问不出）
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let ids = match device_ids_of_identity_checked(conn, identity, year) {
                Err(why) => return YearRead::Unreadable(why),
                Ok(list) => list,
            };
            let Some(first) = ids.first().copied() else {
                // 这台设备在这一年没登记过：同样是答案，安静
                return YearRead::NoTable;
            };
            match conn.query_row("SELECT kind FROM devices WHERE id = ?1", [first], |r| {
                r.get::<_, String>(0)
            }) {
                Ok(kind) => YearRead::Read(kind),
                Err(rusqlite::Error::QueryReturnedNoRows) => YearRead::NoTable,
                Err(e) => YearRead::Unreadable(format!("读那一行登记的类型时读不出来: {e}")),
            }
        });
        match got {
            Err(why) => {
                gaps.push(format!("{year} 年库设备登记表连打开都办不到: {why}"));
            }
            Ok(YearRead::Unreadable(why)) => {
                gaps.push(format!("{year} 年库设备登记表读不出来: {why}"));
            }
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(kind)) => {
                // 拿到一条就够（同一台设备在多个库里各有一条登记，类型取先问到的那一条）；
                // 前面那些年没问出来的那几句照样要说出去
                return (Some(kind), gaps);
            }
        }
    }
    (None, gaps)
}
