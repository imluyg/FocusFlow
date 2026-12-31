#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 手改/坏导入/旧备份留下的负数计数行不许抵掉有效统计，也不许进榜占位。
///
/// daily_counts / key_counts / hourly_counts / device_key_counts 和 device_counts 一样没有
/// 非负约束；排行/总数若仍用裸 SUM，负数会把别的日子与别的键抵小，界面上还会出现负总数、
/// 负柱或只剩负行的键名占着名次。app_usage 与 device_counts 早已逐行钳到 0，这一条钉住
/// 其余四张表与它们同一把尺子。
#[test]
fn negative_count_rows_cannot_cancel_valid_totals_or_enter_ranks() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("dirty_counts_clamp");
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = |off: i64| day_key_of_date(today - chrono::Duration::days(off));
    let device = "VID_046D&PID_C52B&MI_00";
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        // 每天: (回退几天, 次数, 活跃秒数)。前天的负数行是垃圾，不该抵掉今天与昨天。
        for (off, count, seconds) in [(0i64, 10i64, 120i64), (1, 5, -30), (2, -50, 0)] {
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk(off), count, seconds],
            )
            .unwrap();
        }
        for (off, keys) in [
            (0i64, &[("A", 6i64), ("B", 4), ("坏键", -9)][..]),
            (1, &[("A", 5)][..]),
        ] {
            for (name, count) in keys {
                conn.execute(
                    "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, ?3)",
                    rusqlite::params![dk(off), name, count],
                )
                .unwrap();
            }
        }
        for (off, hour, count) in [(0i64, 9i64, 4i64), (0, 10, -3), (1, 9, 2)] {
            conn.execute(
                "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk(off), hour, count],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, '键盘', 'keyboard')",
            [device],
        )
        .unwrap();
        let id = connection::device_id_of(&conn, device).unwrap();
        for (name, count) in [("空格", 10i64), ("坏键", -4)] {
            conn.execute(
                "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![dk(0), id, name, count],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, 10)",
            rusqlite::params![dk(0), id],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    // 单日与多日：总数、键榜都不能被负数抵小，负键不能进榜。
    let day = stats_totals_on(today);
    assert_eq!(day.total, 10, "今日总数不许被负数抵小: {day:?}");
    assert_eq!(day.rows.get("A"), Some(&6));
    assert_eq!(day.rows.get("B"), Some(&4));
    assert!(
        !day.rows.contains_key("坏键"),
        "负键不能进榜: {:?}",
        day.rows
    );

    let week = stats_totals(Some(3), None);
    assert_eq!(
        week.total, 15,
        "三天的总数是 10 + 5，负数那天按 0: {week:?}"
    );
    assert_eq!(week.rows.get("A"), Some(&11), "跨天按键数要相加");
    assert!(
        !week.rows.contains_key("坏键"),
        "负键跨天也不能进榜: {:?}",
        week.rows
    );

    // 每日序列（计数与活跃秒数）：负行钳成 0，不出负柱。
    let daily = daily_counts_windows(3, 3).0;
    assert_eq!(
        daily.series.iter().map(|(_, c)| *c).collect::<Vec<_>>(),
        vec![0, 5, 10],
        "前天的负数行按 0: {:?}",
        daily.series
    );
    let secs = daily_seconds_totals(3, None);
    assert_eq!(
        secs.series.iter().map(|(_, s)| *s).collect::<Vec<_>>(),
        vec![0, 0, 120],
        "负秒行按 0，正秒保留: {:?}",
        secs.series
    );

    // 每小时：窗口与单日都不能出现负柱。
    let hours = hourly_window_totals(3, None);
    assert_eq!(
        hours.hours[9], 6,
        "9 点两天的 4 + 2 要保留: {:?}",
        hours.hours
    );
    assert_eq!(hours.hours[10], 0, "10 点的负数行按 0: {:?}", hours.hours);
    let one = hourly_stats_totals(Some(today));
    assert_eq!(one.hours[9], 4);
    assert_eq!(one.hours[10], 0, "单日小时分布也不许出现负数");

    // 单日详情：键榜、小时、秒数全部走同一把钳零尺子。
    let detail = get_day_detail(today);
    assert_eq!(detail.total, 10);
    assert_eq!(
        detail.key_total, 10,
        "键名榜合计不该被坏键抵小: {:?}",
        detail.keys
    );
    assert!(!detail.keys.iter().any(|(n, _)| n == "坏键"));
    assert_eq!(detail.hourly[10], 0);
    assert_eq!(detail.seconds, 120);

    // 今日单问（只读库那条路）：负数也不许念成负的今日次数。
    assert_eq!(get_today_count(None).0, 10);

    // 设备详情里的键名明细：负数行同样不能抵掉有效键或进榜。
    let dev = get_device_detail(device, 0);
    assert_eq!(dev.all, 10);
    let space = dev
        .keys
        .iter()
        .find(|k| k.name == "空格")
        .expect("有效键应在榜");
    assert_eq!(space.count, 10, "有效键次数不许被负数抵小: {:?}", dev.keys);
    assert!(
        !dev.keys.iter().any(|k| k.name == "坏键"),
        "负键不能进设备键榜: {:?}",
        dev.keys
    );
    assert_eq!(dev.key_total, 10, "设备键榜合计与榜行同口径");

    // 今日那一行被手改成负数时，只读库的今日单问也要钳到 0。
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        conn.execute(
            "UPDATE daily_counts SET count = -7 WHERE date_key = ?1",
            [dk(0)],
        )
        .unwrap();
    }
    connection::clear_ro_cache();
    assert_eq!(get_today_count(None).0, 0, "负的今日行不能念成负数");
}
