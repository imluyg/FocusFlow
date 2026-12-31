#![allow(unused_imports)]

use super::super::reset::*;
use super::super::*;
use super::support::*;

/// 接线腿：`COMMIT` 之后的收尾步骤不许再把错误往上抛。
///
/// 归档已经提交成功，DETACH 失败只该出声；往上抛会让调用方以为"没搬成"，
/// 连带跳过 `mark_expected_year_shrink()` —— 下一次备份就拿归档**前**的基线比总量，
/// 一句假"骤降" + 轮转被冻结（旧备份不再回收）。真让 DETACH 失败要在真机上把源库
/// 锁住才造得出，无头环境给不出那个形态 ⇒ 这里钉形状，行为那半登记为眼验项。
#[test]
fn post_commit_cleanup_does_not_retract_a_committed_archive() {
    let prod = prod_src();
    let at = prod
        .find("fn archive_year_range(")
        .expect("归档函数找不到了");
    let rest = &prod[at..];
    // O1.2 拆分后归档函数在 `archive.rs` 里且已升为 `pub(crate) fn`：两种行首都认。
    let end = ["\nfn ", "\npub(crate) fn "]
        .iter()
        .filter_map(|m| rest.find(m))
        .min()
        .expect("归档函数之后没有顶层函数了");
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

/// 源库已经扣过、目标库批次标记却没删掉时，重试不能再扣一遍：
/// 快照之后源库同一区间新写入的数据会被第二次扣减直接删掉。
#[test]
fn a_retried_pending_batch_does_not_deduct_new_source_rows_twice() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_reconcile_twice");
    let source_year = 2025;
    let target_year = 2024;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(2024, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    let batch = stage_committed_archive(source_year, target_year, from, to, (7, 700));
    // 目标库已提交后，源库同一区间又新写了 3 条。
    connection::open_rw(&source_path)
        .unwrap()
        .execute(
            "UPDATE daily_counts SET count=count+3 WHERE date_key=?1",
            [from],
        )
        .unwrap();
    // 第一次对账成功扣掉 7；随后目标库批次标记没能删掉（崩溃/写失败）。
    let moved = reconcile_archive_source(&source_path, &batch, target_year).expect("首次对账");
    assert_eq!(moved, batch.row_count());
    assert_eq!(sum_of_day(source_path.clone(), from), 3);

    // 重试同一批：只该把剩下的 3 条留给下一批，不能再扣一次。
    assert!(archive_year_range(target_year, source_year, from, to));
    assert_eq!(
        sum_of_day(source_path.clone(), from),
        3,
        "已经扣过的批次不能把快照之后新增的 3 条再扣掉"
    );
    assert_eq!(
        sum_of_day(target_path.clone(), from),
        7,
        "重试不能把旧批次再加一遍"
    );
    assert!(
        read_archive_batch(&connection::open_rw(&target_path).unwrap(), &batch.key())
            .unwrap()
            .is_none(),
        "收尾完成后目标库批次标记要删掉"
    );

    // 下一批再把剩下的 3 条搬走，证明新增数据没有丢。
    assert!(archive_year_range(target_year, source_year, from, to));
    assert_eq!(
        sum_of_day(target_path, from),
        10,
        "下一批只应追加剩下的 3 条"
    );
    assert_eq!(sum_of_day(source_path, from), 0);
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

/// 对账不能把「归档快照之后只新增了活跃时长」的当天行整行删掉。
///
/// 源库原本是 `(count=7, seconds=700)`，这 700 秒已经归档进目标库；快照提交之后
/// 只新增了 300 秒活跃时长、没有新增按键。旧实现的 DELETE 只看 `count<=0`，
/// UPDATE 扣成 `(0, 300)` 后立刻把整行删掉 —— 新写入的 300 秒活跃时长永久丢失。
/// 同族 `delete_key_today` 早已按「count 归零但 seconds 还在时保留该行」处理。
#[test]
fn finishing_a_pending_batch_keeps_seconds_added_after_the_snapshot() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("archive_sweep_seconds_only");
    let source_year = Local::now().year();
    let target_year = source_year - 1;
    let from = queries::day_key_of_date(NaiveDate::from_ymd_opt(target_year, 1, 1).unwrap());
    let to = queries::day_key_of_date(NaiveDate::from_ymd_opt(source_year, 1, 1).unwrap());
    let batch = stage_committed_archive(source_year, target_year, from, to, (7, 700));
    connection::open_rw(&paths::year_db_path(source_year))
        .unwrap()
        .execute(
            "UPDATE daily_counts SET seconds=seconds+300 WHERE date_key=?1",
            [from],
        )
        .unwrap();

    check_yearly_archive(false);

    let row = connection::open_ro(&paths::year_db_path(source_year))
        .unwrap()
        .query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
            [from],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        );
    let (count, seconds) =
        row.expect("归档后只剩纯活跃时长的当天行被整行删掉了，新增的 300 秒活跃时长丢失");
    assert_eq!(
        (count, seconds),
        (0, 300),
        "只该扣掉已归档的 700 秒，快照之后新增的 300 秒必须留下"
    );
    assert!(
        read_archive_batch(
            &connection::open_rw(&paths::year_db_path(target_year)).unwrap(),
            &batch.key()
        )
        .unwrap()
        .is_none(),
        "批次已成功收尾，标记要清掉"
    );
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

/// 合法但早于 1000 年的日期（SQLite/chrono 解得开，年度库文件名却不认）：
/// 不许归档进 `focusflow_999.db` 那种所有读取方都看不见的库。和「超出可换算范围」
/// 同一口径：整轮跳过、所有往年行原样留在源库、日志点名原因（否则每次启动都会为
/// 这行拍一次整库快照再空跑上千个年份）。
#[test]
fn a_valid_date_before_year_1000_is_kept_in_source_and_said_out_loud() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_pre_1000");

    let source_year = 2025;
    let d999 = NaiveDate::from_ymd_opt(999, 6, 15).expect("date");
    let d2024 = NaiveDate::from_ymd_opt(2024, 3, 1).expect("date");
    let dk999 = queries::day_key_of_date(d999);
    let dk2024 = queries::day_key_of_date(d2024);
    {
        let path = paths::year_db_path(source_year);
        let conn = connection::open_rw(&path).expect("建源库");
        connection::ensure_schema(&conn, source_year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 7)",
            [dk999],
        )
        .expect("插一行 999 年的聚合");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 11)",
            [dk2024],
        )
        .expect("插一行 2024 年的聚合");
    }
    queries::invalidate_years_cache();

    let (migrated, logs) = crate::logger::capture_logs(|| archive_stale_years(source_year));
    assert!(!migrated, "存在无法归档的早于千年行 ⇒ 整轮跳过，不假装迁完");
    assert_eq!(
        sum_of_day(paths::year_db_path(source_year), dk999),
        7,
        "999 年那笔无法归档，必须原样留在源库，不能被扣掉"
    );
    assert_eq!(
        sum_of_day(paths::year_db_path(source_year), dk2024),
        11,
        "整轮跳过时其它往年行也不动（和超出日历范围那支同口径）"
    );
    assert!(
        !paths::year_db_path(999).exists(),
        "不得造出所有读取方都不认的 focusflow_999.db"
    );
    assert!(
        !paths::year_db_path(2024).exists(),
        "整轮跳过时不得只迁走一部分往年年份"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("早于 1000 年") && l.contains("999-06-15")),
        "这批行为什么没归档必须出声: {logs:?}"
    );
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
    let prod = prod_src();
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

/// 旧年度库缺设备两张表（2026-09-21 之前的形态）时，归档探测不能因此整轮失败：
/// 归档自己要先补 schema，再遍历 DATA_TABLES 探最早日期；否则往年行留在错误年份的
/// 库里，按日期查询找不到，而启动稍后的设备键迁移补表时归档检查已经结束。
#[test]
fn archiving_self_upgrades_a_source_missing_device_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("archive_old_schema");
    let source_year = Local::now().year() - 1;
    let stale_year = source_year - 1;
    let stale_dk =
        queries::day_key_of_date(NaiveDate::from_ymd_opt(stale_year, 6, 1).expect("date"));
    let path = paths::year_db_path(source_year);
    {
        let conn = connection::open_rw(&path).expect("建源库");
        connection::ensure_schema(&conn, source_year).expect("建表");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 9)",
            [stale_dk],
        )
        .expect("插一行往年聚合");
        conn.execute("DROP TABLE device_key_counts", [])
            .expect("退回旧形态");
        conn.execute("DROP TABLE device_counts", [])
            .expect("退回旧形态");
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    assert!(
        !connection::table_exists_readonly(&path, "device_counts"),
        "夹具前提：device_counts 确实不在了"
    );
    queries::invalidate_years_cache();

    let (migrated, logs) = crate::logger::capture_logs(|| archive_stale_years(source_year));
    assert!(migrated, "旧库缺设备表时归档仍应成功；logs={logs:?}");
    assert_eq!(
        sum_of_day(paths::year_db_path(stale_year), stale_dk),
        9,
        "往年的行要真的迁到对应年份库"
    );
    assert_eq!(
        sum_of_day(path.clone(), stale_dk),
        0,
        "源库里不能继续留着已归档的行"
    );
    assert!(
        connection::table_exists_readonly(&path, "device_counts")
            && connection::table_exists_readonly(&path, "device_key_counts"),
        "归档应先把旧库缺的设备两张表补上"
    );
    assert!(
        !logs.iter().any(|l| l.contains("探测失败")),
        "补表后不能再报探测失败: {logs:?}"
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
