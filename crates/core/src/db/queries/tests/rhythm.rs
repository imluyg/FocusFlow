#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 节奏网格必须把「星期几」与「几点」分成两维：同一小时落在周一与周三上，
/// 是两个格子，不是一格；而「小时合计」那一列仍要把两格加总。
///
/// 这一条防的是最省事的写法：只按小时聚合（等于把网格压成一行 24 格），
/// 屏上会画出一张每列七格都一模一样的图 —— 有颜色、看着正常、没有任何用处。
#[test]
fn the_rhythm_grid_keeps_the_weekday_and_hour_apart() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_rhythm_split");
    let today = Local::now().date_naive();
    let prev = today - chrono::Days::new(1);
    let (year_today, year_prev) = (today.year(), prev.year());
    for y in [year_today, year_prev] {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
    }
    let dk_today = day_key_of_date(today);
    let dk_prev = day_key_of_date(prev);
    let wd_today = today.weekday().num_days_from_monday() as usize;
    let wd_prev = prev.weekday().num_days_from_monday() as usize;
    {
        let conn = connection::open_rw(&paths::year_db_path(year_today)).unwrap();
        connection::ensure_schema(&conn, year_today).unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 5)",
            [dk_today],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 23, 2)",
            [dk_today],
        )
        .unwrap();
    }
    if year_prev != year_today {
        let conn = connection::open_rw(&paths::year_db_path(year_prev)).unwrap();
        connection::ensure_schema(&conn, year_prev).unwrap();
    }
    {
        let conn = connection::open_rw(&paths::year_db_path(year_prev)).unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 7)",
            [dk_prev],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let read = hourly_window_totals(2, None);
    assert!(
        read.unreadable.is_empty(),
        "夹具两天的库都该读得动: {:?}",
        read.unreadable
    );
    assert_eq!(read.hours[10], 12, "小时合计要把两天加在一起");
    assert_eq!(read.hours[23], 2);
    assert_eq!(
        read.rhythm[wd_today][10], 5,
        "今天 10 点那一格不该并进前一天"
    );
    assert_eq!(read.rhythm[wd_prev][10], 7);
    assert_eq!(read.rhythm[wd_today][23], 2);
    if wd_today != wd_prev {
        assert_ne!(
            read.rhythm[wd_today], read.rhythm[wd_prev],
            "两天的分布不同，网格不许把同一天的模式抄到每一行"
        );
    }
    let grid_total: i64 = read.rhythm.iter().flatten().sum();
    assert_eq!(
        grid_total,
        read.hours.iter().sum::<i64>(),
        "同一批行：网格与小时合计的总数必须相等"
    );
}

/// 窗口边界与越界小时：窗口外那一天、99 点那种历史脏值都不许进格。
#[test]
fn the_rhythm_grid_ignores_out_of_window_days_and_out_of_range_hours() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_rhythm_bounds");
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = day_key_of_date(today);
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 5)",
            [dk],
        )
        .unwrap();
        // 40 天前：把 date_key 写进**今年**的库，证明拦它的是窗口条件而不是分库
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 9)",
            [dk - 40],
        )
        .unwrap();
        // 越界小时：历史上真存过，不许进任何一格，也不许把 24 列撑爆
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 99, 1000)",
            [dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let read = hourly_window_totals(4, None);
    assert_eq!(
        read.rhythm.iter().flatten().sum::<i64>(),
        5,
        "窗口外那天与 99 点都不许进格: {:?}",
        read.rhythm
    );
    assert_eq!(read.hours[10], 5, "小时合计同一条边界");
}

/// 单日那一问（hourly_stats_totals）同样要填网格：同一个结构体上的字段不能
/// 「只有窗口那一问才填」—— 那会让读者把「这一天所有时段都没记录」当成答案。
#[test]
fn the_single_day_reading_fills_the_same_grid() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_rhythm_day");
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = day_key_of_date(today);
    let wd = today.weekday().num_days_from_monday() as usize;
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 8, 3)",
            [dk],
        )
        .unwrap();
    }
    connection::clear_ro_cache();

    let day = hourly_stats_totals(Some(today));
    assert_eq!(day.hours[8], 3);
    assert_eq!(day.rhythm[wd][8], 3, "单日那一问也要把这一格填上");
    assert_eq!(
        day.rhythm.iter().flatten().sum::<i64>(),
        3,
        "这一天只有一个小时有记录"
    );
}

/// 读不动的年份：与小时合计同一道闸（点名是哪一年），网格交回全零而不是半截数。
#[test]
fn the_grid_names_the_year_it_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_rhythm_gaps");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();

    let read = hourly_window_totals(7, Some(year));
    assert_eq!(
        read.unreadable.len(),
        1,
        "坏掉的那一年该点一条名，实得 {:?}",
        read.unreadable
    );
    assert!(
        read.unreadable[0].contains(&year.to_string()),
        "gap 要点到年份: {:?}",
        read.unreadable[0]
    );
    assert!(
        read.rhythm.iter().flatten().all(|v| *v == 0),
        "读不动时网格只是下界（这里是 0），不许拿半截数冒充"
    );
}
