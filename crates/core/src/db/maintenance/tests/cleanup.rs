#![allow(unused_imports)]

use super::super::reset::*;
use super::super::*;
use super::support::*;

/// `vacuum_all` 必须交出"真的压成了几套"，`vacuum_line` 据此说话。
///
/// 回归：CLI 与设置页两侧原先都只看 `incomplete()`，于一套库都没扫到时
/// 两边都说「压缩完成」—— 与 `--backup` 的 `NothingToDo`、`--reset` 的
/// `NothingToClear` 同形，是漏下的第三个出口（这条计数就是为了让那句假话造不出来）。
#[test]
fn vacuum_counts_the_year_dbs_it_actually_compacted() {
    let _lock = crate::paths::test_app_dir_lock();
    let _empty = crate::paths::test_app_dir("vac_empty");
    std::fs::create_dir_all(paths::data_dir()).unwrap();

    let r = vacuum_all();
    assert!(!r.incomplete(), "空目录不是失败: {r:?}");
    assert_eq!(r.touched_years, 0, "一套库都没有时计数必须是 0");
    let line = vacuum_line(&r);
    assert!(
        !line.contains("压缩完成") && line.contains("没有可压缩的年度库"),
        "什么都没压成不许说「压缩完成」: {line}"
    );

    // 建一套有统计行的年度库（空壳会被年份列表剔掉，测不到"压成了"那一支）
    let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
    {
        let path = paths::year_db_path(2026);
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, 2026).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 77)",
            [dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let r2 = vacuum_all();
    assert!(!r2.incomplete(), "有库且压成了: {r2:?}");
    assert_eq!(r2.touched_years, 1, "压成几套就要报几套");
    assert!(
        vacuum_line(&r2).contains("1 套年度库"),
        "给人看的那句要带上套数: {}",
        vacuum_line(&r2)
    );
}

#[test]
fn failed_backup_cleanup_removes_partial_file() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_fail");

    let dst = paths::backup_dir().join("focusflow_2026_20260920_000000.db");
    std::fs::write(&dst, b"partial").unwrap();
    std::fs::write(
        dst.with_file_name("focusflow_2026_20260920_000000.db-shm"),
        b"j",
    )
    .unwrap();
    std::fs::write(
        dst.with_file_name("focusflow_2026_20260920_000000.db-wal"),
        b"",
    )
    .unwrap();

    assert!(
        remove_backup(&dst).is_ok(),
        "没人握着时主文件与两个 sidecar 都该删掉"
    );

    let left: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(left.is_empty(), "半成品与 sidecar 都应被清掉: {left:?}");
}

/// 空清理不该吃备份名额。
///
/// 老实现把 `snapshot_before_destructive` 无条件放在循环之前，于是"保留 90 天
/// 但历史只有 30 天"这种最常见的清理每跑一次就写一整套快照并触发轮转 ——
/// 实测两次空跑留下 4 个文件 / 300KB，把 `max_backups` 的近端档挤掉。
///
/// 后半段是对照组：真有可删的东西时快照必须照旧存在。少了这半段，"跳过快照"
/// 就可能悄悄变成"不可逆操作永远没有兜底"。
#[test]
fn empty_cleanup_skips_snapshot_but_real_cleanup_keeps_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_snap");

    let year = Local::now().year();
    let now_date = Local::now().date_naive();
    let today_dk = queries::day_key_of_date(now_date);
    let old_dk = queries::day_key_of_date(now_date - chrono::Days::new(400));
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 7)",
            [today_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    assert_eq!(cleanup_old_data(30).deleted, 0, "今天那行还在保留窗口内");
    assert_eq!(
        backup_db_count(),
        0,
        "删 0 行却写了快照，白占 max_backups 的近端名额"
    );

    // 对照组：改成"只留今天"，400 天前那行就是可删的
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 3)",
            [old_dk],
        )
        .unwrap();
    }
    assert_eq!(cleanup_old_data(1).deleted, 1, "应删掉那一行过期数据");
    assert!(backup_db_count() >= 1, "真删了数据就必须留下执行前快照");
    let left: i64 = connection::open_rw(&paths::year_db_path(year))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM daily_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 1, "过期行应已删除，只剩今天那行");
}

/// 主动清理不是"数据骤降"：下一次备份不许因为自己刚删的数据报警。
///
/// 异常体检拿上一份备份当基线，而清理会先做执行前快照、再删过期行 —— 于是下一个
/// 备份必然看到总量掉一半以上。旧实现会写 SUSPECT 并冻结轮转，设置页红字让用户
/// 去查"是不是丢数据了"，而那批数据正是他自己刚用 `--cleanup` 删的。
///
/// 反向腿盯的是标记不能把体检永久关掉：清理后的新基线之下真丢了数据，仍要报警。
#[test]
fn a_deliberate_cleanup_is_not_reported_as_losing_data() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_not_loss");

    let year = Local::now().year();
    let today = Local::now().date_naive();
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        for days_ago in 0..60 {
            let dk = queries::day_key_of_date(today - chrono::Days::new(days_ago));
            conn.execute(
                "INSERT INTO daily_counts (date_key, count) VALUES (?1, 2000)",
                [dk],
            )
            .unwrap();
        }
    }
    queries::invalidate_years_cache();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    // 第一份备份当基线：120,000 次 / 60 天
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    // 清理到最近 10 天：执行前快照（仍是 120,000）→ 删掉 50 天
    let report = cleanup_old_data(10);
    assert_eq!(report.deleted, 50, "夹具前提：真的删掉了 50 天");
    // 下一份备份与清理前的快照比会"骤降"，但那是主动清理，不许报异常
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    assert!(
        suspect_notes().is_empty(),
        "把自己删的数据报成异常：{:?}",
        suspect_notes()
    );

    // 反向腿：清理后的基线已经是最新的，再真丢一截就必须报警
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        conn.execute(
            "DELETE FROM daily_counts WHERE date_key < ?1",
            [queries::day_key_of_date(today - chrono::Days::new(1))],
        )
        .unwrap();
    }
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    assert!(
        !suspect_notes().is_empty(),
        "清理之后的真实骤降必须仍然报警（标记不能永久关掉体检）"
    );
}

/// 主动「清空全部数据」之后继续使用一段时间，下一次备份不能把清空前的快照当基线
/// 报「数据骤降」。清空和清理/归档一样是用户明确要求的缩减，必须留下缩减标记；
/// 但标记只能挡掉清空前的旧基线，清空后的新基线再真丢数据仍要报警。
#[test]
fn a_deliberate_full_reset_is_not_reported_as_losing_data() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("reset_not_loss");

    let year = Local::now().year();
    let today = Local::now().date_naive();
    let seed = |days: i64, per_day: i64| {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        for days_ago in 0..days {
            let dk = queries::day_key_of_date(today - chrono::Days::new(days_ago as u64));
            conn.execute(
                "INSERT OR REPLACE INTO daily_counts (date_key, count) VALUES (?1, ?2)",
                rusqlite::params![dk, per_day],
            )
            .unwrap();
        }
    };
    seed(60, 2000);
    queries::invalidate_years_cache();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    // 第一份备份当基线：120,000 次 / 60 天
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    // 清空全部数据：执行前快照（仍是 120,000）成为当前组最新备份，随后数据清零
    let report = reset_all_data();
    assert!(!report.incomplete(), "清空应当完整完成: {report:?}");
    assert!(report.deleted > 0, "夹具前提：真的删掉了数据");

    // 清空后继续使用，攒出比快照小得多的新数据（40,000 / 20 天 < 120,000 / 60 天）
    seed(20, 2000);
    queries::invalidate_years_cache();
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    assert!(
        suspect_notes().is_empty(),
        "把自己刚清空的数据报成异常：{:?}",
        suspect_notes()
    );

    // 反向腿：清空后的新基线已经是最新的，再真丢一大截必须照常报警
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        conn.execute(
            "DELETE FROM daily_counts WHERE date_key < ?1",
            [queries::day_key_of_date(today - chrono::Days::new(4))],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    assert!(matches!(backup_database(5), BackupOutcome::Done { .. }));
    assert!(
        !suspect_notes().is_empty(),
        "清空之后的真实骤降必须仍然报警（标记不能永久关掉体检）"
    );
}

/// 库动不了的时候必须报"哪一年没做成"，而不是报"没有可删的"。
///
/// 旧实现里这两者是同一个回报：`open_rw` / `BEGIN IMMEDIATE` 拿不到就 `continue`，
/// 一行日志都不留，最后打印「已删除 0 条」并退出码 0 —— 挂到计划任务上就是
/// "每天准时什么都不做"。GUI 开着（写线程握着库）是这条路径最常见的现实触发。
/// 这里用只读文件模拟，是为了避免吃满 15 秒 busy_timeout 把门禁拖慢。
#[test]
fn cleanup_names_the_years_it_could_not_touch() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_locked");
    let year = Local::now().year();
    let db = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&db).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 3)",
            [queries::day_key_of_date(
                Local::now().date_naive() - chrono::Days::new(40),
            )],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    // 主库和它旁边的 -wal / -shm 一起只读：少了一个，写路径可能仍然走得通
    let mut targets = vec![db.clone()];
    for suffix in ["-wal", "-shm"] {
        let extra = std::path::PathBuf::from(format!("{}{}", db.display(), suffix));
        if extra.is_file() {
            targets.push(extra);
        }
    }
    for p in &targets {
        if let Ok(mut perm) = std::fs::metadata(p).map(|m| m.permissions()) {
            perm.set_readonly(true);
            let _ = std::fs::set_permissions(p, perm);
        }
    }
    let _restore = RestoreWritable(targets.clone());

    let report = cleanup_old_data(30);
    assert_eq!(report.deleted, 0, "动不了的库不该声称删了行");
    assert!(
        report.incomplete() && report.failed_years.contains(&year),
        "被挡住的年份必须被点名（这就是与\"确实没得删\"的区别）: {report:?}"
    );

    // 对照组：恢复可写后同一次清理要真的做成，不能永远报失败
    drop(_restore);
    let again = cleanup_old_data(30);
    assert!(!again.incomplete(), "解锁后不该还报失败: {again:?}");
    assert_eq!(again.deleted, 1, "解锁后应删掉那行过期数据");
}

/// 回归（B 道第七扫 B5）：清理命令遇上"只有四张表"的老年度库会**永久失败**。
/// `min_stale_date_key` 要遍历 `DATA_TABLES` 全部六张，而那条查询的 `?` 把
/// "表不存在"报成探测失败 ⇒ 该年进 `failed_years`、CLI 退非 0，而没有任何路径
/// 会补建这两张表（GUI 只在真要写入时才 `ensure_schema`）。清理本来就是要把这个
/// 库改写的维护命令 ⇒ 探测之前先把表结构补齐，失败仍然照 `failed_years` 走。
///
/// 探测本身不静默：那一臂原来就会 `tracing::error!` 并计入 `failed_years`
/// （注释还写着"当成有过期行去删是盲删、当成没有是静默漏删"），所以这条**不是**
/// 吞失败那一族，是"永久失败没人修"。
#[test]
fn cleanup_self_upgrades_a_year_db_missing_the_device_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_oldfmt");
    crate::db::queries::invalidate_years_cache();
    let year = Local::now().year() - 2;
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (1, 5, 5)",
            [],
        )
        .unwrap();
        // 退回 2026-09-21 之前的形态：设备两张表还没出生
        conn.execute("DROP TABLE device_key_counts", []).unwrap();
        conn.execute("DROP TABLE device_counts", []).unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    // 前提：这张库确实探测不动（缺表 ⇒ 旧实现把它记成 failed_years）
    assert!(
        !connection::table_exists_readonly(&path, "device_counts"),
        "夹具不对：device_counts 还在，测不到缺表那一支"
    );
    crate::db::queries::invalidate_years_cache();

    let report = cleanup_old_data(1);
    assert!(
        !report.failed_years.contains(&year),
        "{year} 年库不该因为缺表就永远清理失败: {:?}",
        report.failed_years
    );
    assert!(
        report.deleted >= 1,
        "date_key=1 早于保留窗口，要真删掉一条才算走通，实得 {}",
        report.deleted
    );
    assert!(
        connection::table_exists_readonly(&path, "device_counts"),
        "清理该把缺的两张表补上，否则下一次还是同一个坑"
    );
}

/// 手动压缩也要盖上「上次压缩时间」：设置页那句"上次压缩"读的就是 `meta.last_vacuum`，
/// 而原先**只有** `maybe_auto_vacuum` 会写它 —— 于是点"立即压缩"拿到绿色"压缩完成"，
/// 刷新维护区仍写"尚未压缩"（一句成功提示配一格过期事实）。
#[test]
fn vacuum_stamps_the_timestamp_the_settings_page_reads_and_absent_is_not_unreadable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("vacuum_stamp");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let conn = Connection::open(&path).expect("建库");
    connection::ensure_schema(&conn, year).expect("建 meta 表");
    drop(conn);
    // 夹具要成立：开局真的没有这一格（否则"压完有了"什么都钉不住）
    assert_eq!(
        last_vacuum_stamp(&path),
        Ok(None),
        "前提：新库里没有压缩时间"
    );

    assert!(vacuum_path(&path), "VACUUM 该成功");
    let stamped = last_vacuum_stamp(&path)
        .unwrap()
        .expect("压完必须留下时间戳");
    chrono::DateTime::parse_from_rfc3339(&stamped).expect("时间戳要能被自动压缩那套算法解析");

    // "查不到"不能折成"从没压过"：界面那句"尚未压缩"承担不起这两种意思
    let absent = paths::year_db_path(year + 1);
    assert!(
        last_vacuum_stamp(&absent).is_err(),
        "库根本不存在时必须报错，而不是 Ok(None)"
    );
}

/// 自动压缩的闸门必须**每库各算各的**。
///
/// 回归：原先只读**当年库**那一格 `last_vacuum`，而当年库没有聚合行时会被
/// `try_available_years` 整个排除（`--reset` 之后、1 月 1 日还没输入之前）⇒
/// 排除 = 压不到 = 盖不上戳 = 下次判定又是"到期"，于是每次启动把全部历史库
/// 重 VACUUM 一遍，还会打一句「自动 VACUUM 完成」。
#[test]
fn auto_vacuum_asks_each_database_on_its_own_schedule() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("vacuum_per_db");
    let cur = Local::now().year();
    let prev = cur - 1;

    // 当年库：表建齐、聚合行一行都没有 ⇒ 正是被排除的那一种
    {
        let conn = connection::open_rw(&paths::year_db_path(cur)).expect("建当年库");
        connection::ensure_schema(&conn, cur).expect("建表");
    }
    // 上一年的库：有数据，且 1 天前刚压过（窗口 7 天 → 这轮不该再碰它）
    let prev_dk = queries::day_key_of_date(NaiveDate::from_ymd_opt(prev, 6, 1).expect("date"));
    let planted = {
        let conn = connection::open_rw(&paths::year_db_path(prev)).expect("建往年库");
        connection::ensure_schema(&conn, prev).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 5)",
            [prev_dk],
        )
        .expect("插一行聚合");
        let stamp = (Local::now() - chrono::Duration::days(1)).to_rfc3339();
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_vacuum', ?1)",
            [&stamp],
        )
        .expect("盖一个新鲜的压缩戳");
        stamp
    };
    queries::invalidate_years_cache();

    // 夹具前提：当年库真的不在名单里（否则这条回归根本构造不出来）
    assert_eq!(
        queries::try_available_years().unwrap(),
        vec![prev],
        "前提：没有聚合行的当年库要被排除、历史库要在名单里"
    );

    maybe_auto_vacuum(7);

    assert_eq!(
        last_vacuum_stamp(&paths::year_db_path(prev))
            .unwrap()
            .as_deref(),
        Some(planted.as_str()),
        "它自己的戳还是新的，这一轮不该把它重压一遍"
    );

    // 另一条腿：到期就得真压 —— "每库各算各的"不能退化成"永远不压"
    let stale = (Local::now() - chrono::Duration::days(30)).to_rfc3339();
    {
        let conn = connection::open_rw(&paths::year_db_path(prev)).expect("改戳");
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_vacuum', ?1)",
            [&stale],
        )
        .expect("盖一个过期的压缩戳");
    }
    maybe_auto_vacuum(7);
    let after = last_vacuum_stamp(&paths::year_db_path(prev))
        .unwrap()
        .expect("30 天前的戳已过期，该真压一次并盖上新戳");
    assert_ne!(after, stale, "过了窗口的库必须真被压到，而不是跳过");
    chrono::DateTime::parse_from_rfc3339(&after).expect("新戳要能被下一轮判定解析");
}

/// 超过当前时间不到 24 小时的未来压缩戳（NTP/系统时钟往回调）也必须算到期；
/// 原先 diff.num_days() < 0 对 -1 小时截断成 0，会误判成未到期而永久跳过自动压缩。
#[test]
fn auto_vacuum_treats_subday_future_stamp_as_due() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("vacuum_future_stamp");
    let cur = Local::now().year();
    let path = paths::year_db_path(cur);
    {
        let conn = connection::open_rw(&path).expect("建当年库");
        connection::ensure_schema(&conn, cur).expect("建表");
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_vacuum', ?1)",
            [&future],
        )
        .expect("盖未来压缩戳");
    }
    assert!(
        super::super::cleanup::vacuum_due(&path, 7),
        "只比现在晚 1 小时的戳也必须按到期处理，不能被 0 天截断成未到期"
    );
}

/// 缺 meta 表的旧库压缩后必须补上时间戳，否则 vacuum_due 每次都按到期处理，自动 VACUUM 永远重复。
#[test]
fn vacuum_restores_missing_meta_table_so_timestamp_is_recorded() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("vacuum_missing_meta");
    let cur = Local::now().year();
    let path = paths::year_db_path(cur);
    {
        let conn = connection::open_rw(&path).expect("建当年库");
        connection::ensure_schema(&conn, cur).expect("建表");
        conn.execute_batch("DROP TABLE meta;")
            .expect("模拟旧库没有 meta 表");
    }
    assert!(
        super::super::cleanup::vacuum_due(&path, 7),
        "没有 meta 表时读不到上次压缩戳，本轮按到期处理"
    );
    assert!(vacuum_path(&path), "压缩应成功");
    assert!(
        last_vacuum_stamp(&path).unwrap().is_some(),
        "压缩后应补建 meta 并写入 last_vacuum"
    );
    assert!(
        !super::super::cleanup::vacuum_due(&path, 7),
        "写上了新鲜时间戳，下一轮不应再把同一库判成到期"
    );
}

/// 保留天数这把尺子（随函数从命令行搬过来：界面上的「按日期清理」用的是同一份）。
#[test]
fn keep_days_argument_is_bounded() {
    assert_eq!(parse_keep_days("30"), Ok(30));
    assert_eq!(parse_keep_days("1"), Ok(1));
    assert_eq!(parse_keep_days("3660"), Ok(3660), "上限本身是合法保留期");
    for bad in [
        "0",
        "-5",
        "abc",
        "",
        " ",
        "30.5",
        "3661",
        "999999",
        "99999999999",
    ] {
        assert!(parse_keep_days(bad).is_err(), "{bad} 应当被拒绝");
    }
    // 文案要能分清是哪一种：会连今天一起删，与"笔误"是两件事
    assert!(parse_keep_days("0").unwrap_err().contains(">= 1"));
    assert!(parse_keep_days("999999").unwrap_err().contains("--reset"));
}

/// 数据目录枚举失败时 reset 不能打「已清空全部统计数据」：年度库一套都没碰，
/// 成功日志却会说全清空了（incomplete 为 true 也挡不住只盯着日志的人）。
#[test]
fn reset_does_not_log_all_cleared_when_data_dir_is_unreadable() {
    let _lock = crate::paths::test_app_dir_lock();
    let scratch = crate::paths::test_app_dir("reset_enum_fail_log");
    let file = scratch.path().join("not_a_dir");
    std::fs::write(&file, b"x").unwrap();
    crate::paths::set_app_dir(&file);
    let (report, logs) = crate::logger::capture_logs(reset_all_data);
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
    assert!(
        report.dir_error.is_some(),
        "夹具前提：年度库枚举失败: {report:?}"
    );
    assert!(
        !logs.iter().any(|m| m.contains("已清空全部统计数据")),
        "年度库一套没碰却打了全部清空成功日志: {logs:?}"
    );
}

/// `--cleanup` 的成功读数要让人判断得了后果：删到哪天、单位是什么、动了哪几个年度库。
/// 旧句子只有「已删除 30 天前的记录 5,782 条」，而 2026-10-26 实测那是 **1,166,643 次活动**
/// ——`deleted` 数的是"每天每键一行"。这条命令又天天挂在计划任务上，"删到哪天"正是它
/// 每天要回答的那一句。
#[test]
fn the_cleanup_success_line_names_the_boundary_the_unit_and_years() {
    let cutoff = chrono::Local::now()
        .date_naive()
        .checked_sub_days(chrono::Days::new(29))
        .expect("往前 29 天一定解得开");
    let r = MaintenanceReport {
        deleted: 5782,
        deleted_years: vec![2026, 2024, 2025],
        cutoff_key: queries::day_key_of_date(cutoff),
        ..MaintenanceReport::default()
    };
    let line = cleanup_line(30, &r);
    let day = cutoff.format("%Y-%m-%d").to_string();
    assert!(line.contains(&day), "要说清删到哪天（{day}）: {line}");
    assert!(
        line.contains(&format!("从 {day} 起")),
        "那一天是**保留的起点**，句子里要这么标: {line}"
    );
    assert!(
        !line.contains("（含）"),
        "边界那天不许写成\"连这一天一起删掉\": {line}"
    );
    assert!(line.contains("不等于活动次数"), "要点破单位: {line}");
    assert!(line.contains("5,782 行"), "行数与单位要连着说: {line}");
    // 顺序稳定：报告里列的年度不许跟着目录序/HashMap 变
    assert!(
        line.contains("2024、2025、2026"),
        "涉及哪几个年度库: {line}"
    );
}

/// 读数里那个日期只能与 DELETE 用的那一把尺子同义：`date_key < 边界` ⇒ 边界那天**保留**。
///
/// 为什么钉源码：这两处隔着一整个文件（DELETE 在 `cleanup_old_data`，句子在 `cleanup_line`），
/// 一旦各说各话，用户读到的就是"删掉了其实还在的那一天"。2026-10-30 在他真实数据的副本上
/// 量到一次：`--cleanup 30` 之后 10-01 那 23,157 次仍然算得出来，而那句写的是
/// 「2026-10-01（含）之前的记录已删除」。
#[test]
fn the_receipt_agrees_with_the_delete_operator_it_reports() {
    let prod: String = prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        prod.contains("&format!(\"DELETEFROM{table}WHEREdate_key<?1\"),[cutoff_dk]"),
        "DELETE 不再是「严格早于边界」这一把尺子（或边界参数不再是 cutoff_dk）：读数那句得跟着改"
    );
    assert!(
        !prod.contains("（含）之前"),
        "边界那天又被写成\"连这一天一起删掉\"——DELETE 用的是 <，那一天其实保留"
    );
}

/// 「0 行」要说成"没有到期的东西"，不许写成"删除了 0 条"：这条天天跑，
/// 每天看到「已删除 …… 0 条」的人会以为清理坏了（与 `--backup` 的 NothingToDo 同一口径）。
#[test]
fn nothing_to_clean_says_so_instead_of_deleting_zero_rows() {
    let r = MaintenanceReport {
        cutoff_key: queries::day_key_of_date(chrono::Local::now().date_naive()),
        ..MaintenanceReport::default()
    };
    let line = cleanup_line(30, &r);
    assert!(line.contains("没有"), "{line}");
    assert!(line.contains("可删"), "{line}");
    assert!(
        !line.contains("已删除"),
        "无事可做不许写成删了 0 条: {line}"
    );
}

/// 未完成那一支原来说的话一个字不许丢（哪些年回滚、已提交的那一半算过没有），
/// 现在再加上同一条边界日期。
#[test]
fn the_incomplete_line_keeps_the_rollback_detail_and_names_the_boundary() {
    let r = MaintenanceReport {
        deleted: 10,
        failed_years: vec![2023],
        cutoff_key: queries::day_key_of_date(chrono::Local::now().date_naive()),
        ..MaintenanceReport::default()
    };
    let line = cleanup_line(30, &r);
    assert!(line.starts_with("清理未完成"), "{line}");
    assert!(
        line.contains("已经删掉 10 行"),
        "已提交的那一半要说清: {line}"
    );
    assert!(line.contains("2023"), "要点名回滚的年份: {line}");
}

/// 边界日期只能由删的那一处交出来。`cutoff_key` 为 0（这一轮根本没算过，
/// 例如连年份都没枚举到）时退回"按保留天数说"，不许自己拿今天减一个数**编**出一个日期。
#[test]
fn a_missing_boundary_falls_back_to_the_keep_days_wording() {
    let r = MaintenanceReport::default();
    let line = cleanup_line(30, &r);
    assert!(line.contains("30 天前"), "{line}");
}

/// 清理与重置必须同时管到独立的汉字统计库：同一边界、先快照、失败要报，不能只清年度库。
#[test]
fn cleanup_and_reset_cover_the_hanzi_store_with_the_same_boundary() {
    use crate::hanzi::store;

    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_hanzi");
    let today = Local::now().date_naive();
    let day = |ago: i64| {
        (today - chrono::Duration::days(ago))
            .format("%Y-%m-%d")
            .to_string()
    };
    let path = store::db_path();
    store::ensure_schema(&path).unwrap();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    store::record_count(&path, &day(40), 8, "chrome.exe", 5).unwrap();
    store::record_count(&path, &day(30), 8, "chrome.exe", 6).unwrap();
    store::record_count(&path, &day(29), 8, "chrome.exe", 7).unwrap();
    store::record_count(&path, &day(0), 8, "chrome.exe", 8).unwrap();

    // 没有年度库、只有汉字库有过期行：也要删、也要在删之前拍快照。
    assert_eq!(backup_db_count(), 0);
    let r = cleanup_old_data(30);
    assert!(!r.incomplete(), "{r:?}");
    assert_eq!(r.deleted, 0, "没有年度库可删");
    assert_eq!(r.aux_deleted, 2, "40 天前与 30 天前各一行");
    assert!(r.failed_aux.is_empty(), "{r:?}");
    assert!(
        backup_db_count() >= 1,
        "有东西要删时快照必须先拍（汉字库也在快照里）"
    );
    let left = store::query_period(&path, None, &day(0), 10)
        .unwrap()
        .unwrap();
    assert_eq!(
        left.daily,
        vec![(day(29), 7), (day(0), 8)],
        "边界日（29 天前）与今天的行必须保留"
    );
    let line = cleanup_line(30, &r);
    assert!(
        line.contains("汉字统计 2 行"),
        "只有汉字库可删时也要报清删了几行: {line}"
    );

    // 再跑一次：没有过期行就不删、也不再拍新快照。
    let before = backup_db_count();
    let again = cleanup_old_data(30);
    assert!(!again.incomplete(), "{again:?}");
    assert_eq!(again.aux_deleted, 0);
    assert_eq!(again.deleted, 0);
    assert_eq!(backup_db_count(), before, "空清理不得再占备份名额");
    let line = cleanup_line(30, &again);
    assert!(line.contains("没有") && line.contains("可删"), "{line}");

    // 重置：没有年度库也要把剩下的汉字行全删掉，只清行、不删文件。
    let reset = reset_all_data();
    assert!(!reset.incomplete(), "{reset:?}");
    assert_eq!(reset.aux_deleted, 2, "29 天前 1 行 + 今天 1 行");
    assert!(path.is_file(), "只清行、不删文件");
    let left = store::query_period(&path, None, &day(0), 10)
        .unwrap()
        .unwrap();
    assert_eq!(left.total, 0);
    crate::db::connection::clear_aux_cache();
}

/// 按日期清理必须清掉过期的暂存明细 key_log：只删聚合表的话，下一次启动
/// migrate_v2 会把过期明细重新聚回刚被清理的日期（而且边界按同一本地日期口径算）。
#[test]
fn cleanup_removes_stale_staged_key_log_so_migration_cannot_resurrect_old_days() {
    use chrono::TimeZone;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_staged_keylog");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let old_day = Local::now().date_naive() - chrono::Days::new(10);
    let old_dk = queries::day_key_of_date(old_day);
    let old_ts = Local
        .from_local_datetime(&old_day.and_hms_opt(12, 0, 0).unwrap())
        .single()
        .expect("本地正午应唯一")
        .timestamp();
    let now_ts = Local::now().timestamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 9)",
            [old_dk],
        )
        .unwrap();
        for i in 0..3i64 {
            conn.execute(
                "INSERT INTO key_log(key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params!["A", old_ts + i],
            )
            .unwrap();
        }
        // 保留窗口内（今天）的暂存明细不能跟着被清掉。
        conn.execute(
            "INSERT INTO key_log(key_name, timestamp) VALUES (?1, ?2)",
            rusqlite::params!["A", now_ts],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let report = cleanup_old_data(1);
    assert!(report.failed_years.is_empty(), "{report:?}");
    assert_eq!(
        report.deleted, 4,
        "过期 daily 1 行 + 过期暂存明细 3 行都该算进删除数: {report:?}"
    );
    {
        let conn = connection::open_ro(&path).unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1, "今天那条暂存明细必须保留");
    }
    // 模拟下次启动：只剩今天那 1 条可迁移，10 天前被清理的计数绝不能复活。
    let migrated = migrate_v2_file(&path, year);
    assert_eq!(migrated, 1, "迁移只该看到今天留下的暂存明细");
    let conn = connection::open_ro(&path).unwrap();
    let old_daily: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
            [old_dk],
            |r| r.get(0),
        )
        .unwrap();
    let old_keys: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM key_counts WHERE date_key = ?1",
            [old_dk],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        (old_daily, old_keys),
        (0, 0),
        "过期暂存明细被下次启动重新聚合回已清理的日期"
    );
}

/// 只有暂存明细 key_log、还没落成任何聚合行的年度库（导入事务提交后崩溃/迁移失败）：
/// 它也是「有数据」的年度库，清理必须看见它，不能因为聚合表全空就当空壳跳过。
#[test]
fn cleanup_sees_a_year_that_only_holds_staged_key_log_rows() {
    use chrono::TimeZone;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_keylog_only_year");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let old_day = Local::now().date_naive() - chrono::Days::new(10);
    let old_dk = queries::day_key_of_date(old_day);
    let old_ts = Local
        .from_local_datetime(&old_day.and_hms_opt(12, 0, 0).unwrap())
        .single()
        .expect("本地正午应唯一")
        .timestamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        for i in 0..2i64 {
            conn.execute(
                "INSERT INTO key_log(key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params!["A", old_ts + i],
            )
            .unwrap();
        }
    }
    queries::invalidate_years_cache();
    assert!(
        queries::try_available_years().unwrap().contains(&year),
        "只带暂存明细的年度库不能被年份列表当空壳剔掉，否则清理根本不会看它"
    );

    let report = cleanup_old_data(1);
    assert!(report.failed_years.is_empty(), "{report:?}");
    assert_eq!(report.deleted, 2, "两条过期暂存明细应被清掉: {report:?}");
    let migrated = migrate_v2_file(&path, year);
    assert_eq!(migrated, 0, "清理后不应再有可迁移的过期明细");
    let conn = connection::open_ro(&path).unwrap();
    let old_daily: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
            [old_dk],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_daily, 0, "只有暂存明细的旧日期在清理后又复活了");
}

/// 汉字库读不动时：清理/重置都要继续做完年度库那部分，同时把自己报成未完成并说清原因。
#[test]
fn unreadable_hanzi_db_is_reported_as_incomplete_with_a_reason() {
    use crate::hanzi::store;

    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("bad_hanzi");
    std::fs::create_dir_all(paths::data_dir()).unwrap();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    crate::db::connection::clear_aux_cache();
    std::fs::write(store::db_path(), b"this is not a sqlite database").unwrap();
    crate::db::connection::clear_aux_cache();

    let r = cleanup_old_data(30);
    assert!(r.incomplete(), "探测失败必须算未完成: {r:?}");
    assert!(
        r.failed_aux.iter().any(|w| w.contains("汉字统计库")),
        "{r:?}"
    );
    assert!(
        r.why_incomplete().contains("汉字统计库"),
        "{}",
        r.why_incomplete()
    );
    assert!(
        cleanup_line(30, &r).contains("汉字统计库"),
        "{}",
        cleanup_line(30, &r)
    );

    crate::db::connection::clear_aux_cache();
    let r = reset_all_data();
    assert!(r.incomplete(), "清空失败必须算未完成: {r:?}");
    assert!(
        r.why_incomplete().contains("汉字统计库"),
        "{}",
        r.why_incomplete()
    );
    crate::db::connection::clear_aux_cache();
}

/// 清理拍快照时写线程手里还攒着一批没落库的增量。
///
/// 旧实现先 `BEGIN IMMEDIATE` 占住写锁，再在锁里调 `snapshot_before_destructive`：
/// `backup_database` 的 flush 永远等不到写线程回音，3 秒后报 Missed，快照里也少那批。
/// 快照必须挪到拿锁之前；写线程的增量要真的进快照，且清理回执不能再带「少了最近一批」。
#[test]
fn cleanup_snapshot_with_a_pending_writer_batch_stays_complete() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cleanup_pending_writer");
    queries::invalidate_years_cache();

    let year = Local::now().year();
    let now_ts = Local::now().timestamp();
    let old_dk = queries::day_key_of_date(Local::now().date_naive() - chrono::Days::new(400));

    let w = crate::db::writer::DbWriter::start(std::time::Duration::from_secs(3600))
        .expect("测试里写线程必须起得来");
    crate::db::writer::register_panic_recovery(std::sync::Arc::clone(&w));
    // 先落一批，把年度库与表结构建出来。
    w.record("已落库", now_ts);
    w.flush(true);
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 3)",
            [old_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    // 这一批还只在内存里：清理的兜底快照必须把它一起带上。
    w.record("待落库", now_ts + 1);

    let report = cleanup_old_data(1);
    w.stop_and_wait();
    assert!(!report.incomplete(), "清理应正常完成: {report:?}");
    assert_eq!(report.deleted, 1, "夹具前提：那行过期的应当被删掉");
    assert!(
        report.snapshot_warning.is_none(),
        "快照不该少最近一批（写线程的 flush 被清理自己的写锁挡住）: {:?}",
        report.snapshot_warning
    );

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
            "SELECT COALESCE(SUM(count), 0) FROM key_counts WHERE key_name = ?1",
            ["待落库"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(in_snap > 0, "快照里必须含拍快照时还在内存里的那批按键");
    let old_in_snap: i64 = snap_conn
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key = ?1",
            [old_dk],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_in_snap, 3, "快照要拍在删除过期行之前");

    let live = connection::open_ro(&paths::year_db_path(year)).expect("活库要打得开");
    let old_left: i64 = live
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key = ?1",
            [old_dk],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert_eq!(old_left, 0, "过期行应在快照之后被删掉");
    let landed: i64 = live
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM key_counts WHERE key_name = ?1",
            ["待落库"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(landed > 0, "备份前的 flush 必须把待落库那批真正写进年度库");
}
