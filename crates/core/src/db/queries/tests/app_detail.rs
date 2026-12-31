#![allow(unused_imports)]

use super::super::*;
use super::support::*;
use chrono::{Duration, Local, NaiveDate};

/// 铺一批应用时长：每行 `(日期, 应用名, 秒)`，按**日期自己那一年**落库（跨年窗口要读两个库）。
fn seed_apps(rows: &[(NaiveDate, &str, i64)]) {
    for (date, name, secs) in rows {
        let year = chrono::Datelike::year(date);
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO app_usage(date_key, app_name, seconds) VALUES (?1, ?2, ?3)",
            rusqlite::params![day_key_of_date(*date), name, secs],
        )
        .unwrap();
    }
    invalidate_years_cache();
}

fn dstr(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// 四个窗口、周期、排名、占比分母、活跃天数与近 30 天分布必须与排行那一套读数同一把尺子。
#[test]
fn app_detail_matches_the_board_rulers_for_every_period() {
    let _lock = paths::test_app_dir_lock();
    let _tmp = paths::test_app_dir("app_detail_windows");
    let today = Local::now().date_naive();
    let day = |back: i64| today - Duration::days(back);
    seed_apps(&[
        (day(0), "编辑器", 600),
        (day(0), "浏览器", 300),
        (day(1), "编辑器", 1200),
        (day(10), "编辑器", 3000),
    ]);

    let d = get_app_detail("编辑器", -1);
    assert_eq!((d.today, d.week, d.all), (600, 1800, 4800));
    assert_eq!(d.period, -1);
    assert_eq!(d.period_seconds, 600, "-1 这一档的分子就是今日");
    assert_eq!(
        d.period_total, 900,
        "今日应用时长合计（编辑器 600 + 浏览器 300）"
    );
    assert_eq!((d.rank, d.app_count), (1, 2));
    assert_eq!(d.active_days, 3, "有记录的三天；没有记录的日子不进活跃天数");
    assert_eq!(d.first_date, dstr(day(10)));
    assert_eq!(d.last_date, dstr(today));
    assert_eq!(d.trend.len(), 30, "近 30 天分布固定 30 格，缺的补 0");
    assert_eq!(d.trend[29], (dstr(today), 600));
    assert_eq!(d.trend[28].1, 1200, "昨天那一格是昨天那个应用的时长");
    assert!((d.avg_per_active_day - 4800.0 / 3.0).abs() < 0.01);

    // 近 7 天：分子只算窗口内那 1800 秒；分母与榜同一趟读回来
    let w = get_app_detail("编辑器", 7);
    assert_eq!(w.period_seconds, 1800);
    let board = app_stats_totals(Some(7), None);
    assert_eq!(
        w.period_total, board.total,
        "占比分母就是应用榜那一趟的总数"
    );
    assert_eq!(w.rank, 1);

    // 总计：跨年度库把每一天都算进来
    let a = get_app_detail("编辑器", 0);
    assert_eq!(a.period_seconds, av_all(&a));
    assert_eq!(a.period_seconds, 4800);

    // 非法周期按今日（与 `get_device_detail` 同一条归一约定）
    let bad = get_app_detail("编辑器", -7);
    assert_eq!((bad.period, bad.period_seconds), (-1, 600));
}

/// `period = 0` 的分子必须等于总数：两条路径都对 `series` 求和，别一处分母全史、分子今日。
fn av_all(d: &AppDetail) -> i64 {
    d.all
}

/// 查一个库里根本没有的应用：交回 0 与空日期，不 panic、不把"没有"说成一个数。
#[test]
fn app_detail_unknown_app_is_empty_not_panicking() {
    let _lock = paths::test_app_dir_lock();
    let _tmp = paths::test_app_dir("app_detail_unknown");
    let today = Local::now().date_naive();
    seed_apps(&[(today, "编辑器", 600)]);
    let d = get_app_detail("不存在的应用", -1);
    assert_eq!((d.today, d.week, d.all, d.period_seconds), (0, 0, 0, 0));
    assert_eq!(d.rank, 0, "没进榜就没有名次");
    assert_eq!(d.active_days, 0);
    assert_eq!(d.avg_per_active_day, 0.0);
    assert_eq!((d.first_date.as_str(), d.last_date.as_str()), ("", ""));
    assert!(d.trend.iter().all(|(_, s)| *s == 0));
}

/// 未来日期的行不进详情：时钟拨快再回拨、恢复旧备份都会留下这种行。
#[test]
fn app_detail_ignores_rows_from_the_future() {
    let _lock = paths::test_app_dir_lock();
    let _tmp = paths::test_app_dir("app_detail_future");
    let today = Local::now().date_naive();
    let tomorrow = today + Duration::days(1);
    seed_apps(&[(today, "编辑器", 100), (tomorrow, "编辑器", 9999)]);
    let d = get_app_detail("编辑器", 0);
    assert_eq!(d.all, 100, "明天那一行不许进总数");
    assert_eq!(d.last_date, dstr(today), "最近使用不许显示明天");
    assert_eq!(d.trend[29].1, 100, "分布里今天仍是今天的数");
}

/// 被手改/坏导入留下的负数秒不许抵掉别的应用：榜单合计、每应用合计与详情按天序列
/// 用同一把尺子（sequence 那一侧逐行 `sec.max(0)`）。裸 `SUM(seconds)` 会让「周期总时长」
/// 比详情自己的分子还小（占比 >100%），只剩负数的应用还会占着名次。
#[test]
fn a_negative_seconds_row_cannot_cancel_the_ranking_total() {
    let _lock = paths::test_app_dir_lock();
    let _tmp = paths::test_app_dir("app_detail_negative");
    let today = Local::now().date_naive();
    seed_apps(&[(today, "编辑器", 600), (today, "坏行", -50)]);
    connection::clear_ro_cache();

    let board = app_stats_totals(Some(1), None);
    assert_eq!(board.total, 600, "负秒行不许把合计抵成 550");
    assert_eq!(board.rows.get("编辑器"), Some(&600));
    assert!(
        !board.rows.contains_key("坏行"),
        "钳成 0 秒的应用不该进榜: {:?}",
        board.rows
    );

    let d = get_app_detail("编辑器", -1);
    assert_eq!(d.period_seconds, 600);
    assert_eq!(d.period_total, 600, "分母与分子同一把尺子");
    assert_eq!((d.rank, d.app_count), (1, 1));

    let bad = get_app_detail("坏行", -1);
    assert_eq!(bad.period_seconds, 0);
    assert_eq!(bad.rank, 0, "被钳成 0 秒的行不参与排名");
    assert_eq!(bad.active_days, 0);
}

/// 某一年库打不开时，详情要把那一句带出来 —— 否则「活跃天数 / 首次使用」都是假断言。
#[test]
fn app_detail_keeps_the_unreadable_years() {
    let _lock = paths::test_app_dir_lock();
    let _tmp = paths::test_app_dir("app_detail_unreadable");
    let today = Local::now().date_naive();
    seed_apps(&[(today, "编辑器", 600)]);
    // 一份不是数据库的年度库：`available_years` 对打不开的文件保守地当"有数据"，
    // 于是它真会进详情那一趟逐年读 —— 结局必须是"读不出来"，不是"那一年没记录"。
    let bad = paths::year_db_path(2030);
    std::fs::write(&bad, b"this is not a sqlite database").unwrap();
    invalidate_years_cache();
    let d = get_app_detail("编辑器", 0);
    assert!(
        d.unreadable.iter().any(|g| g.contains("2030")),
        "坏掉的那一年必须点名: {:?}",
        d.unreadable
    );
    assert!(
        d.unreadable.iter().any(|g| g.contains("应用时长")),
        "理由要说是哪一栏读不出来: {:?}",
        d.unreadable
    );
    let _ = std::fs::remove_file(&bad);
}

/// 接线守卫：详情页的排行/分母必须走带缺口的读数，按天序列必须过三态闸。
#[test]
fn the_app_detail_readers_use_the_three_state_api() {
    let prod = super::support::prod_src();
    let at = prod
        .find("pub fn get_app_detail(")
        .expect("get_app_detail 找不到了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| n + at + 3)
        .unwrap_or(prod.len());
    let code = &prod[at..end];
    assert!(
        !code.contains("get_app_stats("),
        "详情页又走了丢缺口的二元组包装"
    );
    assert!(
        !code.contains("get_app_stats_by_date("),
        "详情页又走了丢缺口的二元组包装"
    );
    assert_eq!(
        code.matches("gaps.extend(totals.unreadable)").count(),
        3,
        "三条周期分支（今日/全部/近 N 天）都要把缺读并进详情页那份账"
    );

    let at = prod
        .find("pub(super) fn app_date_series(")
        .expect("app_date_series 找不到了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| n + at + 3)
        .unwrap_or(prod.len());
    let series = &prod[at..end];
    // 注释里会出现 `rows.flatten()` 这个写法本身（它正是这条判据要说的事），
    // 所以先滤掉注释行再数：判据只看代码。
    let series_code: String = series
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "table_presence_cached",
        "YearRead::NoTable",
        "YearRead::Unreadable",
    ] {
        assert!(
            series_code.contains(needle),
            "按天序列少了一道三态闸: {needle}"
        );
    }
    assert!(
        !series_code.contains(".flatten()"),
        "取行又用 rows.flatten()：坏页那一项会被折成「那几天没用」"
    );
}
