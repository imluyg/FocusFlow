#![allow(unused_imports)]

mod archive;
mod backup;
mod cleanup;
mod reset;
mod restore;
mod support;

use super::reset::*;
use super::*;
use support::*;

/// 「列出来却不在原位」的那一年必须算进没备份出去的清单，不许当成"没有要备份的"。
///
/// 时序是这条缺陷成立的关键：那份名单带 30 秒缓存，所以"列得到"与"备份时文件还在"
/// 之间本来就有窗口（手工清理 `data/`、同步盘或杀软把库搬走、移动盘休眠中读不出来）。
/// 旧写法只是一个 `continue` ⇒ `failed` 空 ⇒ `is_complete()` 说干净 ⇒
/// 设置页与 CLI 都在说"备份完成"，而那一整年这一轮一个字都没进备份。
#[test]
fn a_year_that_vanished_after_listing_is_not_reported_as_nothing_to_back_up() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("backup_vanished_year");
    let this_year = chrono::Local::now().year();
    {
        let conn = connection::open_rw(&paths::year_db_path(this_year)).unwrap();
        connection::ensure_schema(&conn, this_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 7)",
            [],
        )
        .unwrap();
    }
    let gone = 2019;
    {
        let conn = connection::open_rw(&paths::year_db_path(gone)).unwrap();
        connection::ensure_schema(&conn, gone).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 9)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    let listed = queries::try_available_years().expect("名单要读得出来");
    assert!(
        listed.contains(&gone),
        "夹具前提：那一年得先被列进名单: {listed:?}"
    );
    // 名单取到之后文件才没 —— 这正是"缓存里说有数据、磁盘上已经没有"的那个窗口
    std::fs::remove_file(paths::year_db_path(gone)).unwrap();

    let outcome = backup_database(5);
    let failed: Vec<String> = match &outcome {
        BackupOutcome::Done { failed, .. } => failed.clone(),
        BackupOutcome::Failed { reason } => vec![reason.clone()],
        BackupOutcome::NothingToDo => Vec::new(),
    };
    assert!(
        !outcome.is_complete(),
        "少了一整年却被算成「这轮兜住了」: {failed:?}"
    );
    assert!(
        failed.iter().any(|f| f.contains("2019")),
        "没备份出去的那一年必须被点名: {failed:?}"
    );
}

/// 缩放那一步要能说出"这一天没重算成"，别让上层把没写完的天也报进「重算 N 天」。
///
/// 夹具用一条 BEFORE UPDATE 触发器把写挡下来：读还是好的，所以偏差探测照常把这一天
/// 交给我们，而每条 UPDATE 都失败 —— 这正是"库被别的连接握着 / 页坏了 / 盘满"那一类
/// 形态里无头环境能稳定造出来的一个。
#[test]
fn hourly_rescale_reports_refused_writes_instead_of_claiming_success() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hourly_rescale");
    let year = chrono::Local::now().year();
    let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
    connection::ensure_schema(&conn, year).unwrap();

    // 正常一支：写得动 ⇒ 确认为成功，且 Σhourly 真的对齐到 daily
    conn.execute(
        "INSERT INTO daily_counts (date_key, count) VALUES (1, 5)",
        [],
    )
    .unwrap();
    for h in 0..5i64 {
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (1, ?1, 2)",
            [h],
        )
        .unwrap();
    }
    assert!(
        scale_hourly_to_total(&conn, 1, 5).is_ok(),
        "写得动时必须确认为成功，否则自愈每轮都自报失败"
    );
    let sum: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM hourly_counts WHERE date_key = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sum, 5, "缩放要真的把 Σhourly 对齐到 5");

    // 被挡的一支：先造出偏差，再让每一条 UPDATE 都失败
    conn.execute(
        "INSERT INTO daily_counts (date_key, count) VALUES (2, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO hourly_counts (date_key, hour, count) VALUES (2, 0, 9)",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER block_hourly BEFORE UPDATE ON hourly_counts
         BEGIN SELECT RAISE(ABORT, '夹具：写被挡'); END;",
    )
    .unwrap();
    let err = scale_hourly_to_total(&conn, 2, 1)
        .expect_err("UPDATE 全被挡下时必须交回错误 —— 旧写法返回 ()，上层照样打「重算 N 天」");
    assert!(err.contains("写不进"), "要说清是哪一小时的写不进去: {err}");
}

/// 只挡住其中一个小时的更新时，整步缩放必须回滚：不能留下前一个小时已改、
/// 后一个小时没改的半缩放分布。
#[test]
fn hourly_rescale_is_atomic_when_one_hour_update_is_blocked() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE hourly_counts (date_key INTEGER, hour INTEGER, count INTEGER, PRIMARY KEY(date_key, hour));
         INSERT INTO hourly_counts VALUES (9, 0, 2), (9, 1, 2);
         CREATE TRIGGER block_hour1 BEFORE UPDATE ON hourly_counts
         WHEN NEW.hour = 1 BEGIN SELECT RAISE(ABORT, '夹具：挡住 1 时'); END;"
    )
    .unwrap();
    let err = scale_hourly_to_total(&conn, 9, 1).expect_err("挡住 1 时后整步必须报错");
    assert!(err.contains("第 1 时写不进"), "错误要说清哪小时: {err}");
    let mut stmt = conn
        .prepare("SELECT hour, count FROM hourly_counts WHERE date_key=9 ORDER BY hour")
        .unwrap();
    let got: Vec<(i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        got,
        vec![(0, 2), (1, 2)],
        "失败后所有小时应保持原值，不能半缩放"
    );
}

/// 分布里有一行读不出来时整步必须失败：旧 `flatten()` 会把它丢掉、拿幸存行算出一个
/// 比例，然后报「重算成功」，而那一行既没缩放、Σhourly 也仍对不上。
#[test]
fn an_undecodable_hourly_row_fails_the_rescale_instead_of_being_dropped() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE hourly_counts (date_key, hour, count);
         INSERT INTO hourly_counts VALUES (7, 1, 4);
         INSERT INTO hourly_counts VALUES (7, '坏', 4);",
    )
    .unwrap();
    let got = scale_hourly_to_total(&conn, 7, 4);
    assert!(
        got.is_err(),
        "有一行读不出来必须报错，不能拿幸存那几行算完: {got:?}"
    );
    let total: i64 = conn
        .query_row(
            "SELECT SUM(count) FROM hourly_counts WHERE date_key = 7",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total, 8, "失败时不许写进任何一半");
}

/// 一条**平台前提**（本轮现量，三个产品路径都踩在它上面：
/// `data_location.rs` 的"留档先 `rename` 主库"、备份轮转的删除、改数据目录的搬运）：
/// 另一个连接握着这个年度库的**只读句柄**时 ——
/// - 复制、就地覆盖写：都还能做
/// - `rename`、`remove_file`：** sharing violation（os error 32）**
///
/// 所以"闲置在线程本地只读连接池里的那个句柄"足以让留档/搬运失败，而
/// `clear_ro_cache()` 是按代次让**下次查询的线程**自愈的 —— 不再查询的线程永远
/// 不丢句柄。断言写在这里，是为了让"把 rename 换成复制/覆盖"这类修法有一个
/// 可核对的落点，而不是凭印象（这台机器上 `config.rs` 那条夹具也是同一族现象）。
#[test]
fn a_readonly_handle_blocks_rename_and_delete_but_not_copy_or_overwrite() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("ro_handle_blocks_rename");
    let db = tmp.path().join("focusflow_2031.db");
    {
        let w = rusqlite::Connection::open(&db).unwrap();
        w.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x);")
            .unwrap();
        w.execute("INSERT INTO t VALUES (1)", []).unwrap();
    }
    let hold =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let n: i64 = hold
        .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "夹具该读得动");

    std::fs::copy(&db, tmp.path().join("copy.db")).expect("只读句柄不该挡住复制");
    std::fs::write(&db, b"x").expect("只读句柄不该挡住就地覆盖");

    let renamed = std::fs::rename(&db, tmp.path().join("kept.db"));
    assert!(
        renamed.is_err(),
        "前提：只读句柄握着时 rename 必须失败 —— 留档那一步要是改成复制/覆盖，\
         就是为了让这一步不发生（实际错误：{renamed:?}）"
    );
    let removed = std::fs::remove_file(&db);
    assert!(removed.is_err(), "前提：同一只读句柄也挡住删除");
    drop(hold);
    // 句柄放开之后两样都做得了（证明上面失败的原因是句柄，不是权限或路径）
    std::fs::rename(&db, tmp.path().join("kept.db")).expect("放开后 rename 该成功");
}

/// 未变化的历史年度库不再重复备份：内容相同的快照只是白占 backup/ 与磁盘 IO。
/// 但源库一旦真的变了（归档补写、恢复备份、手工替换）必须照常备份。
///
/// 回归：判定不能用 mtime 比较（备份过程本身会更新源库时间戳，判定恒为真），
/// 必须比对备份自己记录的源库指纹 —— 否则这个"跳过"永远不会生效。
#[test]
fn unchanged_historical_year_is_not_rebacked_up() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_skip");

    let year = chrono::Local::now().year();
    let old = year - 1;
    for (y, marker) in [(year, 11i64), (old, 22i64)] {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, ?1)",
            [marker],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let backup_files = || -> Vec<String> {
        std::fs::read_dir(paths::backup_dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".db"))
            .collect()
    };
    let old_prefix = format!("focusflow_{old}_");

    // 首轮：两个年度库都必须有备份（本组此前没有任何备份）
    backup_database(5).first_path().expect("首轮应有备份");
    assert!(
        backup_files().iter().any(|n| n.starts_with(&old_prefix)),
        "首轮应备份历史年度库: {:?}",
        backup_files()
    );

    // 第二轮：内容未变 → 不应新增历史年度库的备份
    let before: Vec<String> = backup_files()
        .into_iter()
        .filter(|n| n.starts_with(&old_prefix))
        .collect();
    backup_database(5)
        .first_path()
        .expect("第二轮应产出当年库备份");
    let after: Vec<String> = backup_files()
        .into_iter()
        .filter(|n| n.starts_with(&old_prefix))
        .collect();
    assert_eq!(
        after,
        before,
        "未变化的历史年度库不应被重复备份（新增 {:?}）",
        after
            .iter()
            .filter(|n| !before.contains(n))
            .collect::<Vec<_>>()
    );

    // 源库真的变了（模拟恢复备份/归档补写）→ 必须重新备份，否则新数据没被覆盖
    {
        let conn = connection::open_rw(&paths::year_db_path(old)).unwrap();
        conn.execute("UPDATE daily_counts SET count = 33 WHERE date_key = 1", [])
            .unwrap();
    }
    // 保证大小/时间戳确实变了（同毫秒内改写可能指纹相同）
    std::thread::sleep(std::time::Duration::from_millis(20));
    backup_database(5).first_path().expect("第三轮应产出备份");
    let changed: Vec<String> = backup_files()
        .into_iter()
        .filter(|n| n.starts_with(&old_prefix))
        .collect();
    assert!(
        changed.len() > before.len(),
        "源库变化后必须重新备份（前 {before:?}，后 {changed:?}）"
    );
    // 最新那份的内容必须是改后的值（证明备份到了新状态）
    let newest = changed.iter().max().expect("应有历史年度库备份");
    let conn = Connection::open(paths::backup_dir().join(newest)).unwrap();
    let count: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 33, "新备份应包含改动后的数据");
}

/// 旧明细的日/时分桶要按**那条时间戳当时**的本地时刻算，负数还要向下取整。
///
/// 原来三条聚合都写成 `CAST((timestamp + 此刻偏移) / 86400 AS INTEGER)`，两个毛病：
/// ① 拿"此刻"的 UTC 偏移去套全部历史 —— 有夏令时的地区里，被导入那一年的
///   上半年按夏天偏移分桶、下半年按冬天，约一半日数据在日界上偏一格
///   （本机 UTC+8 无 DST，这半个改动的效果在这里验不出来，只能靠推导）；
/// ② `CAST` 对负数是**向零截断** —— 1970 年之前的时间戳被塞进错的一天，
///   而且截出来的 0 是"看起来合法"的 1970-01-01，事后完全查不出来。
///   下面测的就是 ②，它在任何时区都有区分度。
#[test]
fn migrate_v2_buckets_pre_epoch_timestamps_by_their_own_local_day() {
    use chrono::{Local, TimeZone, Timelike};
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_bucket");
    let year = 1970i32;
    let path = paths::year_db_path(year);
    // 本地零点**前一秒**（UTC+8 下 = 1969-12-31 23:59:59）：它属于前一天。
    let edge = -28_801i64;
    let at = Local.timestamp_opt(edge, 0).single().expect("合法时间戳");
    let expect_dk = at
        .date_naive()
        .signed_duration_since(chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("date"))
        .num_days();
    let expect_hour = at.hour() as i64;
    assert_eq!(
        expect_dk, -1,
        "前提：这条时间戳在本地确实落在 1970-01-01 之前"
    );

    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        conn.execute(
            "INSERT INTO key_log (key_name, timestamp) VALUES ('A', ?1), ('B', ?1)",
            [edge],
        )
        .unwrap();
    }

    assert_eq!(migrate_v2_file(&path, year), 2, "两条明细都该被聚合");

    let conn = connection::open_rw(&path).unwrap();
    let pick = |sql: &str| -> Vec<(i64, i64)> {
        let mut stmt = match conn.prepare(sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let mapped = match stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        mapped.filter_map(|r| r.ok()).collect::<Vec<_>>()
    };
    assert_eq!(
        pick("SELECT date_key, count FROM daily_counts"),
        vec![(expect_dk, 2)],
        "1970 年之前的时间戳被塞进了错误的一天（向零截断）"
    );
    assert_eq!(
        pick("SELECT hour, count FROM hourly_counts"),
        vec![(expect_hour, 2)],
        "小时桶同样得按那条时间戳的本地时刻"
    );
    let keys: i64 = conn
        .query_row("SELECT COUNT(DISTINCT key_name) FROM key_counts", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    assert_eq!(keys, 2, "键名维度不能漏");
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
        .unwrap_or(0);
    assert_eq!(left, 0, "聚合成功后暂存明细要清空（表本身可以丢弃）");
}

/// 换算不出本地日期的脏时间戳要让整段聚合**中止且不动任何数据**。
///
/// 这条锁住的是"失败时长什么样"：没有守卫时它也会被 hourly_counts 的
/// `(date_key, hour)` 主键挡下来（NULL 进不了主键），但那时日志里是一句
/// `NOT NULL constraint failed`，看不出是脏数据；有了守卫就是
/// "N 条里只有 M 条能换算出本地日期"。两种情况下明细都必须原样留着。
#[test]
fn migrate_v2_aborts_without_deleting_when_a_timestamp_has_no_local_date() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_guard");
    let year = 2026i32;
    let path = paths::year_db_path(year);
    let good = 1_700_000_000i64;
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        conn.execute(
            "INSERT INTO key_log (key_name, timestamp) VALUES ('A', ?1), ('B', ?2)",
            rusqlite::params![good, i64::MAX],
        )
        .unwrap();
    }

    let n = migrate_v2_file(&path, year);
    let conn = connection::open_rw(&path).unwrap();
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
        .unwrap_or(-1);
    assert_eq!(n, 0, "有一条明细换算不出日期，整段聚合就不算成功");
    assert_eq!(
        left, 2,
        "明细一条都不能少（中止之后原样留着，下次再试）：实际剩 {left} 条"
    );
    let days: i64 = conn
        .query_row("SELECT COUNT(*) FROM daily_counts", [], |r| r.get(0))
        .unwrap_or(-1);
    assert_eq!(
        days, 0,
        "中止时不该留下半套聚合（更不该有 NULL date_key 补出来的行）"
    );
}

/// 库这一轮**打不开**时，"有没有 key_log"那一问不能折成"没有"：旧写法用
/// `table_exists_readonly`（`Err(_) => false`）⇒ 安静 `Ok(0)`，而 `Database::init`
/// 照样报成功 ⇒ 那一年的旧版逐条明细既不迁移，也没人知道它为什么还在。
///
/// 反向腿（句柄放开后同一次调用要真的迁移成）证明上面那条断言不是恒真。
#[cfg(windows)]
#[test]
fn an_unopenable_year_db_says_so_instead_of_skipping_the_migration() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_v2_locked");
    let year = 2027i32;
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        connection::ensure_staging_table(&conn).unwrap();
        conn.execute(
            "INSERT INTO key_log (key_name, timestamp) VALUES ('A', ?1)",
            [1_700_000_000i64],
        )
        .unwrap();
        drop(conn);
    }
    // 放行 0 号共享 ⇒ 连读都挡住 ⇒ 走的正是"问不出"那一支，不是"没有这张表"
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("独占句柄应能打开");
    assert!(
        connection::open_ro(&path).is_err(),
        "夹具没成立：这个句柄没挡住只读打开"
    );

    let ((), logs) = crate::logger::capture_logs(|| {
        assert_eq!(
            migrate_v2_file(&path, year),
            0,
            "问不出时不能报成「迁了几条」"
        );
    });
    let text = logs.join("\n");
    assert!(
        text.contains("问不出有没有 key_log"),
        "跳过这件事必须点名，实得: {text}"
    );
    drop(holder);
    // 表还在不在只能在句柄放开之后问 —— 握着的那一刻连 `open_ro` 都被挡，
    // 拿它当"没动表"的证据只会测到夹具自己。
    assert!(
        connection::table_exists_readonly(&path, "key_log"),
        "问不出那一轮不该动表"
    );

    let n = migrate_v2_file(&path, year);
    assert_eq!(n, 1, "句柄放开之后同一条 key_log 该被聚合并清掉，实得 {n}");
}

/// 接线判据：那道守卫走三态尺子，bool 版只许留在测试断言里。
///
/// 探针：把守卫换回 `!connection::table_exists_readonly(path, "key_log")` ⇒
/// 两条计数一起红（生产半边出现 bool 版、三态版少一处）。
#[test]
fn the_v2_migration_guard_asks_with_the_three_state_ruler() {
    let prod = prod_src();
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("table_exists_readonly(").count(),
        0,
        "生产半边不许再用 bool 版问「有没有这张表」：它把打不开折成没有"
    );
    assert_eq!(
        code.matches("table_presence_readonly(path, \"key_log\")")
            .count(),
        1,
        "那一问要走三态尺子，且只问一次"
    );
}

/// 最大余数法：3 小时各 1、目标 1。旧写法把 2 的余数一次性从最大小时扣掉，
/// 那一格变成 -1 又被零值清理删行，Σhourly 反而只剩 2。
#[test]
fn hourly_rescale_spreads_the_remainder_without_going_negative() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE hourly_counts (date_key INTEGER, hour INTEGER, count INTEGER);
         INSERT INTO hourly_counts VALUES (3, 0, 1), (3, 1, 1), (3, 2, 1);",
    )
    .unwrap();
    scale_hourly_to_total(&conn, 3, 1).expect("分摊该成功");
    let sum: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM hourly_counts WHERE date_key=3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sum, 1, "Σhourly 必须等于 target；旧写法负行被删后剩 2");
    let negative: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM hourly_counts WHERE date_key=3 AND count < 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(negative, 0, "任何小时都不许被扣成负数");
}

/// 两个边界方向：target=0 要清干净；target 大于当前总数（补偿方向）也要正好落到位。
#[test]
fn hourly_rescale_handles_zero_and_growth_targets() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE hourly_counts (date_key INTEGER, hour INTEGER, count INTEGER);
         INSERT INTO hourly_counts VALUES (4, 0, 1), (4, 1, 1), (5, 0, 1), (5, 1, 2);",
    )
    .unwrap();
    scale_hourly_to_total(&conn, 4, 0).expect("清零该成功");
    let left: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM hourly_counts WHERE date_key=4",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0, "target=0 时不该留下 count=0 的行");
    scale_hourly_to_total(&conn, 5, 5).expect("放大该成功");
    let sum: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM hourly_counts WHERE date_key=5",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sum, 5, "目标大于当前总数时也要把差额分完");
}
