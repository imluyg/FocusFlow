#![allow(unused_imports)]

use super::super::reset::*;
use super::super::*;
use super::support::*;

/// 日志模式那一格的判据要取「PRAGMA 交回来的那个词」，不是「它没报错」。
///
/// 同一个连接里开着事务时 `PRAGMA journal_mode=DELETE` 切不动，交回来的是当前模式，
/// 而语句本身照样成功 —— 旧写法 `pragma_update(..).is_ok()` 在这里仍是 true，
/// 于是 finalize_backup 会走进"删 sidecar"那一支，把非空 WAL 一起删掉：
/// 那份备份丢掉只写在 WAL 里的几笔，而随后盖上的源库指纹让它以后都被跳过。
#[test]
fn journal_mode_delete_is_confirmed_by_the_mode_it_returns() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("journal_mode_confirm");
    let p = dir.path().join("t.db");
    let conn = Connection::open(&p).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x);")
        .unwrap();
    conn.execute("INSERT INTO t VALUES (1)", []).unwrap();
    // 切得动的一支：必须确认为真
    assert!(
        journal_mode_switched_to_delete(&conn),
        "没有东西挡着时必须确认为真，否则备份 sidecar 永远留着"
    );
    let [wal, _shm] = sidecar_paths(&p);
    assert!(
        std::fs::metadata(&wal)
            .map(|m| m.len() == 0)
            .unwrap_or(true),
        "切成 DELETE 之后 -wal 该被并回主库"
    );

    // 挡着的一支：同连接在事务里，切不动
    let conn2 = Connection::open(&p).unwrap();
    conn2.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    conn2.execute("BEGIN", []).unwrap();
    conn2.execute("INSERT INTO t VALUES (2)", []).unwrap();
    assert!(
        !journal_mode_switched_to_delete(&conn2),
        "事务里切不动时要交回 false；旧判据在这里说 true"
    );
    // 夹具前提：同一种状态下"没报错"那个旧判据依然被满足 ——
    // 这一条才是"新判据不是换了个等价写法"的证据，摘掉它用例就退化成自我确认。
    assert!(
        conn2.pragma_update(None, "journal_mode", "DELETE").is_ok(),
        "夹具没成立：旧判据在这一刻本来是失败的，那这条用例照不出分叉"
    );
    conn2.execute("ROLLBACK", []).ok();
}

/// 接线腿：`finalize_backup` 不许再用「它没报错」当确认。
#[test]
fn finalize_backup_uses_the_returned_mode_as_proof() {
    let prod = prod_src();
    let at = prod.find("fn finalize_backup(").expect("收尾函数找不到了");
    let rest = &prod[at..];
    // O1.2 拆分后这个函数在 `backup.rs` 里且已升为 `pub(crate) fn`：两种行首都认。
    let end = ["\nfn ", "\npub(crate) fn "]
        .iter()
        .filter_map(|m| rest.find(m))
        .min()
        .expect("收尾函数之后没有顶层函数了");
    let code: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("journal_mode_switched_to_delete("),
        "收尾没走那条确认判据"
    );
    assert!(
        !code.contains(".is_ok()"),
        "「它没报错」又被当成「模式切成了」"
    );
}

/// metadata 读不出来 ≠ WAL 是空的：当空删掉会丢备份里还没并回主库的记录。
///
/// NUL 路径让 `metadata` 稳定报 InvalidInput（不依赖权限/杀软），
/// 正是"读不到大小"这一类；判据必须保守地保留。
#[test]
fn an_unreadable_wal_size_is_kept_not_deleted() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("wal_size_unreadable");
    let wal = dir.path().join("x.db-wal");

    assert!(wal_can_be_dropped(false, &wal), "缺失的 WAL 没有可丢的数据");
    std::fs::write(&wal, []).unwrap();
    assert!(wal_can_be_dropped(false, &wal), "0 字节可以直接删");
    std::fs::write(&wal, b"frames").unwrap();
    assert!(!wal_can_be_dropped(false, &wal), "非空 WAL 不许删");
    assert!(
        wal_can_be_dropped(true, &wal),
        "已确认切回 rollback 时 WAL 已并回主库"
    );

    let bad = Path::new("bad\0name.db-wal");
    let (kept, logs) = crate::logger::capture_logs(|| wal_can_be_dropped(false, bad));
    assert!(!kept, "读不到大小不能当空");
    let shown = logs.join("\n");
    assert!(shown.contains("读不到备份 WAL 的大小"), "要出声: {shown}");
    assert!(shown.contains("保留"), "要说明保守方向: {shown}");
}

/// 校验三态：只有明确的损坏/非数据库才算坏；打不开/被占用是"这次验不了"。
#[test]
fn backup_verify_tells_corrupt_apart_from_unreadable() {
    for code in [
        rusqlite::ErrorCode::DatabaseBusy,
        rusqlite::ErrorCode::CannotOpen,
    ] {
        assert!(
            matches!(
                classify_verify_error(&ffi_err(code)),
                BackupVerify::Unreadable(_)
            ),
            "{code:?} 是环境问题，不是确认损坏"
        );
    }
    assert!(matches!(
        classify_verify_error(&rusqlite::Error::InvalidQuery),
        BackupVerify::Unreadable(_)
    ));
    for code in [
        rusqlite::ErrorCode::DatabaseCorrupt,
        rusqlite::ErrorCode::NotADatabase,
    ] {
        assert!(
            matches!(
                classify_verify_error(&ffi_err(code)),
                BackupVerify::Corrupt(_)
            ),
            "{code:?} 必须按确认损坏处理"
        );
    }

    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("backup_verify_shapes");
    let good = dir.path().join("good.db");
    {
        let conn = Connection::open(&good).unwrap();
        conn.execute_batch("CREATE TABLE t(x);").unwrap();
    }
    assert_eq!(verify_backup(&good), BackupVerify::Healthy);

    let junk = dir.path().join("junk.db");
    std::fs::write(&junk, b"not a sqlite database").unwrap();
    assert!(
        matches!(verify_backup(&junk), BackupVerify::Corrupt(_)),
        "垃圾字节是确认损坏，不是「这次验不了」"
    );
    assert!(
        matches!(verify_backup_file(&junk), BackupCheck::Removed),
        "确认损坏那一支要交出「已删」，不是笼统的 false"
    );
    assert!(!junk.exists(), "确认损坏的备份该删掉，别占轮转名额");
}

/// 0 字节文件在 SQLite 眼里是合法空库（quick_check 会回 ok），但作为备份必须按
/// 确认损坏拒掉：否则恢复拿它覆盖当前年度库，界面还报「恢复成功」。
#[test]
fn a_zero_byte_backup_is_corrupt_not_a_healthy_empty_db() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("backup_verify_zero");
    let empty = dir.path().join("empty.db");
    std::fs::write(&empty, b"").unwrap();
    match verify_backup(&empty) {
        BackupVerify::Corrupt(why) => assert!(why.contains("0 字节"), "{why}"),
        other => panic!("0 字节备份不能判成 {other:?}"),
    }
    assert!(
        matches!(verify_backup_file(&empty), BackupCheck::Removed),
        "确认损坏的空备份要清理出轮转名额"
    );
    assert!(!empty.exists());
}

/// 被独占、这次验不了的备份不许被当坏备份删掉：原文件或留档必须留一个。
#[test]
fn an_unverifiable_backup_is_quarantined_instead_of_deleted() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("backup_verify_locked");
    let dst = dir.path().join("focusflow_2026_20260101_000000.db");
    let conn = Connection::open(&dst).unwrap();
    conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
        .unwrap();
    conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE;")
        .unwrap();
    conn.execute("INSERT INTO t VALUES (2)", []).unwrap();

    assert!(
        matches!(verify_backup(&dst), BackupVerify::Unreadable(_)),
        "被独占的库不是损坏"
    );
    let kept = match verify_backup_file(&dst) {
        BackupCheck::StillThere(p) => p,
        other => panic!("被独占的备份不许被折成「已清理」: {other:?}"),
    };
    assert!(
        kept.exists(),
        "验不了的那份必须还在某处（留档名或原地），实得 {}",
        kept.display()
    );
    let quarantined = dst.with_extension("db.unverified");
    assert!(
        dst.exists() || quarantined.exists(),
        "验不了的备份不许被删掉（原文件或留档必须有一个在）"
    );
    drop(conn);
    let _ = std::fs::remove_file(&dst);
    let _ = std::fs::remove_file(&quarantined);
}

/// 确认损坏但连删除/改名都被句柄挡住时，不能交回「已删」：文件还在原地，
/// 调用方据此仍会报失败；下一轮是否重新备份不能只看指纹（见下方历史库用例）。
#[cfg(windows)]
#[test]
fn a_corrupt_backup_that_cannot_be_deleted_is_not_reported_as_removed() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("backup_corrupt_undeletable");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let path = paths::backup_dir().join("focusflow_2025_20260101_000000.db");
    std::fs::write(&path, b"not a sqlite database").unwrap();
    // 允许读/写、但明确不共享删除：校验能读出「损坏」，删除和改名都会失败。
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&path)
        .unwrap();
    match verify_backup_file(&path) {
        BackupCheck::StillThere(p) => assert_eq!(p, path, "没有改名成功时要交出原路径"),
        other => panic!("删不掉的坏备份必须说还在，不能谎报已清理：{other:?}"),
    }
    assert!(path.exists(), "文件仍握着，不能假装已经删掉");
    drop(holder);
    let _ = std::fs::remove_file(&path);
}

/// 那句"备份失败"要说清那份文件现在在哪儿 —— 两支互斥，各钉一条。
///
/// 旧写法把"确认损坏已删"与"这次验不了、已改名留档"折成同一个 `false`，调用方随后统一
/// 说「已清理半成品」：那份留档其实还躺在 `backup/`（轮转永远不碰它，一轮攒一个），
/// 而且它随后还会再被 `remove_backup` 动一次刀 —— 对"只是这一刻验不了、内容可能是好的"
/// 那份，那正是本文件"确认损坏才删"这条口径的反面。
#[test]
fn the_failure_sentence_follows_where_the_backup_file_actually_is() {
    let cleaned = failed_backup_note(None);
    assert!(
        cleaned.contains("已清理") && !cleaned.contains("仍留在"),
        "真的删掉了就不该说还在: {cleaned}"
    );
    let kept = std::path::PathBuf::from("backup/focusflow_2026_20260101_000000.db.unverified");
    let kept_note = failed_backup_note(Some(&kept));
    assert!(
        kept_note.contains("仍留在") && kept_note.contains("unverified"),
        "留档那份要说出现场的名字: {kept_note}"
    );
    assert!(
        !kept_note.contains("已清理"),
        "文件还在就不许说已清理: {kept_note}"
    );
}

/// 接线判据：两个备份循环都按 `kept` 分流 —— 能动那份文件的口子只在"没有留档"那一支开着。
#[test]
fn the_backup_loops_do_not_delete_what_they_could_not_verify() {
    let prod = prod_src();
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("failed_backup_note(kept.as_deref())").count(),
        2,
        "年度库与附属库两支都要走那句会跟着现场变的话"
    );
    assert_eq!(
        code.matches("if kept.is_none() {").count(),
        2,
        "只有这一轮没留下验不了的备份时才许再动 remove_backup"
    );
    assert!(!code.contains("已清理半成品"), "那句反话不许回到调用点");
}

/// 留档改名要把主文件与 sidecar 一起带走。
#[test]
fn quarantine_moves_the_main_and_sidecars() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("backup_quarantine");
    let dst = dir.path().join("focusflow_2026_20260102_000000.db");
    std::fs::write(&dst, b"db").unwrap();
    for suffix in ["-wal", "-shm"] {
        std::fs::write(crate::data_location::with_suffix(&dst, suffix), b"x").unwrap();
    }
    let moved = quarantine_backup(&dst).unwrap();
    assert!(!dst.exists());
    assert_eq!(std::fs::read(&moved).unwrap(), b"db");
    for suffix in ["-wal", "-shm"] {
        assert!(
            crate::data_location::with_suffix(&moved, suffix).exists(),
            "sidecar 要跟着搬: {suffix}"
        );
    }
}

/// 枚举到一半的条目错误必须计数并点名，成功条目按原序留下。
#[test]
fn directory_entry_errors_are_counted_not_swallowed() {
    let boom = || std::io::Error::other("枚举中断");
    let script: Vec<std::io::Result<&str>> = vec![Ok("a"), Err(boom()), Ok("b"), Err(boom())];
    let (kept, unreadable, why) = collect_dir_entries(script.into_iter());
    assert_eq!(kept, vec!["a", "b"], "成功的条目一条都不许丢，顺序照旧");
    assert_eq!(unreadable, 2);
    assert_eq!(why.as_deref(), Some("枚举中断"));

    let (kept, unreadable, why) = collect_dir_entries(vec![Ok(1)].into_iter());
    assert_eq!(
        (kept, unreadable, why),
        (vec![1], 0, None),
        "没问题时不多话"
    );
}

/// 备份发现的两处列目录都走同一把计错尺子：枚举中途出错不许让一份附属库或插件状态
/// 静默漏出备份，而回执照样说「备份完成」。旧写法是 `entries.flatten()`。
#[test]
fn both_backup_scanners_route_through_the_entry_error_counter() {
    let prod = prod_src();
    for name in ["fn auxiliary_db_paths(", "fn plugin_state_backup_files("] {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let rest = &prod[at..];
        let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
        assert!(
            !body.contains(".flatten()"),
            "{name} 又用 flatten 吞掉枚举到一半的条目错误了"
        );
        assert!(
            body.contains("collect_dir_entries("),
            "{name} 没走 collect_dir_entries：条目错误会被静默当成「没有这份」"
        );
    }
}

/// 启动自愈与轮转那几处列目录同样要计错：一条枚举失败只是"这一轮少做一件事"，
/// 但一句话都不留，下一场只能看到"旧数据没聚合""归档没收尾""备份越积越多"这些
/// 没有前因的症状。旧写法都是 `entries.flatten()`。
#[test]
fn startup_and_rotation_scans_count_entry_errors() {
    let prod = prod_src();
    for name in [
        "pub fn migrate_v2(",
        "pub fn sweep_stale_sidecars(",
        "pub fn migrate_all_year_device_keys(",
        "fn finish_all_pending_archive_batches(",
        "fn rotate_state_backups(",
        "fn rotate_backups(",
    ] {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let rest = &prod[at..];
        let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
        let code = body
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code.contains(".flatten()"),
            "{name} 又用 flatten 吞掉枚举到一半的条目错误了"
        );
        assert!(
            code.contains("collect_dir_entries("),
            "{name} 没走 collect_dir_entries：条目错误会被静默跳过"
        );
    }
}

/// 接线腿：清 sidecar 的那条路也要用同一把"读不到大小 ≠ 空"的尺子。    ///
/// 它每次备份前都跑；若在这里另抄一份 `unwrap_or(true)`，上一轮 finalize 刚
/// 保守留下的非空 WAL，下一轮就会被这次清扫按"空"删掉。
#[test]
fn the_sidecar_sweep_uses_the_same_wal_size_ruler() {
    let prod = prod_src();
    let at = prod
        .find("pub fn sweep_stale_sidecars(")
        .expect("清扫函数找不到了");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("wal_can_be_dropped(false"),
        "清 sidecar 没走那条判据"
    );
    assert!(!code.contains("unwrap_or(true)"), "读不到大小又被当成空");
    assert!(
        !code.contains(".map(|m| m.len() == 0)"),
        "别再自己抄一份大小判据"
    );
    assert!(
        !code.contains(".exists()"),
        "主库在不在不许用 exists() 猜：stat 问不出会被读成「已不在」⇒ 非空 WAL 当孤儿删掉"
    );
    assert_eq!(
        code.matches("crate::data_location::probe_open(&db_path)")
            .count(),
        1,
        "问主库在不在只许走那一把尺子，且恰好一次"
    );
}

#[test]
fn a_nonempty_source_wal_prevents_the_history_backup_skip() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("history_backup_wal");
    let year = 2024;
    let src = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&src).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (1, 5)",
            [],
        )
        .unwrap();
    }
    let fp = source_fingerprint(&src);
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let backup = paths::backup_dir().join("focusflow_2024_20260101_000000.db");
    std::fs::copy(&src, &backup).unwrap();
    write_source_fingerprint(&backup, fp);
    assert!(!year_db_needs_backup(year, fp), "主文件指纹一致时允许跳过");

    let wal = crate::data_location::with_suffix(&src, "-wal");
    std::fs::write(&wal, b"uncheckpointed-change").unwrap();
    assert_eq!(source_fingerprint(&src), fp, "夹具前提：主文件指纹没变");
    assert!(year_db_needs_backup(year, fp), "非空 WAL 有变化时不能跳过");
    std::fs::write(&wal, b"").unwrap();
    assert!(!year_db_needs_backup(year, fp), "空 WAL 不含未落库改动");
}

/// 指纹一致只能说明 meta 页记过同一个源库状态；最新备份本身已损坏时绝不能据此
/// 跳过历史年度。否则上一轮确认损坏但删不掉的那份会一直冒充最新有效备份，
/// 这一年的数据永远不再备份，而本轮仍报全部成功。
#[test]
fn a_corrupt_latest_history_backup_is_not_trusted_for_skipping() {
    use std::io::{Seek, SeekFrom, Write};
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("history_backup_corrupt_latest");
    let year = 2024;
    let src = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&src).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (1, 5)",
            [],
        )
        .unwrap();
    }
    let fp = source_fingerprint(&src);
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let backup = paths::backup_dir().join("focusflow_2024_20260101_000000.db");
    std::fs::copy(&src, &backup).unwrap();
    write_source_fingerprint(&backup, fp);
    // 填充表把文件撑大，最后分配的一页属于它；meta 与 daily_counts 留在前面的页。
    {
        let conn = Connection::open(&backup).unwrap();
        conn.execute_batch("CREATE TABLE filler(x BLOB);").unwrap();
        for _ in 0..64 {
            conn.execute("INSERT INTO filler VALUES (zeroblob(4096))", [])
                .unwrap();
        }
    }
    assert_eq!(verify_backup(&backup), BackupVerify::Healthy);
    assert_eq!(backup_source_fingerprint(&backup), fp);
    let len = std::fs::metadata(&backup).unwrap().len();
    let page_size: u64 = {
        let conn = Connection::open(&backup).unwrap();
        conn.query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
            .unwrap() as u64
    };
    {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&backup)
            .unwrap();
        f.seek(SeekFrom::Start(len - page_size)).unwrap();
        f.write_all(&vec![0xA5u8; page_size as usize]).unwrap();
        f.flush().unwrap();
    }
    assert!(
        matches!(verify_backup(&backup), BackupVerify::Corrupt(_)),
        "夹具前提：最后一页被破坏后 quick_check 应判损坏"
    );
    assert_eq!(
        backup_source_fingerprint(&backup),
        fp,
        "夹具前提：meta 仍读得出来，指纹与当前源库相同"
    );
    assert!(
        year_db_needs_backup(year, fp),
        "最新备份已损坏时不能凭 meta 指纹跳过这一年的备份"
    );
}

/// 「没有可比的那一份」与「有一份却读不动」是两件事，不许共用一个 `None`。
///
/// 后者意味着这一轮的异常体检没有比对对象 —— 而"本轮全部通过校验"那句照打，
/// 于是骤降真发生时，没人看得出体检根本没跑过。
#[test]
fn an_unreadable_baseline_is_told_apart_from_a_first_backup() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("baseline_probe");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("focusflow_2026_20260101_000000.db");
    {
        let conn = Connection::open(&good).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts(date_key INTEGER PRIMARY KEY, count INTEGER);
             INSERT INTO daily_counts VALUES (1, 5);",
        )
        .unwrap();
    }
    assert!(
        matches!(
            probe_backup_fingerprint(&good),
            BackupProbe::Read(BackupFingerprint { total: 5, days: 1 })
        ),
        "读得动时要交出体量"
    );
    assert!(
        matches!(
            probe_backup_fingerprint(&dir.join("focusflow_2019_20260101_000000.db")),
            BackupProbe::Absent
        ),
        "从来没有过这一份 = Absent（首轮备份本来就没得比，不该报警）"
    );
    // 有一份，但它不是个能读的库（被同步盘换成占位、写坏、被截断都是这个形态）
    let junk = dir.join("focusflow_2026_20260101_000001.db");
    std::fs::write(&junk, "这不是 sqlite 库".as_bytes()).unwrap();
    match probe_backup_fingerprint(&junk) {
        BackupProbe::Unreadable(reason) => {
            assert!(!reason.is_empty(), "要把读不动的原因带上: {reason}");
        }
        other => panic!("非库文件不许被折成「没有可比的那份」: {other:?}"),
    }
}

/// 备份异常体检的指纹必须与统计读取面同一口径：负计数行按 0 计，只有负数的行不算一天。
/// 否则基线 800+500-400 会被读成 900（低于 1000 的样本下限），下一份真掉到 600 时
/// 整轮体检静默关闭；丢掉负行还会制造假骤降。
#[test]
fn backup_fingerprint_clamps_negative_rows_to_the_reading_ruler() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("baseline_negative_rows");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let baseline = dir.join("focusflow_2026_20260102_000000.db");
    {
        let conn = Connection::open(&baseline).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts(date_key INTEGER PRIMARY KEY, count INTEGER);
             INSERT INTO daily_counts VALUES (1, 800), (2, 500), (3, -400), (4, 0);",
        )
        .unwrap();
    }
    match probe_backup_fingerprint(&baseline) {
        BackupProbe::Read(fp) => {
            assert_eq!(fp.total, 1300, "负行不能抵小体检基线总量");
            assert_eq!(fp.days, 2, "负数/零行不算有效统计日");
            assert!(
                is_suspicious_change(
                    fp,
                    BackupFingerprint {
                        total: 600,
                        days: 2
                    }
                ),
                "真实基线 1300 掉到 600 应触发可疑告警，不能因 900 < MIN_SAMPLE 静默"
            );
        }
        other => panic!("应读出体检指纹，实得 {other:?}"),
    }
}

/// 「备份目录问不出」与「这一组还没有备份」是两件事。
///
/// 旧写法 `read_dir(...).ok()?` 把两者折成同一个 `None`，而调用方拿 `None` 就按
/// "首轮备份"静默跳过异常体检 —— 骤降那道闸整轮不跑，日志照打"已备份 N 个数据库"。
/// 三条腿：目录读不动 ⇒ Err 带原因；目录能读而这一组是空的 ⇒ Ok(None)；放了备份 ⇒ Ok(Some)。
#[test]
fn an_unreadable_backup_dir_is_not_reported_as_having_no_backups() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("baseline_dir_unreadable");
    let dir = paths::backup_dir();
    let _ = std::fs::remove_dir(&dir);
    std::fs::write(&dir, b"junk").expect("把 backup 那个位置做成同名文件");

    let got = newest_backup_of_group("2026");
    let Err(e) = &got else {
        panic!("目录读不动时要交回 Err（问不出≠没有），实得 {got:?}");
    };
    assert!(e.contains("备份目录读不出来"), "要说清是哪一问没答上: {e}");

    // 对照腿：撤掉占位 ⇒ 目录读得动，只是这一组还没有备份
    std::fs::remove_file(&dir).expect("撤掉占位文件");
    assert_eq!(
        newest_backup_of_group("2026").expect("备份目录读得动"),
        None,
        "这一组确实还没有备份 = Ok(None)（首轮备份该安静）"
    );

    // 第三条腿：有了就要挑出那一份
    std::fs::create_dir_all(&dir).expect("重建备份目录");
    let one = dir.join("focusflow_2026_20260101_000000.db");
    std::fs::write(&one, b"x").expect("放一份备份");
    assert_eq!(
        newest_backup_of_group("2026")
            .expect("备份目录读得动")
            .as_deref(),
        Some(one.as_path()),
        "读得动就要交出最新那一份"
    );
}

/// 年度库组名是 `2026`，附属库 `focusflow_2026_notes` 的备份名也以 `focusflow_2026_`
/// 开头：旧实现只按前缀筛，会把更新的附属库备份当成年度库组 2026 的最新一份，让
/// 异常体检比错库、让 `year_db_needs_backup` 拿错指纹判断已备份。分组必须和轮转
/// 同一把尺子——去掉首尾后的整段库名严格相等。
#[test]
fn newest_backup_of_group_does_not_take_a_lookalike_aux_database() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("baseline_aux_lookalike");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let year = dir.join("focusflow_2026_20260101_000000.db");
    let notes = dir.join("focusflow_2026_notes_20260102_000000.db");
    std::fs::write(&year, b"x").unwrap();
    std::fs::write(&notes, b"y").unwrap();
    assert_eq!(
        newest_backup_of_group("2026")
            .expect("备份目录读得动")
            .as_deref(),
        Some(year.as_path()),
        "附属库 2026_notes 的备份不是年度库 2026 的备份"
    );
    assert_eq!(
        newest_backup_of_group("2026_notes")
            .expect("备份目录读得动")
            .as_deref(),
        Some(notes.as_path()),
        "反过来附属库自己那一组也要找得到它"
    );
}

/// 备份那一轮要把"体检没跑成"说出来，而首轮仍要安静。
///
/// 消费侧的腿：只改 `newest_backup_of_group` 的返回值不够 —— 调用方若把 Err 与 Ok(None)
/// 又汇成同一个 `None`，这一问照样白问。两条腿各钉一头。
#[test]
fn the_backup_round_says_when_the_anomaly_check_has_nothing_to_compare() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("baseline_says_so");
    let year = chrono::Local::now().year();
    {
        let path = paths::year_db_path(year);
        let conn = connection::open_rw(&path).expect("建当年库");
        connection::ensure_schema(&conn, year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 3)",
            [queries::day_key_of_date(chrono::Local::now().date_naive())],
        )
        .expect("插一行聚合");
        drop(conn);
    }
    queries::invalidate_years_cache();

    // ① 备份目录问不出 ⇒ 这一轮要比总量，就得承认它没有比对对象
    let dir = paths::backup_dir();
    let _ = std::fs::remove_dir(&dir);
    std::fs::write(&dir, b"junk").expect("把 backup 那个位置做成同名文件");
    let (_, logs) = crate::logger::capture_logs(|| backup_database(5));
    assert!(
        logs.iter().any(|l| l.contains("异常体检没有比对对象")),
        "目录问不出时要说出体检没跑，实得 {logs:?}"
    );

    // ② 对照腿：目录读得动、而这一组还没有备份 ⇒ 首轮本来就没得比，该安静
    std::fs::remove_file(&dir).expect("撤掉占位文件");
    std::fs::create_dir_all(&dir).expect("重建备份目录");
    let (_, logs2) = crate::logger::capture_logs(|| backup_database(5));
    assert!(
        !logs2.iter().any(|l| l.contains("异常体检没有比对对象")),
        "首轮备份不该喊「没有比对对象」，实得 {logs2:?}"
    );
}

/// 备份文件**被别的程序握着**时，体检要说"问不出"，不许当成"没有上一份"。
#[cfg(windows)]
#[test]
fn a_held_baseline_backup_is_not_told_as_absent() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("baseline_held");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).expect("建备份目录");
    let prev = dir.join("focusflow_2026_20260101_000000.db");
    std::fs::write(&prev, b"x").expect("写上一份备份");
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&prev)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&prev).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );
    match probe_backup_fingerprint(&prev) {
        BackupProbe::Unreadable(reason) => assert!(
            reason.contains("问不出这份备份在不在"),
            "要带上是哪一问没答上: {reason}"
        ),
        other => panic!("被握着的备份不许被折成「没有可比的那份」: {other:?}"),
    }
}

/// 「该删的备份删不掉」要交出原因 —— 在这台机器上它是常态而不是意外。
///
/// 上层拿它出声：坏备份站着会被下一轮当成"最新那一份"，旧名额也被它占着，
/// 而原先三处 `let _ =` 之后，日志说的"删除 N 份"与 `backup/` 里实际还剩几份
/// 是两件事。夹具用本文件已有的那条平台事实：一个只读的 SQLite 句柄就足以
/// 让 Windows 的删除返回 sharing violation。
#[test]
fn a_held_backup_reports_the_refusal_instead_of_vanishing_silently() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("remove_backup_stuck");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let p = paths::backup_dir().join("focusflow_2026_20260102_000000.db");
    {
        let w = Connection::open(&p).unwrap();
        w.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x);")
            .unwrap();
        w.execute("INSERT INTO t VALUES (1)", []).unwrap();
    }
    let hold = Connection::open_with_flags(
        &p,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("夹具：只读句柄要能开起来");
    let err =
        remove_backup(&p).expect_err("只读句柄握着时主文件删不动，这一格必须交出原因而不是吞掉");
    assert!(
        err.contains("focusflow_2026_20260102_000000.db"),
        "要说清是哪一份删不掉: {err}"
    );
    assert!(p.exists(), "删不动的那一份确实还站在原地（上层据此出声）");
    drop(hold);
    assert!(
        remove_backup(&p).is_ok(),
        "句柄放开之后该删得掉 —— 证明上面的失败原因是句柄，不是路径或权限"
    );
}

#[cfg(windows)]
#[test]
fn a_failed_sidecar_quarantine_restores_the_main_and_moved_sidecars() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("quarantine_sidecar_rollback");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let db = paths::backup_dir().join("focusflow_2026_20260102_000002.db");
    let wal = crate::data_location::with_suffix(&db, "-wal");
    let shm = crate::data_location::with_suffix(&db, "-shm");
    std::fs::write(&db, b"main").unwrap();
    std::fs::write(&wal, b"wal").unwrap();
    std::fs::write(&shm, b"shm").unwrap();
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&shm)
        .unwrap();
    assert!(quarantine_backup(&db).is_err());
    assert_eq!(std::fs::read(&db).unwrap(), b"main", "主库要回位");
    assert_eq!(std::fs::read(&wal).unwrap(), b"wal", "先搬的 WAL 要回位");
    assert_eq!(
        std::fs::read(&shm).unwrap(),
        b"shm",
        "搬不动的 SHM 要留在原位"
    );
    assert!(!db.with_extension("db.unverified").exists(), "不留半套留档");
    drop(holder);
}

#[cfg(windows)]
#[test]
fn a_failed_main_backup_delete_keeps_its_wal() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("remove_backup_keeps_wal");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let db = paths::backup_dir().join("focusflow_2026_20260102_000001.db");
    let wal = crate::data_location::with_suffix(&db, "-wal");
    std::fs::write(&db, b"main").unwrap();
    std::fs::write(&wal, b"uncheckpointed-tail").unwrap();
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&db)
        .unwrap();
    assert!(remove_backup(&db).is_err());
    assert_eq!(std::fs::read(&wal).unwrap(), b"uncheckpointed-tail");
    drop(holder);
    assert!(remove_backup(&db).is_ok());
    assert!(!wal.exists(), "主文件删成功后 sidecar 才可一起删");
}

/// 数据目录读不出来时，破坏性命令必须带着原因退回去，不能报"已清空 0 行"。
#[test]
fn destructive_commands_notice_an_unreadable_data_dir() {
    let _lock = crate::paths::test_app_dir_lock();
    let scratch = crate::paths::test_app_dir("enum_fail");
    // app_dir 指向一个**普通文件**：`<文件>/data` 既建不出来也读不了
    let file = scratch.path().join("not_a_dir");
    std::fs::write(&file, b"x").unwrap();
    crate::paths::set_app_dir(&file);

    let r = reset_all_data();
    assert!(
        r.dir_error.is_some(),
        "读不到目录不能被当成\"一个年份都没有\": {r:?}"
    );
    assert!(r.incomplete(), "这种情况必须让 CLI 退非 0");
    assert_eq!(r.deleted, 0);
    assert!(
        r.why_incomplete().contains("一套库都没碰"),
        "给人看的那句必须说清什么都没做: {}",
        r.why_incomplete()
    );
    assert!(cleanup_old_data(30).dir_error.is_some());
    assert!(vacuum_all().incomplete(), "压缩同理：没枚举到库就不算完成");

    // 反向腿：目录读得了、只是确实没有年度库 —— 那是真的无事可做，必须报成功，
    // 否则新装机每次 --reset 都会被误报成失败
    crate::paths::set_app_dir(scratch.path());
    let ok = reset_all_data();
    assert!(
        ok.dir_error.is_none() && !ok.incomplete(),
        "空目录不该被算成失败: {ok:?}"
    );
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 启动迁移的目录读失败也要出声：静默跳过下一次启动虽然会重试，但用户当时看到的
/// 是"旧数据没进统计"而日志一个字都没有。
#[test]
fn startup_migrations_say_why_they_skipped_an_unreadable_data_dir() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("migrate_dir_fail");
    let blocked = paths::data_dir();
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&blocked, b"not a directory").unwrap();

    let ((), logs) = crate::logger::capture_logs(|| {
        migrate_v2();
        migrate_all_year_device_keys();
    });
    let shown = logs.join("\n");
    assert!(
        shown.contains("旧数据迁移跳过") && shown.contains("数据目录读不出来"),
        "migrate_v2 静默跳过了: {shown}"
    );
    assert!(
        shown.contains("设备归组键迁移跳过"),
        "设备归组键迁移静默跳过了: {shown}"
    );
    assert!(
        shown.contains("下次启动再试"),
        "要说清这不是永久失败、下次会重试: {shown}"
    );
}

/// 设备键迁移只该处理真正能当年度库的文件：名字必须是 `focusflow_` + 四位数字 + `.db`
/// （并且年份在 `is_year_db_file` 认的区间里）。旧实现自己 `parse::<i32>()`，会把
/// `focusflow_5.db` / `focusflow_+2026.db` 这类无关 SQLite 文件当成年度库打开写入，
/// 顺手在别人库里建出一整套统计 schema。
#[test]
fn device_key_migration_skips_lookalike_year_db_names() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("device_key_lookalike");
    let dir = paths::data_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let lookalikes = ["focusflow_5.db", "focusflow_+2026.db", "focusflow_0000.db"];
    for name in lookalikes {
        let p = dir.join(name);
        std::fs::write(&p, b"").unwrap();
        assert!(
            !connection::table_exists_readonly(&p, "daily_counts"),
            "夹具前提：空文件里本来没有统计 schema"
        );
    }

    migrate_all_year_device_keys();

    for name in lookalikes {
        let p = dir.join(name);
        assert!(
            !connection::table_exists_readonly(&p, "daily_counts"),
            "{name} 不是年度库，却被设备键迁移打开并建了 schema"
        );
    }
}

/// 轮转分组按文件名第一段（年份/库名）：跨日期同组累加，
/// 超出保留数删除最旧的。回归：旧实现按第二段（日期）分组，
/// 每天自成一组导致轮转永远删不到旧备份，backup/ 无限增长。
#[test]
fn rotate_groups_by_database_not_by_date() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("rotate");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    let names = [
        "focusflow_2026_20260911_100000.db",
        "focusflow_2026_20260912_100000.db",
        "focusflow_2026_20260912_110000.db",
        "focusflow_accounting_20260911_100000.db",
        "focusflow_accounting_20260912_100000.db",
        "focusflow_accounting_20260912_110000.db",
    ];
    for name in names {
        std::fs::write(paths::backup_dir().join(name), b"x").unwrap();
    }

    rotate_backups(
        RetentionPolicy {
            recent: 2,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );

    let remaining: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(remaining.len(), 4, "两组各保留 2 个");
    // 关键回归：旧日期的必须被删（修复前按日期分组永不删除）
    assert!(
        !remaining.contains(&"focusflow_2026_20260911_100000.db".to_string()),
        "2026 组最旧备份应被删除"
    );
    assert!(
        !remaining.contains(&"focusflow_accounting_20260911_100000.db".to_string()),
        "accounting 组最旧备份应被删除"
    );
}

/// 组名带下划线的两个库不能被并成一组：`edge_history` 与 `edge_visits` 的第一段
/// 都是 `edge`，按第一段分组时四个文件共用一个"最近 N 份"名额，一个库的轮转
/// 会把另一个库仅存的那份恢复点删掉（本轮之前就是这样）。
#[test]
fn rotate_keeps_lookalike_prefixes_apart() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("rotate_prefix");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    let names = [
        "focusflow_edge_history_20260911_100000.db",
        "focusflow_edge_history_20260912_100000.db",
        "focusflow_edge_visits_20260911_100000.db",
        "focusflow_edge_visits_20260912_100000.db",
    ];
    for name in names {
        std::fs::write(paths::backup_dir().join(name), b"x").unwrap();
    }

    rotate_backups(
        RetentionPolicy {
            recent: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );

    let remaining: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(remaining.len(), 2, "两个库各留最近一份：{remaining:?}");
    for keep in [
        "focusflow_edge_history_20260912_100000.db",
        "focusflow_edge_visits_20260912_100000.db",
    ] {
        assert!(
            remaining.contains(&keep.to_string()),
            "{keep} 被另一个库的轮转删掉了：{remaining:?}"
        );
    }
}

/// 分组键的形状判据：末尾两段必须是时间戳，且组名里的下划线要原样保留。
#[test]
fn backup_group_keeps_the_whole_database_name() {
    assert_eq!(
        backup_group("2026_20260723_075125"),
        Some("2026".to_string())
    );
    assert_eq!(
        backup_group("edge_history_20260723_075125"),
        Some("edge_history".to_string())
    );
    assert_eq!(
        backup_group("edge_visits_20260723_075125123"),
        Some("edge_visits".to_string()),
        "毫秒位是时间戳的一部分，不是组名"
    );
    assert_eq!(
        backup_group("accounting_20260723_075125"),
        Some("accounting".to_string())
    );
    assert_eq!(
        backup_group("20260723_075125"),
        None,
        "没有组名就不参与轮转"
    );
    assert_eq!(
        backup_group("edge_history_20260723_notatime"),
        None,
        "认不出时间戳的旧文件不参与轮转，绝不认成别的组"
    );
}

/// mtime 打平时的次键：一轮备份要给多个库写文件、同一秒内还能跑两轮，而 FAT/同步盘的
/// 粒度是 2 秒 —— 那时「哪份最新」由目录读取顺序决定，`select_retained` 要求的
/// 「输入已按新→旧排序」契约当场失效，于是删掉的是最新那份恢复点、留下旧的。
/// 回归：`.db` 的两处排序只认 mtime，而 `alias_backups` 早就带了文件名次键。
#[test]
fn backup_order_ties_break_to_the_filename_stamp() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("rotate_tie");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    let same = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let newer = "focusflow_2026_20260911_100000.db";
    let older = "focusflow_2026_20260910_100000.db";
    // 先写新的、再写旧的：没有次键时稳定排序原样保留输入序 ⇒ 新的排到末尾被删
    for name in [newer, older] {
        let p = paths::backup_dir().join(name);
        std::fs::write(&p, b"x").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(same)
            .unwrap();
    }
    assert_eq!(
        file_mtime(&paths::backup_dir().join(newer)),
        file_mtime(&paths::backup_dir().join(older)),
        "夹具前提：两份备份的 mtime 必须真的打平，否则这条测的是另一件事"
    );

    let mut files = vec![
        paths::backup_dir().join(newer),
        paths::backup_dir().join(older),
    ];
    sort_backups_newest_first(&mut files);
    assert_eq!(
        files[0].file_name().unwrap().to_string_lossy(),
        newer,
        "mtime 打平时必须按文件名时间戳认最新"
    );

    let picked = newest_backup_of_group("2026")
        .expect("备份目录读得动")
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    assert_eq!(
        picked.as_deref(),
        Some(newer),
        "「这一组最新的一份」走同一把尺子，它决定历史库要不要重备份"
    );

    rotate_backups(
        RetentionPolicy {
            recent: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );
    let left: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        left,
        vec![newer.to_string()],
        "轮转必须删掉旧那份、留下新那份"
    );
}

/// 同步盘/复制/时钟校正会把旧备份的 mtime 改得比新备份晚。排序以文件名时间戳为准，
/// 否则 recent 名额被旧的占满，真正最新的恢复点会被轮转删掉、体检也拿旧文件当基线。
#[test]
fn backup_order_uses_the_filename_stamp_not_a_rewritten_mtime() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("rotate_mtime_rewritten");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    let names: Vec<String> = (1..=6)
        .map(|i| format!("focusflow_2026_2026090{i}_100000.db"))
        .collect();
    let newest = &names[5];
    // 最新那份的 mtime 故意最早；前五份旧的 mtime 都更晚。
    for (i, name) in names.iter().enumerate() {
        let p = paths::backup_dir().join(name);
        std::fs::write(&p, b"x").unwrap();
        let t = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(if i == 5 { 1_600_000_000 } else { 1_700_000_000 });
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
    assert!(
        file_mtime(&paths::backup_dir().join(newest))
            < file_mtime(&paths::backup_dir().join(&names[0])),
        "夹具前提：最新文件名那份的 mtime 反而更早"
    );

    let mut files: Vec<_> = names.iter().map(|n| paths::backup_dir().join(n)).collect();
    sort_backups_newest_first(&mut files);
    assert_eq!(
        files[0].file_name().unwrap().to_string_lossy(),
        newest.as_str(),
        "排序必须看文件名时间戳，不能看被改写的 mtime"
    );
    let picked = newest_backup_of_group("2026")
        .expect("备份目录读得动")
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    assert_eq!(picked.as_deref(), Some(newest.as_str()));

    rotate_backups(
        RetentionPolicy {
            recent: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );
    let left: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        left,
        vec![newest.clone()],
        "轮转不能因为旧备份被同步盘改了 mtime 就删掉最新的恢复点"
    );
}

/// 备份文件名里的日期必须与 [`backup_stamp`] 同源（从**尾部**取两段）。
/// JSON 快照（别名/归类/记账偏好）同样以文件名时间戳排新旧：同步盘改写旧快照的
/// mtime 后，轮转不能删掉真正最新的那份，`prev_snapshot` 也不能拿旧内容当基线。
#[test]
fn json_snapshot_order_uses_the_filename_stamp_not_a_rewritten_mtime() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("json_snapshot_mtime_rewritten");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let old = paths::backup_dir().join("focusflow_aliases_20261201_120000000.json");
    let new = paths::backup_dir().join("focusflow_aliases_20261202_120000000.json");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    // 旧那份的 mtime 故意比新那份晚（同步盘/复制/还原会这样）。
    for (p, secs) in [(&old, 1_700_000_000u64), (&new, 1_600_000_000u64)] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }
    assert!(
        matches!(
            prev_snapshot(b"old", "focusflow_aliases_"),
            PrevAlias::Changed
        ),
        "最新一份是 20261202，内容与旧份相同也必须是 Changed，不能拿旧份比出 Same"
    );
    let mut files = snapshot_files("focusflow_aliases_").unwrap();
    assert_eq!(files.pop().as_deref(), Some(new.as_path()));
    rotate_alias_backups(1, false);
    let left = snapshot_files("focusflow_aliases_").unwrap();
    assert_eq!(left, vec![new], "轮转必须留下文件名最新的那一份");
}

/// 认不出时间戳的 JSON 文件（手工改名、手工副本）既不能当自动快照的去重基线，
/// 也不能参与轮转：旧实现给它们 `None` 排在最前，多份之后第一个删的就是它们。
#[test]
fn json_rotation_never_deletes_files_without_a_snapshot_stamp() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("json_snapshot_manual_kept");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    // 只有手工副本时不能把它当成上一份自动快照：内容相同也必须继续留一份真快照。
    let manual = paths::backup_dir().join("focusflow_aliases_manual.json");
    std::fs::write(&manual, b"same").unwrap();
    assert!(
        matches!(
            prev_snapshot(b"same", "focusflow_aliases_"),
            PrevAlias::Absent
        ),
        "不能拿认不出时间戳的手工文件当自动去重基线"
    );
    std::fs::remove_file(&manual).unwrap();

    for (prefix, rotate) in [
        (
            "focusflow_aliases_",
            rotate_alias_backups as fn(usize, bool),
        ),
        (
            "focusflow_categories_",
            rotate_categories_backups as fn(usize, bool),
        ),
        (
            ACCOUNTING_PREFS_PREFIX,
            rotate_accounting_prefs_backups as fn(usize, bool),
        ),
    ] {
        let manual = paths::backup_dir().join(format!("{prefix}manual.json"));
        std::fs::write(&manual, b"manual").unwrap();
        for day in 1..=3 {
            let p = paths::backup_dir().join(format!("{prefix}2026010{day}_120000000.json"));
            std::fs::write(&p, format!("snapshot-{day}")).unwrap();
        }
        assert_eq!(
            snapshot_files(prefix).unwrap().len(),
            3,
            "{prefix}: 手工文件不该混进自动快照列表"
        );
        rotate(2, false);
        let names: Vec<String> = snapshot_files(prefix)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            names,
            vec![
                format!("{prefix}20260102_120000000.json"),
                format!("{prefix}20260103_120000000.json"),
            ],
            "{prefix}: 轮转后自动快照只剩最新两份"
        );
        assert_eq!(
            std::fs::read(&manual).unwrap(),
            b"manual",
            "{prefix}: 认不出时间戳的手工文件必须原样留着"
        );
    }
}

/// 一轮里只要有一个库没备份成功，同时间戳的其余库也不能被当作完整的恢复组：
/// 按整组恢复会把成功的库拉回旧时间点、失败那个留在新数据上。清单必须跳过这一组，
/// 但成功文件仍留在 backup/ 里，不删用户数据。
#[test]
fn a_round_with_a_failed_database_is_not_offered_for_whole_set_restore() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_partial_round_unlisted");
    let year = chrono::Local::now().year();
    let src = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&src).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 42)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();
    // 这一份附属库不是合法 SQLite：本轮它必然备份失败，而年度库照常成功。
    let broken = crate::paths::data_dir().join("focusflow_accounting.db");
    std::fs::write(&broken, b"not a database").unwrap();

    let out = backup_database(5);
    let BackupOutcome::Done { first, failed, .. } = &out else {
        panic!("年度库成功时整轮仍应返回 Done: {out:?}");
    };
    assert!(!failed.is_empty(), "前提：有一份库没备份成功: {failed:?}");
    let stamp = stamp_of_backup_file(first).expect("成功备份应能解出时间戳");
    let marker = paths::backup_dir().join(format!("{INCOMPLETE_BACKUP_PREFIX}{stamp}.txt"));
    assert!(
        marker.is_file(),
        "缺库的一轮必须留下不完整标记（否则恢复清单会把它当完整组）: {}",
        marker.display()
    );
    let body = std::fs::read_to_string(&marker).unwrap();
    assert!(
        body.contains("accounting") || body.contains("失败"),
        "标记里要写清这一轮为什么不能整组恢复: {body}"
    );
    let sets = list_backup_sets().expect("列恢复组");
    assert!(
        !sets.iter().any(|s| s.stamp == stamp),
        "不完整的一轮仍被列成可整组恢复: {sets:?}"
    );
    assert!(
        first.is_file(),
        "成功的那份库文件不能因为同组另一个失败就被删掉"
    );

    // 轮转把这一组库删光后，标记也应收走，不能永远堆在 backup/。
    std::fs::remove_file(first).unwrap();
    rotate_backups(
        RetentionPolicy {
            recent: 5,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );
    assert!(
        !marker.exists(),
        "对应备份库已不在，不完整标记应被轮转清掉: {}",
        marker.display()
    );
}

/// 回归：旧写法从头部数第 3 段，`focusflow_edge_history_*` 在那里拿到的是 "history"，
/// 解不开就静默改用 mtime —— 同一个函数里年份库按文件名归桶、多词组名按 mtime 归桶。
#[test]
fn backup_file_date_reads_the_stamp_from_the_tail() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("bdate");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();

    let p = paths::backup_dir().join("focusflow_edge_history_20260101_075125123.db");
    std::fs::write(&p, b"x").unwrap();
    // mtime 故意落在另一刻：文件名解得开时它必须完全不参与判断
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        )
        .unwrap();
    assert_eq!(
        backup_file_date(&p),
        NaiveDate::from_ymd_opt(2026, 1, 1),
        "多词组名的备份必须按文件名里的日期归桶，不许静默改用 mtime"
    );

    // 反向腿：单段组名（年份库）本来就对，确认这次没把它一起改坏
    let y = paths::backup_dir().join("focusflow_2026_20251231_075125123.db");
    std::fs::write(&y, b"x").unwrap();
    assert_eq!(
        backup_file_date(&y),
        NaiveDate::from_ymd_opt(2025, 12, 31),
        "年份库的日期不能被这次改动挪位"
    );
}

/// 设备字典清理：删除失败与「确实没有孤儿」必须是两种结局。
/// 回归：原先的 `.unwrap_or(0)` 把前者折成后者，本轮日期删除照常 COMMIT、
/// 照常打「已清理 N 年数据」，那些没人引用的登记永久留在库里且零日志。
#[test]
fn device_prune_separates_failure_from_nothing_to_delete() {
    // 失败腿：连 devices 表都没有 ⇒ 旧写法返回 0，和「没有孤儿」长得一模一样
    let broken = Connection::open_in_memory().unwrap();
    let err = prune_orphan_devices(&broken).expect_err("表解不开必须报 Err");
    assert!(err.contains("devices"), "错误里要看得见是哪张表: {err}");

    // 正向腿一：建好表、确实没有登记 ⇒ Ok(0)
    let good = Connection::open_in_memory().unwrap();
    connection::ensure_schema(&good, 2026).unwrap();
    assert_eq!(
        prune_orphan_devices(&good).unwrap(),
        0,
        "没有孤儿时是 Ok(0)，不是 Err"
    );

    // 正向腿二：有一条没人引用的登记 ⇒ 真删掉（防止这条修成永远不动手）
    good.execute(
        "INSERT INTO devices (id, device_key, name, kind) VALUES (77, 'HID#k', '自动名', 'mouse')",
        [],
    )
    .unwrap();
    assert_eq!(prune_orphan_devices(&good).unwrap(), 1, "孤儿登记必须删掉");
    assert_eq!(
        good.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0,
        "删完必须真的没有残留"
    );
}

/// 「比不了上一份」必须与「没有上一份」分开说：结论照旧保守，但要多留一份的原因得留痕。
///
/// 旧写法两处折成"没有上一份"：`read_dir` 失败折成空表、`read(newest)` 失败折成
/// "内容不同"，两处都静默走到"再写一份"。真实触发面是本仓支持的那几种 ——
/// 数据目录放在同步盘里（占位文件读不动）、杀软临时锁住 `backup/`。症状正是这个
/// 函数自己的注释禁止的事：`backup/` 堆一串逐字节相同的 json，而日志里查不出是哪几轮比不了。
#[test]
fn an_unreadable_previous_snapshot_says_why_it_wrote_another_one() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_snap_unreadable");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    crate::device_alias::invalidate_cache();

    crate::device_alias::set("HID#VID_24AE&PID_1464&MI_00", "新鼠标").unwrap();
    backup_alias_snapshot("20260928_100000000");
    assert_eq!(
        snapshot_files("focusflow_aliases_").unwrap().len(),
        1,
        "第一次改名该留一份"
    );

    // 把"最新那一份"变成一个同名目录：列表照样认得出它（过滤器只看文件名），
    // 而 read() 必然失败 —— 正是"看得见、读不动"那种状态。文件名比已有那份大，
    // mtime 打平时按名字排它就在末尾，无需再改时间戳。
    let fake = paths::backup_dir().join("focusflow_aliases_20260928_100000001.json");
    std::fs::create_dir_all(&fake).unwrap();
    let bytes = std::fs::read(crate::device_alias::file_path()).unwrap();
    assert!(
        matches!(
            prev_snapshot(&bytes, "focusflow_aliases_"),
            PrevAlias::Unreadable(_)
        ),
        "上一份读不出来时不该折成 Absent / Changed"
    );

    let ((), logs) = crate::logger::capture_logs(|| backup_alias_snapshot("20260928_100000002"));
    assert!(
        logs.iter().any(|l| l.contains("上一份快照读不出来")),
        "比不了上一份时必须说明为什么多留一份: {logs:?}"
    );
    assert!(
        paths::backup_dir()
            .join("focusflow_aliases_20260928_100000002.json")
            .is_file(),
        "结论仍是保守：宁可多留一份，也不丢掉这次改名"
    );
    crate::device_alias::invalidate_cache();
}

/// 备份目录整个读不出来时，两处轮转都不许静默"什么都没删"。
///
/// `backup` 是个普通文件（用户手建、或同步盘放了一个同名占位）时 `read_dir` 必然失败，
/// 于是分组表是空的、别名表也是空的 —— 两份函数都"正常返回"，症状却是 `backup/` 里的
/// 旧备份永远删不掉。"目录无限增长"这个病状本仓归因过一次（分组键取错段），
/// 这条钉的是同症状的另一半成因。
#[test]
fn a_backup_dir_that_cannot_be_listed_says_it_skipped_the_rotation() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_snap_blocked");
    // 先落一个普通文件，再让 `backup_dir()` 去撞它：它内部的 create_dir_all 失败是
    // `.ok()` 吞掉的，所以拿到的仍是这个路径，而 read_dir 会对它报错。
    let blocked = paths::data_home().join("backup");
    std::fs::write(&blocked, b"not a directory").unwrap();
    // 别的用例留下的后台线程可能在这几行之间惰性解析/改写全局 app_dir（实测本
    // 用例整套跑时偶发 `backup_dir` 变成 crates/core）—— 调用前重新钉住，
    // 别把"全局路径漂了"记成"轮转没出声"。
    let pin = |p: &std::path::Path| {
        crate::paths::set_app_dir(p);
        crate::paths::force_data_home(p);
    };

    let ((), logs) = crate::logger::capture_logs(|| {
        pin(_tmp.path());
        rotate_alias_backups(1, false)
    });
    assert!(
        logs.iter().any(|l| l.contains("别名快照轮转跳过")),
        "列表读不出来时要说清这一轮一份都没删: {logs:?}（实际 backup_dir={:?}，阻塞位置在 {:?}）",
        paths::backup_dir(),
        blocked
    );
    let ((), logs) = crate::logger::capture_logs(|| {
        pin(_tmp.path());
        rotate_backups(
            RetentionPolicy {
                recent: 1,
                daily: 1,
                weekly: 1,
                monthly: 1,
            },
            false,
            None,
        )
    });
    assert!(
        logs.iter().any(|l| l.contains("备份轮转跳过")),
        "年度库那套轮转同一条判据，不能只修别名半边: {logs:?}"
    );
    assert!(
        matches!(
            prev_snapshot(b"x", "focusflow_aliases_"),
            PrevAlias::Unreadable(_)
        ),
        "快照比对也要把'列表读不出来'从'一份都没有'里分出去"
    );
}

/// 别名快照：**只在内容真的变了时**留一份，并按 keep 轮转、冻结时一份不删。
///
/// 钉住两件事 —— 备份每次退出都跑而改名是低频动作，按轮次无脑复制会让 backup/
/// 里堆一串逐字节相同的 json；反过来"变了却没留"就等于没有任何自动副本。
#[test]
fn alias_snapshot_only_when_content_changed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_snap");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    crate::device_alias::invalidate_cache();

    crate::device_alias::set("HID#VID_24AE&PID_1464&MI_00", "新鼠标").unwrap();
    backup_alias_snapshot("20260928_100000000");
    backup_alias_snapshot("20260928_100001000");
    assert_eq!(
        snapshot_files("focusflow_aliases_").unwrap().len(),
        1,
        "内容没变不该再留一份（改名是低频动作，备份每次退出都跑）"
    );

    crate::device_alias::set("HID#VID_24AE&PID_1464&MI_01", "旧键盘").unwrap();
    backup_alias_snapshot("20260928_100002000");
    assert_eq!(
        snapshot_files("focusflow_aliases_").unwrap().len(),
        2,
        "改过名就该多一份"
    );

    // 冻结轮转（异常体检）时不得删任何东西，与 .db 同口径
    rotate_alias_backups(1, true);
    assert_eq!(
        snapshot_files("focusflow_aliases_").unwrap().len(),
        2,
        "冻结时一份都不许删"
    );

    rotate_alias_backups(1, false);
    let left = snapshot_files("focusflow_aliases_").unwrap();
    assert_eq!(left.len(), 1);
    assert!(
        left[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("100002000"),
        "留下的一定是最新那份: {:?}",
        left[0]
    );
    crate::device_alias::invalidate_cache();
}

/// 应用归类快照与别名同一条纪律：内容变了才留，冻结时一份不删，轮转只留最近 N 份。
#[test]
fn category_snapshot_only_when_content_changed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("cat_snap");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let count = || {
        std::fs::read_dir(paths::backup_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("focusflow_categories_")
            })
            .count()
    };

    // 没有归类文件：不留、也不报错（从没归过类的人不该每次备份多一个空 json）。
    backup_categories_snapshot("20261213_095900000");
    assert_eq!(count(), 0, "文件不存在时不许留快照");

    use crate::app_categories::{set, Category};
    set("code.exe", Category::Productive).unwrap();
    backup_categories_snapshot("20261213_100000000");
    backup_categories_snapshot("20261213_100001000");
    assert_eq!(count(), 1, "内容没变不该再留一份");

    set("chrome.exe", Category::Distracting).unwrap();
    backup_categories_snapshot("20261213_100002000");
    assert_eq!(count(), 2, "改过归类就该多一份");

    rotate_categories_backups(1, true);
    assert_eq!(count(), 2, "冻结时一份都不许删");
    rotate_categories_backups(1, false);
    assert_eq!(count(), 1, "轮转只留最近一份");
}

/// R-04：记账偏好也进备份包（`backup/focusflow_accounting_prefs_*.json`）。
///
/// 回归形状：偏好从 `data/plugins/state/accounting_plugin/state.json` 搬到了数据目录根上，
/// 原先那条「插件状态整目录逐文件快照」因此再也扫不到它 —— 迁移之后旧文件不再更新，
/// 备份里只剩迁移前的旧值，而模板、预算、上次分类在库外**没有第二份**。
#[test]
fn accounting_prefs_snapshot_only_when_content_changed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_prefs_snap");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let prefs = crate::accounting::prefs::path();
    let count = || snapshot_files(ACCOUNTING_PREFS_PREFIX).unwrap().len();

    // 没用过记账（文件不存在）：不留、也不报缺口。
    let mut failed: Vec<String> = Vec::new();
    let mut backed: Vec<std::path::PathBuf> = Vec::new();
    let note = backup_accounting_prefs_snapshot("20261214_100000000", &mut failed, &mut backed);
    assert!(note.is_none(), "新用户不该有一句缺口: {note:?}");
    assert!(failed.is_empty() && backed.is_empty());
    assert_eq!(count(), 0, "文件不存在时不许留快照");

    // 有文件：逐字节进包，内容没变不重复留。
    let first = r#"{"version":1,"last_type":"支出","last_cat":"餐饮","last_sub":"午餐","last_store":"","templates":[],"budget":{"total":3000,"cats":{}}}"#;
    std::fs::write(&prefs, first).unwrap();
    let note = backup_accounting_prefs_snapshot("20261214_100001000", &mut failed, &mut backed);
    assert!(note.is_none(), "正常文件不该报缺口: {note:?}");
    assert_eq!(count(), 1, "有偏好文件就该留一份快照");
    assert_eq!(
        std::fs::read(snapshot_files(ACCOUNTING_PREFS_PREFIX).unwrap()[0].as_path()).unwrap(),
        std::fs::read(&prefs).unwrap(),
        "快照要与源文件逐字节一致（模板/预算都在里面）"
    );
    assert!(failed.is_empty(), "这一轮不该有失败: {failed:?}");

    backup_accounting_prefs_snapshot("20261214_100002000", &mut failed, &mut backed);
    assert_eq!(count(), 1, "内容没变不该再留一份");
    std::fs::write(&prefs, first.replace("3000", "5000")).unwrap();
    backup_accounting_prefs_snapshot("20261214_100003000", &mut failed, &mut backed);
    assert_eq!(count(), 2, "改过预算就该多一份");

    rotate_accounting_prefs_backups(1, true);
    assert_eq!(count(), 2, "异常体检冻结时一份都不许删");
    rotate_accounting_prefs_backups(1, false);
    assert_eq!(count(), 1, "轮转只留最近一份");
    assert!(
        snapshot_files(ACCOUNTING_PREFS_PREFIX).unwrap()[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("100003000"),
        "留下的必须是最新那份"
    );

    // 坏内容（不是合法 JSON）：照样留档（那些字节就是现场），但必须交一句缺口。
    std::fs::write(&prefs, "{oops").unwrap();
    let mut failed: Vec<String> = Vec::new();
    let mut backed: Vec<std::path::PathBuf> = Vec::new();
    let note = backup_accounting_prefs_snapshot("20261214_100004000", &mut failed, &mut backed)
        .expect("坏文件要有一句缺口，不能静默");
    assert!(note.contains("不是合法 JSON"), "{note}");
    assert!(
        failed.is_empty(),
        "字节已经原样进包了，这不是「没备份出去」: {failed:?}"
    );
    assert!(count() >= 1, "坏的那份也要留档");
}

/// 读不出来的偏好文件要并进 `failed`：回执不许念「完成」而这一份根本没进包。
#[test]
fn an_unreadable_prefs_file_makes_the_backup_incomplete() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_prefs_snap_fail");
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    // 用同名目录占住落点：`read` 必然失败，且不是 NotFound（那才是「新用户」）。
    std::fs::create_dir_all(crate::accounting::prefs::path()).unwrap();

    let mut failed: Vec<String> = Vec::new();
    let mut backed: Vec<std::path::PathBuf> = Vec::new();
    let note = backup_accounting_prefs_snapshot("20261214_100000000", &mut failed, &mut backed);
    assert!(note.is_some(), "读不出来要给一句缺口");
    assert_eq!(
        failed.len(),
        1,
        "这一份没进包，回执必须说得出来: {failed:?}"
    );
    assert!(
        failed[0].contains("accounting_prefs"),
        "失败项要点名是哪一份: {failed:?}"
    );
    assert_eq!(snapshot_files(ACCOUNTING_PREFS_PREFIX).unwrap().len(), 0);
}

/// 接线腿：真跑一轮备份也要带上记账偏好（上面两条只测单步）。
#[test]
fn a_backup_round_takes_the_accounting_prefs_along() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_prefs_wired");
    std::fs::write(
        crate::accounting::prefs::path(),
        r#"{"version":1,"last_cat":"餐饮","templates":[],"budget":{"total":3000,"cats":{}}}"#,
    )
    .unwrap();

    // 这一轮没有任何库（NothingToDo 也不影响快照：与别名/归类同一条纪律）。
    let _ = backup_database(5);
    let snaps = snapshot_files(ACCOUNTING_PREFS_PREFIX).unwrap();
    assert_eq!(snaps.len(), 1, "备份这一轮没把记账偏好带上: {snaps:?}");
    let body = std::fs::read_to_string(&snaps[0]).unwrap();
    assert!(body.contains("餐饮"), "快照内容就是偏好文件本身: {body}");
}

/// 从没改过名（别名文件不存在）：这一步整个跳过，不留文件也不许把备份判成失败。
#[test]
fn missing_alias_file_leaves_no_snapshot() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_absent");
    crate::device_alias::invalidate_cache();
    assert!(!crate::device_alias::file_path().exists());

    let out = backup_database(5);
    assert!(matches!(out, BackupOutcome::NothingToDo), "{out:?}");
    assert_eq!(
        snapshot_files("focusflow_aliases_").unwrap().len(),
        0,
        "没有别名文件就不该凭空造一份"
    );
}

/// 有别名、一套库都没有：快照照留，而备份结论仍是「无事可做」。
///
/// 两头都要钉住 —— 别名不能因为"这轮没备份库"就被跳过（那正是它唯一没有副本的
/// 场景），也不能反过来挤占库的名额、把 NothingToDo 撑成 Done（设置页的
/// 「备份数量」只数 `.db`，两码事）。
#[test]
fn alias_snapshot_lands_even_with_no_databases() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_no_db");
    crate::device_alias::invalidate_cache();
    crate::device_alias::set("HID#VID_1234&PID_5678", "手柄").unwrap();

    let out = backup_database(5);
    assert!(
        matches!(out, BackupOutcome::NothingToDo),
        "别名不该改变库的备份结论: {out:?}"
    );
    let snaps = snapshot_files("focusflow_aliases_").unwrap();
    assert_eq!(snaps.len(), 1);
    let body = std::fs::read_to_string(&snaps[0]).unwrap();
    assert!(body.contains("手柄"), "快照内容就是别名表本身: {body}");
    // 库的分组查找不能把 json 认成备份
    assert!(
        newest_backup_of_group("aliases")
            .expect("备份目录读得动")
            .is_none(),
        "别名快照不是库的备份，也不该被当成「问不出」"
    );
    crate::device_alias::invalidate_cache();
}

/// 一份备份必须含"刚记下、还没落库的那一批"。
///
/// 病状不是报错而是**账本少一截**：写线程按 ≤10 秒攒批，用户点下「立即备份」多半就在
/// 刚用过键盘之后；拷贝前不 flush 的那一份缺最近几秒，而屏上说的是「备份完成：5 份」。
/// `flush_confirmed` 的注释写着"备份前的调用方必须走这一条"，可备份走的是 core 的自由
/// 函数，四个调用方（设置页那颗、CLI 的 `--backup`、定时线程、破坏性操作前的快照）
/// 都拿不到 writer ⇒ 谁都没执行过。所以 flush 挪进 `backup_database` 自己身上。
///
/// 夹具刻意用**一小时**的批间隔：那一批只能靠备份前这一次 flush 出去，不会自己到点落库
/// （否则改前也绿）。读数打开的是**拷出来的那个年度库文件**，不是活库。
#[test]
fn a_backup_covers_the_increment_that_is_still_in_memory() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_covers_pending");
    queries::invalidate_years_cache();

    let w = crate::db::writer::DbWriter::start(std::time::Duration::from_secs(3600))
        .expect("测试里写线程必须起得来");
    // core 那道闸读的就是这一份全局注册（`writer::flush_for_backup`）
    crate::db::writer::register_panic_recovery(std::sync::Arc::clone(&w));

    let now = chrono::Local::now().timestamp();
    w.record("第一批", now);
    // 先把年度库建出来：一件东西都没有的那一轮走的是 NothingToDo，红不到这条腿上
    w.flush(true);
    w.record("第二批", now);

    backup_database(5);
    let year_tag = format!("focusflow_{}", chrono::Local::now().format("%Y"));
    let entries: Vec<std::path::PathBuf> = std::fs::read_dir(paths::backup_dir())
        .expect("备份目录该在")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    // 要的是**拷出来的那一份年度库**（`first_path()` 可能是附属库，那一份里没有按键表）
    let dst = entries
        .iter()
        .find(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with(&year_tag) && n.ends_with(".db")
                })
                .unwrap_or(false)
        })
        .unwrap_or_else(|| panic!("这一轮应产出 {year_tag}_*.db 这一份；backup/={entries:?}"));

    let landed: Vec<String> = connection::open_ro(dst.as_path())
        .expect("备份文件要打得开")
        .prepare("SELECT DISTINCT key_name FROM key_counts")
        .expect("拷出来的文件里有这张表")
        .query_map([], |r| r.get::<_, String>(0))
        .expect("读得动")
        .filter_map(|s| s.ok())
        .collect();
    w.stop_and_wait();

    assert!(
        landed.contains(&"第一批".to_string()),
        "已落库那批必须在: {landed:?}"
    );
    assert!(
        landed.contains(&"第二批".to_string()),
        "刚记下、还在内存里的第二批也要进这份拷贝（备份前没 flush 就红在这条）: {landed:?}"
    );
}

/// 备份必须是**单个自包含文件**：不留 `-wal`/`-shm`，且能被只读打开。
///
/// 回归：在线备份 API 会把源库的 WAL 头一起复制过来，于是每次备份都在旁边留下
/// `-wal`(0B)/`-shm`(32KB)；轮转只认 `.db`，sidecar 永久堆积（实测 66 个/1MB）。
#[test]
fn backup_is_self_contained_and_leaves_no_junk() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_self");

    // 源库走 WAL 模式（与运行时一致），确保覆盖「WAL 头被复制」这条路径
    let year = chrono::Local::now().year();
    let src = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&src).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (1, 42)",
            [],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    let dst = backup_database(5).first_path().expect("应产出备份");
    let entries: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        entries.iter().all(|n| n.ends_with(".db")),
        "备份目录不应残留 -wal/-shm: {entries:?}"
    );
    assert!(dst.exists());

    // 只读打开（模拟校验/只读介质）：必须是 rollback 模式且数据完整
    let conn = Connection::open_with_flags(
        &dst,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("备份应能被只读打开");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete", "备份应收尾为 rollback journal");
    let check: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let count: i64 = conn
        .query_row("SELECT count FROM daily_counts WHERE date_key=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 42, "备份内容应完整");
    drop(conn);
}

/// 主库那一格**问不出**（被别的程序挡着读）时，清扫不许把它的 sidecar 当孤儿删掉。
///
/// 备份目录**本身**列不出来时必须出声：那与"扫过了、没有残留"交回同一个 0，而唯一的
/// 读者只在 >0 时出声 ⇒ 孤儿 sidecar 一年年堆着，屏上与日志一个字都没有。
#[test]
fn an_unreadable_backup_dir_says_it_never_started() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("sweep_dir_unreadable");
    let dir = paths::backup_dir();
    // 对照带①：目录在、里面没残留 ⇒ 问得出、答案是零，一行都不该喊
    std::fs::create_dir_all(&dir).expect("先建出备份目录");
    let (n0, logs0) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(n0, 0);
    assert!(
        !logs0.iter().any(|l| l.contains("备份清扫没开始")),
        "目录扫得动就不该说没开始，实得 {logs0:?}"
    );
    // 同一个位置被一个普通文件占住（同步盘/手工挪动是真会发生的形状）⇒ read_dir 失败，
    // 而且失败种类不是"目录还不存在"
    std::fs::remove_dir_all(&dir).expect("腾出位置");
    std::fs::write(&dir, "这不是目录").expect("占住备份目录的位置");
    let (n, logs) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(n, 0, "列不出来时一个残留都不许删");
    assert!(
        logs.iter().any(|l| l.contains("备份清扫没开始")),
        "「根本没开始扫」要留下一行，实得 {logs:?}"
    );
    // 对照带②：路径上谁都没有（首次备份之前）是正常态，同样不许喊
    std::fs::remove_file(&dir).expect("撤掉占位");
    let (n2, logs2) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(n2, 0);
    assert!(
        !logs2.iter().any(|l| l.contains("备份清扫没开始")),
        "目录还没建出来不算失败，实得 {logs2:?}"
    );
}

/// 旧写法 `dir.join(base).exists()` 在这种场合回 `false` ⇒ `!db_exists` 短路掉
/// `wal_can_be_dropped` ⇒ 那份**非空** `-wal` 被删：只写在 WAL 里的几笔从这份备份里永久
/// 消失，而源库指纹已经盖上，那一年之后的备份都会被跳过。三档各留一条腿：问不出 /
/// 确认在 / 确认没有 —— 第三条腿是防修法做成"永远不删"。
#[cfg(windows)]
#[test]
fn an_unanswerable_main_file_does_not_orphan_its_sidecars() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_sweep_unreadable");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).expect("建备份目录");
    let db = dir.join("focusflow_2026_20260910_100000.db");
    let wal = crate::data_location::with_suffix(&db, "-wal");
    std::fs::write(&db, b"x").expect("写主库");
    std::fs::write(&wal, b"data").expect("写非空 WAL");

    // ① 问不出：占位句柄放行 0 号共享 ⇒ 连读都挡 ⇒ 这一档不等于「没有主库」
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&db)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&db).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );
    let (removed, logs) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(removed, 0, "问不出主库在不在时一个 sidecar 都不许删");
    assert!(wal.exists(), "非空 WAL 绝不能被当成孤儿删掉");
    assert!(
        logs.iter().any(|l| l.contains("问不出主库在不在")),
        "跳过要留下一行，实得 {logs:?}"
    );

    // ② 确认在（撤掉占用）：同一份非空 WAL 仍保留，但不该再喊「问不出」
    drop(_holder);
    let (r2, logs2) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(r2, 0, "主库在、WAL 非空 ⇒ 照样保留");
    assert!(wal.exists(), "主库确认还在时 WAL 更不该消失");
    assert!(
        !logs2.iter().any(|l| l.contains("问不出主库在不在")),
        "问得出来就不该说问不出，实得 {logs2:?}"
    );

    // ③ 确认没有：孤儿 sidecar 照旧要被清掉
    std::fs::remove_file(&db).expect("撤掉主库文件");
    let (r3, logs3) = crate::logger::capture_logs(sweep_stale_sidecars);
    assert_eq!(r3, 1, "主库确认不在时非空 WAL 才是孤儿，该被清掉");
    assert!(!wal.exists(), "孤儿 WAL 应已删除");
    assert!(
        !logs3.iter().any(|l| l.contains("问不出主库在不在")),
        "确认没有不等于问不出，实得 {logs3:?}"
    );
}

/// 轮转删除旧备份时要连 sidecar 一起删；遗留的 sidecar 垃圾也要被清理
/// （包含保留下来的备份自己挂着的两个）。
#[test]
fn rotation_and_sweep_clean_sidecars() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("backup_junk");

    // 3 个年度备份（各带 sidecar）+ 2 个孤儿 sidecar（对应 .db 早已不在）
    for name in [
        "focusflow_2026_20260901_100000.db",
        "focusflow_2026_20260902_100000.db",
        "focusflow_2026_20260903_100000.db",
    ] {
        std::fs::write(paths::backup_dir().join(name), b"x").unwrap();
        std::fs::write(paths::backup_dir().join(format!("{name}-wal")), b"").unwrap();
        std::fs::write(paths::backup_dir().join(format!("{name}-shm")), b"junk").unwrap();
    }
    std::fs::write(
        paths::backup_dir().join("focusflow_2026_20260904_100000.db-wal"),
        b"",
    )
    .unwrap();
    std::fs::write(
        paths::backup_dir().join("focusflow_accounting_20260905_100000.db-shm"),
        b"junk",
    )
    .unwrap();
    std::fs::write(
        paths::backup_dir().join("focusflow_accounting_20260905_100000.db-wal"),
        b"junk",
    )
    .unwrap();
    // 非空 WAL：里面可能有没并回主库的数据，必须保留
    std::fs::write(
        paths::backup_dir().join("focusflow_2026_20260906_100000.db"),
        b"x",
    )
    .unwrap();
    std::fs::write(
        paths::backup_dir().join("focusflow_2026_20260906_100000.db-wal"),
        b"data",
    )
    .unwrap();

    let swept = sweep_stale_sidecars();
    assert_eq!(
        swept, 9,
        "9 个可安全删除（空 WAL / 主库已不存在的孤儿；非空 WAL 保留）"
    );
    assert!(
        paths::backup_dir()
            .join("focusflow_2026_20260906_100000.db-wal")
            .exists(),
        "非空 WAL 绝不能删（可能含未合并数据）"
    );

    // 轮转只保留 1 个（每组，仅近端）：被删备份的 sidecar 必须一起消失
    rotate_backups(
        RetentionPolicy {
            recent: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        },
        false,
        None,
    );
    let left: Vec<String> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(left.len(), 2, "1 个 .db + 1 个非空 WAL，实际: {left:?}");
    assert!(
        !left.iter().any(|n| n.ends_with("-shm")),
        "空 WAL 的 sidecar 不该残留: {left:?}"
    );
}

/// R-05：旧 config 里的 `[plugins] disabled` 不再让内置库退出备份。
///
/// 回归形状：升级上来的 config.ini 留着 `[plugins] disabled=accounting_plugin,...`，
/// 页面已经无法把被旧配置"停用"的内置库重新启用，而库仍照常写入 ⇒ 备份循环照旧读
/// 这个键，`focusflow_accounting.db` 就永久不进包 —— 直到要恢复那天才发现包里没有它。
///
/// 两头都钉：候选清单只认盘上的库（签名里没有 config，旧键没有机会参与），
/// 以及真跑一轮备份时四个内置库各留一份。
#[test]
fn legacy_disabled_plugin_keys_no_longer_skip_builtin_backups() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("aux_no_skip");
    // 旧配置照原样留在程序目录：它现在只被"容忍"，不再参与备份判断。
    std::fs::write(
        _tmp.path().join("config.ini"),
        "[plugins]\ndisabled = accounting_plugin,pomodoro_plugin,scheduler_plugin,edge_history_plugin\n\
         [database]\nbackup_disabled_plugins = false\n",
    )
    .unwrap();
    std::fs::create_dir_all(paths::backup_dir()).unwrap();
    let data = crate::paths::data_dir();
    let mut names = Vec::new();
    for name in ["accounting", "pomodoro", "scheduler", "edge_history"] {
        // 真的 SQLite 库：`backup_db_file` 走在线备份 API 并做 quick_check，
        // 拿几个字节冒充 .db 只会在另一条腿上红。
        let conn = rusqlite::Connection::open(data.join(format!("focusflow_{name}.db"))).unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(conn);
        names.push(name.to_string());
    }
    // 候选清单按库名稳定排序（轮转与日志都要能对拍）—— 期望值也要按同一把尺子排。
    names.sort();

    let (aux_paths, listing_gap) = auxiliary_db_paths();
    assert!(
        listing_gap.is_none(),
        "目录读得全时不该报条目缺读: {listing_gap:?}"
    );
    assert_eq!(
        aux_paths.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        names,
        "旧 disabled 键不许再让任何一个内置库从候选清单里消失"
    );

    let out = backup_database(5);
    assert!(
        matches!(out, BackupOutcome::Done { .. }),
        "这一轮该有备份产出: {out:?}"
    );
    for name in ["accounting", "pomodoro", "scheduler", "edge_history"] {
        let prefix = format!("focusflow_{name}_");
        let found = std::fs::read_dir(paths::backup_dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(&prefix) && n.ends_with(".db"))
            .count();
        assert_eq!(
            found, 1,
            "{name} 的库没进备份（旧 disabled 键不该再跳过它）"
        );
    }

    // 备份回执里也不该出现"没成"：被跳过与没做成本来就是两件事，这里是前者不许再发生。
    if let BackupOutcome::Done { failed, .. } = &out {
        assert!(failed.is_empty(), "这一轮不该有失败: {failed:?}");
    }
}

/// 附属库靠**发现**而不是靠清单：新出现的库不用改代码就会进备份，年度库不会被重复收。
///
/// 为什么值得单独钉：四行硬编码的病状不是"备份少一份"那么轻 —— 它红在任何地方都没有，
/// 只有到要恢复的那一天才发现那一份从来没进过包。两条臂各挡一边：
/// 臂一钉"该收的都收到"（含一个谁都没在代码里写过的名字），
/// 臂二钉"不该收的别收"（年度库走的是另一条流程，收两次会把轮转分组搞乱）。
#[test]
fn auxiliary_databases_are_discovered_not_listed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("aux_discovery");
    let data = crate::paths::data_dir();
    for name in [
        "focusflow_accounting.db",   // 随包那批（改名前也照样是这个名字）
        "focusflow_newtool.db",      // 谁都没在代码里列过的新插件库
        "focusflow_edge_history.db", // 名字里带下划线的
        "focusflow_2026.db",         // 年度库 ⇒ 不算附属库
        "focusflow_.db",             // 空名字 ⇒ 拼不出可解的备份名
        "focusflow_a-b.db",          // 形状不对
        "device_aliases.json",       // 别名表另有一条快照流程
        "focusflow_notes.txt",       // 不是 .db
    ] {
        std::fs::write(data.join(name), b"x").unwrap();
    }
    let (aux_paths, listing_gap) = auxiliary_db_paths();
    assert!(
        listing_gap.is_none(),
        "目录读得全时不该报条目缺读: {listing_gap:?}"
    );
    let found: Vec<String> = aux_paths.into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        found,
        vec![
            "accounting".to_string(),
            "edge_history".to_string(),
            "newtool".to_string()
        ],
        "发现出来的附属库清单不对（年度库与怪名字都不该在里面）: {found:?}"
    );
    // 顺序稳定（按名字），备份轮转与日志都要能对拍
    assert!(
        found.windows(2).all(|w| w[0] < w[1]),
        "顺序不稳 ⇒ 同一份盘两次跑能给出两份清单: {found:?}"
    );

    // R-05 之后不再有「按停用跳过」这一层：候选清单只认盘上的库，认不出主人也照常备份。
    // 这里只钉住清单代数（数量与顺序），跳过规则的缺席由
    // `legacy_disabled_plugin_keys_no_longer_skip_builtin_backups` 那一条端到端用例负责。
    assert_eq!(found.len(), 3, "三个库都该在清单里: {found:?}");
}

/// 随包的五个附属库名字仍然对得上内置页面的 id（改名要在这里红，别静默退化）。
///
/// P5 之前这一针对的是盘上的 `.lua` 文件名；插件运行时拆掉之后，附属库的主人就是
/// 内置页面，所以改对 `panels::Registry::builtin()` 的 id 清单。
#[test]
fn aux_db_stems_match_builtin_pages() {
    let registry = crate::panels::Registry::builtin();
    for name in [
        "accounting",
        "pomodoro",
        "scheduler",
        "edge_history",
        "hanzi",
    ] {
        assert!(
            registry.has(name),
            "附属库 {name} 对应的内置页面不存在（停用跳过那一条会认不出）"
        );
        // R-05 之后不再有「停用即跳过」这条反向腿：内置库一律进备份，
        // 所以这一针只要求 id 与库名继续对得上（改名的症状是备份里认不出主人）。
    }
}

/// 插件的 `state/` 进备份，而且**停用不跳过**（方案 3.8）。
///
/// 这一条钉的是两类数据语义不同：附属库停用后不再被写入，跳过只是省名额；
/// 插件状态停用后还在（用户重新启用就得接着用），而轮转只留最近几份 ——
/// 照附属库那条规则跳过几次，那份数据就真没了。
#[test]
fn a_disabled_plugins_state_still_goes_into_the_backup() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("state_backup");
    // 两个插件：一个"停用"、一个启用；各写一份 state.json
    std::fs::write(
        crate::paths::plugin_state_dir("off_plugin").join("state.json"),
        "{\"k\":\"关着的那份\"}",
    )
    .unwrap();
    std::fs::write(
        crate::paths::plugin_state_dir("on_plugin").join("state.json"),
        "{\"k\":\"开着的那份\"}",
    )
    .unwrap();
    // 停用列表里明确写着 off_plugin —— 附属库那一头会跳过它，状态这一头不许。
    let disabled = ["off_plugin".to_string()];
    let mut failed: Vec<String> = Vec::new();
    let mut backed: Vec<std::path::PathBuf> = Vec::new();
    let mut gaps: Vec<String> = Vec::new();
    backup_plugin_state_snapshots("20261103_101112123", &mut failed, &mut backed, &mut gaps);
    assert!(failed.is_empty(), "这一轮不该有失败: {failed:?}");
    assert!(gaps.is_empty(), "目录读得全时不该报条目缺读: {gaps:?}");
    assert_eq!(backed.len(), 2, "两份状态都该进包: {backed:?}");
    for (stem, field) in [("off_plugin", "state"), ("on_plugin", "state")] {
        let dst = crate::paths::backup_dir().join(format!(
            "focusflow_state_{stem}_{field}_20261103_101112123.json"
        ));
        assert!(dst.exists(), "{stem} 的那份没进备份");
        assert_eq!(
            std::fs::read_to_string(&dst).unwrap(),
            std::fs::read_to_string(
                crate::paths::plugin_state_dir(stem).join(format!("{field}.json"))
            )
            .unwrap(),
            "备份里那份与源文件不一样"
        );
    }
    // R-05 之后附属库那一侧也不再读 `[plugins] disabled` —— 这条用例只剩
    // 「插件状态停用也进包」这一半；`disabled` 仍留着，用来证明这一路确实没读它。
    assert_eq!(disabled.len(), 1);
}

/// 备份的范围**只在数据目录**：程序目录那一侧（内置脚本）一份都不进。
///
/// 这条钉的是"扫程序目录"那一次回退：内置脚本是程序的一部分（重装即恢复、也不许用户改），
/// 跟着轮转既没意义又会让安装版去碰 Program Files。
#[test]
fn the_builtin_plugin_scripts_are_not_backed_up() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("builtin_not_backed_up");
    let builtin = crate::paths::plugins_builtin_dir();
    std::fs::create_dir_all(&builtin).unwrap();
    std::fs::write(builtin.join("tool.lua"), "PLUGIN_NAME = \"内置\"\n").unwrap();
    std::fs::write(
        crate::paths::plugin_state_dir("tool").join("state.json"),
        "{}",
    )
    .unwrap();

    let (found, gaps) = plugin_state_backup_files();
    assert!(gaps.is_empty(), "目录读得全时不该报条目缺读: {gaps:?}");
    assert_eq!(found.len(), 1, "只该发现那一份状态: {found:?}");
    // 程序目录那一侧 = `app_dir/plugins/**`（内置脚本住在里面）。数据那一侧在
    // `app_dir/data/plugins/**`（默认位置下也嵌在同一个 app_dir 里），所以要比的是
    // **那一格**，不是整个 app_dir —— 拿 app_dir 比会把合法那份也判成越界。
    let program_plugins = crate::paths::plugins_dir();
    assert!(
        !found
            .iter()
            .any(|(_, _, p)| p.starts_with(&program_plugins)),
        "发现结果里出现了程序目录的东西: {found:?}"
    );

    let mut failed = Vec::new();
    let mut backed = Vec::new();
    let mut gaps = Vec::new();
    backup_plugin_state_snapshots("20261103_101112124", &mut failed, &mut backed, &mut gaps);
    let leftovers: Vec<String> = std::fs::read_dir(crate::paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains("builtin") || n.ends_with(".lua"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "备份目录里出现了程序目录的东西: {leftovers:?}"
    );
}

/// 插件状态目录里有一格问不出来时，整轮备份不许念「完成」。
///
/// 夹具：`plugins/state/broken` 做成自指 junction（metadata 报 os error 1921）。
/// 旧写法 `if !dir.is_dir() { continue }` 把它静默跳过、`gaps` 仍为空 ⇒
/// `Done::is_complete` 照样为真，回执写「备份完成」，而那个插件的运行时数据
/// 一个字都没进包。
#[test]
fn an_unreadable_plugin_state_entry_makes_the_backup_incomplete() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("state_entry_unreadable");
    let root = crate::paths::plugins_state_dir();
    std::fs::create_dir_all(&root).unwrap();
    let broken = root.join("broken");
    if !crate::paths::test_self_loop_junction(&broken) {
        eprintln!("这台机器建不出自指 junction ⇒ 这一条没测过，只是跳过了");
        return;
    }
    let (found, gaps) = plugin_state_backup_files();
    assert!(
        found.is_empty(),
        "那一格既然读不出来，就不该交出一份半截清单: {found:?}"
    );
    assert!(
        !gaps.is_empty(),
        "问不出来必须进 gaps，否则备份会念「完成」: {gaps:?}"
    );
    assert!(
        gaps.iter().any(|g| g.contains("问不出来")),
        "那句话要点名是'问不出来'而不是'没有': {gaps:?}"
    );
}

/// 条目判据：stat 失败既不是"没有"，也不是"不是文件"。
///
/// 这一条用合成错误钉判据本体（`is_dir()` / `is_file()` 会把它折成 false 的那一臂）；
/// 端到端那一条在 `an_unreadable_plugin_state_entry_makes_the_backup_incomplete`。
#[test]
fn an_unreadable_entry_is_not_folded_into_absent_or_not_a_file() {
    use crate::db::maintenance::backup_aux::{entry_state, EntryState};

    assert_eq!(entry_state(std::fs::metadata(".")), EntryState::Dir);
    assert_eq!(
        entry_state(std::fs::metadata(std::env::current_exe().unwrap())),
        EntryState::File
    );
    assert_eq!(
        entry_state(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
        EntryState::Absent
    );
    assert!(
        matches!(
            entry_state(Err(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            ))),
            EntryState::Unreadable(_)
        ),
        "问不出来不许折成 Absent / Other"
    );
}

/// 分组解析与轮转：每个插件的每个字段各留最近 N 份，名字认不出的那份不参与。
#[test]
fn state_snapshots_rotate_per_plugin_and_field() {
    assert_eq!(
        state_backup_group(std::path::Path::new(
            "focusflow_state_my_tool_state_20261103_101112123.json"
        ))
        .as_deref(),
        Some("my_tool_state"),
        "带下划线的插件名要把整段认成一格，不能只取第一段"
    );
    assert_eq!(
        state_backup_group(std::path::Path::new(
            "focusflow_state_tool_state_notatimestamp.json"
        )),
        None,
        "解不出时间戳的名字不许参与轮转（会被当成别的插件那一组删掉）"
    );
    assert_eq!(
        state_backup_group(std::path::Path::new(
            "focusflow_aliases_20261103_101112123.json"
        )),
        None,
        "别名快照那一族有自己的轮转，不能被这里一起吃掉"
    );

    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("state_rotate");
    let backup = crate::paths::backup_dir();
    for stamp in [
        "20261101_101112123",
        "20261102_101112123",
        "20261103_101112123",
    ] {
        std::fs::write(
            backup.join(format!("focusflow_state_a_state_{stamp}.json")),
            "{}",
        )
        .unwrap();
    }
    std::fs::write(
        backup.join("focusflow_state_b_state_20261101_101112123.json"),
        "{}",
    )
    .unwrap();
    rotate_state_backups(1, false);
    let names: Vec<String> = std::fs::read_dir(&backup)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        names.contains(&"focusflow_state_a_state_20261103_101112123.json".to_string()),
        "每组都要留下**最新**那一份: {names:?}"
    );
    assert!(
        !names.contains(&"focusflow_state_a_state_20261101_101112123.json".to_string()),
        "a 那组的旧份该删掉: {names:?}"
    );
    assert!(
        names.contains(&"focusflow_state_b_state_20261101_101112123.json".to_string()),
        "b 那一组只有一份，不能被 a 那组的轮转连带删掉: {names:?}"
    );
    // 冻结那一路（异常体检）一份都不删
    rotate_state_backups(1, true);
    std::fs::write(
        backup.join("focusflow_state_c_state_20261101_101112123.json"),
        "{}",
    )
    .unwrap();
    std::fs::write(
        backup.join("focusflow_state_c_state_20261102_101112123.json"),
        "{}",
    )
    .unwrap();
    rotate_state_backups(1, true);
    assert!(
        std::fs::read_dir(&backup)
            .unwrap()
            .flatten()
            .filter(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with("focusflow_state_c_"))
            .count()
            == 2,
        "冻结轮转时 c 那组两份都该留着"
    );
}

/// 分层保留：无论短期备份多密集，都留着「每天 / 每周 / 每月」的快照 ——
/// 这样异常数据被连续备份时，仍有一份更早的干净副本可回滚。
///
/// 回归场景：原来「只留最新 5 份」，一天内多开几次程序（退出即备份）就能
/// 把 5 个槽位全换成坏数据，干净历史彻底消失。
#[test]
fn retention_keeps_daily_weekly_monthly_tiers() {
    // 造 2026-08-01 ~ 2026-09-20 每天 3 份的备份名（列表按新→旧，日内也是新→旧）
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let start = NaiveDate::from_ymd_opt(2026, 8, 1).unwrap();
    let end = NaiveDate::from_ymd_opt(2026, 9, 20).unwrap();
    let mut d = end;
    loop {
        for t in ["235959000", "120000000", "010000000"] {
            files.push(std::path::PathBuf::from(format!(
                "focusflow_2026_{}_{t}.db",
                d.format("%Y%m%d")
            )));
        }
        if d == start {
            break;
        }
        d = d.pred_opt().unwrap();
    }

    let policy = RetentionPolicy {
        recent: 5,
        daily: 7,
        weekly: 4,
        monthly: 6,
    };
    let keep = select_retained(&files, policy);
    let kept: Vec<&std::path::PathBuf> = files
        .iter()
        .zip(keep.iter())
        .filter(|(_, k)| **k)
        .map(|(f, _)| f)
        .collect();

    assert_eq!(keep.len(), files.len(), "结果与输入等长");
    assert!(keep[..5].iter().all(|k| *k), "最近 5 份必须保留");
    assert!(
        kept.len() < files.len(),
        "必须真的删掉一部分（否则不算轮转）"
    );

    // 每天一份：最近 7 天里，超出「最近 5 份」窗口的那些日子必须**恰好**保留一份
    // （近端窗口内的日子会多留，属预期）
    for offset in 2..=6 {
        let day = end - chrono::Duration::days(offset);
        let day_kept: Vec<&&std::path::PathBuf> = kept
            .iter()
            .filter(|f| {
                f.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(&day.format("%Y%m%d").to_string())
            })
            .collect();
        assert_eq!(day_kept.len(), 1, "{day} 应恰好保留一份（每天一份）");
        assert!(
            day_kept[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("235959000"),
            "{day} 保留的应是该天最新那份"
        );
    }

    // 月级：8 月已被日/周档覆盖掉大部分，但月末那份（8-31 最新）必须留 ——
    // 它超出「最近 7 天」与「最近 4 周」，只有月档能保住它
    assert!(
        kept.iter().any(|f| f
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("20260831_235959000")),
        "月档必须保留 8 月最新一份（超出日/周窗口的干净副本）"
    );
}

/// 异常体检：骤降/暴涨/天数减少判定为可疑；样本太小不误报。
#[test]
fn suspicious_change_flags_drops_and_spikes() {
    let base = BackupFingerprint {
        total: 100_000,
        days: 120,
    };
    assert!(
        !is_suspicious_change(
            base,
            BackupFingerprint {
                total: 102_000,
                days: 121
            }
        ),
        "正常增长不应告警"
    );
    assert!(
        is_suspicious_change(
            base,
            BackupFingerprint {
                total: 40_000,
                days: 120
            }
        ),
        "总量掉一半以上：疑似丢数据"
    );
    assert!(
        is_suspicious_change(
            base,
            BackupFingerprint {
                total: 500_000,
                days: 120
            }
        ),
        "天数没变、日均涨到 4 倍以上：疑似重复计数"
    );
    // 他真实发生过的一次：把生产库导进来之后那份备份 181,056/22 天 →
    // 1,162,562/55 天。按总量比是 6.4 倍（当时报了假警报、冻结轮转、
    // 设置页从此挂着红字），按日均只涨 2.6 倍 —— 这是预期增长。
    assert!(
        !is_suspicious_change(
            BackupFingerprint {
                total: 181_056,
                days: 22
            },
            BackupFingerprint {
                total: 1_162_562,
                days: 55
            },
        ),
        "导入旧库/恢复更大的备份：总量翻数倍但天数同步增长，不该告警"
    );
    assert!(
        !is_suspicious_change(
            base,
            BackupFingerprint {
                total: 400_000,
                days: 400
            }
        ),
        "换机迁库：总量与天数同倍增长，日均没变，不该告警"
    );
    assert!(
        is_suspicious_change(
            base,
            BackupFingerprint {
                total: 100_000,
                days: 100
            }
        ),
        "天数明显减少（历史被清）"
    );
    assert!(
        !is_suspicious_change(
            BackupFingerprint {
                total: 500,
                days: 3
            },
            BackupFingerprint { total: 10, days: 1 },
        ),
        "基线太小不判定（新装用户）"
    );
    // 基线够大、这一份只剩几百：几乎全丢，不能因为 cur 也低于样本下限就静默
    assert!(
        is_suspicious_change(
            base,
            BackupFingerprint {
                total: 400,
                days: 1
            }
        ),
        "几乎全丢（只剩几百）是最严重的一档，不能静默"
    );
}

/// 指纹是库里的总量/天数，手改或损坏的库能给出接近 i64 上限的值。
/// 旧实现直接做 i64 乘法：debug 下检测到溢出会 panic，release 下回绕成错误的小值，
/// 把一份正常增长的备份误报成骤降/暴涨（或反过来漏报）。
#[test]
fn suspicious_change_extreme_fingerprints_do_not_overflow() {
    // cur.total * 2 在旧实现里溢出：数学上 2*cur > prev，不该被判为骤降。
    assert!(
        !is_suspicious_change(
            BackupFingerprint {
                total: i64::MAX,
                days: 1,
            },
            BackupFingerprint {
                total: i64::MAX / 2 + 10,
                days: 1,
            },
        ),
        "接近 i64 上限的总量只掉了一半：乘法溢出不能误报成骤降"
    );
    // prev.total * cur.days * 4 在旧实现里溢出：日均实际下降，不该判为暴涨。
    assert!(
        !is_suspicious_change(
            BackupFingerprint {
                total: 5_000_000_000_000_000_000,
                days: 1,
            },
            BackupFingerprint {
                total: 3_000_000_000_000_000_000,
                days: 1,
            },
        ),
        "日均实际下降：乘法回绕不能把正常备份误报成暴涨"
    );
    // 总量与天数都接近 i64 上限：两侧乘积都可能溢出，同样不该 panic 或误报。
    assert!(
        !is_suspicious_change(
            BackupFingerprint {
                total: i64::MAX,
                days: i64::MAX,
            },
            BackupFingerprint {
                total: i64::MAX,
                days: i64::MAX,
            },
        ),
        "完全相同的极端指纹不该判为异常"
    );
}

/// 冻结轮转：体检可疑时一份都不删（宁可多留，也不让坏数据顶掉干净历史）。
#[test]
fn freeze_skips_rotation_entirely() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("freeze");

    for i in 0..10 {
        std::fs::write(
            paths::backup_dir().join(format!("focusflow_2026_202609{:02}_120000000.db", i + 1)),
            b"x",
        )
        .unwrap();
    }
    let policy = RetentionPolicy {
        recent: 2,
        daily: 0,
        weekly: 0,
        monthly: 0,
    };

    rotate_backups(policy, true, None);
    assert_eq!(
        std::fs::read_dir(paths::backup_dir()).unwrap().count(),
        10,
        "冻结时不得删除任何备份"
    );

    rotate_backups(policy, false, None);
    assert_eq!(
        std::fs::read_dir(paths::backup_dir()).unwrap().count(),
        2,
        "未冻结时按策略保留最近 2 份"
    );
}

/// `Done` 不等于"全都备份到了" —— 这条钉住那个区分（破坏性操作与 `--backup`
/// 的退出码都读它）。
///
/// 真正的"部分失败"要在测试里造出一轮"列得出来、却备份不动"的库：
/// `try_available_years()` 会把读不出聚合行的库整个排除，所以它压根不进 `failed`，
/// 得搭一套"能打开、能数出行、复制过去却过不了校验"的夹具 —— 不是一行的事。
/// 而"这个结局被读成什么"全部经过 `is_complete()`，把它钉住就挡住了那个误读本身：
/// 下面两组 `count` 都大于 0（这正是原先唯一看得见的数），只有 `failed` 分得开。
#[test]
fn a_backup_round_that_missed_some_dbs_is_not_complete() {
    let first = std::path::PathBuf::from("focusflow_2026_x.db");
    let all_landed = BackupOutcome::Done {
        first: first.clone(),
        count: 5,
        failed: Vec::new(),
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Landed,
    };
    let partial = BackupOutcome::Done {
        first: first.clone(),
        count: 1,
        failed: vec!["2026 年库".to_string(), "device_stats".to_string()],
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Landed,
    };
    // 没有"库"失败，但目录里有条目列不出来：同样不许念完成
    let gapped = BackupOutcome::Done {
        first,
        count: 5,
        failed: Vec::new(),
        listing_gaps: vec!["附属库发现：数据目录里有 1 个条目列不出来".to_string()],
        batch: crate::db::writer::BatchFlush::Landed,
    };
    assert!(all_landed.is_complete(), "全部备份到了就该判成兜住了");
    assert!(
        !partial.is_complete(),
        "只出 1 份、另有 2 个库失败的一轮不能判成兜住了 —— 它原先与上面那一组\
         在调用方眼里是同一个结局（都只看 count > 0）"
    );
    assert!(
        !gapped.is_complete(),
        "五个库都备份到了、但目录里有条目列不出来，仍是「没看全」——\
         回执不许据此念「完成」（条目没有名字，进不了 `failed`）"
    );
    assert!(
        partial.first_path().is_some(),
        "部分失败仍然有第一份路径可给：这条不是把 Done 判成 Failed"
    );
    assert!(
        BackupOutcome::NothingToDo.is_complete(),
        "本来就没有库要备份 ⇒ 破坏性操作没有要保护的东西"
    );
    assert!(!BackupOutcome::Failed {
        reason: "一个都没成".to_string()
    }
    .is_complete());
}

/// 备份失败时不得留下半成品（半成品会占轮转名额、顶掉好备份）。
/// 快照结局要不要变成一句"没有退路"：三条臂各钉一条。
///
/// `Done` 不等于全都兜住（`count` 只是成功份数），而以前这个事实**只进日志** ——
/// `--reset` 在"五个库里只兜住一个"的那一轮里照样只说"所有统计记录已清空"并退 0，
/// 用户看不到自己刚刚把数据删在没有快照的库上。
#[test]
fn the_snapshot_note_is_said_only_when_the_safety_net_has_holes() {
    let holes = BackupOutcome::Done {
        first: std::path::PathBuf::from("backup/a.db"),
        count: 1,
        failed: vec!["focusflow_2025.db".to_string()],
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Landed,
    };
    let note = snapshot_note("reset_all_data", &holes).expect("只兜住一部分必须说一句");
    assert!(
        note.contains("focusflow_2025.db") && note.contains("没有退路"),
        "要点名没兜住的库：{note}"
    );
    assert!(note.contains("1 份"), "已经拿到的份数不能丢：{note}");

    let full = BackupOutcome::Done {
        first: std::path::PathBuf::from("backup/a.db"),
        count: 3,
        failed: vec![],
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Landed,
    };
    // 失败清单是空的，但目录没看全：破坏性操作照样要看到一句
    let gapped = BackupOutcome::Done {
        first: std::path::PathBuf::from("backup/a.db"),
        count: 3,
        failed: vec![],
        listing_gaps: vec!["插件状态目录：有 1 个条目列不出来".to_string()],
        batch: crate::db::writer::BatchFlush::Landed,
    };
    let gap_note = snapshot_note("reset_all_data", &gapped)
        .expect("有目录条目列不出来时，快照不算兜全，必须说一句");
    assert!(
        gap_note.contains("条目列不出来") && gap_note.contains("没有退路"),
        "要把「没看全」与没有退路一起说出来: {gap_note}"
    );
    assert_eq!(
        snapshot_note("reset_all_data", &full),
        None,
        "全都兜住时不多话"
    );
    // 第三份事实（拷贝前那批没等到）不许被前两份盖住：`Done` 且 `failed` 为空
    // 以前就等于"这句不用说了"，而那份文件其实少了最近几秒的按键。
    let full_but_short = BackupOutcome::Done {
        first: std::path::PathBuf::from("backup/a.db"),
        count: 3,
        failed: vec![],
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Missed,
    };
    let short_note = snapshot_note("reset_all_data", &full_but_short)
        .expect("兜住了份数、却少了最近一批 ⇒ 照样要有话");
    assert!(
        short_note.contains("3 份") && short_note.contains("最近几秒"),
        "已拿到的份数与\"少了最近一批\"都要在: {short_note}"
    );
    let holes_and_short = BackupOutcome::Done {
        first: std::path::PathBuf::from("backup/a.db"),
        count: 1,
        failed: vec!["focusflow_2025.db".to_string()],
        listing_gaps: Vec::new(),
        batch: crate::db::writer::BatchFlush::Missed,
    };
    let both = snapshot_note("reset_all_data", &holes_and_short)
        .expect("两样毛病要一起说出来，不是后者顶掉前者");
    assert!(
        both.contains("focusflow_2025.db")
            && both.contains("没有退路")
            && both.contains("最近几秒"),
        "两半都要在屏上: {both}"
    );
    assert_eq!(
        snapshot_note("reset_all_data", &BackupOutcome::NothingToDo),
        None,
        "本来没东西要兜不是失败"
    );

    let dead = BackupOutcome::Failed {
        reason: "备份目录建不出来".to_string(),
    };
    let note = snapshot_note("cleanup_old_data", &dead).expect("一个都没兜住要有话");
    assert!(
        note.contains("备份目录建不出来") && note.contains("cleanup_old_data"),
        "原因与是哪一道操作都要在里面: {note}"
    );
}

/// 快照的洞要跟着报告走出去，而且**不许**污染 `incomplete()`：
/// 破坏性操作本身做完了，退出码不该因为"退路没备好"而变 —— 那句话只是必须说。
#[test]
fn the_snapshot_warning_rides_on_the_report_without_changing_the_verdict() {
    let clean = MaintenanceReport::default();
    assert!(clean.snapshot_warning.is_none() && !clean.incomplete());
    let r = MaintenanceReport {
        snapshot_warning: Some("执行前快照只兜住了 1 份".to_string()),
        ..MaintenanceReport::default()
    };
    assert!(!r.incomplete(), "快照没兜住不等于这一轮删除没做成");
    assert!(
        r.why_incomplete().is_empty(),
        "结论那句里不该混进快照的话: {:?}",
        r.why_incomplete()
    );
}

/// checkpoint 被读事务挡住时必须判成"没并回去"。
///
/// `rusqlite::pragma_update` 走 `execute_batch`，而 SQLite 把 BUSY 当成结果行的
/// `busy=1` 返回、语句本身仍是成功 —— 旧判据于是把"只复制了旧主文件"的兜底备份
/// 标成完整，历史年度从此不再补备份。
#[test]
fn a_blocked_wal_checkpoint_is_not_reported_as_success() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("wal_busy");

    let db = paths::year_db_path(Local::now().year());
    let writer = connection::open_rw(&db).unwrap();
    writer.execute("CREATE TABLE t (x INTEGER)", []).unwrap();
    writer.execute("INSERT INTO t VALUES (1)", []).unwrap();

    // 读事务握着旧快照：TRUNCATE 要等所有读者离开
    let reader = Connection::open(&db).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let one: i64 = reader
        .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(one, 1, "夹具前提：读得到的正是插进去那一行");

    writer
        .busy_timeout(std::time::Duration::from_millis(1))
        .unwrap();
    // 旧判据在这时是 Ok（这正是要修的假成功），新判据必须是 false
    assert!(
        writer
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .is_ok(),
        "夹具前提：pragma_update 会吞掉 BUSY（它若改成会报错，这条测试要重写）"
    );
    assert!(
        !wal_checkpoint_truncate(&writer),
        "读事务还握着快照，checkpoint 不可能完成"
    );

    reader.execute_batch("ROLLBACK").unwrap();
    drop(reader);
    assert!(
        wal_checkpoint_truncate(&writer),
        "读者走了之后必须能真正把 WAL 并回主库"
    );
    drop(writer);
}

/// checkpoint 没并回 WAL 时，兜底整文件复制只能判失败：WAL 里已提交的行不在主文件里，
/// 只复制主库再 quick_check 通过也不能当完整备份（否则破坏性操作会拿它当退路）。
#[test]
fn a_fallback_copy_with_a_non_empty_wal_tail_is_not_complete() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("wal_fallback_tail");
    let db = tmp.path().join("y.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;\
         CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);",
    )
    .unwrap();
    let [wal, _shm] = sidecar_paths(&db);
    assert!(
        std::fs::metadata(&wal)
            .map(|m| m.len() > 0)
            .unwrap_or(false),
        "夹具前提：已提交的那一行还只在 WAL 里"
    );
    assert!(
        !fallback_copy_covers_source(false, &wal),
        "WAL 非空且没并回主库，兜底复制不完整"
    );

    // 模拟「在线备份失败 + checkpoint 被挡」：不完整副本必须整体判失败、不留在备份目录里。
    let dst = tmp.path().join("fallback.db");
    let (ok, kept) = fallback_copy_with_checkpoint(&db, &dst, None, false);
    assert!(!ok, "WAL 非空却只复制主文件，不能报完整成功");
    assert!(kept.is_none());
    assert!(!dst.exists(), "不完整的兜底副本不能留在目录里");

    // 反向腿：checkpoint 成功（WAL 已并回主库）后整文件复制是完整快照，行读得回来。
    assert!(wal_checkpoint_truncate(&conn), "没有读者挡着时必须能并回");
    let (ok, kept) = fallback_copy_with_checkpoint(&db, &dst, None, true);
    assert!(ok && kept.is_none(), "checkpoint 成功后兜底复制应完整成功");
    let copied = Connection::open(&dst).unwrap();
    let n: i64 = copied
        .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "备份里必须有 WAL 里那一行");
    drop(copied);
    drop(conn);

    // 没有 WAL 尾巴（缺失/0 字节）时，即使 checkpoint 标志是 false 也不算缺数据。
    let missing = tmp.path().join("missing-wal");
    assert!(fallback_copy_covers_source(false, &missing));
    let empty = tmp.path().join("empty-wal");
    std::fs::write(&empty, b"").unwrap();
    assert!(fallback_copy_covers_source(false, &empty));
    std::fs::write(&empty, b"tail").unwrap();
    assert!(!fallback_copy_covers_source(false, &empty));
    assert!(
        fallback_copy_covers_source(true, &empty),
        "checkpoint 成功就不再依赖 WAL 文件是否清空"
    );
}

/// 两个探测必须分得清「读不出来」与「没有行」。
///
/// 原先查询 Err 被折成 false/None，于是当前年库损坏（表压根没建出来）时
/// 年度归档与过期清理都判定为"没有数据要处理"，静默跳过且一条日志都不留。
#[test]
fn probes_report_read_errors_instead_of_no_rows() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    assert!(
        range_has_rows(&conn, 1, 2).is_err(),
        "表不存在必须报 Err，不能当成 false"
    );
    assert!(min_stale_date_key(&conn, 10).is_err(), "同样不能折成 None");

    // 表齐了但没有行 —— 那才是正常的"没有"
    connection::ensure_schema(&conn, 2026).unwrap();
    assert!(
        !range_has_rows(&conn, 1, 2).unwrap(),
        "空表是正常答案，不该报错"
    );
    assert_eq!(min_stale_date_key(&conn, 10).unwrap(), None);

    conn.execute(
        "INSERT INTO daily_counts (date_key, count, seconds) VALUES (5, 1, 1)",
        [],
    )
    .unwrap();
    assert_eq!(min_stale_date_key(&conn, 10).unwrap(), Some(5));
    assert!(range_has_rows(&conn, 5, 6).unwrap());
    assert!(!range_has_rows(&conn, 6, 7).unwrap(), "区间外不该算有数据");

    // 只有设备明细里的往年行也算"有数据"（不能只探 daily_counts）
    conn.execute(
        "INSERT INTO devices (device_key, name, kind) VALUES ('k', '', 'mouse')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO device_counts VALUES (3, 1, 7)", [])
        .unwrap();
    assert_eq!(
        min_stale_date_key(&conn, 10).unwrap(),
        Some(3),
        "设备明细里的往年天也要探到"
    );
}

/// 异常说明文件（SUSPECT-*.txt）不能只增不减，且轮转不得碰别的文件。
#[test]
fn suspect_notes_are_capped_and_no_other_file_is_touched() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("suspect_rot");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).unwrap();
    // 文件名里的时间戳是 %Y%m%d_%H%M%S%3f，字典序即时间序
    for i in 0..7 {
        std::fs::write(dir.join(format!("SUSPECT-20260901_00000000{i}.txt")), b"x").unwrap();
    }
    let keep_db = dir.join("focusflow_2026_20260901_000000001.db");
    let keep_txt = dir.join("readme.txt");
    std::fs::write(&keep_db, b"keep").unwrap();
    std::fs::write(&keep_txt, b"keep").unwrap();

    rotate_suspect_notes();

    let left: Vec<String> = {
        let mut v: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("SUSPECT-"))
            .collect();
        v.sort();
        v
    };
    assert_eq!(left.len(), 5, "说明文件应只留最近 5 份: {left:?}");
    assert!(
        left.contains(&"SUSPECT-20260901_000000006.txt".to_string()),
        "最近那份必须在: {left:?}"
    );
    assert!(
        !left.contains(&"SUSPECT-20260901_000000000.txt".to_string()),
        "最旧那份应已删除: {left:?}"
    );
    assert!(keep_db.is_file(), "备份库不归它管");
    assert!(keep_txt.is_file(), "别的 txt 也不能碰");

    // 已经不超过上限时是 no-op（不得把留下的那些再删一轮）
    rotate_suspect_notes();
    assert_eq!(
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("SUSPECT-"))
            .count(),
        5
    );
}

/// 一次干净的备份必须把旧的异常说明带走。
///
/// 那些文件是设置页红字的唯一来源，而红字以前只会越挂越久：异常只出现过一次、
/// 之后连续几天备份都干净，界面上仍然写着"检测到备份数据异常"，
/// 用户除了手动去 backup/ 删文件没有任何办法让它消失。
#[test]
fn a_clean_backup_clears_previous_suspect_notes() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("suspect_clear");
    let dir = paths::backup_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let note = dir.join("SUSPECT-20260901_000000000.txt");
    let keep_db = dir.join("focusflow_2026_20260901_000000000.db");
    std::fs::write(&note, b"x").unwrap();
    std::fs::write(&keep_db, b"keep").unwrap();

    assert!(!suspect_notes().is_empty());
    clear_suspect_notes();
    assert!(!note.exists(), "干净的一轮之后旧异常说明不该再挂着");
    assert!(keep_db.is_file(), "备份库一份都不能少");
    assert!(suspect_notes().is_empty());
    // 没有说明时是 no-op，不得报错
    clear_suspect_notes();
}

/// 附属库进了备份名单、逐份备份时却消失：这一档要进 failed，不能折成"没有"。
#[test]
fn a_vanished_aux_db_is_named_as_a_failure() {
    let note = aux_missing_note("pomodoro");
    assert!(
        note.contains("pomodoro") && note.contains("发现后文件消失"),
        "要点名是哪份库、以及为什么没备份: {note}"
    );
}

/// 接线腿：aux 循环里的 `!src.exists()` 必须走 `failed.push(note)`，不许 `continue` 折空。
#[test]
fn the_aux_backup_branch_pushes_a_failure_instead_of_folding_it_away() {
    let prod = prod_src();
    let at = prod
        .find("for (name, src) in aux_paths")
        .expect("附属库备份循环不见了");
    let window: String = prod[at..].chars().take(320).collect();
    assert!(
        window.contains("aux_missing_note") && window.contains("failed.push(note)"),
        "附属库消失又被折成静默 continue 了: {window}"
    );
}
