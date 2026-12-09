use super::*;
use chrono::Datelike;

/// 旧形态（统计表直接存 device_key 文本）→ 整数 id 字典的自动迁移。
///
/// 旧形态每行都要重复存 84~151 字符的设备实例路径（实测 200~300B/行，
/// 设备明细表一年涨 4~7MB），迁移必须保住行数、计数与设备归属。
#[test]
fn migrates_legacy_device_key_tables_to_ids() {
    let dir = std::env::temp_dir().join("ff_rs_db_migrate_devices");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("focusflow_2026.db");
    std::fs::remove_file(&path).ok();

    let conn = open_rw(&path).unwrap();
    // 旧形态 schema（设备字典化之前）
    conn.execute_batch(
        "CREATE TABLE devices (device_key TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL) WITHOUT ROWID;
         CREATE TABLE device_counts (
            date_key INTEGER NOT NULL, device_key TEXT NOT NULL, count INTEGER NOT NULL,
            PRIMARY KEY (date_key, device_key)) WITHOUT ROWID;
         CREATE TABLE device_key_counts (
            date_key INTEGER NOT NULL, device_key TEXT NOT NULL, key_name TEXT NOT NULL,
            count INTEGER NOT NULL, PRIMARY KEY (date_key, device_key, key_name)) WITHOUT ROWID;",
    )
    .unwrap();
    let kb = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
    conn.execute(
        "INSERT INTO devices (device_key, name, kind) VALUES (?1, 'HID 键盘 · 046D/C52B', 'keyboard')",
        [kb],
    )
    .unwrap();
    conn.execute("INSERT INTO device_counts VALUES (20716, ?1, 12)", [kb])
        .unwrap();
    conn.execute(
        "INSERT INTO device_key_counts VALUES (20716, ?1, '空格', 7)",
        [kb],
    )
    .unwrap();
    // 孤儿：只有统计行、登记表里没有（归档早于设备登记表落地的历史库）
    conn.execute(
        "INSERT INTO device_counts VALUES (20715, 'HID#ORPHAN', 3)",
        [],
    )
    .unwrap();

    ensure_schema(&conn, 2026).unwrap();

    assert_eq!(
        column_presence(&conn, "devices", "id"),
        Presence::Yes,
        "devices 应有整数 id"
    );
    assert_eq!(
        column_presence(&conn, "device_counts", "device_key"),
        Presence::No,
        "旧列要**确认消失**才算迁完：问不出不能算通过"
    );
    assert!(
        !table_exists(&conn, "key_log"),
        "运行期不再无条件创建暂存表"
    );
    // B14-2：3 段形态的完整路径键在 ensure_schema 里被一并迁成硬件身份段
    let identity = "VID_046D&PID_C52B&MI_00";
    let id = device_id_of(&conn, identity).expect("登记行应保留");
    let cnt: i64 = conn
        .query_row(
            "SELECT count FROM device_counts WHERE date_key=20716 AND device_id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cnt, 12, "计数必须原样保留");
    let (key, n): (String, i64) = conn
        .query_row(
            "SELECT key_name, count FROM device_key_counts WHERE date_key=20716 AND device_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((key.as_str(), n), ("空格", 7));
    let name: String = conn
        .query_row(
            "SELECT name FROM devices WHERE device_key=?1",
            [identity],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(name, "HID 键盘 · 046D/C52B", "登记名不能丢");
    // 形状认不准的键（这里只有两段）不并也不改：HID#ORPHAN 原样保留
    let orphans: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM devices WHERE device_key = 'HID#ORPHAN'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 1, "孤儿统计行必须补占位登记，不能静默丢数");
    let total: i64 = conn
        .query_row("SELECT SUM(count) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 15);

    // 幂等：重复调用不得重复登记、重复加数
    ensure_schema(&conn, 2026).unwrap();
    let dev_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dev_rows, 2);
    let total2: i64 = conn
        .query_row("SELECT SUM(count) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total2, 15);

    drop(conn);
    std::fs::remove_dir_all(&dir).ok();
}

/// 决策表：四个"有没有"里任何一个问不出 ⇒ 本轮什么都不动，并点名是哪一问。
///
/// 这一臂无头造不出来（健康库上的 `sqlite_master` / `pragma_table_info` 读不会失败），
/// 所以钉在纯函数上而不是行为用例上 —— 同 `classify_stamp`、`pick_active_seconds_source`。
/// 表里 `devices 在 / id 列问不出` 那一格就是本轮的病灶：旧写法把它折成"没有 id 列"
/// ⇒ 判成旧形态 ⇒ 末尾 `ALTER TABLE devices_new RENAME TO devices` 撞上一条没被 DROP
/// 掉的表 ⇒ 回滚 ⇒ `ensure_schema` 失败 ⇒ **程序每个启动都起不来**。
#[test]
fn the_device_migration_decision_holds_when_any_probe_cannot_answer() {
    let yes = || Presence::Yes;
    let no = || Presence::No;
    let unknown = || Presence::Unreadable("夹具：读不出来".to_string());
    // (counts, detail, devices 表, devices.id, 期望, 期望点名的那一问)
    type Case = (
        Presence,
        Presence,
        Presence,
        Presence,
        DeviceMigration,
        Option<&'static str>,
    );
    let cases: Vec<Case> = vec![
        (yes(), no(), no(), no(), DeviceMigration::Run, None),
        (no(), yes(), no(), no(), DeviceMigration::Run, None),
        (no(), no(), yes(), no(), DeviceMigration::Run, None),
        (no(), no(), yes(), yes(), DeviceMigration::Skip, None),
        (
            unknown(),
            no(),
            yes(),
            yes(),
            DeviceMigration::Hold,
            Some("device_counts"),
        ),
        (
            no(),
            unknown(),
            yes(),
            yes(),
            DeviceMigration::Hold,
            Some("device_key_counts"),
        ),
        (
            no(),
            no(),
            unknown(),
            yes(),
            DeviceMigration::Hold,
            Some("devices 这张表"),
        ),
        (
            no(),
            no(),
            yes(),
            unknown(),
            DeviceMigration::Hold,
            Some("devices 的 id 列"),
        ),
        (
            yes(),
            yes(),
            yes(),
            unknown(),
            DeviceMigration::Hold,
            Some("devices 的 id 列"),
        ),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .enumerate()
        .filter_map(|(i, (c, d, t, id, want, frag))| {
            let tag = i + 1;
            let (got, why) = decide_device_migration(&c, &d, &t, &id);
            if got != want {
                return Some(format!("第 {tag} 格判成 {got:?}，期望 {want:?}"));
            }
            match (want, frag) {
                (DeviceMigration::Hold, Some(needle)) => match why {
                    None => Some(format!("第 {tag} 格 Hold 却没说原因")),
                    Some(text) if text.contains(needle) => None,
                    Some(text) => Some(format!("第 {tag} 格的原因没点名「{needle}」：{text}")),
                },
                _ if why.is_some() => Some(format!("第 {tag} 格本不该有原因，实得 {why:?}")),
                _ => None,
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 接线判据：**两条**设备整表重建的迁移（归组键迁移 + 字典化迁移）里，"有没有"只许走
/// 三态尺子，bool 版一条不许留。
///
/// 切片必须盖到 `mod tests {` 为止，不能只切一个函数：第一版只切
/// `migrate_device_tables`，探针把 `migrate_device_identity_keys` 末尾的 DROP 改回
/// "再问一次 in 不在" ⇒ **三条用例全绿**（那条链的折叠代价同样是启动失败，却没人盯）。
/// 区间里现在是 0 处 bool 版探测；`table_exists` 在别的函数（如
/// `ensure_staging_table`）里仍是"确认有才算有"的窄视图，不在本判据范围内。
#[test]
fn the_device_migration_asks_only_with_the_three_state_ruler() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let from = src
        .find("fn migrate_device_identity_keys(")
        .expect("归组键迁移函数找不到了");
    let prod_end = src[from..]
        .find("\n#[cfg(test)]\nmod tests;")
        .map(|i| from + i)
        .expect("测试模块的起点找不到了");
    let body: String = src[from..prod_end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in ["table_exists(", "column_exists("] {
        assert_eq!(
            body.matches(forbidden).count(),
            0,
            "两条设备迁移里不许留 bool 版探测（它把问不出折成没有，代价是 RENAME 撞车、\
             程序起不来）：{forbidden}"
        );
    }
    // 计数只按 `migrate_device_tables` 那一个函数体数（整段里还有别家迁移，
    // 它们的探测数目不是这条要钉的东西）。
    let guard_from = body
        .find("fn migrate_device_tables(")
        .expect("字典化迁移函数找不到了");
    let guard_body = &body[guard_from..];
    assert_eq!(
        guard_body.matches("column_presence(").count(),
        3,
        "三列之问都要走 `column_presence`，多了少了都说明守卫被改过"
    );
    assert_eq!(
        guard_body.matches("table_presence(").count(),
        1,
        "devices 在不在要走 `table_presence`"
    );
}

/// B14-2：完整实例路径键 → 硬件身份段，同一硬件（只差拓扑实例号）的历史计数
/// 必须并成一台。这是「换 USB 口就新起一行、计数从零开始」的根治，
/// 代价（同型号 + 同接口必然并组）见 `device_alias::hardware_identity_key`。
#[test]
fn migrates_full_path_keys_to_identity_and_merges_same_hardware() {
    let dir = std::env::temp_dir().join("ff_rs_db_migrate_identity");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("focusflow_2026.db");
    std::fs::remove_file(&path).ok();

    let conn = open_rw(&path).unwrap();
    ensure_schema(&conn, 2026).unwrap();
    // 同一只鼠标在两个 USB 口登记过（只差第三段拓扑实例号），另有一台键盘
    let mouse_a = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
    let mouse_b = "HID#VID_046D&PID_C52B&MI_00#8&2c5f77d4&0&0001";
    let kb = "VID_1B1C&PID_1B2D"; // 已是身份形态：迁移必须原样保留
    let ins_dev = |key: &str, name: &str, kind: &str| {
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
            rusqlite::params![key, name, kind],
        )
        .unwrap();
    };
    let ins_cnt = |key: &str, dk: i64, n: i64| {
        let id = device_id_of(&conn, key).unwrap();
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
            rusqlite::params![dk, id, n],
        )
        .unwrap();
    };
    ins_dev(mouse_a, "HID-compliant mouse · 046D/C52B", "mouse");
    ins_dev(mouse_b, "HID-compliant mouse · 046D/C52B", "mouse");
    ins_dev(kb, "我的键盘 · 1B1C/1B2D", "keyboard");
    ins_cnt(mouse_a, 20710, 30);
    ins_cnt(mouse_b, 20711, 12);
    ins_cnt(kb, 20711, 50);

    ensure_schema(&conn, 2026).unwrap();

    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2, "同一硬件的两条路径必须并成一行");
    let identity = "VID_046D&PID_C52B&MI_00";
    let mouse_id = device_id_of(&conn, identity).expect("身份键应在登记表里");
    let (name, kind): (String, String) = conn
        .query_row(
            "SELECT name, kind FROM devices WHERE device_key=?1",
            [identity],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        name, "HID-compliant mouse · 046D/C52B",
        "先登记的（id 小的）名字保留"
    );
    assert_eq!(kind, "mouse");
    let mouse_total: i64 = conn
        .query_row(
            "SELECT SUM(count) FROM device_counts WHERE device_id=?1",
            [mouse_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mouse_total, 42, "两个口的计数必须求和，不能丢");
    // 已是身份形态的设备不受影响
    let kb_total: i64 = conn
        .query_row(
            "SELECT SUM(count) FROM device_counts WHERE device_id=?1",
            [device_id_of(&conn, kb).unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kb_total, 50);
    let grand: i64 = conn
        .query_row("SELECT SUM(count) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(grand, 92, "总数守恒");

    // 幂等：再跑一遍不得再并、不得再变
    ensure_schema(&conn, 2026).unwrap();
    let rows2: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows2, 2);
    let grand2: i64 = conn
        .query_row("SELECT SUM(count) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(grand2, 92);

    drop(conn);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn schema_roundtrip() {
    let dir = std::env::temp_dir().join("ff_rs_db_test");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("focusflow_2026.db");
    std::fs::remove_file(&path).ok();

    let conn = open_rw(&path).unwrap();
    ensure_schema(&conn, 2026).unwrap();
    conn.execute(
        "INSERT INTO daily_counts (date_key, count) VALUES (20771, 2)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO hourly_counts (date_key, hour, count) VALUES (20771, 10, 2)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO key_counts (date_key, key_name, count) VALUES (20771, 'A', 2)",
        [],
    )
    .unwrap();

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM daily_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 1);

    // 新库直接就是字典化形态，且不建运行期用不到的 key_log
    assert_eq!(column_presence(&conn, "devices", "id"), Presence::Yes);
    assert_eq!(
        column_presence(&conn, "device_counts", "device_id"),
        Presence::Yes
    );
    assert_eq!(
        column_presence(&conn, "device_key_counts", "device_id"),
        Presence::Yes
    );
    assert!(
        !table_exists(&conn, "key_log"),
        "key_log 只在导入时按需创建"
    );
    for idx in ["idx_device_counts_dev", "idx_device_key_counts_dev"] {
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                [idx],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{idx} 必须存在（设备详情按 device_key 过滤要靠它）");
    }

    drop(conn);
    std::fs::remove_dir_all(&dir).ok();
}

/// WAL 年度库缺 `-shm`（崩溃残留的那一类）时，只读路径必须还能读出内容。
///
/// 不修的表现是"那一年静默读成空"：`open_ro` 打不开 → `with_ro_conn` 返回
/// `None` → 调用方普遍 `unwrap_or(0)`，界面上就是整年排行榜空掉。
#[test]
fn ro_conn_reads_a_wal_db_that_lost_its_shm_sidecar() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_wal_shm");

    // ① 正常建一个 WAL 库并写三行
    let src = crate::paths::year_db_path(2031);
    {
        let conn = open_rw(&src).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap()
                .to_ascii_uppercase(),
            "WAL",
            "夹具必须是 WAL 库，否则这条用例什么都验不到"
        );
        conn.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
        for i in 0..3 {
            conn.execute("INSERT INTO t VALUES (?1)", [i]).unwrap();
        }
    }
    // ② 只取主库文件。正常关闭会把 -wal/-shm 合并回主库并删掉 sidecar，
    //    而库头的 journal 形态仍是 WAL —— 这正是"崩溃后只剩主文件"的形状。
    let orphan = src.parent().unwrap().join("orphan_2031.db");
    std::fs::copy(&src, &orphan).unwrap();
    assert!(!orphan.with_extension("db-shm").exists());

    // ③ 只读路径要读出 3 行，而不是 None（上层会把它当成 0）
    let got = with_ro_conn(&orphan, |c| {
        c.query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
            .unwrap()
    });
    assert_eq!(got, Some(3), "只读打开无 -shm 的 WAL 库不该静默读成空");
    // 兜底句柄仍须只读：读路径不能顺手写数据
    let can_write = with_ro_conn(&orphan, |c| c.execute("INSERT INTO t VALUES (9)", []));
    assert_eq!(
        can_write.map(|r| r.is_ok()),
        Some(false),
        "兜底之后仍然不许写"
    );
}

/// 更硬的一种形态：主库 + **还在的 -wal**，但 -shm 没了。
///
/// 这才是"崩溃/整目录搬运后只剩 sidecar"的形状：未 checkpoint 的已提交帧还在
/// -wal 里，只读连接要先把 WAL 恢复出来才能读，而恢复需要写 -shm。
/// 这条用例先回答"SQLite 到底会不会失败"，再决定要不要在 `open_ro` 里兜底 ——
/// 上一节那种"只有主库文件"的形态实测根本不失败（见另一个用例）。
#[test]
fn ro_conn_reads_a_wal_db_with_orphaned_wal_sidecar() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_wal_orphan");

    let src = crate::paths::year_db_path(2032);
    let orphan = src.parent().unwrap().join("orphan_2032.db");
    let conn = open_rw(&src).unwrap();
    conn.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
    for i in 0..3 {
        conn.execute("INSERT INTO t VALUES (?1)", [i]).unwrap();
    }
    // 连接还开着的时候拷走主库 + -wal：关掉连接会把 -wal 合并回主库并删掉，
    // 那样就变回"只有主库文件"的温和形态，验不到想验的这一种。
    assert!(
        Path::new(&format!("{}-wal", src.display())).exists(),
        "夹具前提：WAL 里得有未合并的帧"
    );
    std::fs::copy(&src, &orphan).unwrap();
    std::fs::copy(
        format!("{}-wal", src.display()),
        format!("{}-wal", orphan.display()),
    )
    .unwrap();
    drop(conn);
    assert!(
        !Path::new(&format!("{}-shm", orphan.display())).exists(),
        "夹具前提：-shm 必须不存在"
    );

    let got = with_ro_conn(&orphan, |c| {
        c.query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
            .unwrap_or(-1)
    });
    assert_eq!(
        got,
        Some(3),
        "带着孤儿 -wal 的库不该被只读路径读成空（None 在上层就是 0）"
    );
}

/// 老库的 active_seconds 必须被并入 daily_counts.seconds，数据一天都不能丢。
///
/// 这条用例专门走到「迁移分支」——其余测试都是用新 ensure_schema 直接建库，
/// 压根不会执行 merge_active_seconds_into_daily，所以这里要手工搭老形态。
#[test]
fn ensure_schema_merges_legacy_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_merge");

    let year = chrono::Local::now().date_naive().year();
    let path = crate::paths::year_db_path(year);
    {
        // 手工搭「2026-09-21 之前」的老形态：daily_counts 只有两列，时长另表存
        let conn = open_rw(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL
             );
             CREATE TABLE active_seconds (
                date_key INTEGER PRIMARY KEY,
                seconds INTEGER NOT NULL
             );",
        )
        .unwrap();
        // A：既有按键也有时长（rusqlite 的 execute 只跑单条语句，多条要用 batch）
        conn.execute_batch(
            "INSERT INTO daily_counts VALUES (1000, 42);
             INSERT INTO active_seconds VALUES (1000, 3600);
             INSERT INTO daily_counts VALUES (1001, 7);
             INSERT INTO active_seconds VALUES (1002, 900);",
        )
        .unwrap();
    }

    let conn = open_rw(&path).unwrap();
    ensure_schema(&conn, year).unwrap();

    let ones = |dk: i64| -> (i64, i64) {
        conn.query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
            [dk],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(ones(1000), (42, 3600), "A 天：按键与时长都应保留");
    assert_eq!(ones(1001), (7, 0), "B 天：没有时长应补 0，按键数不受影响");
    assert_eq!(ones(1002), (0, 900), "C 天：只有时长的行不得丢失");
    assert!(
        !table_exists(&conn, "active_seconds"),
        "旧表必须删掉，否则后续写入会写进没人读的表"
    );
    drop(conn);

    // 幂等：再跑一次不能报错，也不能把 seconds 重新清零
    let conn = open_rw(&path).unwrap();
    ensure_schema(&conn, year).unwrap();
    assert_eq!(ones_reopen(&conn, 1000), (42, 3600), "重复迁移必须幂等");
    drop(conn);
}

/// 中间态（`daily_counts.seconds` 已建好、旧表的秒数一条没搬）必须被**补并**，
/// 而不是被当成"已完成合并"删掉。
///
/// 旧写法只问一句"孤岛表还在吗"就在 `DROP`，那一刻孤岛是历史活跃时长的唯一一份
/// 副本 —— 界面上这段时长永久归零，而日志写的是「已完成合并」。
/// 探针：把 `reconcile_island_active_seconds` 换回"看见就删" ⇒ 本条红在 `ones(1000)`
/// 的 seconds（0 而非 3600），且孤岛表被删后无从重试。
#[test]
fn an_island_holding_unmerged_seconds_is_repaired_not_dropped() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_island");
    let year = chrono::Local::now().date_naive().year();
    let path = crate::paths::year_db_path(year);

    // 手工搭出上面那个中间态：新列已经在，秒数还留在孤岛表里
    let conn = open_rw(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE daily_counts (
            date_key INTEGER PRIMARY KEY,
            count INTEGER NOT NULL,
            seconds INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE active_seconds (
            date_key INTEGER PRIMARY KEY,
            seconds INTEGER NOT NULL
         );
         INSERT INTO daily_counts VALUES (1000, 42, 0);
         INSERT INTO active_seconds VALUES (1000, 3600);
         INSERT INTO active_seconds VALUES (1002, 900);",
    )
    .unwrap();
    drop(conn);

    let conn = open_rw(&path).unwrap();
    let ((), logs) = crate::logger::capture_logs(|| ensure_schema(&conn, year).unwrap());
    let days = |dk: i64| -> (i64, i64) {
        conn.query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
            [dk],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(
        days(1000),
        (42, 3600),
        "缺的那一天时长必须补并回 daily_counts"
    );
    assert_eq!(
        days(1002),
        (0, 900),
        "daily_counts 里压根没有的那一天要新建一行（count=0）"
    );
    assert!(
        !table_exists(&conn, "active_seconds"),
        "补并成功之后孤岛表才允许删掉"
    );
    let text = logs.join("\n");
    assert!(
        text.contains("漏了 2 天"),
        "补并这件事要说出漏了几天，不能静悄悄改完，实得: {text}"
    );
    drop(conn);
}

/// 对照腿：孤岛表里的天数库里都兜得住时，照旧安静删掉（别把清理改成永远留着垃圾）。
#[test]
fn a_fully_reflected_island_is_still_dropped() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_island_clean");
    let year = chrono::Local::now().date_naive().year();
    let path = crate::paths::year_db_path(year);

    let conn = open_rw(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE daily_counts (
            date_key INTEGER PRIMARY KEY,
            count INTEGER NOT NULL,
            seconds INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE active_seconds (
            date_key INTEGER PRIMARY KEY,
            seconds INTEGER NOT NULL
         );
         INSERT INTO daily_counts VALUES (1000, 42, 3600);
         INSERT INTO active_seconds VALUES (1000, 3600);",
    )
    .unwrap();
    ensure_schema(&conn, year).unwrap();
    assert!(
        !table_exists(&conn, "active_seconds"),
        "对账通过就该把垃圾清掉"
    );
    assert_eq!(
        conn.query_row(
            "SELECT seconds FROM daily_counts WHERE date_key=?1",
            [1000i64],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        3600,
        "清理不许动到已经落好的数"
    );
    drop(conn);
}

/// 回归（第八扫 A2）：`migrate_device_identity_keys` 的守卫原来问的是
/// "库里有没有 `#`"（`device_key LIKE '%#%'`），而 `hardware_identity_key` 只在
/// `parts.len() >= 3 && 中间段非空` 时才剥 `#` ⇒ 两段形态（`HID#ORPHAN`）与
/// 中间段为空的键（`HID##MI_00`）**迁完还是原样**，守卫于是永远为真：
/// 每次 `ensure_schema`（启动/导入/归档都算）都把 devices 与两张统计表整表读进
/// 内存再 `DROP/CREATE/INSERT/RENAME` 一遍，写锁贯穿、info 每次刷。
/// 不丢数据，但那是"每次启动白干一遍"的白账，而且上面那条"幂等"用例分不出来
/// （它只查数据守恒，重建十遍也守恒）—— 所以这条直接数**重建跑了几次**。
#[test]
fn identity_migration_guard_asks_whether_anything_changes() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_ident_guard");
    let year = 2031i32;
    let path = crate::paths::year_db_path(year);
    let conn = open_rw(&path).unwrap();
    ensure_schema(&conn, year).unwrap();
    conn.execute("DELETE FROM devices", []).unwrap();
    for (id, key, name) in [
        (1i64, "HID#ORPHAN", "孤儿"),
        (2, "HID##MI_00", "空段"),
        (3, "VID_046D&PID_C52B", "已归一"),
    ] {
        conn.execute(
            "INSERT INTO devices (id, device_key, name, kind) VALUES (?1, ?2, ?3, 'mouse')",
            rusqlite::params![id, key, name],
        )
        .unwrap();
    }
    let base = IDENTITY_MIGRATIONS.with(|c| c.get());
    migrate_device_identity_keys(&conn, year).unwrap();
    assert_eq!(
        IDENTITY_MIGRATIONS.with(|c| c.get()),
        base,
        "三个键都改不动 ⇒ 守卫不该放行整表重建"
    );

    // 反向腿：真有一条完整实例路径 ⇒ 必须放行，而且迁过之后再跑就该收手
    conn.execute(
        "INSERT INTO devices (id, device_key, name, kind) VALUES (4, 'HID#VID_1234&PID_5678#MI_00', '路径', 'kbd')",
        [],
    )
    .unwrap();
    migrate_device_identity_keys(&conn, year).unwrap();
    assert_eq!(
        IDENTITY_MIGRATIONS.with(|c| c.get()),
        base + 1,
        "有键会被改变时守卫必须放行"
    );
    migrate_device_identity_keys(&conn, year).unwrap();
    assert_eq!(
        IDENTITY_MIGRATIONS.with(|c| c.get()),
        base + 1,
        "迁完之后第二次不该再重建一遍"
    );
    // 改不动的那几行不能被顺手丢掉
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert!(
        rows >= 3,
        "迁不动的键要原样留着（宁可保持原状也不错并）: {rows}"
    );
}

/// 孤儿占位键与登记表里已有的那一行同名时，迁移必须**并进去**，不许撞 UNIQUE 回滚。
///
/// `devices_new.device_key` 是 UNIQUE，而孤儿那一段以前无条件 push 一条
/// `device-id:<年>:<id>`。上一轮迁移写下的占位行恰好就叫这个：第二次迁移会 INSERT
/// 冲突 ⇒ 整次 `ensure_schema` 失败 ⇒ 之后每次启动都起不来（数据还在，程序进不去）。
#[test]
fn an_orphan_placeholder_key_that_already_exists_does_not_abort_the_migration() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("conn_orphan_dup");
    let year = 2032i32;
    let conn = open_rw(&crate::paths::year_db_path(year)).unwrap();
    ensure_schema(&conn, year).unwrap();
    conn.execute("DELETE FROM devices", []).unwrap();
    conn.execute("DELETE FROM device_counts", []).unwrap();
    let placeholder = crate::db::queries::archived_device_key(year, 3);
    assert_eq!(placeholder, "device-id:2032:3");
    // 上一轮迁移留下的占位登记行（键已经是身份形态，所以它自己不再触发迁移）
    conn.execute(
        "INSERT INTO devices (id, device_key, name, kind) VALUES (1, ?1, ?1, 'unknown')",
        [&placeholder],
    )
    .unwrap();
    // 一条老形态的实例路径：它负责让守卫放行这次迁移
    conn.execute(
        "INSERT INTO devices (id, device_key, name, kind) VALUES (2, ?1, '旧路径', 'kbd')",
        ["HID#VID_1234&PID_5678#MI_00"],
    )
    .unwrap();
    // 3 号：统计行有、登记行没有 ⇒ 孤儿，而它的占位键正是上面那一行
    conn.execute(
        "INSERT INTO device_counts (date_key, device_id, count) VALUES (10, 3, 5)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO device_counts (date_key, device_id, count) VALUES (10, 2, 7)",
        [],
    )
    .unwrap();

    migrate_device_identity_keys(&conn, year)
        .expect("占位键已存在时必须并进那一行，而不是撞 UNIQUE 回滚");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2, "占位行不许变成两行，实得 {rows}");
    let dev_id: i64 = conn
        .query_row(
            "SELECT id FROM devices WHERE device_key=?1",
            [&placeholder],
            |r| r.get(0),
        )
        .unwrap();
    let merged: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM device_counts WHERE device_id=?1",
            [dev_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(merged, 5, "孤儿的次数要并进那条占位登记");
    let total: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM device_counts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total, 12, "一行计数都不许丢");
}
fn ones_reopen(conn: &rusqlite::Connection, dk: i64) -> (i64, i64) {
    conn.query_row(
        "SELECT count, seconds FROM daily_counts WHERE date_key=?1",
        [dk],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}
