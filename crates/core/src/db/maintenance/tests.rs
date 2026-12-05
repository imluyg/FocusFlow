use super::*;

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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod.find("fn finalize_backup(").expect("收尾函数找不到了");
    let rest = &prod[at..];
    let end = rest.find("\nfn ").expect("收尾函数之后没有顶层函数了");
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

fn ffi_err(code: rusqlite::ErrorCode) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code,
            extended_code: 0,
        },
        None,
    )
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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

/// 接线腿：`COMMIT` 之后的收尾步骤不许再把错误往上抛。
///
/// 归档已经提交成功，DETACH 失败只该出声；往上抛会让调用方以为"没搬成"，
/// 连带跳过 `mark_expected_year_shrink()` —— 下一次备份就拿归档**前**的基线比总量，
/// 一句假"骤降" + 轮转被冻结（旧备份不再回收）。真让 DETACH 失败要在真机上把源库
/// 锁住才造得出，无头环境给不出那个形态 ⇒ 这里钉形状，行为那半登记为眼验项。
#[test]
fn post_commit_cleanup_does_not_retract_a_committed_archive() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn archive_year_range(")
        .expect("归档函数找不到了");
    let rest = &prod[at..];
    let end = rest.find("\nfn ").expect("归档函数之后没有顶层函数了");
    let body = &rest[..end];
    let commit_at = body.find("\"COMMIT;\"").expect("那次提交不见了");
    let after = &body[commit_at..];
    assert!(
        after.contains("if let Err(e) = conn.execute(\"DETACH DATABASE source\", [])"),
        "提交后的 DETACH 要自己接住错误、只出声"
    );
    assert!(
        !after.contains("DETACH DATABASE source\", [])?;"),
        "DETACH 又被 ? 往上抛：已经提交成功的归档会被说成失败"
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

/// 备份文件名里的日期必须与 [`backup_stamp`] 同源（从**尾部**取两段）。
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
    assert_eq!(alias_backups().unwrap().len(), 1, "第一次改名该留一份");

    // 把"最新那一份"变成一个同名目录：列表照样认得出它（过滤器只看文件名），
    // 而 read() 必然失败 —— 正是"看得见、读不动"那种状态。文件名比已有那份大，
    // mtime 打平时按名字排它就在末尾，无需再改时间戳。
    let fake = paths::backup_dir().join("focusflow_aliases_20260928_100000001.json");
    std::fs::create_dir_all(&fake).unwrap();
    let bytes = std::fs::read(crate::device_alias::file_path()).unwrap();
    assert!(
        matches!(prev_alias_snapshot(&bytes), PrevAlias::Unreadable(_)),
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
        )
    });
    assert!(
        logs.iter().any(|l| l.contains("备份轮转跳过")),
        "年度库那套轮转同一条判据，不能只修别名半边: {logs:?}"
    );
    assert!(
        matches!(prev_alias_snapshot(b"x"), PrevAlias::Unreadable(_)),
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
        alias_backups().unwrap().len(),
        1,
        "内容没变不该再留一份（改名是低频动作，备份每次退出都跑）"
    );

    crate::device_alias::set("HID#VID_24AE&PID_1464&MI_01", "旧键盘").unwrap();
    backup_alias_snapshot("20260928_100002000");
    assert_eq!(alias_backups().unwrap().len(), 2, "改过名就该多一份");

    // 冻结轮转（异常体检）时不得删任何东西，与 .db 同口径
    rotate_alias_backups(1, true);
    assert_eq!(alias_backups().unwrap().len(), 2, "冻结时一份都不许删");

    rotate_alias_backups(1, false);
    let left = alias_backups().unwrap();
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
        alias_backups().unwrap().len(),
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
    let snaps = alias_backups().unwrap();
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

/// 跨年归档前必须留下「归档前」快照。
///
/// 回归：归档是跨库搬数据（ATTACH + INSERT 目标 + DELETE 源），WAL 下多库事务
/// 整体不原子，崩溃可能造成「目标已加、源未删」→ 下次启动重复归档 → 计数翻倍。
/// 此前快照只挂在 清理/清空/删除今日 上，跨年这一刻没有任何兜底。
#[test]
fn archiving_takes_snapshot_before_migrating() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_snap");

    let source_year = 2025;
    let stale_year = 2024;
    let stale_dk =
        queries::day_key_of_date(NaiveDate::from_ymd_opt(stale_year, 6, 1).expect("date"));
    {
        let path = paths::year_db_path(source_year);
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 77)",
            [stale_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    assert!(archive_stale_years(source_year), "应迁移往年数据");

    // 归档后：源库里往年数据已清空，目标（stale_year）库里有了
    let before: i64 = connection::open_ro(&paths::year_db_path(source_year))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM daily_counts WHERE date_key = ?1",
            [stale_dk],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(before, 0, "源库中的往年数据应已迁走");

    // 快照必须存在，且内容是**归档前**的（源库里还能看到那条往年数据）
    let snapshots: Vec<std::path::PathBuf> = std::fs::read_dir(paths::backup_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            n.starts_with(&format!("focusflow_{source_year}_")) && n.ends_with(".db")
        })
        .collect();
    assert_eq!(snapshots.len(), 1, "归档前应留下一份当年库快照");
    let snap_count: i64 = connection::open_ro(&snapshots[0])
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
            [stale_dk],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        snap_count, 77,
        "快照必须是归档前的状态（能查到尚未迁走的 77 次）"
    );
}

/// 设备维度跨库归档：整数 id 必须过映射表换算，设备登记也要跟着搬。
///
/// 两个年度库的自增 id 各不相干，若照搬 device_id，明细会挂到目标库里
/// 编号相同的另一台设备上（查询显示错名字）；而 devices 不搬则老年度
/// 只能显示 VID/PID 回退名。
#[test]
fn archive_remaps_device_ids_and_carries_registry() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_dev");

    // B14-2 后库里的键是身份形态；本测试的靶子是跨库 id 重映射，与键形态无关
    let dev = "VID_046D&PID_C52B&MI_00";
    let other = "VID_1B1C&PID_1B2D";
    let dk = |y: i32, m: u32, d: u32| {
        queries::day_key_of_date(NaiveDate::from_ymd_opt(y, m, d).expect("date"))
    };
    let (stale, fresh) = (dk(2024, 6, 1), dk(2025, 3, 1));

    // 目标年库先放一台「别的」设备，占掉 id=1，逼出源/目标 id 不一致
    {
        let conn = connection::open_rw(&paths::year_db_path(2024)).unwrap();
        connection::ensure_schema(&conn, 2024).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, 'HID 鼠标 · 1B1C/1B2D', 'mouse')",
            [other],
        )
        .unwrap();
    }
    // 源库（2025）里混入 2024 年的设备数据
    {
        let conn = connection::open_rw(&paths::year_db_path(2025)).unwrap();
        connection::ensure_schema(&conn, 2025).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, 'HID 键盘 · 046D/C52B', 'keyboard')",
            [dev],
        )
        .unwrap();
        let sid = connection::device_id_of(&conn, dev).expect("源 id");
        assert_eq!(sid, 1, "源库自己编号");
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, 9)",
            rusqlite::params![stale, sid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (?1, ?2, '空格', 9)",
            rusqlite::params![stale, sid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, 4)",
            rusqlite::params![fresh, sid],
        )
        .unwrap();
    }

    assert!(
        archive_year_range(2024, 2025, dk(2024, 1, 1), dk(2025, 1, 1)),
        "应把 2024 年数据迁到 2024 年库"
    );

    // 目标库：登记搬到了、id 是本库的（=2，不是照搬源库的 1）、名字对得上
    let dst = connection::open_ro(&paths::year_db_path(2024)).unwrap();
    let did = connection::device_id_of(&dst, dev).expect("设备登记应随归档搬过去");
    assert_ne!(did, 1, "id 必须经映射换算，不能照搬源库编号");
    let n: i64 = dst
        .query_row(
            "SELECT count FROM device_counts WHERE date_key=?1 AND device_id=?2",
            rusqlite::params![stale, did],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 9);
    let (name, kname): (String, String) = dst
        .query_row(
            "SELECT d.name, k.key_name FROM device_key_counts k \
               JOIN devices d ON d.id = k.device_id WHERE k.date_key=?1",
            [stale],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (name.as_str(), kname.as_str()),
        ("HID 键盘 · 046D/C52B", "空格"),
        "明细必须挂在对的设备上"
    );
    drop(dst);

    // 源库只少了往年那一行
    let src = connection::open_ro(&paths::year_db_path(2025)).unwrap();
    let sid = connection::device_id_of(&src, dev).expect("源登记仍在");
    let left: i64 = src
        .query_row(
            "SELECT SUM(count) FROM device_counts WHERE device_id=?1",
            [sid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 4, "2025 年自己的数据不得迁走");
    drop(src);

    // 端到端：按 2024 年查设备排行，名字与次数都要对
    let (total, stats) = queries::get_device_stats(None, Some(2024));
    assert_eq!(total, 9);
    let hit = stats
        .iter()
        .find(|s| s.key == dev)
        .expect("2024 年应能查到该设备");
    assert_eq!(hit.name, "HID 键盘 · 046D/C52B");
    assert_eq!(hit.count, 9);
}

/// 年度归档必须一次迁走**所有**更早年份的数据（不只上一年），且覆盖全部统计表。
///
/// 回归：旧实现只调 archive_year_data(上一年)，若当前库里存在两个以上更早年份
/// （长期未运行后由恢复文件回放、或旧版单库迁移而来），旧数据永远迁不走，
/// 而每次启动都重复判定"有数据要归档"空跑一次 ATTACH + VACUUM；
/// 且 active_seconds / app_usage 从不参与归档。
#[test]
fn archive_migrates_all_stale_years_and_all_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive");

    let source_year = 2025;
    let dk = |y: i32, m: u32, d: u32| {
        queries::day_key_of_date(NaiveDate::from_ymd_opt(y, m, d).expect("date"))
    };

    // 当前年份库（2025）里混入 2023 与 2024 两年的数据
    let src_path = paths::year_db_path(source_year);
    let conn = connection::open_rw(&src_path).unwrap();
    connection::ensure_schema(&conn, source_year).unwrap();
    for (y, m, d) in [(2023, 5, 1), (2024, 6, 1), (2025, 3, 1)] {
        let k = dk(y, m, d);
        // 活跃时长已并入 daily_counts（2026-09-21），同一行同时写两列
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 100, 200)",
            [k],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO app_usage (date_key, app_name, seconds) VALUES (?1, 'a.exe', 300)",
            [k],
        )
        .unwrap();
    }
    drop(conn);

    assert!(archive_stale_years(source_year), "应迁移到往年数据");

    // 各年库都拿到了自己那一份，且三张表都跟着走
    for (y, m, d) in [(2023, 5, 1), (2024, 6, 1)] {
        let k = dk(y, m, d);
        let year_conn = connection::open_ro(&paths::year_db_path(y)).unwrap();
        let daily: i64 = year_conn
            .query_row(
                "SELECT count FROM daily_counts WHERE date_key=?1",
                [k],
                |r| r.get(0),
            )
            .unwrap();
        let active: i64 = year_conn
            .query_row(
                "SELECT seconds FROM daily_counts WHERE date_key=?1",
                [k],
                |r| r.get(0),
            )
            .unwrap();
        let apps: i64 = year_conn
            .query_row(
                "SELECT seconds FROM app_usage WHERE date_key=?1",
                [k],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((daily, active, apps), (100, 200, 300), "{y} 年数据不完整");
    }

    // 源库只剩 2025 年自己的数据
    let src_conn = connection::open_ro(&src_path).unwrap();
    let leftover: i64 = src_conn
        .query_row(
            "SELECT COUNT(*) FROM daily_counts WHERE date_key < ?1",
            [dk(2025, 1, 1)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leftover, 0, "往年数据必须全部迁走");
    let kept: i64 = src_conn
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [dk(2025, 3, 1)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 100, "当年数据不能被误迁");

    // 幂等：再次归档应无事可做（旧实现会每次启动空跑一遍）
    assert!(
        !archive_stale_years(source_year),
        "无往年数据时不应重复归档"
    );
}

/// 非当年年度库里的错位行（更早年份）也要归位。
///
/// 导入按**源文件名**把整库放进 `focusflow_<年>.db`，而库里可能含更早年份的
/// 时间戳：按日期查询会去那一年找（看不见），总计却算得进去，两个面各说各的。
/// 启动归档原先只从当年库出发，这些行永远搬不走。
#[test]
fn stale_rows_in_an_older_year_db_are_archived_too() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_older_db");
    let current = Local::now().year();
    let source_year = current - 1;
    let stale_year = source_year - 1;
    let dk = |y: i32, m: u32, d: u32| {
        queries::day_key_of_date(NaiveDate::from_ymd_opt(y, m, d).expect("date"))
    };

    let src_path = paths::year_db_path(source_year);
    let conn = connection::open_rw(&src_path).unwrap();
    connection::ensure_schema(&conn, source_year).unwrap();
    conn.execute(
        "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 7, 11)",
        [dk(stale_year, 6, 1)],
    )
    .unwrap();
    drop(conn);
    queries::invalidate_years_cache();

    check_yearly_archive(true);

    let moved = connection::open_ro(&paths::year_db_path(stale_year)).unwrap();
    let count: i64 = moved
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [dk(stale_year, 6, 1)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 7, "错位到更早年份库的行必须归位");
    drop(moved);
    let left = connection::open_ro(&src_path).unwrap();
    let stale: i64 = left
        .query_row(
            "SELECT COUNT(*) FROM daily_counts WHERE date_key < ?1",
            [dk(source_year, 1, 1)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stale, 0, "源库里的往年行要搬走");
}

/// 目标库已存在同 date_key 时必须合并计数而不是冲突回滚。
///
/// 回归：旧实现裸 INSERT，主键冲突会让整个归档事务回滚，
/// 归档从此永久失败、旧数据一直留在错误的文件里。
#[test]
fn a_committed_archive_batch_is_reconciled_without_double_counting() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_crash_retry");
    let source_year = 2025;
    let target_year = 2024;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    {
        let conn = connection::open_rw(&source_path).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 7)",
            [from],
        )
        .unwrap();
    }
    {
        let conn = connection::open_rw(&target_path).unwrap();
        connection::ensure_schema(&conn, target_year).unwrap();
    }
    let batch = snapshot_archive_range(
        &connection::open_ro(&source_path).unwrap(),
        source_year,
        from,
        to,
    )
    .unwrap();

    // 模拟目标库已提交、进程在源库 DELETE 前崩溃。
    {
        let conn = connection::open_rw(&target_path).unwrap();
        conn.execute(
            "ATTACH DATABASE ?1 AS source",
            [source_path.to_str().unwrap()],
        )
        .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) SELECT date_key, count FROM source.daily_counts \
             WHERE date_key >= ?1 AND date_key < ?2",
            rusqlite::params![from, to],
        )
        .unwrap();
        write_archive_batch(&conn, &batch).unwrap();
        conn.execute_batch("COMMIT; DETACH DATABASE source;")
            .unwrap();
    }
    // 崩溃后又追加了 3 条：重试只能扣掉已归档的 7 条，不能把新增的一起删掉。
    {
        let conn = connection::open_rw(&source_path).unwrap();
        conn.execute(
            "UPDATE daily_counts SET count=count+3 WHERE date_key=?1",
            [from],
        )
        .unwrap();
    }
    assert!(archive_year_range(target_year, source_year, from, to));
    let target_count: i64 = connection::open_ro(&target_path)
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [from],
            |r| r.get(0),
        )
        .unwrap();
    let source_count: i64 = connection::open_ro(&source_path)
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [from],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target_count, 7, "重试不能把旧批次再加一遍");
    assert_eq!(source_count, 3, "新增数据必须留在源库等下一批");

    assert!(archive_year_range(target_year, source_year, from, to));
    let target_count: i64 = connection::open_ro(&target_path)
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [from],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target_count, 10, "下一批只应追加剩下的 3 条");
    assert!(!range_has_rows(&connection::open_ro(&source_path).unwrap(), from, to).unwrap());
}

#[test]
fn reset_finishes_a_pending_archive_batch_before_clearing_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_reset_retry");
    let source_year = 2025;
    let target_year = 2024;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    {
        let conn = connection::open_rw(&source_path).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 7)",
            [from],
        )
        .unwrap();
    }
    {
        let conn = connection::open_rw(&target_path).unwrap();
        connection::ensure_schema(&conn, target_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 7)",
            [from],
        )
        .unwrap();
    }
    let batch = snapshot_archive_range(
        &connection::open_ro(&source_path).unwrap(),
        source_year,
        from,
        to,
    )
    .unwrap();
    write_archive_batch(&connection::open_rw(&target_path).unwrap(), &batch).unwrap();

    assert!(!reset_all_data().incomplete());
    assert!(!range_has_rows(&connection::open_ro(&source_path).unwrap(), from, to).unwrap());
    assert!(!range_has_rows(&connection::open_rw(&target_path).unwrap(), from, to).unwrap());
    assert!(
        read_archive_batch(&connection::open_rw(&target_path).unwrap(), &batch.key())
            .unwrap()
            .is_none()
    );
}

/// 造一份「目标库已提交、源库还没扣减」的现场：源库一行 `(count, seconds)`，
/// 目标库已经含这批数据、且带着同一份批次标记（＝进程在源库清理前崩掉）。
fn stage_committed_archive(
    source_year: i32,
    target_year: i32,
    from: i64,
    to: i64,
    row: (i64, i64),
) -> ArchiveBatch {
    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    {
        let conn = connection::open_rw(&source_path).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) VALUES (?1, ?2, ?3)",
            rusqlite::params![from, row.0, row.1],
        )
        .unwrap();
    }
    {
        let conn = connection::open_rw(&target_path).unwrap();
        connection::ensure_schema(&conn, target_year).unwrap();
    }
    let batch = snapshot_archive_range(
        &connection::open_ro(&source_path).unwrap(),
        source_year,
        from,
        to,
    )
    .unwrap();
    {
        let conn = connection::open_rw(&target_path).unwrap();
        conn.execute(
            "ATTACH DATABASE ?1 AS source",
            [source_path.to_str().unwrap()],
        )
        .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) \
             SELECT date_key, count, seconds FROM source.daily_counts \
              WHERE date_key >= ?1 AND date_key < ?2",
            rusqlite::params![from, to],
        )
        .unwrap();
        write_archive_batch(&conn, &batch).unwrap();
        conn.execute_batch("COMMIT; DETACH DATABASE source;")
            .unwrap();
    }
    batch
}

/// 崩溃留下的批次标记要在启动时收尾，哪怕源库已经不是"当年库"、常规归档再也走不到它。
///
/// 跨年重启正是最难看见的那种：标记在 2024 年库里，源数据留在 2025 年库里，
/// 而启动时的归档只从当年库出发 —— 不收尾就等于两个库各留一份、总计翻倍。
#[test]
fn startup_sweep_finishes_a_pending_batch_whose_source_year_is_already_past() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_startup_sweep");
    let source_year = 2025;
    let target_year = 2024;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let batch = stage_committed_archive(source_year, target_year, from, to, (7, 700));

    // 归档开关关着也别跳过：这一半已经提交进目标库了，必须补完。
    check_yearly_archive(false);

    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    assert!(!range_has_rows(&connection::open_ro(&source_path).unwrap(), from, to).unwrap());
    assert!(
        read_archive_batch(&connection::open_rw(&target_path).unwrap(), &batch.key())
            .unwrap()
            .is_none(),
        "收尾之后标记要删掉，不然每次启动都重做一遍"
    );
    let kept: i64 = connection::open_ro(&target_path)
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [from],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 7, "目标库那份是已经提交的，收尾不能连它一起清");
}

/// 对账要扣掉**已归档的那一份**（count 与 seconds 一起），并盖缩减标记。
///
/// 快照之后同一 date_key 还会继续增长（跨年那几小时里写线程照常记账），
/// 只按 count 扣会把这批数据的活跃时长留在源库里，两边各算一遍。
#[test]
fn finishing_a_pending_batch_subtracts_the_archived_seconds_and_marks_the_shrink() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_sweep_partial");
    let source_year = Local::now().year();
    let target_year = source_year - 1;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(target_year, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(source_year, 1, 1).unwrap());
    let batch = stage_committed_archive(source_year, target_year, from, to, (7, 700));
    connection::open_rw(&paths::year_db_path(source_year))
        .unwrap()
        .execute(
            "UPDATE daily_counts SET count=count+3, seconds=seconds+300 WHERE date_key=?1",
            [from],
        )
        .unwrap();

    check_yearly_archive(false);

    let (count, seconds): (i64, i64) = connection::open_ro(&paths::year_db_path(source_year))
        .unwrap()
        .query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
            [from],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (count, seconds),
        (3, 300),
        "对账只该扣走已归档的那一份，count 与 seconds 都要扣"
    );
    assert!(
        expected_shrink_marker().exists(),
        "当年库被扣减后要盖缩减标记，否则下一次备份报假骤降并冻结轮转"
    );
    assert!(read_archive_batch(
        &connection::open_rw(&paths::year_db_path(target_year)).unwrap(),
        &batch.key()
    )
    .unwrap()
    .is_none());
}

#[test]
fn archive_merges_into_existing_target_rows() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_merge");

    let k = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 7, 1).expect("date"));
    // 目标库（2024）已有同一天的行（历史遗留/跨年误写）
    let target = connection::open_rw(&paths::year_db_path(2024)).unwrap();
    connection::ensure_schema(&target, 2024).unwrap();
    target
        .execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 5)",
            [k],
        )
        .unwrap();
    drop(target);
    // 源库（2025）里也有这一天
    let source = connection::open_rw(&paths::year_db_path(2025)).unwrap();
    connection::ensure_schema(&source, 2025).unwrap();
    source
        .execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 7)",
            [k],
        )
        .unwrap();
    drop(source);

    let y0 = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 1, 1).expect("date"));
    let y1 = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).expect("date"));
    assert!(
        archive_year_range(2024, 2025, y0, y1),
        "同 date_key 冲突时必须靠 UPSERT 合并完成归档，而不是回滚"
    );

    let merged: i64 = connection::open_ro(&paths::year_db_path(2024))
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [k],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(merged, 12, "已存在的行应合并计数（5 + 7）");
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

/// 备份失败时不得留下半成品（半成品会占轮转名额、顶掉好备份）。    #[test]
/// 已停用插件的数据不参与备份（可用 backup_disabled_plugins 强制全量）。
///
/// 回归：此前只看文件在不在，插件关掉后其库仍被反复备份、白占轮转名额 ——
/// 用户看到的现象是「插件都关了，备份里还有番茄钟/定时任务/Edge 历史」。
#[test]
fn disabled_plugin_data_skipped_in_backup() {
    let disabled = vec![
        "pomodoro_plugin".to_string(),
        "scheduler_plugin".to_string(),
        "edge_history_plugin".to_string(),
    ];
    assert!(
        should_backup_aux("accounting_plugin", &disabled, false),
        "启用中的插件照常备份"
    );
    assert!(!should_backup_aux("pomodoro_plugin", &disabled, false));
    assert!(!should_backup_aux("edge_history_plugin", &disabled, false));
    assert!(
        should_backup_aux("pomodoro_plugin", &disabled, true),
        "backup_disabled_plugins=true 时强制全量"
    );
    assert!(
        should_backup_aux("scheduler_plugin", &[], false),
        "无停用项时全部备份"
    );

    // 停用列表解析：逗号分隔 + 空白容错（与 plugins::manager 同语义）
    // test_app_dir 会切全局 app_dir，所以这里也得持串行锁；目录由它的 Drop 回收
    // （原来这个用例不碰 app_dir，收尾那行手写 remove_dir_all 在只读连接未放时
    // 会静默失败，每轮留一个目录）
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("disabled");
    let cfg_path = _tmp.path().join("config.ini");
    std::fs::write(&cfg_path, "[plugins]\ndisabled = a_plugin, b_plugin ,\n").unwrap();
    let cfg = FocusFlowConfig::load(&cfg_path).unwrap();
    assert_eq!(
        disabled_plugin_stems(&cfg),
        vec!["a_plugin".to_string(), "b_plugin".to_string()]
    );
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
    let found: Vec<String> = aux_paths.into_iter().map(|(n, _, _)| n).collect();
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

    // 停用跳过认两种写法：库名与插件文件名同名，或插件文件叫 `<库名>_plugin`
    let disabled = vec!["accounting_plugin".to_string(), "newtool".to_string()];
    assert!(
        !should_backup_aux("accounting", &disabled, false),
        "随包那批的旧写法（插件文件带 _plugin 后缀）必须还能认出停用"
    );
    assert!(
        !should_backup_aux("newtool", &disabled, false),
        "新插件库与插件同名 ⇒ 停用也要认"
    );
    assert!(
        should_backup_aux("edge_history", &disabled, false),
        "没停用的照常备份"
    );
    assert!(
        should_backup_aux("accounting", &disabled, true),
        "backup_disabled_plugins=true 时强制全量"
    );
    // 认不出主人的那个库**不许**被跳过：认不出顶多多占一格名额，跳过是丢数据
    assert!(
        should_backup_aux("unknown_tool", &disabled, false),
        "停用列表里没有的名字必须照常备份（不能把认不出折成停用）"
    );
}

/// 随包的四个附属库名字仍然对得上盘上的插件文件（改名要在这里红，别静默退化）。
#[test]
fn aux_db_plugin_stems_match_plugin_files() {
    for name in ["accounting", "pomodoro", "scheduler", "edge_history"] {
        let stem = format!("{name}_plugin");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("plugins")
            .join(format!("{stem}.lua"));
        assert!(
            path.exists(),
            "附属库 {name} 对应的插件文件不存在: {}（改名后停用跳过这一条会认不出）",
            path.display()
        );
        // 反向腿：这条判据本身要能被满足 —— 停用那一项必须真能命中这个名字
        let disabled = vec![stem.clone()];
        assert!(
            !should_backup_aux(name, &disabled, false),
            "停用 {stem} 之后，库 {name} 却没被跳过 ⇒ 两边对不上"
        );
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
    let disabled = vec!["off_plugin".to_string()];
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
    // `disabled` 这一头只用来证明"这里没有读它"：把它交给附属库那条会跳，交给状态这条不跳
    assert!(
        !should_backup_aux("off_plugin", &disabled, false),
        "对照臂失效：附属库那侧现在不认停用了，那这两条规则就没在分开了"
    );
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

    rotate_backups(policy, true);
    assert_eq!(
        std::fs::read_dir(paths::backup_dir()).unwrap().count(),
        10,
        "冻结时不得删除任何备份"
    );

    rotate_backups(policy, false);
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

/// 往年数据只在设备明细里时也必须被归档；归档不得顺手造出空年度库。
///
/// 两处回归：
/// 1. 陈旧判定原先只查 daily_counts，而 `record_device` 从不写它 —— 于是
///    「只有设备行留在上一年库中」的数据永远判成无需归档，而按日期的查询
///    只去 2022 库里找，那批计数就永久不可见。
/// 2. 归档范围是 `first_stale_year..source_year` 的连续年份，而
///    `archive_year_range` 一进来就 `open_rw` 目标库 —— 2025 库里只有 2022
///    的数据时，会连带建出 focusflow_2023.db / _2024.db 两个空壳，此后
///    永久出现在 available_years() 里、白占备份轮转名额，每个还各挨一次
///    VACUUM。
#[test]
fn stale_device_only_rows_archive_without_creating_empty_year_dbs() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_gap");

    let source_year = 2025;
    let stale_year = 2022;
    // 取 6 月：避开 1 月 1 日，免得日期换算的时区边界干扰本用例
    let stale_dk =
        queries::day_key_of_date(NaiveDate::from_ymd_opt(stale_year, 6, 1).expect("date"));
    {
        let conn = connection::open_rw(&paths::year_db_path(source_year)).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        // 只插设备明细，daily_counts 一行都没有；devices 字典故意留空，
        // 归档侧应自动补占位登记而不是静默丢掉这行
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 7, 99)",
            [stale_dk],
        )
        .unwrap();
    }
    queries::invalidate_years_cache();

    assert!(
        archive_stale_years(source_year),
        "往年数据只存在于 device_counts 时也必须触发归档"
    );

    for gap in (stale_year + 1)..source_year {
        assert!(
            !paths::year_db_path(gap).exists(),
            "{gap} 年没有任何数据，不该被建出空库"
        );
    }
    assert!(
        paths::year_db_path(stale_year).exists(),
        "{stale_year} 年有数据，应建库并迁入"
    );

    let moved: i64 = connection::open_ro(&paths::year_db_path(stale_year))
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM device_counts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(moved, 99, "设备计数应搬到目标年库");
    let left: i64 = connection::open_ro(&paths::year_db_path(source_year))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0, "源库里的往年设备行应已清空");

    // 生产路径由 check_yearly_archive 在迁移成功后负责失效；这里直接调
    // archive_stale_years，就得自己补这一步（否则读到的是归档前快照流程
    // 顺手填进 TTL 缓存的旧年份列表）
    queries::invalidate_years_cache();
    let years = queries::available_years();
    assert!(
        years.contains(&stale_year),
        "迁入数据的那一年必须在年份列表里: {years:?}"
    );
    // 源库这一整年本来只有那一条被搬走的设备行，归档后它一行聚合数据都不剩
    // （上面 left == 0 已经证明）。available_years() 现在会滤掉这种空壳，
    // 所以「文件还在、没被误删」这件事直接按文件断言 —— 它本来也不该由
    // 年份列表来代证。
    assert!(
        paths::year_db_path(source_year).exists(),
        "{source_year} 年的库文件不该被归档顺手删掉"
    );
    for gap in (stale_year + 1)..source_year {
        assert!(
            !years.contains(&gap),
            "available_years 不该混进空年份 {gap}: {years:?}"
        );
    }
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

/// backup/ 里有几份备份库（只数 .db，SUSPECT 说明等旁证文件不算）。
fn backup_db_count() -> usize {
    std::fs::read_dir(paths::backup_dir())
        .map(|it| {
            it.flatten()
                .filter(|e| {
                    e.path()
                        .file_name()
                        .map(|n| n.to_string_lossy().ends_with(".db"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0)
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

/// 退出时把记下的一批文件恢复可写。
///
/// 必须恢复：临时目录是 `TestAppDir::drop` 删的，留一个只读文件在里头
/// `remove_dir_all` 就会失败 —— 那是本仓测过好几轮的 `%TEMP%` 泄漏路径。
struct RestoreWritable(Vec<std::path::PathBuf>);
impl Drop for RestoreWritable {
    // clippy 不让 set_readonly(false)：在 Unix 上它会把权限一律设成 0o666 而不是
    // 还原原值。这里只在 Windows 的测试里成对使用（先 true 后 false），且目录本身就是
    // 用完即删的临时程序目录，不存在"误放开别人文件"的口子。
    #[allow(clippy::permissions_set_readonly_false)]
    fn drop(&mut self) {
        for p in &self.0 {
            if let Ok(mut perm) = std::fs::metadata(p).map(|m| m.permissions()) {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
            }
        }
    }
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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

/// 某个年度库里那一天在 `daily_counts` 的合计（0 = 那一行不在这套库里）。
fn sum_of_day(path: std::path::PathBuf, dk: i64) -> i64 {
    let conn = connection::open_ro(&path).expect("读年度库");
    conn.query_row(
        "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
        [dk],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

/// 1970 年之前的记录要按**真实年份**归库，而不是一句「解不出日期」就跳过整轮。
///
/// `day_key_of_ts` 用的是 `div_euclid`，1970 年前的瞬时本来就算得出负序号
/// （旧版 Python 库导入、或系统时钟被调到 1970 前）。旧实现 `day_key_to_date` 里
/// 的 `u64::try_from(...).ok()?` 把它们全折成 None ⇒ 归档算不出目标年份、整轮 no-op，
/// 而那些行却照常进总计 —— 「总数」与「每日序列之和」从此永远差这一截。
#[test]
fn pre_epoch_records_archive_into_their_real_year_databases() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_pre_epoch");

    let source_year = 2025;
    let d1969 = NaiveDate::from_ymd_opt(1969, 6, 15).expect("date");
    let d2024 = NaiveDate::from_ymd_opt(2024, 3, 1).expect("date");
    let dk1969 = queries::day_key_of_date(d1969);
    let dk2024 = queries::day_key_of_date(d2024);
    assert!(dk1969 < 0, "前提：1969-06-15 的序号要是负数，实得 {dk1969}");
    {
        let path = paths::year_db_path(source_year);
        let conn = connection::open_rw(&path).expect("建源库");
        connection::ensure_schema(&conn, source_year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 9)",
            [dk1969],
        )
        .expect("插一行 1969 年的聚合");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 11)",
            [dk2024],
        )
        .expect("插一行 2024 年的聚合");
    }
    queries::invalidate_years_cache();

    let (migrated, logs) = crate::logger::capture_logs(|| archive_stale_years(source_year));
    assert!(migrated, "1969 与 2024 两笔都该迁走");
    assert_eq!(
        sum_of_day(paths::year_db_path(1969), dk1969),
        9,
        "1969 年库要真拿到那一笔",
    );
    assert_eq!(
        sum_of_day(paths::year_db_path(2024), dk2024),
        11,
        "2024 年库同理",
    );
    assert_eq!(
        sum_of_day(paths::year_db_path(source_year), dk1969),
        0,
        "源库里不能再留着 1969 那一行",
    );
    assert_eq!(sum_of_day(paths::year_db_path(source_year), dk2024), 0);
    assert!(
        logs.iter().any(|l| l.contains("1969-06-15")),
        "搬之前要把这批来源说出来，否则用户不知道 `focusflow_1969.db` 是哪来的: {logs:?}",
    );
    // 中间那些没有数据的年份不能留下空壳库：`archive_year_range` 是先判有行、
    // 后建目标库的，这条腿钉的就是那个顺序。
    let mut shells: Vec<String> = std::fs::read_dir(paths::data_dir())
        .expect("读数据目录")
        .flatten()
        .filter_map(|e| paths::is_year_db_file(&e.path()))
        .map(|y| y.to_string())
        .collect();
    shells.sort();
    let want = vec!["1969".to_string(), "2024".to_string(), "2025".to_string()];
    assert_eq!(shells, want, "归档只能在真有数据的那几年建库");
}

/// 说过「开始归档…」之后不许闭嘴：源库不在原位要点名是哪一年、哪个路径。
///
/// 旧写法 `if !source_path.exists() { return false; }` 一次顶掉了三件事：源库读得动、
/// 确认不在原位、**这一次问不出**（移动盘休眠／同步盘正握着／杀软首扫）。后两种都静默
/// 返回，而那批早于本年的行留在当前库里，下次启动重跑一遍、再静默一遍。
/// 三条腿各管一头：库不在要出声；库在、里面没有往年数据时仍要安静；
/// **这一次问不出**要按第三种说法念（不许念成「不在原位」那句关于用户历史的断言）。
#[test]
fn a_missing_source_year_is_said_out_loud_after_the_archive_promise() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_missing_source");

    // ① 数据目录是空的 ⇒ 确认没有 ⇒ 要说清是哪一年的库不在原位
    let (migrated, logs) = crate::logger::capture_logs(|| archive_stale_years(2025));
    assert!(!migrated, "源库不在 ⇒ 什么都没迁");
    assert!(
        logs.iter().any(|l| l.contains("2025 年库不在原位")),
        "要点名是哪一年的库不在，实得 {logs:?}"
    );

    // ② 对照腿：库在、里面只有本年的数据 ⇒ 照样是 false，但这一支该安静
    let path = paths::year_db_path(2025);
    let y0 = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).expect("date"));
    let dk = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 6, 1).expect("date"));
    assert!(
        dk >= y0,
        "前提：这一行要落在 2025 年内，实得 dk={dk} y0={y0}"
    );
    {
        let conn = connection::open_rw(&path).expect("建源库");
        connection::ensure_schema(&conn, 2025).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 3)",
            [dk],
        )
        .expect("插一行本年的聚合");
        drop(conn);
    }
    let (m2, logs2) = crate::logger::capture_logs(|| archive_stale_years(2025));
    assert!(!m2, "只有本年的数据 ⇒ 没有往年要迁");
    assert!(
        !logs2.iter().any(|l| l.contains("不在原位")),
        "库在的时候不许喊不在，实得 {logs2:?}"
    );

    // ③ 第三种结局：**这一次 stat 自己问不出**。旧形态是被 `exists()` 读成"没有这个文件"，
    // 于是那一轮喊的是「年库不在原位」——一句关于用户历史的假话，而文件其实躺在原地。
    // 这一臂原先登记为眼验（"要 ACL 拒绝或占位盘"），现量推翻了那句：自指 junction 让
    // `metadata` 报 os error 1921，正是这一臂的形状（工装 `paths::test_self_loop_junction`）。
    crate::db::connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("换夹具前要拿掉那一年那份合法的库");
    if !crate::paths::test_self_loop_junction(&path) {
        eprintln!("这台机器建不出自指 junction，第③臂跳过（不是测过了）");
        return;
    }
    let (m3, logs3) = crate::logger::capture_logs(|| archive_stale_years(2025));
    let shown3 = logs3.join("\n");
    assert!(!m3, "问不出时本轮什么都不动");
    assert!(
        shown3.contains("说不出 2025 年库在不在"),
        "第三种结局要按第三种说法念，实得 {shown3}"
    );
    assert!(
        !shown3.contains("不在原位"),
        "问不出不许念成「确认不在原位」——那是替用户断言文件不在: {shown3}"
    );
    assert!(
        shown3.contains("未做任何改动"),
        "要说出这一轮没动过数据，下次启动还会再试: {shown3}"
    );
}

/// 接线判据：源库那一问不许再用 `exists()` 猜，且两种"做不成"都要带原因。
///
/// 上面那条用例的三腿现在把三种结局都钉住了（第③臂用的是自指 junction，os error 1921），
/// 这条判据守的是另一头：**共用的尺子只许问一次**（`year_db_presence(&source_path)`
/// 恰好一份）与两种"做不成"各带各的原因 —— 有人把第③臂的措辞改掉时，行为用例红在这里，
/// 而把尺子换回 `exists()` 时两条一起红。
#[test]
fn the_archive_still_asks_the_source_year_in_three_states() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("pub fn archive_stale_years(")
        .expect("归档函数找不到了");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!code.contains(".exists()"), "源库在不在不许用 exists() 猜");
    assert_eq!(
        code.matches("year_db_presence(&source_path)").count(),
        1,
        "那一问只许走共用的尺子，且恰好一次"
    );
    assert!(
        code.contains("说不出") && code.contains("不在原位"),
        "两种做不成都要各自说出原因"
    );
}

/// 序号**超出可换算范围**时仍然要出声并跳过这一轮。负数如今解得开了，这一支只剩
/// 「真的猜不出年份」那种脏值：宁可留着不迁，也不替它编一个年份 —— 归档是破坏性的，
/// 搬错一年就等于把数据写进另一本账。
#[test]
fn a_date_key_beyond_the_calendar_range_is_skipped_and_said_out_loud() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_unbounded_dk");

    let source_year = 2025;
    let wild_dk: i64 = -100_000_000;
    assert_eq!(
        queries::day_key_to_date(wild_dk),
        None,
        "前提：这个序号确实超出 `NaiveDate` 能表示的范围",
    );
    {
        let path = paths::year_db_path(source_year);
        let conn = connection::open_rw(&path).expect("建源库");
        connection::ensure_schema(&conn, source_year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 7)",
            [wild_dk],
        )
        .expect("插一行超出范围的 date_key");
    }
    queries::invalidate_years_cache();

    let conn = connection::open_ro(&paths::year_db_path(source_year)).expect("开源库");
    let y0 = queries::day_key_of_date(NaiveDate::from_ymd_opt(source_year, 1, 1).expect("date"));
    assert_eq!(
        min_stale_date_key(&conn, y0).unwrap(),
        Some(wild_dk),
        "前提：它要真的算成早于本年",
    );
    drop(conn);

    let (migrated, logs) = crate::logger::capture_logs(|| archive_stale_years(source_year));
    assert!(!migrated, "解不出年份时不能假装迁完了");
    assert_eq!(
        sum_of_day(paths::year_db_path(source_year), wild_dk),
        7,
        "被跳过的那一行必须原样留着",
    );
    assert!(
        logs.iter()
            .any(|l| l.contains(&wild_dk.to_string()) && l.contains("超出可换算的日期范围")),
        "这一轮的失败必须出声（同文件探测失败那支就会 error!）: {logs:?}",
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let prod: String = src[..cut]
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

/// 导入/换目录留下的整库副本按组保留最近三份；旧的连 sidecar 一起删，
/// 不匹配标记的文件（`.db` 主库、非库名）一律不动。
#[test]
fn side_archives_are_pruned_to_the_newest_three_per_group() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_prune");
    let data = crate::paths::data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let write = |name: &str| {
        let p = data.join(name);
        std::fs::write(&p, b"db").unwrap();
        p
    };
    let mut import: Vec<std::path::PathBuf> = (1..=5)
        .map(|i| {
            write(&format!(
                "focusflow_accounting.db.import-backup-20260101_00000000{i}"
            ))
        })
        .collect();
    let oldest_wal = data.join(format!("{}-wal", import[0].to_string_lossy()));
    std::fs::write(&oldest_wal, b"wal").unwrap();
    import.sort();
    let pre = write("focusflow_2025.db.pre-switch-20260101_000000001");
    write("focusflow_2025.db.pre-switch-20260101_000000002");
    let decoy = write("notes.import-backup-20260101_000000000");
    let current = write("focusflow_accounting.db");

    let (removed, kept, bytes) = prune_side_archives(3).expect("数据目录读得出来");
    assert_eq!(removed, 2, "每组只该删超出三份的那两份");
    assert_eq!(kept, 5, "3 份导入留档 + 2 份换目录留档");
    assert!(bytes > 0);
    assert!(!import[0].exists(), "最旧的一份该删");
    assert!(!oldest_wal.exists(), "删主档时 sidecar 也要带走");
    assert!(import[4].exists(), "最新的一份必须保留");
    assert!(pre.exists(), "不足三份的组一份都不删");
    assert!(decoy.exists(), "不是库名 + 标记的文件不许动");
    assert!(current.exists(), "现行库不许动");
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let prod = &src[..cut];
    let at = prod
        .find("for (name, stem, src) in aux_paths")
        .expect("附属库备份循环不见了");
    let window: String = prod[at..].chars().take(320).collect();
    assert!(
        window.contains("aux_missing_note") && window.contains("failed.push(note)"),
        "附属库消失又被折成静默 continue 了: {window}"
    );
}
