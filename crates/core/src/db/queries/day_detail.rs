//! 单日详情：点日历里某一天，看这一天自己的键鼠/应用/小时读数。
//!
//! 与设备/应用详情同一形状（点一格看一页），但这里**不另造口径**：
//! 总数与键名榜走 [`stats_totals_on`]，应用时长走 [`app_stats_totals_on`]，
//! 小时分布走 [`hourly_stats_totals`]，活跃秒数补一条按日读 `daily_counts.seconds`。
//! 四个读数各自带着"这一轮没读全"的缺读，汇总到 [`DayDetail::unreadable`]。
use super::*;

/// 单日详情（点击分析页「日历」里的某一格时按需查询）。
///
/// 次数是键鼠事件数；`seconds` 是 `daily_counts.seconds` 的活跃秒数（与看板
/// 「活跃时长」同一列）；`app_total` 是应用时长合计，**不是**同一个口径 —— 它只含
/// 识别到前台应用的那段，界面要分开念，不许拿一个除另一个。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DayDetail {
    /// 这一天的本地日期（`YYYY-MM-DD`）。
    pub date: String,
    /// 这一天记到的键鼠次数。
    pub total: i64,
    /// 这一天的活跃秒数（`daily_counts.seconds`）。
    pub seconds: i64,
    /// 今天还没落库的增量（只并进 `total`；历史日为 0）。
    ///
    /// 日历那一格与打卡条都把今天这笔增量并进去了，单日详情若只读库，同一屏上
    /// 会出现「格子说 20,050、弹窗说 20,000」——同一页两把尺子。core 不碰采集侧，
    /// 所以由 native 在打开今天这一页时填；下面的键名/应用/小时分项拿不到它，
    /// 界面要说明这笔只算总数。
    pub pending: i64,
    /// 键名榜里鼠标侧/键盘侧的合计（与榜同一批行，不是卡片那个含增量的总数）。
    pub mouse_total: i64,
    pub keyboard_total: i64,
    /// 键名榜自己的总计（鼠标 + 键盘）；与 `total` 可能差一截，见模块文档。
    pub key_total: i64,
    /// 键名榜，按次数降序（同分按名字升序，走 `format::cmp_rank_desc` 那一把尺子）。
    pub keys: Vec<(String, i64)>,
    /// 应用时长榜，按秒数降序。
    pub apps: Vec<(String, i64)>,
    /// 应用时长合计（占比分母，与 `apps` 同一次读回来）。
    pub app_total: i64,
    /// 24 个小时各自的次数（0..23）。
    pub hourly: Vec<i64>,
    /// 这一轮没答上来的那些问。**非空时上面所有数字都只是下界**，界面必须说出来。
    pub unreadable: Vec<String>,
}

/// 单日活跃秒数：`daily_counts.seconds` 按 `date_key` 读一行。
///
/// 与 `daily_counts_totals` 那一族同一条三态纪律：没有这一年的库 = 安静 0；
/// 问不出在不在 / 库打不开 / 表问不出 / 取行坏页 = 点名，绝不折成"那天没活跃"。
fn day_seconds_on(date: chrono::NaiveDate) -> (i64, Vec<String>) {
    let year = date.year();
    let path = paths::year_db_path(year);
    let dk = day_key_of_date(date);
    let gap_of = |why: String| format!("{year} 年库{DOMAIN_DAILY}读不出来: {why}");
    let mut gaps: Vec<String> = Vec::new();
    match gate_year(year, &path, DOMAIN_DAILY) {
        YearGate::SkipAbsent => return (0, gaps),
        YearGate::CannotTell(why) => return (0, vec![gap_of(why)]),
        YearGate::Read => {}
    }
    let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<i64>> {
        match connection::table_presence_cached(conn, "daily_counts") {
            connection::Presence::No => return YearRead::NoTable,
            connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
            connection::Presence::Yes => {}
        }
        match conn.query_row(
            "SELECT seconds FROM daily_counts WHERE date_key = ?1",
            [dk],
            |r| r.get::<_, i64>(0),
        ) {
            Ok(v) => YearRead::Read(vec![v]),
            // 这一天没有行是答案（那天没记录），不是读失败。
            Err(rusqlite::Error::QueryReturnedNoRows) => YearRead::Read(Vec::new()),
            Err(e) => {
                tracing::error!("单日活跃秒数读不出来（{year} 年库）: {e}");
                YearRead::Unreadable(format!("单日活跃秒数读不出来: {e}"))
            }
        }
    });
    let seconds = match got {
        Err(why) => {
            gaps.push(gap_of(why));
            0
        }
        Ok(YearRead::Unreadable(why)) => {
            gaps.push(gap_of(why));
            0
        }
        // 没有这张表 = 那一天确实没有按日记录；安静 0
        Ok(YearRead::NoTable) => 0,
        Ok(YearRead::Read(v)) => v.first().copied().unwrap_or(0).max(0),
    };
    (seconds, gaps)
}

/// 单日详情：这一天的键鼠次数、活跃秒数、键名榜、应用时长榜与小时分布。
///
/// 传入未来日期也不 panic：读取层按 `date_key` 精确匹配，未来那天就是 0；
/// 三个读数各带自己的缺读，汇总后交给界面。
pub fn get_day_detail(date: chrono::NaiveDate) -> DayDetail {
    let stats = stats_totals_on(date);
    let apps = app_stats_totals_on(date);
    let app_total = apps.total;
    let hourly = hourly_stats_totals(Some(date));
    let (seconds, seconds_gaps) = day_seconds_on(date);

    let mut unreadable = Vec::new();
    unreadable.extend(stats.unreadable);
    unreadable.extend(apps.unreadable);
    unreadable.extend(hourly.unreadable);
    unreadable.extend(seconds_gaps);

    // 键名榜：与屏幕/导出同一把排序尺子；`HashMap` 自己不带顺序。
    let mut keys: Vec<(String, i64)> = stats.rows.into_iter().collect();
    keys.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    let key_total: i64 = keys.iter().map(|(_, c)| *c).sum();
    let mouse_total: i64 = keys
        .iter()
        .filter(|(name, _)| {
            crate::format::MOUSE_GROUPS.contains(&crate::format::classify_key(name))
        })
        .map(|(_, c)| *c)
        .sum();

    let mut apps: Vec<(String, i64)> = apps.rows.into_iter().collect();
    apps.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));

    DayDetail {
        date: date.format("%Y-%m-%d").to_string(),
        total: stats.total.max(0),
        seconds,
        pending: 0,
        mouse_total: mouse_total.max(0),
        keyboard_total: (key_total - mouse_total).max(0),
        key_total: key_total.max(0),
        keys,
        apps,
        app_total: app_total.max(0),
        hourly: hourly.hours,
        unreadable,
    }
}
