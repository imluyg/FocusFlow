#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 四个读数各进各的格子：次数/秒数/键名榜/应用榜/小时分布。
///
/// 这一条同时钉住「鼠标/键盘是把键名榜按 classify_key 分出来的」：不是从卡片那个
/// 含增量的总数里猜的，也不是另查一张表。
#[test]
fn the_day_detail_reads_each_table_into_its_own_column() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_day_detail");
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = day_key_of_date(today);
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 100, 3600)",
            [dk],
        )
        .unwrap();
        for (name, count) in [("A", 30i64), ("鼠标左键", 20), ("空格", 10)] {
            conn.execute(
                "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, name, count],
            )
            .unwrap();
        }
        for (app, sec) in [("Code.exe", 120i64), ("chrome.exe", 60)] {
            conn.execute(
                "INSERT INTO app_usage (date_key, app_name, seconds) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, app, sec],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, 40)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 60)",
            [dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let d = get_day_detail(today);
    assert_eq!(d.date, today.format("%Y-%m-%d").to_string());
    assert_eq!(d.total, 100);
    assert_eq!(d.seconds, 3600);
    assert_eq!(d.key_total, 60);
    assert_eq!(
        d.mouse_total, 20,
        "鼠标侧只算 classify_key 判成鼠标的那些行"
    );
    assert_eq!(d.keyboard_total, 40, "键盘侧 = 榜合计减鼠标侧");
    assert_eq!(
        d.keys,
        vec![
            ("A".to_string(), 30),
            ("鼠标左键".to_string(), 20),
            ("空格".to_string(), 10),
        ],
        "榜按次数降序（同分再按名字）"
    );
    assert_eq!(
        d.apps,
        vec![
            ("Code.exe".to_string(), 120),
            ("chrome.exe".to_string(), 60)
        ]
    );
    assert_eq!(d.app_total, 180);
    assert_eq!(d.hourly.len(), 24);
    assert_eq!(d.hourly[9], 40);
    assert_eq!(d.hourly[10], 60);
    assert!(
        d.unreadable.is_empty(),
        "读得动的库不该点名: {:?}",
        d.unreadable
    );
}

/// 这一天一行都没有：交回全零/空榜/24 个 0，而不是报"读不出来"。
///
/// 未来日期也走同一条路：读取层按 date_key 精确匹配，未来那天就是 0。
#[test]
fn an_empty_day_is_all_zero_and_not_a_refusal() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_day_empty");
    let today = Local::now().date_naive();
    let year = today.year();
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let empty = get_day_detail(today);
    assert_eq!(empty.total, 0);
    assert_eq!(empty.seconds, 0);
    assert!(empty.keys.is_empty());
    assert!(empty.apps.is_empty());
    assert_eq!(empty.hourly, vec![0i64; 24]);
    assert!(empty.unreadable.is_empty());

    let future = get_day_detail(today + chrono::Days::new(1));
    assert_eq!(
        future.total, 0,
        "未来日期不许 panic，也不许把明天的行算进来"
    );
    assert!(future.unreadable.is_empty());
}

/// 越界的小时值不许把 24 格撑大、也不许进任何一格。
#[test]
fn an_out_of_range_hour_does_not_escape_the_24_slots() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_day_hour");
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = day_key_of_date(today);
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, 5)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 99, 1000)",
            [dk],
        )
        .unwrap();
    }
    connection::clear_ro_cache();

    let d = get_day_detail(today);
    assert_eq!(d.hourly.len(), 24);
    assert_eq!(d.hourly.iter().sum::<i64>(), 5, "99 点那笔一分都不许进账");
}

/// 坏年份：四个读数各自点名，但不 panic；数字只是下界（这里是 0）。
#[test]
fn the_day_detail_names_the_year_it_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_day_gaps");
    let today = Local::now().date_naive();
    let year = today.year();
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    std::fs::write(
        paths::year_db_path(year),
        b"this is not a sqlite database at all",
    )
    .unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();

    let d = get_day_detail(today);
    assert!(!d.unreadable.is_empty(), "坏库必须点名，不能折成 0");
    assert!(
        d.unreadable.iter().any(|s| s.contains(&year.to_string())),
        "gap 要点到年份: {:?}",
        d.unreadable
    );
    assert_eq!(d.total, 0);
    assert_eq!(d.seconds, 0);
    assert!(d.keys.is_empty() && d.apps.is_empty());
}
