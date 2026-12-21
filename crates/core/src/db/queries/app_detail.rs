//! 单个应用的详情读数：跨年度库的按天时长序列、周期排行与占比。
//!
//! 与 `device_detail` 同一形状（点一行看一页），但应用只有 `app_usage` 这一个维度：
//! 没有别名、没有设备身份段要归并，所以这里**不另造一套口径**——周期、今日、排行
//! 全部复用 `app_stats_totals*` 那三条带缺口的读数，序列则按年度库逐个开只读连接。

use super::*;

/// 单个应用的详情（点击「应用排行」某一行时按需查询）。
///
/// 时长单位全是**秒**（`app_usage.seconds` 与原子的口径），界面自己格式化。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AppDetail {
    /// 应用名（`app_usage.app_name`，与排行那一行同一个字符串）
    pub name: String,
    /// 今日 / 近 7 天 / 近 30 天 / 全部 的前台时长（秒）
    pub today: i64,
    pub week: i64,
    pub month: i64,
    pub all: i64,
    /// 所选周期：-1 今日 / 0 全部 / n 近 n 天
    pub period: i64,
    /// 本应用在所选周期内的时长（秒）
    pub period_seconds: i64,
    /// 周期内全部应用的时长（占比分母）
    pub period_total: i64,
    /// 周期内排名（1 起；周期内没有这个应用为 0）
    pub rank: i64,
    /// 周期内有记录的应用个数
    pub app_count: i64,
    /// 有使用记录的天数
    pub active_days: i64,
    /// 活跃日均秒数（活跃天数为 0 时为 0）
    pub avg_per_active_day: f64,
    /// 首次 / 最近使用日期（YYYY-MM-DD）
    pub first_date: String,
    pub last_date: String,
    /// 近 30 天每日时长（含没用的 0，日期升序）
    pub trend: Vec<(String, i64)>,
    /// 这一轮没答上来的那些问（按天序列要逐年问；排行与分母走 `app_stats_totals`）。
    /// **非空时上面这一页所有数字都只是下界**，界面必须说出来 —— 否则「这一年读不动」
    /// 会穿成「这个应用最近没怎么用」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// 一个应用跨年度库的按天时长序列（`date_key` 升序），连同"这一轮没答上来的那些问"。
///
/// 四道折都收进 `gaps`：年度清单列不出来、库打不开、`app_usage` 表问不出在不在、
/// 取行时坏页 —— 任何一道折回"没有"，这一页的「活跃天数 / 首次与最近使用」就变成
/// 关于用户历史的假断言。
pub(super) fn app_date_series(app: &str) -> (Vec<(i64, i64)>, Vec<String>) {
    let mut merged: HashMap<i64, i64> = HashMap::new();
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_APPS);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let gap_of = |why: String| format!("{year} 年库应用时长按天序列读不出来: {why}");
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(i64, i64)>> {
            match connection::table_presence_cached(conn, "app_usage") {
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let mut stmt =
                match conn.prepare("SELECT date_key, seconds FROM app_usage WHERE app_name = ?1") {
                    Ok(s) => s,
                    Err(e) => return YearRead::Unreadable(format!("准备查询失败: {e}")),
                };
            // 取行不许 `rows.flatten()`：坏页那一项的 Err 会被丢掉，某几天的时长悄悄消失，
            // 而这一页照样念得出「活跃天数」——把读失败说成"那几天没用"。
            let rows = stmt.query_map([app], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)));
            match rows.and_then(|it| it.collect::<Result<Vec<_>, rusqlite::Error>>()) {
                Ok(v) => YearRead::Read(v),
                Err(e) => YearRead::Unreadable(format!("读应用时长失败: {e}")),
            }
        });
        match got {
            Ok(YearRead::Read(rows)) => {
                for (dk, sec) in rows {
                    // 负数按 0 兜住：库里被手改/导入坏行时，别让它把别的日子抵掉。
                    *merged.entry(dk).or_insert(0) += sec.max(0);
                }
            }
            // 这一年没有这张表 = 那一年本来就没有应用维度，安静跳过（不是"读不出来"）。
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Unreadable(why)) => gaps.push(gap_of(why)),
            Err(why) => gaps.push(gap_of(why)),
        }
    }
    let mut series: Vec<(i64, i64)> = merged.into_iter().collect();
    series.sort_by_key(|(dk, _)| *dk);
    (series, gaps)
}

/// 应用详情：各周期时长、周期内排名与占比、活跃天数、近 30 天分布。
///
/// `period` 是外部输入（界面药丸/CLI），非法值一律按「今日」——与 `get_device_detail`
/// 同一条归一约定，两处各写一套就会出现"同一屏上分子按今日、分母按全史"。
pub fn get_app_detail(app: &str, period: i64) -> AppDetail {
    let period = if is_valid_period(period) { period } else { -1 };
    let today_date = Local::now().date_naive();
    let today_key = day_key_of_date(today_date);
    let (mut series, mut gaps) = app_date_series(app);
    // 未来日期的行不进详情：系统时钟被拨快后回拨、恢复旧备份都会留下这种行，而同一页
    // 的分母（`app_stats_totals` 的 `[today-n+1, today]` 窗口）不含它 —— 分子带上会让
    // 占比超过 100%，「最近使用」还会显示明天。
    series.retain(|(dk, _)| *dk <= today_key);
    // 0 秒的行不参与"活跃天数"（写入侧不会刻意写 0，但导入的旧库可能带）。
    series.retain(|(_, sec)| *sec > 0);

    let from_key = super::device_detail::period_start_key(today_key, period);
    let sum_where = |f: &dyn Fn(i64) -> bool| -> i64 {
        series
            .iter()
            .filter(|(dk, _)| f(*dk))
            .map(|(_, sec)| *sec)
            .sum()
    };
    let period_seconds = sum_where(&|dk| dk >= from_key);
    let today = sum_where(&|dk| dk == today_key);
    let week = sum_where(&|dk| dk >= today_key - 6);
    let month = sum_where(&|dk| dk >= today_key - 29);
    let all: i64 = series.iter().map(|(_, sec)| *sec).sum();
    let active_days = series.len() as i64;

    // 排名与分母复用「应用排行」那一趟读数（含"哪一年没读上来"）：二元组包装
    // (`get_app_stats`) 会把缺读丢掉，于是排名与占比一起静默变成下界，而详情页那句
    // 「这一轮没读全」并不响。
    let (period_total, mut rows) = if period == -1 {
        let totals = app_stats_totals_on(today_date);
        gaps.extend(totals.unreadable);
        (totals.total, totals.rows)
    } else if period == 0 {
        // 「全部」档的分母/排名也排除未来行：分子已剔除，分母若仍用含未来行的全史，
        // 同一张详情里占比会小于 100%，只存在于未来的应用还能排第一。
        let totals = app_stats_totals_until(today_date);
        gaps.extend(totals.unreadable);
        (totals.total, totals.rows)
    } else {
        let totals = app_stats_totals((period > 0).then_some(period), None);
        gaps.extend(totals.unreadable);
        (totals.total, totals.rows)
    };
    // 榜的顺序与屏幕/导出同一把尺子（次数降序、同分按名字升序）；`HashMap` 自己不带顺序。
    let mut sorted: Vec<(String, i64)> = rows.drain().collect();
    sorted.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    let rank = sorted
        .iter()
        .position(|(name, _)| name == app)
        .map(|i| i as i64 + 1)
        .unwrap_or(0);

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
            let sec = series
                .iter()
                .find(|(k, _)| *k == dk)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            (date_str(dk), sec)
        })
        .collect();

    AppDetail {
        name: app.to_string(),
        today,
        week,
        month,
        all,
        period,
        period_seconds,
        period_total,
        rank,
        app_count: sorted.len() as i64,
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
        unreadable: gaps,
    }
}
