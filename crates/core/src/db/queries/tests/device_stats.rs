#![allow(unused_imports)]

use super::super::device_detail::registered_kind;
use super::super::*;
use super::support::*;

/// 夹具用日期：不能写“今年 6 月 1 日”——元旦到 6 月 1 日之间那还是未来，
/// 按今天收口的窗口读不到它。今年用今天，过去年份用该年 12 月 31 日。
fn past_day_in_year(year: i32, this_year: i32, today: chrono::NaiveDate) -> chrono::NaiveDate {
    if year == this_year {
        today
    } else {
        chrono::NaiveDate::from_ymd_opt(year, 12, 31).expect("date")
    }
}

/// 设备查询：登记名 JOIN、无名回退、同名去重、按次数降序。
#[test]
fn device_stats_merge_join_and_dedupe() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq");

    let dk = day_key_of_date(Local::now().date_naive());
    {
        let path = paths::year_db_path(Local::now().year());
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, Local::now().year()).unwrap();
        let ins_dev = |key: &str, name: &str, kind: &str| {
            conn.execute(
                "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
                rusqlite::params![key, name, kind],
            )
            .unwrap();
        };
        let ins_cnt = |key: &str, n: i64| {
            // 字典化后统计表只存 devices.id：设备路径必须先在 devices 里注册。
            // 无登记行时补一行空名占位（与写入侧的兜底一致）。
            conn.execute(
                "INSERT OR IGNORE INTO devices (device_key, name, kind) \
                 VALUES (?1, '', 'unknown')",
                [key],
            )
            .unwrap();
            let id = crate::db::connection::device_id_of(&conn, key).expect("设备 id");
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, id, n],
            )
            .unwrap();
        };
        // devA/devD：展示名相同的两只（登记名相同 → 去重加序号）。
        // B14-2 后同库键都是身份形态；「两只同型号」在真机上会并成一台
        //（见 hardware_identity_key 的硬取舍），所以这里用不同 VID 制造
        // 同名异机，去重路径的覆盖不变。
        ins_dev(
            "VID_046D&PID_C52B",
            "HID-compliant mouse · 046D/C52B",
            "mouse",
        );
        ins_dev(
            "VID_046D&PID_C52C",
            "HID-compliant mouse · 046D/C52B",
            "mouse",
        );
        // devB：登记名为空 → 走 VID/PID 回退
        ins_dev("VID_046D&PID_C52D", "", "mouse");
        // devC（键盘）：只有统计行、登记名为空 → 回退 + kind=unknown
        ins_cnt("VID_046D&PID_C52D", 70);
        ins_cnt("VID_1B1C&PID_1B2D", 50);
        // devA 也要有统计行：先登记后补一行计数
        ins_cnt("VID_046D&PID_C52B", 30);
        ins_cnt("VID_046D&PID_C52C", 10);
    }

    let (total, stats) = get_device_stats_by_date(Local::now().date_naive());
    assert_eq!(total, 160);
    assert_eq!(stats.len(), 4, "设备按身份键独立成行");
    // 降序：70 / 50 / 30 / 10
    assert_eq!(
        stats[0].name, "HID 设备 · 046D/C52D",
        "空登记名回退 VID/PID"
    );
    assert_eq!(stats[0].name, stats[0].auto_name, "无别名时展示名 = 自动名");
    assert_eq!(
        stats[0].key, "VID_046D&PID_C52D",
        "行内必须带 device_key（UI 改名回写要用）"
    );
    assert_eq!(stats[0].count, 70);
    assert_eq!(stats[1].name, "HID 设备 · 1B1C/1B2D", "未登记设备同样回退");
    assert_eq!(stats[1].kind, "unknown", "未登记设备的类型为 unknown");
    assert_eq!(stats[1].count, 50);
    assert_eq!(
        stats[2].name, "HID 鼠标 · 046D/C52B",
        "库里存的英文名在读侧换成词条（写入侧没动，历史库不迁移）"
    );
    assert_eq!(stats[2].count, 30);
    assert_eq!(stats[2].kind, "mouse");
    assert_eq!(
        stats[3].name, "HID 鼠标 · 046D/C52B (2)",
        "同显示名去重：换算是幂等的，两只才仍然算同名"
    );
    assert_eq!(stats[3].count, 10);
}

/// 跨年查询里同一台设备必须是一行（1 月看「最近 30 天」就会走到这条路）。
///
/// `devices.id` 各年度库自增、互不相干，两个库里的同一台设备只有 device_key
/// 认得出来。逐年 append 而不按 key 并起来时，设备页每个设备显示两行、
/// 各占一半次数，第二行还被同名去重加上 "(2)"，看着就像多了一只鼠标。
/// B14-2 后同库按身份键存：旧库若因占用没迁成，行里还是完整路径 ——
/// 归组按身份段认（`merge_device_rows`），两种形态照样并成一行。
#[test]
fn device_stats_collapse_the_same_device_across_year_dbs() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_year");

    let this_year = Local::now().year();
    let today = Local::now().date_naive();
    let prev_year = this_year - 1;
    // 旧库是升级前的完整路径键、新库是身份键：同一台设备的两种形态
    let prev_key = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
    let this_key = "VID_046D&PID_C52B&MI_00";
    // 两个库各登记一台设备，让同一台设备在两侧的自增 id 真的错开
    for (year, n, other, key) in [
        (prev_year, 40, "HID#VID_1B1C&PID_1B2D#old", prev_key),
        (this_year, 60, "", this_key),
    ] {
        let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        let dk = day_key_of_date(past_day_in_year(year, this_year, today));
        let ins_cnt = |k: &str, c: i64| {
            conn.execute(
                "INSERT OR IGNORE INTO devices (device_key, name, kind) VALUES (?1, ?2, 'mouse')",
                rusqlite::params![k, format!("HID-compliant mouse · {k}")],
            )
            .unwrap();
            let id = crate::db::connection::device_id_of(&conn, k).expect("设备 id");
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, id, c],
            )
            .unwrap();
        };
        if !other.is_empty() {
            ins_cnt(other, 5);
        }
        ins_cnt(key, n);
        // available_years() 会滤掉没有任何聚合行的空壳库，补一行当"这年真在用"
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, 10)",
            rusqlite::params![dk, n],
        )
        .unwrap();
    }
    invalidate_years_cache();

    let (total, stats) = get_device_stats(None, None);
    let shown: Vec<_> = stats.iter().map(|s| (&s.key, &s.name, s.count)).collect();
    assert_eq!(total, 105, "跨年总次数 = 两个库相加");
    assert_eq!(
        stats.len(),
        2,
        "一只跨年共用设备 + 一只旧库设备 = 两行，实际：{shown:?}"
    );
    let same = stats
        .iter()
        .find(|s| s.key == prev_key || s.key == this_key)
        .expect("同一台设备必须只有一行（旧路径键与新身份键都行）");
    assert_eq!(same.count, 100, "两个年度库的次数必须并起来");
    assert!(
        !same.name.ends_with("(2)"),
        "跨年重复行不该被同名去重顶成两只：{}",
        same.name
    );
    // 按单年查询不受影响
    assert_eq!(get_device_stats(None, Some(this_year)).0, 60);
    assert_eq!(get_device_stats(None, Some(prev_year)).0, 45);

    // ===== 行键必须是身份段，不能是"这个组里第一条库行的原始键" =====
    // 读库顺序在两条路上是**反的**：period=0 走 `available_years()`（降序，
    // 今年的身份键先进来），跨年窗口走 `start.year()..=now.year()`（升序，
    // 去年的完整路径先进来）。行键跟着第一条走的话，同一台设备在两个统计
    // 周期里交出两种键 —— 别名只认一种，改名又按当前那种落盘。
    assert_eq!(same.key, this_key, "总计视图的行键");
    let window = get_device_stats(Some(600), None)
        .1
        .into_iter()
        .find(|s| s.key == this_key || s.key == prev_key)
        .expect("跨年窗口里这台设备必须还是那一行");
    assert_eq!(
        window.key, this_key,
        "跨年窗口的行键也得是身份段（升序读库时它是后到的那一条）"
    );
    assert_eq!(window.count, 100, "窗口里并起来的次数与总计同口径");

    // 一次改名，两个视图都要认（这就是"改完名切个周期名字没了"的那条腿）
    crate::device_alias::invalidate_cache();
    crate::device_alias::set(&window.key, "跨年也认的名字").unwrap();
    let (t_total, t_stats) = get_device_stats(None, None);
    assert_eq!(t_total, 105);
    assert_eq!(
        t_stats
            .iter()
            .find(|s| s.key == this_key)
            .expect("总计视图找得到这台设备")
            .name,
        "跨年也认的名字"
    );
    assert_eq!(
        get_device_stats(Some(600), None)
            .1
            .iter()
            .find(|s| s.key == this_key)
            .expect("跨年视图找得到这台设备")
            .name,
        "跨年也认的名字",
        "别名不能只认写入时那一种键形态"
    );

    // 详情必须给整台设备的数：单设备查询原先按 `d.device_key = ?1` 文本等值比，
    // 于是「排行那一行 100 次、点进详情只有 60 次」（另一半库在历史形态的键上）。
    let detail = get_device_detail(this_key, 0);
    assert_eq!(detail.all, 100, "详情的总计要等于排行那一行");
    assert_eq!(detail.period_count, 100);
    assert_eq!(detail.active_days, 2, "两个库各一天 = 活跃两天");
    assert_eq!(detail.name, "跨年也认的名字");
    // 拿历史形态的键进来（旧界面快照、CLI、手改的别名文件）也得是同一台设备
    let from_legacy = get_device_detail(prev_key, 0);
    assert_eq!(from_legacy.all, 100, "用旧形态键点详情也得拿到全部次数");
    assert_eq!(from_legacy.key, this_key, "详情回写的键必须是身份段");
    crate::device_alias::clear(this_key).unwrap();
    crate::device_alias::invalidate_cache();
}

/// 两个年度库里**恰好同号**的孤儿设备必须是两台设备（C6）。
///
/// 「有统计行、没登记行」的历史数据在查询侧用 `device-id:<...>` 占位键兜底，
/// 而 `devices.id` 是每个年度库各自自增的 —— 占位键不带来源年份时，2025 库的
/// 3 号设备和 2026 库的 3 号设备（两台毫无关系的设备）会被 `merge_device_rows`
/// 按同一身份并成一行：次数相加、给其中一台起的别名显示在另一台头上。
#[test]
fn archived_placeholder_keys_from_different_year_dbs_stay_separate() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_orphan");

    let this_year = Local::now().year();
    let today = Local::now().date_naive();
    let prev_year = this_year - 1;
    // 两个库各插一条"只有统计行、没有登记行"的孤儿，并且故意用同一个 id=3
    for (year, n) in [(prev_year, 40i64), (this_year, 60)] {
        let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        let dk = day_key_of_date(past_day_in_year(year, this_year, today));
        // 直接写 device_counts：绕开 devices 字典，制造孤儿行
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 3, ?2)",
            rusqlite::params![dk, n],
        )
        .unwrap();
        // 让这个库真的算"有数据"（否则 available_years 把它当空壳滤掉）
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, 10)",
            rusqlite::params![dk, n],
        )
        .unwrap();
        drop(conn);
    }
    invalidate_years_cache();

    // 总计视图（period=0）：两台设备两行
    let (total, stats) = get_device_stats(None, None);
    assert_eq!(total, 100, "两库次数都该算进来");
    assert_eq!(
        stats.len(),
        2,
        "跨库同号的孤儿必须是两台设备，不是一行: {:?}",
        stats.iter().map(|s| (&s.key, s.count)).collect::<Vec<_>>()
    );
    assert!(
        stats.iter().all(|s| s.count != 100),
        "任何一行都不许是两库相加的数"
    );
    // 键必须带来源年份，且各自指向自己的库
    let mut keys: Vec<&str> = stats.iter().map(|s| s.key.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            archived_device_key(prev_year, 3).as_str(),
            archived_device_key(this_year, 3).as_str()
        ],
        "占位键必须是 device-id:<来源年份>:<库内 id>"
    );
    // 显示名要说清来历，不能把机器串端给用户
    for s in &stats {
        assert!(
            s.name.contains("年归档 #3"),
            "占位设备的名得能看懂: {:?}",
            s.name
        );
        assert!(
            !s.name.contains("device-id"),
            "机器串不许上界面: {}",
            s.name
        );
    }

    // 别名互串是这台设备最疼的形态：给今年那只起名，去年的另一只不能跟着变
    crate::device_alias::invalidate_cache();
    let mine = archived_device_key(this_year, 3);
    let theirs = archived_device_key(prev_year, 3);
    crate::device_alias::set(&mine, "今年这只").unwrap();
    let (_, after) = get_device_stats(None, None);
    let row = |k: &str| {
        after
            .iter()
            .find(|s| s.key == k)
            .unwrap_or_else(|| panic!("找不到 {k}"))
    };
    assert_eq!(row(&mine).name, "今年这只");
    assert_eq!(
        row(&theirs).name,
        row(&theirs).auto_name,
        "另一台同号设备的名字被别名串走了"
    );
    // 详情也必须只统计自己那个库
    assert_eq!(get_device_detail(&mine, 0).all, 60);
    assert_eq!(get_device_detail(&theirs, 0).all, 40);
    crate::device_alias::clear(&mine).unwrap();
    crate::device_alias::invalidate_cache();
}

/// 身份迁移重发 id 之后，占位键里的**旧**库内 id 不许再被当成现役 id。
///
/// `migrate_device_identity_keys` 给整表重新下发 id（连续 1..N），而旧登记行的 id
/// 可能不连续：孤儿占着的旧号 3 在迁移后很可能已经发给另一台设备。查询侧如果
/// 把占位键里的旧号也并进 id 列表，详情就会把那台设备的次数一起加进来 ——
/// 排行那一行写着 40、点进去 70，且 active_days / 首次日期也被污染。
#[test]
fn an_archived_placeholder_does_not_pick_up_another_devices_old_id() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_placeholder_old_id");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let dk = day_key_of_date(Local::now().date_naive());
    let keys = [
        "HID#VID_AAAA&PID_0001&MI_00#7&1&0&0000",
        "HID#VID_BBBB&PID_0002&MI_00#7&2&0&0000",
        "HID#VID_CCCC&PID_0003&MI_00#7&3&0&0000",
    ];
    {
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        // 旧登记行的 id 故意不连续（1、2、5）：孤儿占用的旧号 3 在迁移后
        // 会被重新发给第三台设备 —— 那正是要防的撞号。
        for (i, key) in keys.iter().enumerate() {
            let id = [1i64, 2, 5][i];
            conn.execute(
                "INSERT INTO devices (id, device_key, name, kind)
                 VALUES (?1, ?2, ?3, 'keyboard')",
                rusqlite::params![id, key, format!("设备{i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, id, 10 * (i as i64 + 1)],
            )
            .unwrap();
        }
        // 孤儿：统计行有、登记行没有（旧号 3）
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 3, 40)",
            rusqlite::params![dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 100, 10)",
            rusqlite::params![dk],
        )
        .unwrap();
    }
    // 第二次 ensure_schema 才真的跑身份迁移（第一次建表时表还是空的）
    {
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
    }
    invalidate_years_cache();

    let orphan = archived_device_key(year, 3);
    let detail = get_device_detail(&orphan, 0);
    assert_eq!(
        detail.all, 40,
        "归档占位设备把撞号那台设备的明细算进来了: {detail:?}"
    );
    // 第三台设备自己的明细仍是 30，没被占位那台吃掉
    assert_eq!(get_device_detail("VID_CCCC&PID_0003&MI_00", 0).all, 30);
}

/// 库里已有的裸占位键（旧版本写下的）要在 `ensure_schema` 里补上来源年份，
/// 并且**重复执行是空操作**（不能每次都改写一遍）。
#[test]
fn legacy_bare_placeholder_keys_get_retagged_once() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_retag");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    {
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        // 旧形态：设备表里躺着 `device-id:3`（没有来源年份）
        conn.execute(
            "INSERT INTO devices (id, device_key, name, kind) VALUES (3, 'device-id:3', 'device-id:3', 'unknown')",
            [],
        )
        .unwrap();
        let dk = day_key_of_date(chrono::NaiveDate::from_ymd_opt(year, 6, 1).expect("date"));
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 3, 9)",
            rusqlite::params![dk,],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 9, 10)",
            rusqlite::params![dk],
        )
        .unwrap();
    }
    // 再走一次 ensure_schema（= 下次启动、或归档/导入打开这个库）
    let conn = crate::db::connection::open_rw(&path).unwrap();
    crate::db::connection::ensure_schema(&conn, year).unwrap();
    let key: String = conn
        .query_row("SELECT device_key FROM devices WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(key, archived_device_key(year, 3), "裸 id 要补上来源年份");
    // 计数必须还挂在这行上（改的是键的写法，不是归属）
    let n: i64 = conn
        .query_row("SELECT SUM(count) FROM device_counts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 9);
    drop(conn);
    // 幂等：第三次跑不得再改一次（第三次会把年份写成两层）
    let conn = crate::db::connection::open_rw(&path).unwrap();
    crate::db::connection::ensure_schema(&conn, year).unwrap();
    let key2: String = conn
        .query_row("SELECT device_key FROM devices WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(key2, key, "重跑 ensure_schema 不该再改写占位键");
}

/// 登记名被写成裸设备路径时（历史脏登记）不计为真名，一律走回退。
///
/// 有三个来源都把 device_key 当 name 写进 devices 表：
/// 恢复文件回放后缺 meta 的补登（2026-09-21 前的写法）、
/// `migrate_device_tables` 对旧库的迁移补登、跨年归档的占位登记。
/// 逐个堵写入点会随版本漏掉，所以兜底收在查询侧一处。
#[test]
fn device_stats_ignores_device_key_as_name() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devdirty");

    let dk = day_key_of_date(Local::now().date_naive());
    // B14-2 后库里的键是身份形态；「name == key」这条脏登记规则与键形态无关
    let dirty = "VID_046D&PID_C52B&MI_00";
    let clean = "VID_1B1C&PID_1B2D";
    {
        let path = paths::year_db_path(Local::now().year());
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, Local::now().year()).unwrap();
        let ins = |key: &str, name: &str, kind: &str, n: i64| {
            conn.execute(
                "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
                rusqlite::params![key, name, kind],
            )
            .unwrap();
            let id = crate::db::connection::device_id_of(&conn, key).expect("设备 id");
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, id, n],
            )
            .unwrap();
        };
        ins(dirty, dirty, "unknown", 40);
        ins(clean, "我的键盘 · 1B1C/1B2D", "keyboard", 10);
    }

    let (_, stats) = get_device_stats_by_date(Local::now().date_naive());
    let row = |key: &str| stats.iter().find(|s| s.key == key).expect("设备行");
    assert_eq!(
        row(dirty).name,
        "HID 设备 · 046D/C52B",
        "登记名等于 device_key 时必须当作「没名字」回退"
    );
    assert_ne!(row(dirty).name, dirty, "不能把设备实例路径显示出来");
    assert_eq!(
        row(clean).name,
        "我的键盘 · 1B1C/1B2D",
        "正常登记名不得被这条规则改掉"
    );
}

/// 用户起的别名永不被加序号，即使是两只设备起了同一个名字。
#[test]
fn identical_aliases_are_both_kept_verbatim() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_two_aliases");
    crate::device_alias::invalidate_cache();
    // 两只设备的 VID/PID 必须**不同**：同一型号会走 model_key 回退，
    // 那会让两条键都解析到同一个别名，测的就不是去重而是回退了。
    let k1 = "HID#VID_1111&PID_2222#1";
    let k2 = "HID#VID_3333&PID_4444#2";
    crate::device_alias::set(k1, "双鼠").unwrap();
    crate::device_alias::set(k2, "双鼠").unwrap();
    crate::device_alias::invalidate_cache();
    let row = |key: &str, count: i64| DeviceRow {
        device_key: key.to_string(),
        name: Some("HID 鼠标 · 046D/C52B".to_string()),
        kind: Some("mouse".to_string()),
        count,
        year: 2026,
    };
    let (_, stats) = merge_device_rows(vec![row(k1, 300), row(k2, 200)]);
    assert_eq!(stats[0].name, "双鼠");
    assert_eq!(
        stats[1].name, "双鼠",
        "两只都叫「双鼠」是用户自己的决定，去重只对自动名生效",
    );
    crate::device_alias::clear(k1).unwrap();
    crate::device_alias::clear(k2).unwrap();
    crate::device_alias::invalidate_cache();
}

/// 别名与另一台的**自动名**撞车时：该加序号的是那台没起过名的设备。
///
/// 旧实现按键是展示名，谁次数高谁占走干净名字 —— 而次数高的往往是用户
/// 起了别名那台排在前面时才相反：这里 B 次数最高、A（别名）次数最低，
/// 旧实现会把**用户起的别名**改写成「罗技M590 (2)」。
#[test]
fn an_alias_reserves_its_name_against_other_auto_names() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_alias_reserve");
    crate::device_alias::invalidate_cache();
    // 同上：三只键各用不同 VID/PID，只有 aliased 那只起了别名
    let auto_hi = "HID#VID_AAAA&PID_BBBB#a";
    let aliased = "HID#VID_046D&PID_C52B#b";
    let auto_lo = "HID#VID_CCCC&PID_DDDD#c";
    crate::device_alias::set(aliased, "罗技M590").unwrap();
    crate::device_alias::invalidate_cache();
    let row = |key: &str, name: &str, count: i64| DeviceRow {
        device_key: key.to_string(),
        name: Some(name.to_string()),
        kind: Some("mouse".to_string()),
        count,
        year: 2026,
    };
    let (_, stats) = merge_device_rows(vec![
        row(auto_hi, "罗技M590", 300),
        row(aliased, "别的登记名", 100),
        row(auto_lo, "罗技M590", 50),
    ]);
    assert_eq!(stats[0].name, "罗技M590 (2)", "没起过名的自动名让路");
    assert_eq!(stats[1].name, "罗技M590", "用户起的别名一字不改");
    assert_eq!(stats[2].name, "罗技M590 (3)");
    assert_eq!(
        stats[1].auto_name, "别的登记名",
        "auto_name 仍是登记名，供副标题用"
    );
    crate::device_alias::clear(aliased).unwrap();
    crate::device_alias::invalidate_cache();
}

/// 词条表对显示名必须**幂等**，且不认识的一律原样交出去。
///
/// 幂等这条不是讲究：读侧过表之后，两只同型号设备的名字要仍然相等，
/// 同名去重才会给第二只加 "(2)"；表若对已中文化的串再动一次手，
/// 两只就变成两个名字，去重静默失效（症状是设备页并列两只一模一样的鼠标）。
#[test]
fn localizing_a_display_name_is_idempotent_and_conservative() {
    assert_eq!(
        localize_display_name("HID-compliant mouse · 046D/C52B"),
        "HID 鼠标 · 046D/C52B",
        "写侧存过英文的旧行要换得过来"
    );
    assert_eq!(
        localize_display_name("HID 鼠标 · 046D/C52B"),
        "HID 鼠标 · 046D/C52B",
        "已经中文化的名字二次过表不许再变"
    );
    assert_eq!(
        localize_display_name("HID Keyboard Device"),
        "HID 键盘",
        "没有 ` · ` 分隔符的整串也要过表"
    );
    assert_eq!(
        localize_display_name("罗技 G502 HERO · 046D/C07D"),
        "罗技 G502 HERO · 046D/C07D",
        "词条表里没有的真名一个字都不许动"
    );
    assert_eq!(localize_display_name(""), "");
}

/// 同一台设备跨年两行时，展示名与类型都不许跟着"哪个库先读到"变。
///
/// 上面那条 `device_stats_collapse_the_same_device_across_year_dbs` 钉住了**次数与行键**
/// 在读序翻转时不变，却没钉名字：旧实现是"第一条非空即定"，于是两只库行名字不同时就
/// 会「总计视图叫 A、最近 30 天叫 B」（详情弹窗复用排行那一行，两处跟着一起变）。
/// 这里把两种读序都跑一遍，只许有一个答案。
#[test]
fn a_device_keeps_its_name_whichever_year_is_read_first() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_name_order");
    crate::device_alias::invalidate_cache();

    // 旧库那行是升级前的完整实例路径、新库是身份键：同一台设备的两种形态
    let prev_key = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
    let this_key = "VID_046D&PID_C52B&MI_00";
    let row = |key: &str, name: &str, kind: &str, count: i64, year: i32| DeviceRow {
        device_key: key.to_string(),
        name: Some(name.to_string()),
        kind: Some(kind.to_string()),
        count,
        year,
    };
    let old = row(
        prev_key,
        "HID-compliant mouse · 046D/C52B",
        "mouse",
        30,
        2025,
    );
    let new = row(this_key, "罗技 M590 · 046D/C52B", "mouse", 70, 2026);

    for (first, second, label) in [
        (old.clone(), new.clone(), "旧库先读到（跨年窗口那条路）"),
        (
            new.clone(),
            old.clone(),
            "新库先读到（period=0 降序那条路）",
        ),
    ] {
        let (total, stats) = merge_device_rows(vec![first, second]);
        assert_eq!(total, 100, "{label}：次数必须照并");
        assert_eq!(stats.len(), 1, "{label}：两种键形态要并成一台");
        assert_eq!(
            stats[0].auto_name, "罗技 M590 · 046D/C52B",
            "{label}：名字取最新登记年那条，读序不参与决定"
        );
        assert_eq!(
            stats[0].key, "VID_046D&PID_C52B&MI_00",
            "{label}：行键是身份段"
        );
    }

    // 空名占位行仍然永远让位：新库那条没登记名时，只能用旧库那条（不能回退成占位串）
    let empty_new = row(this_key, "  ", "mouse", 70, 2026);
    let (_, stats) = merge_device_rows(vec![empty_new, old]);
    assert_eq!(
        stats[0].auto_name, "HID 鼠标 · 046D/C52B",
        "空白登记名让位于有值的那条，同时读侧词条照样生效"
    );
}

/// 别名生效：改过名的设备展示别名，自动名仍保留在 auto_name 里做副标题。
#[test]
fn device_alias_overrides_display_name() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_alias");
    crate::device_alias::invalidate_cache();

    // B14-2 后库里的键是身份形态；别名按精确键解析（parse_vid_pid 对它照样有效）
    let key = "VID_046D&PID_C52B&MI_00";
    let dk = day_key_of_date(Local::now().date_naive());
    {
        let path = paths::year_db_path(Local::now().year());
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, Local::now().year()).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
            rusqlite::params![key, "HID 鼠标 · 046D/C52B", "mouse"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_counts VALUES (?1, ?2, 42)",
            rusqlite::params![
                dk,
                crate::db::connection::device_id_of(&conn, key).expect("设备 id")
            ],
        )
        .unwrap();
    }

    // 无别名：展示自动名
    let (_, stats) = get_device_stats_by_date(Local::now().date_naive());
    assert_eq!(stats[0].name, "HID 鼠标 · 046D/C52B");
    assert_eq!(stats[0].name, stats[0].auto_name);

    // 改名后：展示别名，自动名保留
    crate::device_alias::set(key, "新鼠标").unwrap();
    let (_, stats) = get_device_stats_by_date(Local::now().date_naive());
    assert_eq!(stats[0].name, "新鼠标", "展示名应被别名覆盖");
    assert_eq!(stats[0].auto_name, "HID 鼠标 · 046D/C52B");
    assert_eq!(stats[0].count, 42, "改名不影响计数");

    // 清空别名：回到自动名
    crate::device_alias::clear(key).unwrap();
    let (_, stats) = get_device_stats_by_date(Local::now().date_naive());
    assert_eq!(stats[0].name, "HID 鼠标 · 046D/C52B");

    crate::device_alias::invalidate_cache();
}

/// 占位登记名还有第三种形态没被兜住：合并行的名字来自**另一条库行**。
///
/// 同一台设备跨年换过口（或两个年度库里各留一条占位登记），合并时"名字取最新登记年
/// 那条"，于是展示行的 `device_key` 是 A 的原始键、而 `name` 是 B 的完整实例路径 ——
/// 旧判据只比这两者，两条都不命中 ⇒ 榜上直接把 `\\?\HID#VID_…#{GUID}` 端给用户。
#[test]
fn a_placeholder_name_from_another_row_is_still_recognised() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_merge_name");
    crate::device_alias::invalidate_cache();

    let a = r"\\?\HID#VID_046D&PID_C52B#7&aaa&0&0000#{GUID-A}";
    let b = r"\\?\HID#VID_046D&PID_C52B#7&bbb&0&0000#{GUID-B}";
    // 两条库行都是「name == 自己的键」这种占位登记，只有年份不同
    let row = |key: &str, year: i32, count: i64| DeviceRow {
        device_key: key.to_string(),
        name: Some(key.to_string()),
        kind: Some("mouse".to_string()),
        count,
        year,
    };
    let (_, stats) = merge_device_rows(vec![row(a, 2024, 100), row(b, 2025, 50)]);

    assert_eq!(
        stats.len(),
        1,
        "夹具前提：同一身份的两条库行必须并成一行，否则测的不是合并名这一路"
    );
    assert!(
        !stats[0].auto_name.contains('#') && !stats[0].auto_name.contains(r"\\?\"),
        "合并过来的占位名要一起折成「没名字」走回退，实际端出去的是 {:?}",
        stats[0].auto_name
    );
    assert!(
        !stats[0].has_alias,
        "这台设备没起过别名（别名侧不参与这条判据）"
    );

    // 正向腿：真人起的名字不会被这条判据吃掉
    let (_, kept) = merge_device_rows(vec![row(a, 2024, 100), {
        let mut r = row(b, 2025, 50);
        r.name = Some("书房那只鼠标".to_string());
        r
    }]);
    assert_eq!(
        kept[0].auto_name, "书房那只鼠标",
        "归一后不等于身份段的真名必须原样保留"
    );
}

/// 「这台设备的类型问得出吗」也走同一把三态尺子：答不出的那一年要进详情页那份账。
///
/// 后果本来只到「类型」那一格写 `unknown`（名称、次数、别名都不受影响，也不写任何东西），
/// 所以它排在同族最后一名；但静默才是这一族的病根 —— 旧写法四道各自折：
/// `with_ro_conn` 折掉打不开、bool 的 `table_exists` 折掉"表问不出"、
/// `device_ids_of_identity` 折掉"登记表读不动"、`query_row(..).ok()` 折掉"那一行读不动"，
/// 四道的结局都是"这台设备没登记类型"。
///
/// 四段按「答得出 → 那一年连库都打不开 → 库打得开而登记表扫不动 → 又拿走」排：
/// 中间两段是区分度，少了它们，"点一名"可能只是整段压根没去问；最后一段证明那句
/// 不是缓存留着的老话。第三段用的夹具（把这台设备的登记表本身铺到文件后半段）
/// 正是台账里登记过"造不出"的那一类，这一轮造出来了。
#[test]
fn the_device_kind_question_names_the_year_it_cannot_ask() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_registered_kind");
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    let this = Local::now().year();
    let key = r"\\?\hid#vid_1a2b&pid_3c4d#fake&0100";
    // 按天那一行放在 400 天前：这一年仍是「有数据的年」，而今日那一档里没有这台设备
    // —— 详情只有在这时才会回退去问登记表（`rank == 0` 就是这条路的现量凭据）。
    let old_dk = day_key_of_date(Local::now().date_naive()) - 400;

    // 一、答得出：类型从登记表来，且不许多造一句
    {
        let conn = connection::open_rw(&paths::year_db_path(this)).unwrap();
        connection::ensure_schema(&conn, this).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (id, device_key, name, kind) VALUES (9, ?1, '键盘', 'keyboard')",
            [key],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 9, 12)",
            [old_dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let (kind, gaps) = registered_kind(key);
    assert_eq!(
        kind.as_deref(),
        Some("keyboard"),
        "夹具要走的就是登记表那条回退，实得 {kind:?} / {gaps:?}"
    );
    assert!(gaps.is_empty(), "答得出就不许造一句，实得 {gaps:?}");
    let detail = get_device_detail(key, -1);
    assert_eq!(
        detail.rank, 0,
        "夹具前提：今日那一档里没有这台设备，否则问不到登记表"
    );
    assert_eq!(detail.kind, "keyboard", "详情页那一格要从登记表来");
    assert!(
        detail.unreadable.is_empty(),
        "读全了不许凭空造一句，实得 {:?}",
        detail.unreadable
    );

    // 二、那一年连库都打不开（同步盘换成占位文件那一类）：类型照旧答得出，但要说出这一年
    let gone = this + 1;
    std::fs::write(
        paths::year_db_path(gone),
        b"this is not a sqlite database at all",
    )
    .unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let (kind, gaps) = registered_kind(key);
    assert_eq!(
        kind.as_deref(),
        Some("keyboard"),
        "坏一年不许把别年问到的类型一起吃掉"
    );
    assert!(
        gaps.iter().any(|g| g.contains("设备登记表")
            && g.contains(&gone.to_string())
            && g.contains("连打开都办不到")),
        "{gone} 这一年连库都打不开，类型那一问要说出是哪一年问的，实得 {gaps:?}"
    );
    let detail = get_device_detail(key, -1);
    assert!(
        detail
            .unreadable
            .iter()
            .any(|g| g.contains("设备登记表") && g.contains(&gone.to_string())),
        "接线腿：登记表那一问的原因要走进详情页那份账，实得 {:?}",
        detail.unreadable
    );

    // 三、库打得开、**登记表本身**扫不动：把这台设备的登记行铺到文件后半段再涂坏后半段
    let tail = this + 2;
    let tail_path = paths::year_db_path(tail);
    {
        let conn = connection::open_rw(&tail_path).unwrap();
        connection::ensure_schema(&conn, tail).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (id, device_key, name, kind) VALUES (9, ?1, '键盘', 'keyboard')",
            [key],
        )
        .unwrap();
        // 别人家的登记把 `devices` 这张表推到后半段：扫全表才撞得上坏页
        // （前一轮的详情夹具只把 `device_counts` 铺到后半段，`devices` 就一两行住在合法页里，
        // 所以那一轮这一臂拿不到行为见证）
        for i in 0..12_000i64 {
            conn.execute(
                "INSERT INTO devices (id, device_key, name, kind) VALUES (?1, ?2, '别家', 'mouse')",
                rusqlite::params![200 + i, format!(r"\\?\hid#vid_9999&pid_{i}#other&0000")],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 9, 5)",
            [old_dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    connection::clear_ro_cache();
    // 刷坏页之前必须让边车先走：见 [`strip_db_sidecars`]。
    strip_db_sidecars(&tail_path);
    let mut bytes = std::fs::read(&tail_path).unwrap();
    assert!(
        bytes.len() > 4096 * 40,
        "夹具太小，登记表那几页没铺到文件后半段（实得 {} 字节）",
        bytes.len()
    );
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&tail_path, &bytes).unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let (kind, gaps) = registered_kind(key);
    assert_eq!(
        kind.as_deref(),
        Some("keyboard"),
        "别年问到的类型不许被这一年吃掉"
    );
    let tail_gap = gaps
        .iter()
        .find(|g| g.contains("设备登记表") && g.contains(&tail.to_string()))
        .unwrap_or_else(|| panic!("{tail} 这一年登记表扫不动也要点名，实得 {gaps:?}"));
    assert!(
        !tail_gap.contains("打不开"),
        "这一臂是打得开、读到一半坏页，原因别说错：{tail_gap}"
    );
    assert!(
        tail_gap.contains("读登记表失败") || tail_gap.contains("准备登记表的查询失败"),
        "这一臂钉的是「表问得出、内容问不出」那个形状：`sqlite_master` 读得到，\
         扫全表才撞坏页（若红在这里，说明夹具让更早那一问就先失败了），实得 {tail_gap}"
    );

    // 四、把坏的那两年拿走：又回到安静（证明上面那句"点名"不是缓存留着的老话）
    connection::clear_ro_cache();
    std::fs::remove_file(paths::year_db_path(gone)).expect("删掉占位那一年（先 clear_ro_cache）");
    std::fs::remove_file(&tail_path).expect("删掉坏页那一年（先 clear_ro_cache）");
    invalidate_years_cache();
    connection::clear_ro_cache();
    let (kind, gaps) = registered_kind(key);
    assert_eq!(kind.as_deref(), Some("keyboard"));
    assert!(
        gaps.is_empty(),
        "坏年份拿走之后回到答得出，gap 不许留着，实得 {gaps:?}"
    );

    // 五、这台设备压根没登记过：那是答案，安静交回 `None`（详情页那一格写 unknown）。
    // 少了这一腿，"凡是问不到就点一名"那种改法照样能让上面四段都绿。
    let (never_kind, never_gaps) = registered_kind(r"\\?\hid#vid_dead&pid_beef#nobody&0000");
    assert_eq!(never_kind, None, "没登记过的设备不该被编出一个类型");
    assert!(
        never_gaps.is_empty(),
        "「确实没登记」不是「问不出」，不许造 gap，实得 {never_gaps:?}"
    );
}
