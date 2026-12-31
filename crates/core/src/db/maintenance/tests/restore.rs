#![allow(unused_imports)]

use super::super::restore::*;
use super::super::*;
use super::support::*;

/// 一套只有年度库的现场：写入一条 `daily_counts`，返回这一年的路径。
fn seed_year(year: i32, date_key: i64, count: i64) -> std::path::PathBuf {
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).expect("开年度库");
        connection::ensure_schema(&conn, year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, ?2)",
            rusqlite::params![date_key, count],
        )
        .expect("种一行");
    }
    queries::invalidate_years_cache();
    path
}

/// 不走连接池的读：恢复之后池里那份句柄还指着旧文件，读了会给出旧值。
fn read_count(path: &std::path::Path, date_key: i64) -> i64 {
    let conn = rusqlite::Connection::open(path).expect("直接开库");
    conn.query_row(
        "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
        [date_key],
        |r| r.get(0),
    )
    .expect("读那一行")
}

/// 同一组的 stamp（刚备份完那一组就是最新的一组）。
fn newest_stamp() -> String {
    list_backup_sets().expect("列备份组").remove(0).stamp
}

#[test]
fn restoring_a_set_brings_the_year_database_back() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_roundtrip");
    let year = 2026;
    let path = seed_year(year, 1, 111);
    let outcome = backup_database(5);
    assert!(outcome.is_complete(), "夹具前提：这一轮备份要成功");
    let stamp = newest_stamp();
    assert!(
        list_backup_sets()
            .unwrap()
            .iter()
            .find(|s| s.stamp == stamp)
            .unwrap()
            .dbs
            .iter()
            .any(|d| d.unit == year.to_string()),
        "夹具前提：这一组里要有 {year} 年度库"
    );

    // 备份之后再改库：恢复要把它改回 111。
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 1", [])
            .unwrap();
    }
    assert_eq!(read_count(&path, 1), 999, "夹具前提：库已经被改过");

    let sets_before = list_backup_sets().expect("列备份组").len();
    let report = restore_set(&stamp).expect("整组恢复应当成功");
    assert!(report.error.is_none());
    // 恢复前必须留一份快照："整组恢复"最怕的就是没有退路。
    let sets_after = list_backup_sets().expect("列备份组");
    assert!(
        sets_after.len() > sets_before,
        "恢复前没有留快照：{} → {}",
        sets_before,
        sets_after.len()
    );
    assert!(
        sets_after
            .iter()
            .any(|s| s.stamp != stamp && s.dbs.iter().any(|d| d.unit == year.to_string())),
        "快照里要有这一年的库"
    );
    assert!(
        report
            .restored
            .iter()
            .any(|n| n.contains(&format!("_{year}_"))),
        "报告里要说出恢复了哪一份: {:?}",
        report.restored
    );
    assert_eq!(read_count(&path, 1), 111, "恢复后要回到备份时点");
    for suffix in ["-wal", "-shm"] {
        assert!(
            !crate::data_location::with_suffix(&path, suffix).exists(),
            "恢复后不该留下 {suffix} 残留"
        );
    }
}

/// 备份侧把 `focusflow_0001.db` 当作附属库（四位年份只认 1000..=9999），
/// 恢复侧必须用同一把尺子；否则一个这样的附属库会让整组备份永远恢复不了。
#[test]
fn a_low_numbered_auxiliary_db_does_not_block_restoring_its_group() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_low_aux_unit");
    let year = 2026;
    let year_path = seed_year(year, 1, 111);
    let aux_path = paths::data_dir().join("focusflow_0001.db");
    {
        let conn = Connection::open(&aux_path).unwrap();
        conn.execute_batch("CREATE TABLE t(value INTEGER); INSERT INTO t VALUES (7);")
            .unwrap();
    }
    let outcome = backup_database(5);
    assert!(
        outcome.is_complete(),
        "夹具前提：0001 这类附属库也该被正常备份: {outcome:?}"
    );
    let stamp = newest_stamp();
    let listed = list_backup_sets().unwrap();
    let group = listed.iter().find(|s| s.stamp == stamp).unwrap();
    assert!(
        group.dbs.iter().any(|d| d.unit == "0001"),
        "夹具前提：备份组里要真的含 0001 附属库: {:?}",
        group.dbs.iter().map(|d| &d.unit).collect::<Vec<_>>()
    );

    // 备份之后改掉两个库，恢复必须把年度库与 0001 附属库都带回原样。
    {
        let conn = Connection::open(&year_path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 1", [])
            .unwrap();
    }
    {
        let conn = Connection::open(&aux_path).unwrap();
        conn.execute("UPDATE t SET value = 999", []).unwrap();
    }
    let report = restore_set(&stamp).expect("含 0001 附属库的备份组应能整组恢复");
    assert!(
        report.error.is_none(),
        "恢复不应留下错误: {:?}",
        report.error
    );
    assert_eq!(read_count(&year_path, 1), 111, "年度库应恢复到备份时点");
    let aux_value: i64 = Connection::open(&aux_path)
        .unwrap()
        .query_row("SELECT value FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(aux_value, 7, "0001 附属库应恢复到备份时点");
}

/// 备份旁边若还留着非空 `-wal`（旧版备份、收尾被占用而保守保留），恢复必须把
/// WAL 里已提交的数据一起恢复，不能只复制主库然后报成功。
#[test]
fn restoring_a_backup_with_nonempty_wal_keeps_the_committed_rows() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("restore_nonempty_wal");
    let year = 2026;
    let path = seed_year(year, 1, 111);
    let outcome = backup_database(5);
    assert!(outcome.is_complete(), "夹具前提：这一轮备份要成功");
    let stamp = newest_stamp();
    let backup_path = list_backup_sets()
        .unwrap()
        .into_iter()
        .find(|s| s.stamp == stamp)
        .unwrap()
        .dbs
        .into_iter()
        .find(|d| d.unit == year.to_string())
        .expect("夹具前提：组里有年度库备份")
        .path;

    // 在备份里切 WAL 并改数据，关连接前把主文件与非空 WAL 另存；随后把它们放回
    // 备份目录，得到「主库旧内容 + 非空 -wal 里只有最新已提交数据」的形状。
    let holder = Connection::open(&backup_path).unwrap();
    holder.pragma_update(None, "journal_mode", "WAL").unwrap();
    holder.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    holder
        .execute("UPDATE daily_counts SET count = 222 WHERE date_key = 1", [])
        .unwrap();
    let backup_wal = crate::data_location::with_suffix(&backup_path, "-wal");
    assert!(
        std::fs::metadata(&backup_wal).unwrap().len() > 0,
        "夹具前提：备份 WAL 必须非空"
    );
    let saved = dir.path().join("saved-wal-fixture");
    std::fs::create_dir_all(&saved).unwrap();
    std::fs::copy(&backup_path, saved.join("main.db")).unwrap();
    std::fs::copy(&backup_wal, saved.join("wal")).unwrap();
    drop(holder);
    std::fs::copy(saved.join("main.db"), &backup_path).unwrap();
    std::fs::copy(saved.join("wal"), &backup_wal).unwrap();
    let _ = std::fs::remove_file(crate::data_location::with_suffix(&backup_path, "-shm"));
    assert!(std::fs::metadata(&backup_wal).unwrap().len() > 0);

    // 备份之后再改当前库：恢复要把它改回备份时点（含 WAL 里的 222）。
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 1", [])
            .unwrap();
    }
    assert_eq!(read_count(&path, 1), 999);
    assert!(
        matches!(verify_backup(&backup_path), BackupVerify::Healthy),
        "夹具前提：只读校验能读到备份 WAL 里的内容"
    );

    let report = restore_set(&stamp).expect("带非空 WAL 的备份也应能正确恢复");
    assert!(report.error.is_none());
    assert_eq!(
        read_count(&path, 1),
        222,
        "恢复不能丢掉只写在备份 -wal 里的已提交数据"
    );
    for suffix in ["-wal", "-shm"] {
        assert!(
            !crate::data_location::with_suffix(&path, suffix).exists(),
            "暂存副本并回 WAL 后，恢复目标旁不该留下 {suffix}"
        );
    }
    let leftovers: Vec<String> = std::fs::read_dir(paths::data_dir())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.contains(".restoring-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "恢复后不该留下暂存文件：{leftovers:?}"
    );
}

/// 源复制失败必须发生在任何破坏性动作之前：当前库的 -wal/-shm 不能被先删掉。
#[test]
fn a_failed_source_copy_leaves_the_current_wal_and_shm_untouched() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_copy_fail_keeps_wal");
    let year = 2026;
    let path = seed_year(year, 1, 111);
    backup_database(5);
    let stamp = newest_stamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 1", [])
            .unwrap();
    }
    let set = list_backup_sets()
        .unwrap()
        .into_iter()
        .find(|s| s.stamp == stamp)
        .unwrap();
    let name = set
        .dbs
        .iter()
        .find(|d| d.unit == year.to_string())
        .unwrap()
        .name
        .clone();
    let wal = crate::data_location::with_suffix(&path, "-wal");
    let shm = crate::data_location::with_suffix(&path, "-shm");
    std::fs::write(&wal, b"current-wal").unwrap();
    std::fs::write(&shm, b"current-shm").unwrap();
    let tmp = path
        .parent()
        .unwrap()
        .join(format!(".{name}.restoring-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();

    let err = restore_set(&stamp).expect_err("临时文件位置被目录占住时复制必失败");
    assert!(err.contains("当前库一份未动"), "{err}");
    assert_eq!(
        std::fs::read(&wal).unwrap(),
        b"current-wal",
        "复制失败前就把当前库的 -wal 删了"
    );
    assert_eq!(
        std::fs::read(&shm).unwrap(),
        b"current-shm",
        "复制失败前就把当前库的 -shm 删了"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 旧 -wal 清不掉时绝不能继续换主库：那会把上一代的 WAL 留在新库旁边。
#[test]
fn a_wal_cleanup_failure_refuses_to_replace_the_target() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_wal_cleanup_fail");
    let year = 2026;
    let path = seed_year(year, 2, 111);
    backup_database(5);
    let stamp = newest_stamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 2", [])
            .unwrap();
    }
    let wal = crate::data_location::with_suffix(&path, "-wal");
    std::fs::create_dir_all(&wal).unwrap();

    let err = restore_set(&stamp).expect_err("旧 -wal 清不掉时整份不能换");
    assert!(
        err.contains("-wal") && err.contains("没清掉"),
        "要说清是哪一份库的 -wal 清不掉: {err}"
    );
    assert!(wal.is_dir(), "夹具目录不该被动过");
    // 拿开占位的夹具目录再读：当前库必须还是恢复前的 999，而不是备份里的 111。
    std::fs::remove_dir_all(&wal).unwrap();
    assert_eq!(read_count(&path, 2), 999, "-wal 清不掉时当前库必须原样保留");
}

/// 替换主库失败时，旧 `-wal/-shm` 必须放回原位：旧主库还在，删掉它的已提交 WAL
/// 会直接丢最新数据，和报错里「这一份没有换」的承诺相反。
#[test]
fn a_failed_replace_puts_the_current_wal_and_shm_back() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_replace_fail_keeps_wal");
    let year = 2026;
    let path = seed_year(year, 1, 111);
    backup_database(5);
    let stamp = newest_stamp();

    // 把目标年度库路径占成目录：边车挪开之后，ReplaceFileW/rename 必然失败。
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let wal = crate::data_location::with_suffix(&path, "-wal");
    let shm = crate::data_location::with_suffix(&path, "-shm");
    std::fs::write(&wal, b"current-wal").unwrap();
    std::fs::write(&shm, b"current-shm").unwrap();

    let err = restore_set(&stamp).expect_err("目标路径被目录占住时替换必失败");
    assert!(err.contains("没换成"), "{err}");
    assert!(
        err.contains("当前这一份的旧 -wal/-shm 已放回"),
        "失败文案要说清旧边车已放回: {err}"
    );
    assert_eq!(
        std::fs::read(&wal).unwrap(),
        b"current-wal",
        "替换失败后旧 -wal 必须还在原位（里面有当前库最新已提交数据）"
    );
    assert_eq!(
        std::fs::read(&shm).unwrap(),
        b"current-shm",
        "替换失败后旧 -shm 必须还在原位"
    );
    let leftovers: Vec<String> = std::fs::read_dir(paths::data_dir())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.contains("restore-old") || n.contains(".restoring-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "失败后不许留下回滚边车或暂存临时文件：{leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&path);
}

/// 恢复失败后，选中的那份备份组不能被恢复前快照的轮转删掉，否则无法重试。
///
/// 现场：同一天已有 5 份以上备份（默认 recent=5，同日只有一个日桶），用户选的是会被
/// 「最近 N 份」挤出的那组；恢复前快照又产出一份新备份触发轮转，随后替换被占位目录
/// 挡住，失败路径清掉暂存副本——旧实现到这一步连恢复源都没了。
#[test]
fn a_failed_restore_keeps_the_selected_backup_set_for_retry() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_fail_keeps_source");
    let year = chrono::Local::now().year();
    let path = seed_year(year, 1, 111);
    // 另一个能备份成功的附属库：让恢复前快照这一轮确实产出备份，从而触发轮转。
    {
        let aux = paths::data_dir().join("focusflow_aux.db");
        let conn = Connection::open(&aux).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
    }
    let outcome = backup_database(5);
    assert!(outcome.is_complete(), "夹具前提：首次备份要成功");
    let stamp = newest_stamp();
    let set = list_backup_sets()
        .unwrap()
        .into_iter()
        .find(|s| s.stamp == stamp)
        .unwrap();
    let year_file = set
        .dbs
        .iter()
        .find(|d| d.unit == year.to_string())
        .expect("夹具前提：组里有年度库备份")
        .clone();
    // 同一天再造 5 组更早的备份（同日只有一个日桶），最旧那组会被挤出 recent。
    let date = stamp.split('_').next().unwrap().to_string();
    let mut fabricated: Vec<String> = Vec::new();
    for i in 1..=5 {
        let s = format!("{date}_00000{i}000");
        let name = format!("focusflow_{year}_{date}_00000{i}000.db");
        std::fs::copy(&year_file.path, paths::backup_dir().join(&name)).unwrap();
        fabricated.push(s);
    }
    let chosen = fabricated[0].clone();
    assert!(
        list_backup_sets()
            .unwrap()
            .iter()
            .any(|s| s.stamp == chosen),
        "夹具前提：选中的那一组要被列出"
    );

    // 目标年度库路径被目录占住：替换必然失败（与上一条用例同法）。
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let err = restore_set(&chosen).expect_err("目标路径被目录占住时替换必失败");
    assert!(err.contains("没换成"), "{err}");

    // 关键：这次失败之后，选中的恢复点仍在备份目录里。
    assert!(
        list_backup_sets()
            .unwrap()
            .iter()
            .any(|s| s.stamp == chosen),
        "恢复失败后选中的备份组被恢复前快照的轮转删掉了，无法重试同一份恢复点"
    );

    // 拿开占位目录后，对同一 stamp 重试必须能成功。
    let _ = std::fs::remove_dir_all(&path);
    let report = restore_set(&chosen).expect("同一份备份应当能重试恢复");
    assert!(report.error.is_none());
    assert_eq!(read_count(&path, 1), 111, "重试后要恢复成备份里的内容");
}

/// 0 字节备份、只有 SQLite 头的空壳库、缺 daily_counts 的年度库都不能用来恢复：
/// quick_check 说 ok 只是页结构没坏，恢复成功却会把当前年度数据换成空库。
#[test]
fn a_zero_byte_or_schemaless_backup_is_refused_and_leaves_the_current_db_alone() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_empty_backup");
    let year = 2026;
    let path = seed_year(year, 1, 111);
    backup_database(5);
    let stamp = newest_stamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 999 WHERE date_key = 1", [])
            .unwrap();
    }
    let set = list_backup_sets()
        .unwrap()
        .into_iter()
        .find(|s| s.stamp == stamp)
        .unwrap();
    let backup_path = set
        .dbs
        .iter()
        .find(|d| d.unit == year.to_string())
        .expect("夹具前提：组里有年度库备份")
        .path
        .clone();

    // A. 0 字节：SQLite 空库，verify_backup 必须按损坏拒掉。
    std::fs::write(&backup_path, b"").unwrap();
    let err = restore_set(&stamp).expect_err("0 字节备份必须拒绝");
    assert!(
        err.contains("已损坏") && err.contains("0 字节"),
        "要说清是 0 字节损坏: {err}"
    );
    assert_eq!(read_count(&path, 1), 999, "被拒的恢复不能动当前库");

    // B. 合法 SQLite 头、没有任何用户表：quick_check 照样 ok，但内容空壳。
    {
        let conn = rusqlite::Connection::open(&backup_path).unwrap();
        conn.execute_batch("CREATE TABLE placeholder(x); DROP TABLE placeholder;")
            .unwrap();
    }
    assert!(std::fs::metadata(&backup_path).unwrap().len() > 0);
    assert_eq!(
        verify_backup(&backup_path),
        BackupVerify::Healthy,
        "夹具前提：空壳库的页结构确实通过 quick_check"
    );
    let err = restore_set(&stamp).expect_err("没有业务表的空壳库必须拒绝");
    assert!(
        err.contains("不能用来恢复") && err.contains("没有任何数据表"),
        "要说清是空壳库: {err}"
    );
    assert_eq!(read_count(&path, 1), 999);

    // C. 有别的表但年度库核心表 daily_counts 不在。
    {
        let conn = rusqlite::Connection::open(&backup_path).unwrap();
        conn.execute_batch("CREATE TABLE t(x);").unwrap();
    }
    let err = restore_set(&stamp).expect_err("年度备份缺 daily_counts 必须拒绝");
    assert!(
        err.contains("不能用来恢复") && err.contains("daily_counts"),
        "要说清缺的是年度表: {err}"
    );
    assert_eq!(read_count(&path, 1), 999);
}

#[test]
fn a_corrupt_backup_rejects_the_whole_group_and_touches_nothing() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_corrupt");
    let year = 2026;
    let path = seed_year(year, 2, 5);
    backup_database(5);
    let stamp = newest_stamp();

    // 同一组里塞一份打不开的"附属库备份"：整组必须拒绝。
    let junk = paths::backup_dir().join(format!("focusflow_clipboard_{stamp}.db"));
    std::fs::write(&junk, b"this is not a sqlite database").unwrap();

    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 777 WHERE date_key = 2", [])
            .unwrap();
    }
    let err = restore_set(&stamp).expect_err("坏备份必须整组拒绝");
    assert!(
        err.contains("整组拒绝恢复") && err.contains("当前库一份未动"),
        "拒绝时要说明当前库没动: {err}"
    );
    assert_eq!(read_count(&path, 2), 777, "被拒的那一轮不许改动任何库");
}

#[test]
fn an_unrecognised_group_name_is_refused_before_anything_is_replaced() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_bad_unit");
    let year = 2026;
    let path = seed_year(year, 3, 21);
    backup_database(5);
    let stamp = newest_stamp();
    // 组名带 '-' 拼不出目标库：与 aux_db_name 同一把尺子，整组拒绝。
    let valid = paths::backup_dir().join(format!("focusflow_2026_{stamp}.db"));
    let weird = paths::backup_dir().join(format!("focusflow_weird-name_{stamp}.db"));
    std::fs::copy(&valid, &weird).unwrap();

    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 888 WHERE date_key = 3", [])
            .unwrap();
    }
    let err = restore_set(&stamp).expect_err("组名认不出来要拒绝");
    assert!(
        err.contains("对不上任何目标库"),
        "要说清是组名的问题: {err}"
    );
    assert_eq!(read_count(&path, 3), 888, "整组拒绝时当前库一份不动");
}

#[test]
fn listing_groups_by_stamp_and_counts_the_json_side_cars() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_listing");
    let dir = paths::backup_dir();
    // 手工摆两组：一组 2026 + clipboard，附一份同 stamp 的 json；另一组只一个年份。
    for name in [
        "focusflow_2026_20260101_120000.db",
        "focusflow_clipboard_20260101_120000.db",
        "focusflow_state_x_field_20260101_120000.json",
        "focusflow_2025_20251231_235959.db",
        "focusflow_2026_20260102_000000.db-wal",
    ] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let sets = list_backup_sets().expect("列备份组");
    assert_eq!(sets.len(), 2, "两个时间戳 = 两组: {sets:?}");
    assert_eq!(sets[0].stamp, "20260101_120000", "按时间倒序");
    assert_eq!(sets[0].dbs.len(), 2);
    assert_eq!(sets[0].skipped, 1, "同组的 json 要点名, wal 不算");
    assert_eq!(sets[1].stamp, "20251231_235959");
}

#[test]
fn pending_restore_runs_once_and_clears_the_marker() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending");
    let year = 2026;
    let path = seed_year(year, 4, 42);
    backup_database(5);
    let stamp = newest_stamp();
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 7 WHERE date_key = 4", [])
            .unwrap();
    }
    write_pending_restore(&stamp).expect("写标记");
    assert_eq!(pending_restore_stamp().as_deref(), Some(stamp.as_str()));

    let report = run_pending_restore().expect("标记存在就该跑一次");
    assert!(report.error.is_none(), "这一轮应当成功: {report:?}");
    assert!(
        !pending_restore_path().exists(),
        "成功后原标记要离开待恢复位置"
    );
    let archived: Vec<String> = std::fs::read_dir(paths::data_dir())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with("restore.pending.done-"))
        .collect();
    assert_eq!(
        archived.len(),
        1,
        "成功消费的标记要改名归档（不再匹配 restore.pending，重启不会重放旧备份）: {archived:?}"
    );
    assert_eq!(read_count(&path, 4), 42, "启动时执行的那一次要真的恢复");
    assert!(run_pending_restore().is_none(), "标记没了就不该再跑");
}

/// 用户确认恢复旧备份后不会立刻退出；退出备份/定时备份会先做一轮新备份并轮转。
/// 轮转必须保护待恢复标记里的那一组：否则“已确认的恢复点”会在下次启动前被删掉，
/// 重启时只能整组拒绝，用户再也拿不回自己选中的那份。
#[test]
fn a_pending_restore_group_survives_rotation_before_restart() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending_protected_from_rotation");
    let year = 2026;
    let path = seed_year(year, 5, 111);
    let outcome = backup_database(5);
    assert!(
        outcome.is_complete(),
        "夹具前提：第一轮备份要成功: {outcome:?}"
    );
    let latest = list_backup_sets()
        .expect("列备份组")
        .into_iter()
        .next()
        .expect("刚备份完应至少有一组");
    let source = latest
        .dbs
        .iter()
        .find(|d| d.unit == year.to_string())
        .expect("夹具前提：这一组里要有年度库")
        .path
        .clone();
    assert_eq!(read_count(&source, 5), 111, "夹具前提：备份文件本身可读");

    // 同一天里造 6 组更旧的合法备份（都复制同一份真实库内容）。保留策略按
    // 天/周/月只留该桶最新一份，因此同一桶里最旧的那组在普通轮转下必被删。
    let mut fake = Vec::new();
    for stamp in [
        "20000101_000000",
        "20000101_000001",
        "20000101_000002",
        "20000101_000003",
        "20000101_000004",
        "20000101_000005",
    ] {
        let dst = paths::backup_dir().join(format!("focusflow_{year}_{stamp}.db"));
        std::fs::copy(&source, &dst).expect("复制一份旧备份");
        fake.push((stamp, dst));
    }
    let oldest_stamp = fake[0].0;
    let oldest_path = fake[0].1.clone();

    // 备份之后再改当前库：待恢复的那一组里仍是 111，恢复必须把它改回来。
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 777 WHERE date_key = 5", [])
            .unwrap();
    }
    write_pending_restore(oldest_stamp).expect("写待恢复标记");

    // 模拟用户确认恢复后没立刻重启：退出备份或定时备份跑了一轮更紧的保留策略。
    let rotated = backup_database(1);
    assert!(
        matches!(rotated, BackupOutcome::Done { .. }),
        "轮转这一轮备份应成功: {rotated:?}"
    );
    assert!(
        oldest_path.exists(),
        "待恢复标记里的那一组 {} 不能在重启前被轮转删掉",
        oldest_stamp
    );

    let report = run_pending_restore().expect("标记存在，重启时应执行恢复");
    assert!(
        report.error.is_none(),
        "被选中的恢复点仍完整，应当整组恢复成功: {:?}",
        report.error
    );
    assert_eq!(
        read_count(&path, 5),
        111,
        "启动恢复要真的把库改回用户选中的那份内容"
    );
}

/// 待恢复标记记下了整组成员清单；用户确认后到重启前若组里少了一份备份（被轮转/
/// 手工清理），恢复必须整组拒绝、当前库一份不动 —— 不能只恢复剩下的成员再报成功，
/// 否则年度库与附属库会停在两个不同的时间点。
#[test]
fn pending_restore_refuses_the_whole_group_when_a_recorded_member_is_gone() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending_missing_member");
    let year = 2026;
    let year_path = seed_year(year, 4, 42);
    let aux_path = crate::paths::data_dir().join("focusflow_clipboard.db");
    {
        let conn = rusqlite::Connection::open(&aux_path).unwrap();
        conn.execute_batch("CREATE TABLE keeper(value INTEGER);")
            .unwrap();
        conn.execute("INSERT INTO keeper(value) VALUES (11)", [])
            .unwrap();
    }
    let outcome = backup_database(5);
    assert!(
        outcome.is_complete(),
        "夹具前提：这一轮备份要成功: {outcome:?}"
    );
    let stamp = newest_stamp();
    let set = list_backup_sets()
        .expect("列备份组")
        .into_iter()
        .find(|s| s.stamp == stamp)
        .expect("要能找到刚备份的那一组");
    assert_eq!(
        set.dbs.len(),
        2,
        "夹具前提：这一组要有年度库和附属库两份: {set:?}"
    );
    let victim = set
        .dbs
        .iter()
        .find(|d| d.unit == "clipboard")
        .expect("夹具前提：附属库也要进这一组")
        .clone();

    write_pending_restore(&stamp).expect("写标记");
    let marker = std::fs::read_to_string(pending_restore_path()).expect("读标记");
    for db in &set.dbs {
        assert!(
            marker.contains(&format!("file={}", db.name)),
            "标记要逐行记下整组成员 {}: {marker}",
            db.name
        );
    }
    // 用户确认之后、重启之前：这一组被轮转/手工清理掉了一份。
    std::fs::remove_file(&victim.path).expect("删掉组里一份备份");

    // 当前两个库都改成与备份不同的值：被拒绝时它们必须一份都没被动过。
    {
        let conn = connection::open_rw(&year_path).unwrap();
        conn.execute("UPDATE daily_counts SET count = 7 WHERE date_key = 4", [])
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&aux_path).unwrap();
        conn.execute("UPDATE keeper SET value = 99", []).unwrap();
    }
    let before = list_backup_sets().expect("列备份组").len();

    let report = run_pending_restore().expect("标记存在就该交回一份报告");
    let why = report
        .error
        .as_deref()
        .expect("少一份必须整组拒绝并交回原因");
    assert!(report.restored.is_empty(), "拒绝时一份都不许换: {report:?}");
    assert!(why.contains(&victim.name), "原因要点名少了哪一份: {why}");
    assert!(why.contains("整组拒绝"), "要说清当前库一份未动: {why}");
    assert!(
        report.snapshot.is_none(),
        "拒绝发生在快照之前，不应多拍一份快照: {report:?}"
    );
    assert_eq!(read_count(&year_path, 4), 7, "年度库必须保持拒绝前的内容");
    {
        let conn = rusqlite::Connection::open(&aux_path).unwrap();
        let v: i64 = conn
            .query_row("SELECT value FROM keeper", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 99, "附属库必须保持拒绝前的内容");
    }
    assert_eq!(
        list_backup_sets().expect("列备份组").len(),
        before,
        "拒绝不应留下新的快照组"
    );
    assert!(
        !pending_restore_path().exists(),
        "失败后标记要改名，不无限重试"
    );
}

/// 恢复成功后改名归档失败（只读/被占/同步盘）时，必须退回原位改写为已消费终态：
/// 不能留着原 stamp 让下次启动再把旧备份整组恢复一遍、覆盖首次恢复后新写入的数据。
#[test]
fn a_consumed_marker_that_cannot_be_renamed_is_cleared_in_place_and_never_replays() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending_consumed");
    let path = pending_restore_path();
    std::fs::write(&path, "stamp=20260101_120000\n").unwrap();
    let done = path.with_file_name("restore.pending.done-test");
    let at = consume_pending_marker_with(
        &path,
        &done,
        |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "被占用",
            ))
        },
        |p, b| std::fs::write(p, b),
    )
    .expect("改名失败要退回原位写 consumed 终态");
    assert_eq!(at, path, "原位兜底不留下第二个文件");
    assert!(path.exists());
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("consumed=1"),
        "原位内容必须是已消费终态，不能再有 stamp= 原标记"
    );
    assert!(
        run_pending_restore().is_none(),
        "已消费终态不得被当成待恢复标记去重放旧备份"
    );
    assert!(!path.exists(), "读到 consumed 终态后应清理这份残留");
}

/// 改名与原地改写都失败：不能吞掉；报告必须带出「已恢复但标记没消费、重启会
/// 重放旧备份覆盖新数据、请手动删 restore.pending」的原因，原标记保留现状。
#[test]
fn when_a_marker_cannot_be_marked_consumed_the_error_says_replay_risk() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending_stuck");
    let path = pending_restore_path();
    std::fs::write(&path, "stamp=20260101_120000\n").unwrap();
    let done = path.with_file_name("restore.pending.done-test");
    let err = consume_pending_marker_with(
        &path,
        &done,
        |_, _| Err(std::io::Error::other("改名被拒")),
        |_, _| Err(std::io::Error::other("写入被拒")),
    )
    .expect_err("两种终态都写不进必须交回 Err");
    for needle in [
        "待恢复标记无法置为已消费",
        "改名被拒",
        "写入被拒",
        "下次启动可能用同一份旧备份再次恢复",
        "手动删除",
    ] {
        assert!(err.contains(needle), "原因缺少「{needle}」: {err}");
    }
    assert!(
        std::fs::read_to_string(&path).unwrap().contains("stamp="),
        "失败路径不能用假成功掩盖：原标记仍在原位供日志/人工处理"
    );
}

/// 标记存在性不能再用 Path::exists()（stat 失败返回 false 会让该恢复的备份静默不恢复）；
/// 成功路径必须走 consume_pending_marker 而不是只 warn 的 remove_file。
#[test]
fn pending_restore_uses_tri_state_presence_and_consumes_the_marker() {
    let src = include_str!("../restore.rs").replace("\r\n", "\n");
    let at = src
        .find("pub fn run_pending_restore(")
        .expect("run_pending_restore 不见了");
    let rest = &src[at..];
    let body = &rest[..rest
        .find("fn consume_pending_marker_with(")
        .expect("收尾找不到了")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("std::fs::metadata(&path)") && code.contains("ErrorKind::NotFound"),
        "待恢复标记的存在性必须三态探测：只有 NotFound 才算没有标记"
    );
    assert!(
        !code.contains("path.exists()"),
        "又在用 Path::exists()：stat 失败会被静默当成没有待恢复标记"
    );
    assert!(
        code.contains("consume_pending_marker(&path)") && code.contains("report.error = Some(why)"),
        "恢复成功后必须消费标记，消费失败必须挂到报告 error 上首屏"
    );
    assert!(
        !code.contains("恢复成功但标记没删掉"),
        "成功路径又回到「删不掉只 warn」：原 stamp 留下会让下次启动重放旧备份"
    );
}

#[test]
fn a_failed_pending_restore_renames_the_marker_instead_of_retrying_forever() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("restore_pending_fail");
    std::fs::write(
        pending_restore_path(),
        "stamp=19990101_000000
",
    )
    .unwrap();
    let report = run_pending_restore().expect("有标记就要交回一份报告");
    let why = report.error.as_deref().expect("失败必须把原因带回来");
    assert!(why.contains("没有时间戳"), "要说清是哪一步失败: {why}");
    assert!(!pending_restore_path().exists(), "失败后原标记要改名");
    let leftover: Vec<String> = std::fs::read_dir(paths::data_dir())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with("restore.pending.failed-"))
        .collect();
    assert_eq!(leftover.len(), 1, "失败的那一份要留档: {leftover:?}");
}

#[test]
fn backup_names_parse_from_the_tail_so_underscored_units_survive() {
    assert_eq!(
        parse_backup_db_name("focusflow_2026_20260101_120000.db"),
        Some(("20260101_120000".to_string(), "2026".to_string()))
    );
    assert_eq!(
        parse_backup_db_name("focusflow_edge_history_20260101_120000123.db"),
        Some(("20260101_120000123".to_string(), "edge_history".to_string()))
    );
    for bad in [
        "focusflow_2026.db",
        "focusflow_2026_20260101.db",
        "focusflow_2026_20260101_120000.db-wal",
        "backup.txt",
    ] {
        assert_eq!(parse_backup_db_name(bad), None, "{bad} 不该认成备份库");
    }
    let p = std::path::Path::new("E:\\x\\focusflow_clipboard_20260101_120000.db");
    assert_eq!(stamp_of_backup_file(p).as_deref(), Some("20260101_120000"));
}

/// 恢复用的备份清单不能吞掉目录枚举或条目 metadata 的失败：漏掉组里一份 .db 时，
/// `restore_set` 会把看得见的成员当成完整一组恢复，得到跨时间点的混合数据。
///
/// 条目中途出错在真目录上不好稳定制造；这里钉住接线（与 backup_aux 的合成迭代器
/// 用例互补）：走 `collect_dir_entries` 计数并返回 Err，不再 `let Ok(entry) = ... else continue`，
/// metadata 失败不得折成 0 或静默跳过。
#[test]
fn backup_listing_does_not_swallow_entry_or_metadata_errors() {
    let src = prod_src();
    let at = src
        .find("pub fn list_backup_sets(")
        .expect("list_backup_sets 不见了");
    let rest = &src[at..];
    let body = &rest[..rest.find("\n}\n").expect("list_backup_sets 函数体切不出来")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("collect_dir_entries(") && code.contains("unreadable > 0"),
        "list_backup_sets 没走 collect_dir_entries 的计错并拒绝：枚举中途漏一份会被当成完整组恢复"
    );
    assert!(
        !code.contains("let Ok(entry) = entry"),
        "枚举条目出错又被 continue 跳过了：备份组可能少一份"
    );
    assert!(
        code.contains(".metadata().map_err") && !code.contains(".map(|m| m.len()).unwrap_or(0)"),
        "条目 metadata 失败又被折成 0 长度/跳过：清单不完整必须 Err"
    );
}
