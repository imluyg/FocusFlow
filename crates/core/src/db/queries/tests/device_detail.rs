#![allow(unused_imports)]

use super::super::device_detail::period_start_key;
use super::super::*;
use super::support::*;

/// 设备详情的周期起点：`period` 是外部输入，极端值不许把 `today_key - (n-1)` 算崩。
/// 修前是就地 `today_key - (n.max(1) - 1)`，`n = i64::MAX` 时下溢
/// （debug 直接 panic，release abort）→ 这里必须只落进 `1..=MAX_QUERY_DAYS`。
#[test]
fn device_detail_period_cannot_underflow() {
    assert_eq!(period_start_key(20_720, -1), 20_720, "-1 = 今日");
    assert_eq!(
        period_start_key(20_720, 0),
        i64::MIN,
        "0 = 总计，下界不能筛掉任何一天"
    );
    assert_eq!(period_start_key(20_720, 7), 20_714);
    assert_eq!(period_start_key(20_720, 1), 20_720);
    assert_eq!(
        period_start_key(20_720, i64::MAX),
        period_start_key(20_720, MAX_QUERY_DAYS),
        "i64::MAX 要夹到 MAX_QUERY_DAYS，而不是回绕"
    );
    assert_eq!(period_start_key(20_720, i64::MIN), 20_720);
    assert_eq!(period_start_key(20_720, -100), 20_720, "非法负值退回今日");
}
use super::*;

/// 周期合法性守卫：-1/0/N 合法，其他负值与超大天数非法。
#[test]
fn period_validation_accepts_only_known_ranges() {
    assert!(is_valid_period(-1), "-1 = 今日");
    assert!(is_valid_period(0), "0 = 总计");
    assert!(is_valid_period(1));
    assert!(is_valid_period(365));
    assert!(is_valid_period(MAX_QUERY_DAYS));
    assert!(!is_valid_period(-2), "回归：-2 曾让应用每次启动即崩溃");
    assert!(!is_valid_period(-100));
    assert!(!is_valid_period(MAX_QUERY_DAYS + 1));
    assert!(!is_valid_period(i64::MIN));
    assert!(!is_valid_period(i64::MAX));
}

/// 天数收敛：非法天数被夹到安全区间，不参与越界日期运算。
#[test]
fn clamp_query_days_bounds_everything() {
    assert_eq!(clamp_query_days(-1), 1);
    assert_eq!(clamp_query_days(0), 1);
    assert_eq!(clamp_query_days(30), 30);
    assert_eq!(clamp_query_days(i64::MAX), MAX_QUERY_DAYS);
    assert_eq!(clamp_query_days(i64::MIN), 1);
}

/// 设备详情页的排行/分母读不全时，详情页那份 `unreadable` 必须响。
#[test]
fn the_device_detail_rank_read_keeps_the_unreadable_gaps() {
    // O1.2：设备详情整段已抽到 `../device_detail.rs`，生产段拼起来扫。
    let src = super::support::prod_src();
    let prod = &src[..];
    let at = prod
        .find("pub fn get_device_detail(")
        .expect("get_device_detail 找不到了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| n + at + 3)
        .unwrap_or(prod.len());
    let code = &prod[at..end];
    assert!(
        !code.contains("get_device_stats("),
        "详情页又走了丢缺口的二元组包装"
    );
    assert!(
        !code.contains("get_device_stats_by_date("),
        "详情页又走了丢缺口的二元组包装"
    );
    assert_eq!(
        code.matches("gaps.extend(totals.unreadable)").count(),
        3,
        "三条周期分支（今日/全部/近 N 天）都要把缺读并进详情页那份账"
    );
}

/// 回归：非法周期值不得 panic（`panic = "abort"` 下会直接终止进程，
/// 且 `gui.default_period` 每次启动都会重聚合 —— 曾导致应用永久无法启动）。
#[test]
fn invalid_days_never_panic_on_date_math() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("period_guard");

    // 这些值此前都会让 `NaiveDate - Days::new(days as u64)` panic
    for days in [-2i64, -100, i64::MIN, i64::MAX, MAX_QUERY_DAYS + 1] {
        let _ = get_stats(Some(days), None);
        let _ = get_app_stats(Some(days), None);
        let _ = get_daily_counts(days, None);
        let _ = get_weekday_stats(days);
    }
    // 合法值同样走通
    let _ = get_stats(Some(7), None);
    let _ = get_daily_counts(7, None);
}

/// 近 N 天含今天与过去，不含时钟拨错或恢复文件带进来的未来行。
#[test]
fn finite_period_totals_exclude_future_rows_in_every_domain() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("period_future_rows");
    let today = Local::now().date_naive();
    let year = today.year();
    let today_dk = day_key_of_date(today);
    let device_key = "VID_046D&PID_C52B";
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        for (dk, count, seconds) in [
            (today_dk - 1, 2, 20),
            (today_dk, 3, 30),
            (today_dk + 1, 100, 1000),
        ] {
            conn.execute(
                "INSERT INTO daily_counts(date_key, count, seconds) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, count, seconds],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO key_counts(date_key, key_name, count) VALUES (?1, 'A', ?2)",
                rusqlite::params![dk, count],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO app_usage(date_key, app_name, seconds) VALUES (?1, 'Editor', ?2)",
                rusqlite::params![dk, seconds],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO devices(device_key, name, kind) VALUES (?1, '鼠标', 'mouse')",
            [device_key],
        )
        .unwrap();
        let device_id = connection::device_id_of(&conn, device_key).unwrap();
        for (dk, count) in [(today_dk - 1, 2), (today_dk, 3), (today_dk + 1, 100)] {
            conn.execute(
                "INSERT INTO device_counts(date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, device_id, count],
            )
            .unwrap();
        }
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let keys = stats_totals(Some(2), None);
    assert_eq!(keys.total, 5, "近 2 天只能含昨天和今天: {keys:?}");
    assert_eq!(keys.rows.get("A"), Some(&5));
    assert!(keys.unreadable.is_empty(), "实得 {:?}", keys.unreadable);

    let apps = app_stats_totals(Some(2), None);
    assert_eq!(apps.total, 50, "未来应用时长不该算进近 2 天: {apps:?}");
    assert_eq!(apps.rows.get("Editor"), Some(&50));
    assert!(apps.unreadable.is_empty(), "实得 {:?}", apps.unreadable);

    let devices = device_totals(Some(2), None);
    assert_eq!(devices.total, 5, "未来设备输入不该算进近 2 天: {devices:?}");
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].count, 5);
    assert!(
        devices.unreadable.is_empty(),
        "实得 {:?}",
        devices.unreadable
    );

    assert_eq!(stats_totals(None, None).total, 105, "全历史仍应保留未来行");
    assert_eq!(app_stats_totals(None, None).total, 1050);
    assert_eq!(device_totals(None, None).total, 105);

    // 详情页「全部」档：分子早已剔除未来行，分母/排名/台数也必须同口径，
    // 否则同一张弹窗里占比小于 100%、只存在于未来的应用或设备还能排第一。
    let dd = get_device_detail(device_key, 0);
    assert_eq!(
        (dd.period_count, dd.period_total),
        (5, 5),
        "设备详情全部档的分子与分母都要排除未来行: {dd:?}"
    );
    assert_eq!((dd.rank, dd.device_count, dd.all), (1, 1, 5));
    let ad = get_app_detail("Editor", 0);
    assert_eq!(
        (ad.period_seconds, ad.period_total),
        (50, 50),
        "应用详情全部档的分子与分母都要排除未来行: {ad:?}"
    );
    assert_eq!((ad.rank, ad.app_count, ad.all), (1, 1, 50));
}

/// 设备详情：各周期次数、活跃天数、首末日期、排名占比与近 30 天分布。
#[test]
fn device_detail_reports_periods_and_trend() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devdetail");

    let today = Local::now().date_naive();
    let dk = |d: &chrono::NaiveDate| day_key_of_date(*d);
    // B14-2 后库里的键是身份形态；鼠标/键盘两面靠接口段（&MI_00/&MI_01）区分，
    // 同 VID/PID 不同接口不会并组（这正是接口段进键的原因）。
    let a = "VID_046D&PID_C52B&MI_00";
    let b = "VID_046D&PID_C52B&MI_01";
    {
        let path = paths::year_db_path(today.year());
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, today.year()).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
            rusqlite::params![a, "HID 鼠标 · 046D/C52B", "mouse"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
            rusqlite::params![b, "HID 键盘 · 046D/C52B", "keyboard"],
        )
        .unwrap();
        let dev_id = |key: &str| -> i64 {
            crate::db::connection::device_id_of(&conn, key).expect("设备 id")
        };
        let ins = |key: &str, off: i64, n: i64| {
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk(&today) - off, dev_id(key), n],
            )
            .unwrap();
        };
        ins(a, 0, 100);
        ins(a, 1, 50);
        ins(a, 2, 25);
        ins(b, 0, 10);
        // 未来日期的行（时钟被拨快后回拨、恢复旧备份）：详情各口径都不该算它，
        // 尤其不能让"周期次数"超过分母、「最后记录日期」显示明天。
        ins(a, -1, 7);
        // 键名明细：A 设备今天 左下键多于滚轮；B 设备也有明细（用于验证按设备隔离）
        for (key, n, off) in [
            ("鼠标左键", 60, 0),
            ("滚轮上滑", 40, 0),
            ("鼠标左键", 150, 1),
        ] {
            conn.execute(
                "INSERT INTO device_key_counts (date_key, device_id, key_name, count) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![dk(&today) - off, dev_id(a), key, n],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO device_key_counts (date_key, device_id, key_name, count) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![dk(&today), dev_id(b), "空格", 10],
        )
        .unwrap();
    }
    crate::device_alias::invalidate_cache();

    // 今日视角
    let d = get_device_detail(a, -1);
    assert_eq!(d.today, 100);
    assert_eq!(d.period_count, 100, "今日周期只算今天");
    assert_eq!(d.period_total, 110, "占比分母 = 今日全部设备");
    assert_eq!(d.rank, 1, "今日该设备第一");
    assert_eq!(d.device_count, 2);
    assert_eq!(d.kind_rank, 1, "鼠标类型内第一");
    assert_eq!(d.kind_count, 1);
    assert_eq!(d.kind, "mouse");

    // 全部历史视角
    let d = get_device_detail(a, 0);
    assert_eq!(d.all, 175);
    assert_eq!(d.today, 100);
    assert_eq!(d.week, 175, "三天数据都在 7 天窗口内");
    assert_eq!(d.month, 175);
    assert_eq!(d.period_count, 175);
    assert_eq!(d.active_days, 3);
    assert!((d.avg_per_active_day - 175.0 / 3.0).abs() < 0.01);
    assert_eq!(
        d.first_date,
        (today - chrono::Duration::days(2)).to_string()
    );
    assert_eq!(d.last_date, today.to_string());
    assert_eq!(d.trend.len(), 30, "近 30 天分布固定 30 格");
    assert_eq!(d.trend.last().unwrap().1, 100, "最后一格是今天");
    assert_eq!(
        d.trend[0].0,
        (today - chrono::Duration::days(29)).to_string()
    );

    // 近 2 天窗口：只含今天与昨天
    let d = get_device_detail(a, 2);
    assert_eq!(d.period_count, 150);
    assert_eq!(d.period_total, 160);

    crate::device_alias::invalidate_cache();
}

/// 0/负数的 device_counts 行只可能是手改/坏导入/旧备份留下的垃圾：
/// 与 app_usage 的负秒同一把尺子——逐行钳到 0，0 次行不算「有输入的天」，
/// 全零/负数的设备不进榜；详情与排行的分母必须同口径，否则占比会超过 100%。
#[test]
fn zero_and_negative_device_counts_do_not_inflate_active_days_or_rank() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devdetail_dirty_counts");
    let today = Local::now().date_naive();
    let dk = |off: i64| day_key_of_date(today - chrono::Duration::days(off));
    let a = "VID_046D&PID_C52B&MI_00";
    let b = "VID_046D&PID_C52B&MI_01";
    {
        let path = paths::year_db_path(today.year());
        let conn = crate::db::connection::open_rw(&path).unwrap();
        crate::db::connection::ensure_schema(&conn, today.year()).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, '鼠标', 'mouse')",
            [a],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, '键盘', 'keyboard')",
            [b],
        )
        .unwrap();
        let id_a = crate::db::connection::device_id_of(&conn, a).unwrap();
        let id_b = crate::db::connection::device_id_of(&conn, b).unwrap();
        for (off, n) in [(3, 10), (2, 0), (1, -5)] {
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk(off), id_a, n],
            )
            .unwrap();
        }
        // 只有 0 次行的设备不该出现在排行与详情里。
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, 0)",
            rusqlite::params![dk(2), id_b],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let totals = device_totals(None, None);
    assert_eq!(totals.total, 10, "负数行不能抵掉有效计数: {totals:?}");
    let row = totals
        .devices
        .iter()
        .find(|d| d.key == a)
        .expect("有正计数的设备应在榜");
    assert_eq!(row.count, 10, "排行也要把负数钳到 0 再求和");
    assert!(
        !totals.devices.iter().any(|d| d.key == b),
        "全是 0/负数行的设备不该进榜: {:?}",
        totals.devices
    );

    let d = get_device_detail(a, 0);
    assert_eq!(d.all, 10, "全部次数按钳零后的行求和");
    assert_eq!(d.period_count, 10);
    assert_eq!(d.period_total, totals.total, "详情分子与排行分母同口径");
    assert_eq!(d.active_days, 1, "0 次与负数的行不算有输入的天");
    assert_eq!(
        d.first_date,
        (today - chrono::Duration::days(3)).to_string()
    );
    assert_eq!(d.last_date, (today - chrono::Duration::days(3)).to_string());
    assert!((d.avg_per_active_day - 10.0).abs() < 0.01);
    assert_eq!(d.trend.last().unwrap().1, 0, "今天没输入，趋势应为 0");
    let yesterday = d.trend.len() - 2;
    assert_eq!(
        d.trend[yesterday].1, 0,
        "负数的行在趋势里按 0，不能画成负柱"
    );

    // 只有 0 行的设备：详情各项为 0、不进榜，不因垃圾行显示成「今天刚用过」。
    let zero = get_device_detail(b, 0);
    assert_eq!((zero.all, zero.period_count, zero.active_days), (0, 0, 0));
    assert_eq!(
        (zero.first_date.as_str(), zero.last_date.as_str()),
        ("", "")
    );
    assert_eq!(zero.rank, 0, "钳成 0 次的设备不该占名次");
}

/// 单设备详情那两条 helper 与「类型那一格背后的那一问」都走同一批三态尺子
/// （形状判据，理由同 `the_window_readers_ask_the_three_state_table_ruler`）。
///
/// 额外钉一条：它们必须问 `device_ids_of_identity_checked`，不许再写一条吞错误的变体
/// （把"登记表读不动"折成"这台设备在这个库没有 id"，于是整年的明细安静消失，界面念的是
/// "这台设备最近用得少了"）。那个 `Vec` 版包装本轮已随唯一调用方改走三态而删掉，
/// 这条判据防的是它被造回来。
///
/// ⚠ 与上一条判据同理，`registered_kind` 的臂各有几只是**行为**覆盖、几只是形状：
/// 现量过的行为腿是"连库都打不开"与"登记表扫不动"，`table_presence` 问不出那一臂
/// 与 `QueryReturnedNoRows` 那一臂只有这条形状判据守着（要"表问得出、内容问不出"以外
/// 的形状才触发，本轮没造那种夹具）。
#[test]
fn the_device_detail_readers_ask_the_three_state_rulers() {
    // O1.2：设备详情整段已抽到 `../device_detail.rs`，生产段拼起来扫。
    let src = super::support::prod_src();
    let prod = &src[..];
    for header in ["fn device_date_series(", "fn registered_kind("] {
        let at = prod
            .find(header)
            .unwrap_or_else(|| panic!("{header} 找不到了"));
        let raw = &prod[at..at + prod[at..].find("\n}").expect("函数体切不出来")];
        let body: String = raw
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !body.contains("table_exists("),
            "{header} 又用 bool 那把尺子问表"
        );
        assert!(
            !body.contains("device_ids_of_identity(conn,"),
            "{header} 回到了吞错误的 ids 那一条：登记表读不动会被折成「这台设备这年没记录」"
        );
        assert!(
            body.contains("device_ids_of_identity_checked("),
            "{header} 必须问那条会说出原因的 ids"
        );
        assert!(
            !body.contains("with_ro_conn(&path"),
            "{header} 用只回 None 的那条打开库 —— 「打不开」就没人说了"
        );
        assert!(
            body.contains("with_ro_conn_why("),
            "{header} 必须带走打开失败的原因"
        );
        assert!(
            body.contains("connection::table_presence_cached(conn,"),
            "{header} 问表要走三态那把尺子（读侧走带记忆的那一条），不是 bool"
        );
        assert!(
            !body.contains("connection::table_presence(conn,"),
            "{header} 回到了不记忆的那一条 ⇒ 同一趟里为同一个库重复问同一张表"
        );
        assert!(
            body.contains("Presence::Unreadable(why) => return YearRead::Unreadable(why)"),
            "{header} 问不出那一臂必须原样交出去，不许落进 NoTable（「没这张表」）"
        );
    }
}

/// 设备详情那一页必须说得出"这一轮哪几问没答上来"。
///
/// 详情按年份库要跑几趟（按天序列、排行，外加类型那一问），这些问以前各折各的：
/// 读不动时界面交出的是一句关于用户历史的假话，而不是"这次没读全"。
/// ⚠ 从前这里还多两问（键名明细本体、"这台设备记过明细吗"的标记），随 `keys` 那三个
/// 字段一起撤了 —— 原生弹窗不画那张表、命令行也没有出口，全仓零读者（2026-11-02 现量）。
/// 剩下每一问仍要能点名。
#[test]
fn the_device_detail_says_which_readings_are_incomplete() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_detail_gaps");
    let this = Local::now().year();
    let key = r"\\?\hid#vid_1234&pid_5678#fake&0000";
    let dk = day_key_of_date(Local::now().date_naive());

    // 好的一年：明细与按天都有；读全了就不许凭空造一句
    {
        let conn = connection::open_rw(&paths::year_db_path(this)).unwrap();
        connection::ensure_schema(&conn, this).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (id, device_key, name, kind) VALUES (7, ?1, '鼠标', 'mouse')",
            [key],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 7, 40)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (?1, 7, '左键', 25)",
            [dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let healthy = get_device_detail(key, 0);
    assert!(
        healthy.unreadable.is_empty(),
        "读全了不该造一句警告，实得 {:?}",
        healthy.unreadable
    );
    assert_eq!(
        healthy.all, 40,
        "夹具得真被读进来，否则下面那些断言测的是空集（按天那一栏），实得 {}",
        healthy.all
    );

    // 坏的一年（文件不是 SQLite）：两栏各点一条名，已读到的数不许一起归零
    let broken = this + 1;
    std::fs::write(
        paths::year_db_path(broken),
        b"this is not a sqlite database at all",
    )
    .unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let detail = get_device_detail(key, 0);
    // 过滤认**整段前缀**「2027 年库」：只比年份数字会被临时目录名里的纳秒串撞上
    // （实测 `…_179511220287…` 里就含着 "2028"），于是断到别人的那一句上去。
    let broken_prefix = format!("{broken} 年库");
    assert!(
        detail
            .unreadable
            .iter()
            .any(|g| g.starts_with(&broken_prefix) && g.contains("按天序列")),
        "按天序列那一年读不出来必须点名，实得 {:?}",
        detail.unreadable
    );

    // **库头合法、明细那几页坏**：取行撞上就是 `Err`，不许折成"这台设备的明细就这些"
    let tail = this + 2;
    let tail_path = paths::year_db_path(tail);
    // 边车先清一遍（第二遍在刷坏页之前）：见 [`strip_db_sidecars`]。
    strip_db_sidecars(&tail_path);
    if let Err(e) = std::fs::remove_file(&tail_path) {
        assert!(
            crate::data_location::is_confirmed_absent(&e),
            "换夹具前删不掉这一年的库（不是「本来就没有」）: {e}"
        );
    }
    {
        let conn = connection::open_rw(&tail_path).unwrap();
        connection::ensure_schema(&conn, tail).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (id, device_key, name, kind) VALUES (7, ?1, '鼠标', 'mouse')",
            [key],
        )
        .unwrap();
        // 别人家的设备把页铺到文件后半段：这一台的行要到 seek 之后才撞坏页
        for i in 0..12_000i64 {
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (1, ?1, 1)",
                [100 + i],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (1, ?1, ?2, 1)",
                rusqlite::params![100 + i, format!("K{i}")],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, 7, 60)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_key_counts (date_key, device_id, key_name, count) VALUES (?1, 7, '右键', 33)",
            [dk],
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
        "夹具太小，明细没铺到文件后半段（实得 {} 字节）",
        bytes.len()
    );
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&tail_path, &bytes).unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let half = get_device_detail(key, 0);
    let tail_prefix = format!("{tail} 年库");
    let named: Vec<&String> = half
        .unreadable
        .iter()
        .filter(|g| g.starts_with(&tail_prefix))
        .collect();
    assert!(
        !named.is_empty(),
        "{tail} 这一年读不出来必须点名（按天序列与设备榜这两问都会撞上坏页），\
         实得 {:?}",
        half.unreadable
    );
    for g in &named {
        assert!(
            !g.contains("打不开"),
            "这一臂是打得开、读到一半坏页，原因别说错：{g}"
        );
    }
}

/// 设备维度同一条口径：`device_counts` 没这张表 ⇒ 安静空榜；读不出来 ⇒ 点名。
#[test]
fn device_totals_says_which_year_it_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_device_gaps");
    let year = Local::now().year();
    let path = paths::year_db_path(year);

    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (a INTEGER);")
            .unwrap();
    }
    let none = device_totals(None, Some(year));
    assert!(
        none.devices.is_empty() && none.unreadable.is_empty(),
        "没有 `device_counts` 是真没有数据，实得 {:?}",
        none.unreadable
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");

    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    let broken = device_totals(None, Some(year));
    assert!(
        broken
            .unreadable
            .iter()
            .any(|g| g.contains("设备统计") && g.contains(&year.to_string())),
        "读不出来的那一年必须点名，实得 {:?}",
        broken.unreadable
    );
    assert_eq!(
        broken.total, 0,
        "旧写法在这里交回 0 台 / 0 次，与「今天没插设备」同形"
    );
}

/// 看板「设备数」那一格：跨年按身份去重、没有表安静为 0、读不出来要点名。
///
/// 与 `device_totals` 不是一把尺子（那把读 `device_counts`，问的是"窗口里有活动的设备"）。
/// 去重这条最容易错：同一台键盘换过一次接口，两个年度库里就各留一行，按行数相加
/// 会把一台念成两台 —— 而这正是这一格存在的意义（"我一共认得几台"）。
#[test]
fn the_device_registry_counts_distinct_identities_across_years() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_dash_devices");
    let year = Local::now().year();
    let prev = year - 1;
    let dk = day_key_of_date(Local::now().date_naive());
    let seed = |y: i32, keys: &[&str]| {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        // `available_years()` 只列"聚合表里还有行"的年份，所以每年都得摆一行聚合数据
        conn.execute_batch(
            "CREATE TABLE daily_counts (date_key INTEGER PRIMARY KEY, count INTEGER, seconds INTEGER);
             CREATE TABLE devices (id INTEGER PRIMARY KEY, device_key TEXT, name TEXT, kind TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 1)",
            [dk],
        )
        .unwrap();
        for key in keys {
            conn.execute(
                "INSERT INTO devices (device_key, name, kind) VALUES (?1, 'x', 'keyboard')",
                [*key],
            )
            .unwrap();
        }
    };
    // 本年：同一台键盘的两个实例路径（身份都是 AAA）+ 一台鼠标 BBB
    seed(year, &["HID#AAA#1", "HID#AAA#2", "HID#BBB#1"]);
    // 上一年：那台键盘（又一条实例路径）+ 一台新的 CCC
    seed(prev, &["HID#AAA#MI_02", "HID#CCC#1"]);
    invalidate_years_cache();
    connection::clear_ro_cache();

    let got = device_registry_totals();
    assert!(
        got.unreadable.is_empty(),
        "两个库都读得动，实得 {:?}",
        got.unreadable
    );
    assert_eq!(
        got.devices, 3,
        "四个登记行里三个身份（AAA 跨库、跨实例路径都算一台）；按行数相加会是 4"
    );

    // 有聚合行但没有 devices 表 = 那一年真没登记过设备，安静为 0、不编错误
    connection::clear_ro_cache();
    std::fs::remove_file(paths::year_db_path(prev)).unwrap();
    {
        let conn = connection::open_rw(&paths::year_db_path(prev)).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (date_key INTEGER PRIMARY KEY, count INTEGER, seconds INTEGER);
             INSERT INTO daily_counts VALUES (1, 1, 1);",
        )
        .unwrap();
    }
    connection::clear_ro_cache();
    invalidate_years_cache();
    let no_table = device_registry_totals();
    assert_eq!(
        no_table.devices, 2,
        "少了一年 ⇒ 只剩本年那三个登记行里的两个身份"
    );
    assert!(
        no_table.unreadable.is_empty(),
        "没有 devices 表是真答案，实得 {:?}",
        no_table.unreadable
    );

    // 读不出来的那一年：点名，并且**不许**把已读到的那些当成全貌闭嘴说个总数
    std::fs::write(paths::year_db_path(prev), b"not a database").unwrap();
    connection::clear_ro_cache();
    invalidate_years_cache();
    let broken = device_registry_totals();
    assert!(
        broken
            .unreadable
            .iter()
            .any(|g| g.contains(&prev.to_string()) && g.contains("设备登记")),
        "读不出来的那一年必须点名，实得 {:?}",
        broken.unreadable
    );
}

/// 设备详情的键名明细：跨年度库合并、按周期裁剪、只算这台设备、并列顺序稳定。
///
/// 这张表在 2026-11-02 被撤过一次（弹窗不画、CLI 没出口，零读者），写入侧却一直没停。
/// 2026-12-09 补回来时唯一的风险就是「读的量对不上攒的量」：跨年漏一库、窗口算错、
/// 或把同库另一台设备的键名并进来。三种都在下面钉住。
#[test]
fn device_key_breakdown_merges_years_and_respects_period() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devq_keys");

    let this_year = Local::now().year();
    let prev_year = this_year - 1;
    let full = "HID#VID_24AE&PID_1464&MI_00#7&1f126e19&0&0000";
    let other = "VID_1111&PID_2222&MI_00";
    let today_key = day_key_of_date(Local::now().date_naive());
    let prev_day = day_key_of_date(chrono::NaiveDate::from_ymd_opt(prev_year, 6, 1).expect("date"));

    for (year, dk, mine) in [
        (
            this_year,
            today_key,
            vec![("鼠标左键", 5i64), ("滚轮上滑", 2i64)],
        ),
        (this_year, today_key - 1, vec![("鼠标左键", 3i64)]),
        (prev_year, prev_day, vec![("鼠标右键", 7i64)]),
    ] {
        let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (device_key, name, kind) VALUES (?1, '我的鼠标', 'mouse')",
            [full],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO devices (device_key, name, kind) VALUES (?1, '别的鼠标', 'mouse')",
            [other],
        )
        .unwrap();
        let mine_id = crate::db::connection::device_id_of(&conn, full).expect("本设备 id");
        let other_id = crate::db::connection::device_id_of(&conn, other).expect("别的设备 id");
        for (name, n) in mine {
            conn.execute(
                "INSERT INTO device_key_counts (date_key, device_id, key_name, count) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![dk, mine_id, name, n],
            )
            .unwrap();
        }
        // 同一年的另一台设备：它的键名一次都不许出现在我的详情里
        conn.execute(
            "INSERT INTO device_key_counts (date_key, device_id, key_name, count) \
             VALUES (?1, ?2, '别人的键', 99)",
            rusqlite::params![dk, other_id],
        )
        .unwrap();
        // 让这一年算「有数据」（available_years 看 daily_counts）
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 10)",
            rusqlite::params![dk],
        )
        .unwrap();
        drop(conn);
    }
    invalidate_years_cache();

    let today = get_device_detail(full, -1);
    let names: Vec<&str> = today.keys.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["鼠标左键", "滚轮上滑"],
        "今日只算今天；实得 {:?}",
        today.keys
    );
    assert_eq!(today.keys[0].count, 5);
    assert_eq!(today.key_total, 7, "另一台设备的键名不许混进来");

    let all = get_device_detail(full, 0);
    let order: Vec<(&str, i64)> = all
        .keys
        .iter()
        .map(|k| (k.name.as_str(), k.count))
        .collect();
    assert_eq!(
        order,
        vec![("鼠标左键", 8), ("鼠标右键", 7), ("滚轮上滑", 2)],
        "跨年合并 + 次数降序"
    );
    assert_eq!(all.key_total, 17);
    assert!(
        all.unreadable.is_empty(),
        "读全了就别报缺读：{:?}",
        all.unreadable
    );

    // 近 30 天：去年的 6 月 1 日在窗口外
    let month = get_device_detail(full, 30);
    let month_rows: Vec<(&str, i64)> = month
        .keys
        .iter()
        .map(|k| (k.name.as_str(), k.count))
        .collect();
    assert_eq!(
        month_rows,
        vec![("鼠标左键", 8), ("滚轮上滑", 2)],
        "窗口只算最近 30 天"
    );
    assert_eq!(month.key_total, 10);
}
/// 非法周期（如 -2）必须在入口归一，不许出现「分子今日 / 分母全史」的拼盘。
///
/// 修前：`period_start_key(-2)` 夹到 1 ⇒ 分子是今日；而下半分母走
/// `device_totals((period > 0).then_some(period))` 对 -2 传 None ⇒ 全史。
/// 同一张弹窗里 `period_count` 是今天的 3 次，`period_total`/`rank` 却是全史 ——
/// 占比与名次都失真，而 `unreadable` 为空、屏上没有任何一句话解释。
#[test]
fn an_invalid_negative_period_reads_as_today_on_both_halves() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("devdetail_bad_period");
    let today = Local::now().date_naive();
    let dk = day_key_of_date(today);
    let a = "VID_1111&PID_2222&MI_00";
    let b = "VID_1111&PID_2222&MI_01";
    {
        let path = paths::year_db_path(today.year());
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, today.year()).unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, '鼠标', 'mouse')",
            [a],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES (?1, '键盘', 'keyboard')",
            [b],
        )
        .unwrap();
        let dev_id =
            |key: &str| -> i64 { connection::device_id_of(&conn, key).expect("设备 id") };
        let ins = |key: &str, off: i64, n: i64| {
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk - off, dev_id(key), n],
            )
            .unwrap();
        };
        ins(a, 0, 3);
        ins(b, 0, 7);
        // 更早的历史：只该进「全部」，不该进今日/今日的分母
        ins(a, 10, 400);
        ins(b, 10, 90);
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let today_only = get_device_detail(a, -1);
    let bad = get_device_detail(a, -2);
    assert_eq!(
        bad.period, -1,
        "非法周期要归一到「今日」，别把 -2 原样念到屏上"
    );
    assert_eq!(bad.period_count, today_only.period_count, "分子是今日");
    assert_eq!(
        bad.period_total, today_only.period_total,
        "分母必须与分子同一个窗口，实得 {} vs {}（修前是全史 500）",
        bad.period_total, today_only.period_total
    );
    assert_eq!(bad.rank, today_only.rank, "排名也要同一个窗口");
    assert_eq!(bad.device_count, today_only.device_count);
    assert_eq!(bad.kind_rank, today_only.kind_rank);
    assert_eq!(bad.kind_count, today_only.kind_count);
    // 全部那一档仍要看得见历史：这一条防「把非法值统一改成 0」的修法
    assert_eq!(get_device_detail(a, 0).period_count, 403);
}
