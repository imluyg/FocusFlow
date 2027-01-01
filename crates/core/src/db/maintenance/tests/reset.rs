#![allow(unused_imports)]

use super::super::reset::*;
use super::super::*;
use super::support::*;

/// 启动自愈：不一致的天必须被修好，且体检阶段只读。
#[test]
fn heal_detects_before_writing_and_repairs_mismatch() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal");

    let year = chrono::Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        // 一致的一天
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (1, 'A', 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (1, 9, 10)",
            [],
        )
        .unwrap();
        // 不一致的一天：daily=99 但明细只有 4
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (2, 99)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (2, 'A', 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (2, 9, 4)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    // 体检阶段：只读地发现第 2 天不一致
    {
        let ro = connection::open_ro(&path).unwrap();
        let d = daily_inconsistency(&ro);
        assert!(d.has_daily_mismatch, "应检出 daily 与明细不一致");
        assert_eq!(d.hourly_mismatch_days, vec![2], "只有第 2 天 hourly 偏差");
    }

    heal_daily_consistency();

    let conn = connection::open_ro(&path).unwrap();
    let day1: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let day2: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(day1, 10, "一致的天不应被改动");
    assert_eq!(day2, 4, "不一致的天应被重算为 Σkey_counts");
    let sum2: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM hourly_counts WHERE date_key=2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sum2, 4, "Σhourly 应被对齐到 daily");
    drop(conn);

    // 再跑一次：已经没有可修的东西
    {
        let ro = connection::open_ro(&path).unwrap();
        let d = daily_inconsistency(&ro);
        assert!(!d.has_daily_mismatch);
        assert!(d.hourly_mismatch_days.is_empty());
    }
}

/// daily 被按 key_counts 重算后，hourly 的偏差名单必须按新的 daily 复查：
/// 某天 Σhourly 恰好等于旧 daily（旧名单里没有它）、却与 Σkey_counts 不符时，
/// 旧代码只改 daily 不缩放 hourly，留下 Σhourly != daily 直到下次启动。
#[test]
fn heal_rescales_hourly_against_the_recomputed_daily() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_hourly_after_daily");
    let year = chrono::Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        // 第 2 天：旧代码的常规形状（hourly 与旧 daily 已不符）
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (2, 99)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (2, 'A', 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (2, 9, 4)",
            [],
        )
        .unwrap();
        // 第 3 天：hourly 合计 99 == 旧 daily 99，但 Σkey_counts 只有 4
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (3, 99)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (3, 'A', 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (3, 9, 60)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (3, 10, 39)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    {
        let ro = connection::open_ro(&path).unwrap();
        let before = daily_inconsistency(&ro);
        assert!(before.has_daily_mismatch);
        assert!(
            !before.hourly_mismatch_days.contains(&3),
            "写前体检看不出第 3 天的 hourly 偏差: {:?}",
            before.hourly_mismatch_days
        );
    }

    heal_daily_consistency();

    let conn = connection::open_ro(&path).unwrap();
    for dk in [2i64, 3] {
        let daily: i64 = conn
            .query_row(
                "SELECT count FROM daily_counts WHERE date_key=?1",
                [dk],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(daily, 4, "date_key {dk} 的 daily 应按 Σkey_counts 重算");
        let hourly: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(count),0) FROM hourly_counts WHERE date_key=?1",
                [dk],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            hourly, daily,
            "date_key {dk} 的 hourly 必须跟着重算后的 daily 对齐"
        );
    }
    drop(conn);
    let ro = connection::open_ro(&path).unwrap();
    let after = daily_inconsistency(&ro);
    assert!(!after.has_daily_mismatch);
    assert!(
        after.hourly_mismatch_days.is_empty(),
        "自愈完成后不应留下 hourly 偏差: {:?}",
        after.hourly_mismatch_days
    );
}

/// 自愈与明细探测必须和读取面用同一把尺子：负计数行按 0 计。
/// daily=20、明细 A=15/B=-10 时，读面给出的 Σkey_counts 是 15，
/// 自愈只能把 daily 改成 15，不能拿裸 SUM 的 5 把当天写小、再带着 hourly 一起缩成 5。
#[test]
fn heal_clamps_negative_key_rows_to_the_reading_ruler() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_negative_key_rows");
    let year = chrono::Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 20)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (1, 'A', 15), (1, 'B', -10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (1, 9, 20)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    {
        let ro = connection::open_ro(&path).unwrap();
        let before = daily_inconsistency(&ro);
        assert!(
            before.has_daily_mismatch,
            "daily=20 应被判为与钳零后的明细 15 不一致"
        );
        assert!(
            before.hourly_mismatch_days.is_empty(),
            "钳零后的 hourly 合计 20 与旧 daily 暂时一致: {:?}",
            before.hourly_mismatch_days
        );
    }

    heal_daily_consistency();

    let conn = connection::open_ro(&path).unwrap();
    let daily: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let hourly: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM hourly_counts WHERE date_key=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        daily, 15,
        "daily 必须按钳零后的 Σkey_counts 重算，不能被负行抵成 5"
    );
    assert_eq!(hourly, 15, "hourly 必须跟着重算后的 daily 对齐");
    drop(conn);

    let ro = connection::open_ro(&path).unwrap();
    let after = daily_inconsistency(&ro);
    assert!(!after.has_daily_mismatch);
    assert!(
        after.hourly_mismatch_days.is_empty(),
        "自愈完成后不能再报偏差: {:?}",
        after.hourly_mismatch_days
    );
}

/// 负的小时行不参与 Σhourly：daily=10、hourly={10,-5} 在读取面看来已经是 10。
/// 旧探测拿裸 SUM 得 5，报出实际上不存在的偏差；自愈又因钳零后 cur_total==target
/// 原地返回，于是每次启动都重复报「重算 1 天」而永不收敛。
#[test]
fn heal_treats_negative_hourly_rows_as_zero_and_converges() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_negative_hourly_rows");
    let year = chrono::Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (2, 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (2, 'A', 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (2, 0, 10), (2, 1, -5)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    {
        let ro = connection::open_ro(&path).unwrap();
        let before = daily_inconsistency(&ro);
        assert!(!before.has_daily_mismatch, "daily 与钳零后的明细一致");
        assert!(
            before.hourly_mismatch_days.is_empty(),
            "钳零后 Σhourly=10 与 daily 一致，不该报偏差: {:?}",
            before.hourly_mismatch_days
        );
    }

    heal_daily_consistency();

    let ro = connection::open_ro(&path).unwrap();
    let after = daily_inconsistency(&ro);
    assert!(
        after.hourly_mismatch_days.is_empty(),
        "自愈后仍把这一天报成偏差，说明检测口径没跟读取面统一: {:?}",
        after.hourly_mismatch_days
    );
    let daily: i64 = ro
        .query_row("SELECT count FROM daily_counts WHERE date_key=2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(daily, 10, "本来一致的一天不应被徒手重算");
}

#[test]
fn heal_preserves_days_without_key_detail() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_aggregate_only");
    let year = chrono::Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 99)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (1, 9, 99)",
            [],
        )
        .unwrap();
    }
    {
        let ro = connection::open_ro(&path).unwrap();
        let d = daily_inconsistency(&ro);
        assert!(
            !d.has_daily_mismatch,
            "整个库没有按键明细时，不能把 daily 当成残留偏差"
        );
    }
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (2, 99)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (2, 'A', 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (2, 9, 4)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    heal_daily_consistency();

    let conn = connection::open_ro(&path).unwrap();
    let legacy: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let repaired: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(legacy, 99, "没有按键明细的旧聚合日必须原样保留");
    assert_eq!(repaired, 4, "确有按键明细的偏差日仍按明细重算");
}

/// 「今天没有这个按键」时删除不该付快照；真删了则要快照，且
/// key_counts / daily_counts / hourly_counts 三方必须一起归零。
#[test]
fn delete_key_today_skips_snapshot_when_nothing_to_delete() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("delkey_snap");

    let year = Local::now().year();
    let today_dk = queries::day_key_of_date(Local::now().date_naive());
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, 'A', 6)",
            [today_dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 6)",
            [today_dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, 6)",
            [today_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    assert_eq!(delete_key_today("Ghost"), 0);
    assert_eq!(backup_db_count(), 0, "什么都没删掉却写了一整套快照");

    assert_eq!(delete_key_today("A"), 6);
    assert!(backup_db_count() >= 1, "真的删除后必须留下执行前快照");
    let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
    let daily: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let hourly: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM hourly_counts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let keys: i64 = conn
        .query_row("SELECT COUNT(*) FROM key_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        (keys, daily, hourly),
        (0, 0, 0),
        "三方应一起归零（Σhourly == daily == key_counts）"
    );
}

/// 写线程里还攒着今日按键增量：删除前快照必须先把它们逼进库。
///
/// 旧实现先 `BEGIN IMMEDIATE` 再拍快照：写线程被自己的写锁挡住，flush 等满 3 秒报
/// Missed，快照缺待落库那批；删完提交后写线程才把那批落库，该键今天的记录又「复活」。
#[test]
fn delete_key_today_snapshots_pending_writer_batch_before_deleting() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("delkey_pending_writer");
    queries::invalidate_years_cache();
    let year = Local::now().year();
    let now_ts = Local::now().timestamp();
    let w = crate::db::writer::DbWriter::start(std::time::Duration::from_secs(3600))
        .expect("测试里写线程必须起得来");
    crate::db::writer::register_panic_recovery(std::sync::Arc::clone(&w));
    w.record("A", now_ts);
    w.flush(true);
    // 这一批还只在内存里。
    w.record("A", now_ts + 1);
    assert!(w.has_pending(), "夹具前提：确实有一批未落库");

    let removed = delete_key_today("A");
    w.stop_and_wait();
    assert_eq!(
        removed, 2,
        "已落库的一笔与待落库的一笔都该删掉（不能只删到快照前那半）"
    );

    let live = connection::open_ro(&paths::year_db_path(year)).expect("活库要打得开");
    let left: i64 = live
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM key_counts WHERE key_name='A'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0, "删除之后再落库不能把该键复活");

    // 快照里必须含待落库那批。
    let year_tag = format!("focusflow_{year}_");
    let snap = std::fs::read_dir(paths::backup_dir())
        .expect("备份目录该在")
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with(&year_tag) && n.ends_with(".db")
                })
                .unwrap_or(false)
        })
        .expect("这一轮应产出年度库快照");
    let snap_conn = connection::open_ro(&snap).expect("快照要打得开");
    let in_snap: i64 = snap_conn
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM key_counts WHERE key_name='A'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(in_snap, 2, "快照必须包含拍快照时还在内存里的那批按键");
}

/// 钉住一条不变量：`key_log` 的行数**读不出来**时，本轮既不迁移也不删表、返回 0。
///
/// 修的是"两种状态并成一件"（`.unwrap_or(0)` 把"未知"折成"空表"，而紧接着那条
/// 分支就是 `DROP TABLE`）。**但这条用例不是区分性的**：注入取证 INJ-38 把
/// `.map_err(..)?` 换回 `.unwrap_or(0)` 之后它仍然绿 —— 因为让 `COUNT(*)` 失败的那
/// 批坏页同样让 `DROP TABLE` 失败，表其实没被删掉。所以：
/// - 子代理报的"一次坏页就把仅存的旧明细连表删掉"在这台机器上**不成立**，严重性已降级；
/// - 这条用例真正钉住的是另一头：以后有人把这支改成"读不出来也照删"或"当成迁移成功"，
///   它会红。长路径损坏下"读不出与删不掉同源"这件事记在 §二十。
///
/// 夹具配方与 `queries.rs::available_years_keeps_dbs_whose_pages_are_corrupt`
/// 同族，但**只坏文件后半段**：`key_log` 是最后建的表，它的页在文件尾部，
/// 这样六张聚合表的页还活着 ⇒ 能证明"库打得开、聚合表读得出、只有 key_log 读不出"，
/// 而不是整个文件都是垃圾（那种情况会在 `ensure_schema` 之前就 Err，
/// 用例照不出这一支，属于假绿）。
#[test]
fn unreadable_key_log_is_not_treated_as_empty_and_dropped() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_corrupt");
    let year = 2027i32;
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        // 聚合表先占住前面的页
        for k in 1..2001i64 {
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 1)",
                [k],
            )
            .unwrap();
        }
        connection::ensure_staging_table(&conn).unwrap();
        for k in 1..8001i64 {
            conn.execute(
                "INSERT INTO key_log (key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params![format!("K{k}"), 1_700_000_000 + k],
            )
            .unwrap();
        }
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 4096 * 40, "夹具太小，key_log 没铺到文件尾部");
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();

    // ―― 先证明夹具真的落在"打得开、聚合表读得出、只有 key_log 读不出"这一族 ――
    assert!(
        connection::table_exists_readonly(&path, "key_log"),
        "前提：sqlite_master 在第 1 页，表登记必须还在"
    );
    let conn = connection::open_rw(&path).expect("库头合法，连接该打得开");
    connection::ensure_schema(&conn, year).expect("前提：ensure_schema 必须走得通");
    let daily_ok: i64 = conn
        .query_row("SELECT COUNT(*) FROM daily_counts", [], |r| r.get(0))
        .expect("前提：聚合表那半边要读得出来");
    assert!(daily_ok > 0, "前提：daily_counts 有行，实得 {daily_ok}");
    assert!(
        conn.query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get::<_, i64>(0))
            .is_err(),
        "夹具没坏到 key_log：这条用例什么也没钉住"
    );
    drop(conn);

    // ―― 断言：读不出来时不许把表删掉 ――
    let n = migrate_v2_file(&path, year);
    assert_eq!(n, 0, "读不出来的那一支不能报成「迁了几条」");
    assert!(
        connection::table_exists_readonly(&path, "key_log"),
        "COUNT 读不出来被当成空表 ⇒ key_log 被 DROP 掉了，那份旧明细从此不会再被迁移"
    );
}

/// `key_log` 的存在性这一问读不出来，不是「确认没有这张表」。
///
/// 旧实现只 `warn` 后 `return Ok(0)`：调用方据此当成功，整库复制那条路不回滚副本，
/// 合并那条路不撤导入标记，用户看到导入成功而旧明细还没聚合。这里钉住带原因的错误
/// 必须交回调用方。
#[test]
fn migrate_v2_file_result_errors_when_key_log_presence_is_unreadable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_presence_unreadable");
    let year = 2027i32;
    let path = paths::year_db_path(year);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not a sqlite database").unwrap();
    let presence = connection::table_presence_readonly(&path, "key_log");
    assert!(
        matches!(presence, connection::Presence::Unreadable(_)),
        "夹具前提：这份文件要让 key_log 存在性问不出来，实得 {presence:?}"
    );

    let err = migrate_v2_file_result(&path, year)
        .expect_err("存在性读不出来必须交回 Err；返回 Ok(0) 会让导入误报成功");
    let text = err.to_string();
    assert!(
        text.contains("key_log"),
        "错误要指出是哪一问没答上来: {text}"
    );
}

/// 回归：一致性体检的两条探测以前写成 `.is_ok()` 与 `.unwrap_or_default()`，
/// 于是"读不出来"与"确实没有偏差"是同一个答案 ⇒ 坏库每轮体检都报"健康"，
/// 自愈从此不再经过它，而且一句错都不报。
///
/// 现在 `Inconsistency` 多一条 `probe_errors`：探测没做成必须单独说出来
/// （`heal_daily_consistency` 据此跳过该年并打 `error`，而不是当成健康）。
/// 这条用例点的是纯探测函数本身 —— 日志面没有无头断言可用，能把"三种结局分开"
/// 的只有这个返回值。
#[test]
fn inconsistency_probe_separates_read_failure_from_healthy() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_probe");
    let year = 2027i32;
    let path = paths::year_db_path(year);
    let conn = connection::open_rw(&path).unwrap();
    connection::ensure_schema(&conn, year).unwrap();
    conn.execute(
        "INSERT INTO daily_counts (date_key, count, seconds) VALUES (5, 4, 40)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO key_counts (date_key, key_name, count) VALUES (5, 'A', 4)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO hourly_counts (date_key, hour, count) VALUES (5, 9, 4)",
        [],
    )
    .unwrap();

    // 反向腿先走：三张表齐、数据一致 ⇒ 是"健康"，且没有探测错误
    let ok = daily_inconsistency(&conn);
    assert!(!ok.has_daily_mismatch, "数据本就一致，不该报偏差");
    assert!(ok.hourly_mismatch_days.is_empty());
    assert!(
        ok.probe_errors.is_empty(),
        "健康库不该有探测错误: {:?}",
        ok.probe_errors
    );

    // 第二条探测的表没了 ⇒ 不能当成"没有偏差的一天"
    conn.execute("DROP TABLE hourly_counts", []).unwrap();
    let bad = daily_inconsistency(&conn);
    assert!(
        !bad.probe_errors.is_empty(),
        "hourly_counts 读不出来必须记一条探测错误"
    );
    assert!(
        bad.hourly_mismatch_days.is_empty(),
        "探不出来时不该给出天数: {:?}",
        bad.hourly_mismatch_days
    );

    // 第一条探测的表也没了 ⇒ 两条各记一条（不是一条盖过另一条）
    conn.execute("DROP TABLE daily_counts", []).unwrap();
    let worse = daily_inconsistency(&conn);
    assert_eq!(
        worse.probe_errors.len(),
        2,
        "两条探测都读不出来时要有两条话: {:?}",
        worse.probe_errors
    );
}

/// 逐行解码失败也属于"体检没做成"：原先 `rows.flatten()` 把坏行丢掉，
/// 那几天不进清单、`probe_errors` 还是空 —— 自愈于是把坏库报成健康。
#[test]
fn a_mismatch_row_that_cannot_be_decoded_is_a_failed_probe_not_health() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE daily_counts (date_key, count);
         CREATE TABLE key_counts (date_key, key_name, count);
         CREATE TABLE hourly_counts (date_key, hour, count);
         INSERT INTO daily_counts VALUES ('不是数字', 5);
         INSERT INTO key_counts VALUES ('不是数字', 'A', 5);
         INSERT INTO hourly_counts VALUES ('不是数字', 3, 1);",
    )
    .unwrap();
    let d = daily_inconsistency(&conn);
    assert!(
        d.hourly_mismatch_days.is_empty(),
        "解码失败时不该交出一份天数清单"
    );
    assert!(
        !d.probe_errors.is_empty(),
        "逐行读不出来必须记一条探测错误，不能当成健康（旧 flatten 会静默丢掉）"
    );
}

/// 年度库清单读不出来时，一致性自愈要**说出来**，不能静默当成「都健康」。
///
/// 旧写法用的是 `available_years()`（它把 `read_dir` 的失败折成 `[]`），于是数据目录
/// 出问题的那一轮什么都不修、一行日志都没有；而同一个函数里每一把库级失败都会
/// error!（「体检没做成不能当成健康」）—— 坏在枚举那一步时反而最安静。
#[test]
fn heal_daily_consistency_says_so_when_the_year_list_cannot_be_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("heal_list_fail");
    // 夹具：把数据目录的位置占成一个普通文件 ⇒ `read_dir` 必失败
    //（与 `--reset` 那笔端到端跑过的同款形状）
    let data = paths::data_dir();
    // 先把它清掉：隔离目录里这个路径可能已经是个空目录（上一句才建的），
    // 而往一个已存在的目录上写会得到 PermissionDenied，不是夹具想要的形状。
    let _ = std::fs::remove_dir_all(&data);
    std::fs::write(&data, "这不是目录").expect("占住数据目录的位置");
    queries::invalidate_years_cache();
    assert!(
        queries::try_available_years().is_err(),
        "前提：年度库清单要真的读不出来",
    );

    let ((), logs) = crate::logger::capture_logs(heal_daily_consistency);
    assert!(
        logs.iter().any(|l| l.contains("年度库列不出来")),
        "读不出清单要出声，不能静默停摆（这一轮本来会修的偏差就没人管了）: {logs:?}",
    );
}

/// 删掉今天最后一个键只该把 count 清零：daily_counts.seconds 是当天活跃时长的
/// 唯一来源，旧收尾 SQL 按 count<=0 删整行，会把时长一起删掉。
#[test]
fn deleting_the_last_key_of_today_keeps_the_days_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("delkey_seconds");

    let year = Local::now().year();
    let today_dk = queries::day_key_of_date(Local::now().date_naive());
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, 'A', 6)",
            [today_dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 6, 40)",
            [today_dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, 6)",
            [today_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    assert_eq!(delete_key_today("A"), 6);
    let conn = connection::open_ro(&paths::year_db_path(year)).unwrap();
    let (count, seconds): (i64, i64) = conn
        .query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
            [today_dk],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("这一行必须留着：时长还没归零");
    assert_eq!(count, 0, "计数该归零");
    assert_eq!(seconds, 40, "当天的活跃时长不许被顺手删掉");
}

/// CLI 的 --reset 只走 init_readonly（不补表），旧结构年度库缺 device 两表时
/// 过去会 DELETE 报 no such table、整年回滚且重试永远失败；reset 自己必须先补表。
#[test]
fn reset_completes_on_an_old_schema_year_without_device_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("reset_old_schema");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 7)",
            [],
        )
        .unwrap();
        // 模拟 2026-09-21 之前的四表旧库（连 meta 也没有，且没有 key_log）
        conn.execute_batch(
            "DROP TABLE device_counts; DROP TABLE device_key_counts; DROP TABLE meta;",
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let report = reset_all_data();
    assert!(
        report.failed_years.is_empty(),
        "旧结构年度库必须能补表后清掉，不能永远回滚失败: {report:?}"
    );
    assert!(report.deleted >= 1, "旧库里的那行统计要被清掉: {report:?}");
    let conn = connection::open_ro(&path).unwrap();
    for table in DATA_TABLES {
        let n: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap_or_else(|e| panic!("{table} 应已补建: {e}"));
        assert_eq!(n, 0, "{table} 应当已清空");
    }
}

/// 某年曾导入旧源，cleanup 按日期把它删成空壳后：指纹必须随删除一起清掉；
/// 已是空壳（不进 available_years）的库，reset 也必须按文件找到并清指纹，
/// 否则用户清空后想重导同一份源会被“已导过”指纹静默跳过。
#[test]
fn cleanup_and_reset_clear_import_fingerprints_on_empty_years() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("reset_empty_fingerprint");
    let year = 2020;
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 5)",
            [queries::day_key_of_date(
                chrono::NaiveDate::from_ymd_opt(2020, 1, 1).unwrap(),
            )],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('imported_src_old', 'fingerprint')",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let cleaned = cleanup_old_data(30);
    assert!(
        cleaned.failed_years.is_empty(),
        "cleanup 应成功: {cleaned:?}"
    );
    assert!(cleaned.deleted >= 1);
    let fingerprint_count = |path: &std::path::Path| -> i64 {
        connection::open_ro(path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key GLOB 'imported_src_*'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        fingerprint_count(&path),
        0,
        "cleanup 把一年删空时必须在同一事务清掉导入指纹"
    );

    // 模拟旧版本遗留的空壳库：一头统计行都没有，但仍带导入指纹。
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('imported_src_old', 'fingerprint')",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    assert!(
        !queries::try_available_years().unwrap().contains(&year),
        "空壳年度库确实不在 available_years 名单里（这就是 reset 原先漏掉它的原因）"
    );

    let report = reset_all_data();
    assert!(
        report.failed_years.is_empty(),
        "reset 应处理空壳年度库: {report:?}"
    );
    assert_eq!(
        fingerprint_count(&path),
        0,
        "reset 必须按年度库文件清空壳库的导入指纹，不能只走 available_years"
    );
}

/// 清空必须把暂存明细 key_log 一起清掉：否则下一次启动 migrate_v2 会把刚清空的
/// 键鼠计数重新聚合回来（界面/CLI 已说「已清空」，数据却复活）。
#[test]
fn reset_clears_staged_key_log_so_migration_cannot_resurrect_cleared_counts() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("reset_staged_keylog");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let today_dk = queries::day_key_of_date(Local::now().date_naive());
    let now_ts = Local::now().timestamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        for i in 0..4i64 {
            conn.execute(
                "INSERT INTO key_log(key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params!["A", now_ts + i],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 5)",
            [today_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let report = reset_all_data();
    assert!(!report.incomplete(), "reset 应成功: {report:?}");
    // 模拟下次启动的迁移：它必须先看到 key_log 里没有可迁移的明细。
    let migrated = migrate_v2_file(&path, year);
    assert_eq!(
        migrated, 0,
        "清空后暂存明细还剩 {migrated} 条可迁移：下次启动会重新聚合"
    );
    let conn = connection::open_ro(&path).unwrap();
    let daily: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
            [today_dk],
            |r| r.get(0),
        )
        .unwrap();
    let keys: i64 = conn
        .query_row("SELECT COALESCE(SUM(count), 0) FROM key_counts", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        (daily, keys),
        (0, 0),
        "已清空的键鼠计数被暂存 key_log 在下次启动重新聚合回来了"
    );
}

/// `--reset` 判断「有没有东西可清」与列出待清年份必须与 reset_all_data 同源：
/// 磁盘上存在但没有任何聚合行/key_log 的空壳年度库不会进 try_available_years()，
/// 但 reset 会处理它的导入指纹/设备登记；`year_db_files_for_reset` 必须看得见它。
#[test]
fn reset_file_list_sees_an_empty_shell_year_excluded_from_available_years() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("reset_files_empty_shell");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('imported_src_old', 'fingerprint')",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    assert!(
        !queries::try_available_years().unwrap().contains(&year),
        "夹具前提：没有聚合行/key_log 的空壳不进读侧年份列表"
    );
    let files = super::super::year_db_files_for_reset().expect("枚举年度库文件");
    assert!(
        files.contains(&year),
        "--reset 的年份清单必须包含磁盘上存在但为空的年度库: {files:?}"
    );
}
