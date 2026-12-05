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

/// 日期 ↔ 天数序号必须原样往返。
///
/// 说明清楚它的适用边界：在 UTC+8 这台机器上，改前改后都过 —— 老实现的错要
/// 在**负偏移时区**（`day_key_to_date` 把偏移加了第二次 → 每行日数据标到前一天）
/// 或**有夏令时的时区**（`day_key_of_date` 加的是"此刻"的偏移 → 冬天查夏天少一天）
/// 才露出来。留着它是为了让任何一次时区相关的改动都不能悄悄把这条不变量弄坏，
/// 也是 CI（跑在别的时区）上的真守卫。
#[test]
fn day_key_roundtrips_over_eight_hundred_days() {
    let base = chrono::NaiveDate::from_ymd_opt(2024, 1, 1).expect("date");
    for i in 0..800u64 {
        let d = base + chrono::Days::new(i);
        let k = day_key_of_date(d);
        assert_eq!(day_key_to_date(k), Some(d), "{d} -> {k} -> 反算不一致");
    }
    // 序号就是"距 1970-01-01 的天数"，与本机时区无关
    assert_eq!(
        day_key_of_date(chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("date")),
        0
    );
    assert_eq!(
        day_key_of_date(chrono::NaiveDate::from_ymd_opt(1970, 1, 2).expect("date")),
        1
    );
    assert_eq!(
        day_key_of_date(base + chrono::Days::new(365)) - day_key_of_date(base),
        365
    );
    // 往 1970 之前同样要往返。旧实现里 `day_key_to_date` 只对非负序号工作
    // （`u64::try_from(...).ok()?`），负序号一律 `None` ⇒ 归档算不出目标年份、
    // 按日视图丢掉那一行，而总计照算（两本账）。
    let eve = chrono::NaiveDate::from_ymd_opt(1969, 12, 31).expect("date");
    for i in 0..4000u64 {
        let d = eve.checked_sub_days(chrono::Days::new(i)).expect("date");
        let k = day_key_of_date(d);
        assert!(k < 0, "{d} 的序号应当是负数，实得 {k}");
        assert_eq!(day_key_to_date(k), Some(d), "{d} -> {k} -> 反算不一致");
    }
}

/// 换算的两端都得是不溢出的纯函数 —— release 配置是 `panic = "abort"`，
/// 一个在 `i64::MIN` 上写错的 `-x` 就是整个应用消失。
#[test]
fn day_key_to_date_handles_the_extremes_without_panicking() {
    assert_eq!(
        day_key_to_date(-1),
        chrono::NaiveDate::from_ymd_opt(1969, 12, 31),
        "历元前一天要解得开"
    );
    assert_eq!(
        day_key_to_date(-100_000_000),
        None,
        "约公元前 27 万年，超出范围"
    );
    assert_eq!(day_key_to_date(i64::MIN), None, "不能因为取反而溢出");
    assert_eq!(day_key_to_date(i64::MAX), None);
}

/// `hour_of_ts` 在 1970 之前也必须落在 0..=23。
///
/// `div_euclid(3600)` 对负瞬时给出负商，而 Rust 的 `%` 跟着被除数的符号走 ⇒
/// 旧写法算出 -1..-23 这种「小时」：它进得了 `(date_key, hour)` 主键、却永远
/// 落在任何 0..=23 的读侧窗口之外（又是总数算它、小时图看不见那一族）。
#[test]
fn hour_of_ts_stays_in_range_before_the_epoch() {
    let day_start = |dk: i64| dk * 86_400 - local_utc_offset_seconds();
    for dk in [-4000i64, -2, -1, 0, 1, 20727] {
        for h in 0..24i64 {
            let got = hour_of_ts(day_start(dk) + h * 3600);
            assert_eq!(got, h, "date_key={dk} 的第 {h} 小时，实得 {got}");
        }
    }
}

/// 查询用的日期序号，必须等于写入侧给"该日中午那个瞬时"算出的序号。
///
/// 取中午是刻意避开夏令时切换的那一小时（那里任何按瞬时分桶的写法都有歧义）。
#[test]
fn day_key_of_date_matches_the_instant_based_key_at_local_noon() {
    use chrono::{Local, TimeZone};
    for (y, m, d) in [
        (2024, 1, 5),
        (2024, 3, 31),
        (2024, 7, 1),
        (2024, 10, 27),
        (2025, 12, 31),
    ] {
        let date = chrono::NaiveDate::from_ymd_opt(y, m, d).expect("date");
        let naive = date.and_hms_opt(12, 0, 0).expect("noon");
        let ts = Local
            .from_local_datetime(&naive)
            .latest()
            .expect("可解析")
            .timestamp();
        assert_eq!(
            day_key_of_date(date),
            day_key_of_ts(ts),
            "{date} 的查询序号与写入侧分桶不一致"
        );
    }
}

/// 空壳年度库不该再算进 `available_years()`。
///
/// 年份列表按文件名取，于是「按日期把一整年删空」（`cleanup_old_data`）或历史
/// 遗留的空文件，会让此后每一轮刷新都为它开一次连接、把全部聚合查询各跑一遍，
/// 备份与 VACUUM 也各挨一次 —— 收益是 0，因为它一行数据都没有。
#[test]
fn available_years_skips_empty_shell_dbs() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("years_shell");
    invalidate_years_cache();

    // 2031：只有表结构的空壳；2032：有一行聚合数据
    for y in [2031, 2032] {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
        if y == 2032 {
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (1, 1, 1)",
                [],
            )
            .unwrap();
        }
    }
    invalidate_years_cache();
    let years = available_years();
    assert!(years.contains(&2032), "有数据的年份必须在: {years:?}");
    assert!(!years.contains(&2031), "空壳年份不该再被扫: {years:?}");

    // 读不了的库方向相反，必须**保留**：宁可多扫一趟，也不能因为一次 I/O
    // 失败或文件损坏，把一整年静默地从统计里抹掉。
    std::fs::write(paths::year_db_path(2033), b"not a database at all").unwrap();
    invalidate_years_cache();
    assert!(
        available_years().contains(&2033),
        "损坏的年度库应按「有数据」保守处理"
    );
}

/// 数据目录枚举到一半出错时，名单必须整份失败而不是少一年。
///
/// 旧写法 `entries.flatten()` 把那一项静默跳过：`try_available_years()` 是备份、
/// 清理、压缩、重置的唯一名单来源，少一年就有一年的库既不备份也不被处理，
/// 而回执照样念「完成」。这条用例用脚本化的条目迭代器直接钉住"出错即失败"。
#[test]
fn a_half_readable_data_dir_fails_the_year_listing_instead_of_dropping_a_year() {
    let dir = std::path::Path::new(r"E:\data");
    let script = vec![
        Ok(std::path::PathBuf::from(r"E:\data\focusflow_2026.db")),
        Ok(std::path::PathBuf::from(r"E:\data\notes.txt")),
        Err(std::io::Error::other("枚举中断")),
        Ok(std::path::PathBuf::from(r"E:\data\focusflow_2025.db")),
    ];
    let why = collect_year_db_names(dir, script.into_iter())
        .expect_err("有条目列不出来时，整份年度库名单不许交出来");
    let why = why.to_string();
    assert!(why.contains("1 个条目列不出来"), "{why}");
    assert!(why.contains("枚举中断"), "{why}");
    assert!(why.contains(&dir.display().to_string()), "{why}");

    // 对照：读得全时只认 `focusflow_<1000..=9999>.db`，别的名字不进名单
    let clean = vec![
        Ok(std::path::PathBuf::from(r"E:\data\focusflow_2026.db")),
        Ok(std::path::PathBuf::from(r"E:\data\focusflow_0000.db")),
        Ok(std::path::PathBuf::from(r"E:\data\focusflow_2026.db-wal")),
    ];
    assert_eq!(
        collect_year_db_names(dir, clean.into_iter()).unwrap(),
        vec![2026]
    );
}

/// 「这一年的库在不在」必须能说出"我不知道"。
///
/// `Path::exists()` 把任何一次 stat 失败都答成"没有"，而 `get_daily_counts` 对"没有"
/// 的做法是安静地跳过那一年 —— 于是休眠的移动盘、被同步盘换成普通文件的 `data`、
/// 杀软首扫，全都被读成「那几年我没打字」，日志零字，而同一页上「今日」卡片还是真数。
/// 这个 helper 按路径问（不收 `&self`），所以三态都能直接钉，不用碰进程全局。
#[test]
fn the_year_db_presence_question_can_also_say_it_cannot_tell() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("year_presence");
    let present = tmp.path().join("focusflow_2026.db");
    std::fs::write(&present, b"whatever").expect("写一个存在的库文件");
    let absent = tmp.path().join("focusflow_1999.db");

    assert!(year_db_presence(&present).unwrap(), "在就是在");
    assert!(
        !year_db_presence(&absent).unwrap(),
        "确认没有（NotFound）才是「那一年没有库」"
    );
    // 目录也算"在"：它会在后面真开一次连接时失败，那条路上有自己的日志
    // （`每日计数查询失败`），不该在这里被折成"没有"。
    let dir = tmp.path().join("focusflow_2027.db");
    std::fs::create_dir_all(&dir).expect("把某年的库位置做成目录");
    assert!(year_db_presence(&dir).unwrap(), "是个目录也不能说成没有");

    // 实测那一支：**`data` 被换成普通文件时，这台 Windows 的 stat 报的是 NotFound**，
    // 所以它落在「确认没有」而不是「说不出」。上一版用例假设它报"不是目录"，跑出来是
    // `Ok(false)` —— 判据要按量出来的写。（上游 `paths::ensure_dir` 在那个位置建不成
    // 目录时另有它自己的 error 日志，见 bc86445 那轮。）
    let plain = tmp.path().join("focusflow_2028.db");
    std::fs::write(&plain, b"not a folder").unwrap();
    let nested = plain.join("focusflow_2029.db");
    assert!(
        !year_db_presence(&nested).unwrap(),
        "父是普通文件在本机的读法是 NotFound ⇒ 按「没有」处理"
    );

    // 判据表：哪些码算"确认没有"、哪些算"说不出"。
    // ⚠ 这一臂**不再是眼验账**：`an_unanswerable_presence_question_is_not_read_as_no_database`
    // 用自指目录 junction 让真实的 stat 失败（os error 1921）走满整条链。这里按码钉的是
    // **映射规则**（哪些码不许折成"没有"），那条用例钉的是**真实系统调用下这一臂走得到**
    // ——两件事，谁也不替代谁，所以两条都留着。
    // （上一版这里写着"无头造不出真实的 stat 失败，要 ACL 拒绝或杀软握着句柄"：前一句被
    // 现量推翻——`mklink /J` 不要管理员，而这一臂要的只是 stat 回来的码不是 2/3。）
    for code in [2, 3] {
        // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND
        assert!(
            matches!(
                classify_stat(Err(std::io::Error::from_raw_os_error(code))),
                Ok(false)
            ),
            "错误码 {code} 该算「确认没有」：全新安装与那年没数据都是这个形状"
        );
    }
    for code in [5, 32, 267] {
        // ERROR_ACCESS_DENIED / ERROR_SHARING_VIOLATION / ERROR_DIRECTORY
        let got = classify_stat(Err(std::io::Error::from_raw_os_error(code)));
        let Err(e) = got else {
            panic!("错误码 {code} 不许被折成「没有」，实得 {got:?}");
        };
        assert_ne!(
            e.kind(),
            std::io::ErrorKind::NotFound,
            "码 {code} 要落在「说不出」这一支"
        );
    }

    // 形状腿：那道"在不在"之问里 `exists()` 尺子不许回来，三态也不许再折成 bool。
    // 锚点第二次搬家：这轮把四处读数各自问的那一遍并成了共用的 `gate_year`
    // （榜／设备／时间窗口／当日小时）。判据留在调用方就只剩"它调了谁"，
    // 抽掉的那半边反而没人守 —— 探针＝把 `Ok(false) => SkipAbsent` 那一臂删掉，
    // 这条与 `a_missing_year_db_is_an_answer_not_a_refusal` 一起红。
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod.find("fn gate_year(").expect("gate_year 找不到了");
    let raw = &prod[at..at + prod[at..].find("\n}").expect("函数体切不出来")];
    // 先摘注释行：这一段自己的说明文字里就写着 `path.exists()`，带着它判"不许再用"
    // 会红在该改的地方之外、绿在真正要防的地方之上。
    let body: String = raw
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !body.contains(".exists()"),
        "又用 exists() 猜在不在 —— 那次失败会被读成「那一年没有库」"
    );
    assert!(
        body.contains("year_db_presence(path)"),
        "这一处必须问三态那把尺子"
    );
    assert!(
        body.contains("Ok(false) => YearGate::SkipAbsent"),
        "「确认没有」必须是第三条路，不能与「说不出」并成同一句读不出来"
    );
    assert!(
        body.contains("不进{label}的读数"),
        "说不出在不在那一支必须出声，而不是安静跳过"
    );
    // 四个调用方都要经过这道闸：谁绕过它自己开库，"没有那一年库"就又会被说成"读不出来"
    for head in [
        "fn gather_rank_totals(",
        "fn gather_device_totals(",
        "fn read_window_years(",
        "pub fn hourly_stats_totals(",
    ] {
        let w_at = prod.find(head).unwrap_or_else(|| panic!("{head} 找不到了"));
        let w_raw = &prod[w_at..w_at + prod[w_at..].find("\n}").expect("函数体切不出来")];
        let w_body: String = w_raw
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            w_body.contains("gate_year("),
            "{head} 绕过了那道三态闸 —— 「没有库」会在这一支被念成「读不出来」"
        );
        assert!(
            !w_body.contains("year_db_presence("),
            "{head} 自己又问了一遍在不在：判据要从共用那一份走，别在这里分叉"
        );
    }
    // 三个二元组口子必须是薄包装：它们自己再去读一遍库的话，上面那套判据就管不到它们了
    for head in [
        "pub fn get_daily_counts(",
        "pub fn get_hourly_totals(",
        "pub fn get_hourly_stats(",
    ] {
        let w_at = prod.find(head).unwrap_or_else(|| panic!("{head} 找不到了"));
        let w_raw = &prod[w_at..w_at + prod[w_at..].find("\n}").expect("包装函数体切不出来")];
        let w_body: String = w_raw
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !w_body.contains("with_ro_conn"),
            "{head} 自己又开了一次库 —— gap 会从这条包装里漏掉"
        );
    }
    // 共用一把尺子之后，闸那一头的口径不许被顺手改掉（本轮只是把两处并成一份判据，
    // 没有改变"确认在/说不出都去真开一次"这件事）
    assert!(
        prod.contains("Ok(true) | Err(_) => connection::open_ro(&path).is_err()"),
        "那道闸的口径变了要显式改这条判据，别顺手把「说不出」当成打不开"
    );
}

/// 打卡条那道可读性闸只该拦「这一窗口真会读到的那一年」。
///
/// 两半都有真实后果。漏拦：窗口里坏一年会被 `get_daily_counts` 静默跳过（只记一行日志），
/// 那一年每天都是 0，于是「连续打卡 N 天」悄悄缩到跨年之后，横条照旧是绿色。
/// 多拦：一条每 60 秒自动刷新的横条，因为一个它压根没读的旧年份坏了而整块变红。
/// 所以这道闸不能直接套用"全部年度库都问一遍"那一条。
#[test]
fn the_daily_counts_gate_covers_exactly_the_years_it_reads() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("gate_window");
    invalidate_years_cache();
    let this = Local::now().year();
    let prev = this - 1;
    let far = this - 5;
    // 窗口里的两年：都建库，都真有聚合行（不然会被当成空壳从年份列表里退掉）
    for y in [this, prev] {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (1, 1, 1)",
            [],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    assert!(
        check_daily_counts_readable(370, None).is_ok(),
        "两个库都读得动时不该拦"
    );

    // 窗口**外**的旧年份坏了：全库那一条要拒绝，这一条必须放行 —— 这两半放在一起
    // 才说明这道闸不是"抄一份全库口径"
    std::fs::write(paths::year_db_path(far), b"not a database at all").unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    assert!(
        check_years_readable().is_err(),
        "对照：全库口径确实把这一年算成坏了"
    );
    assert!(
        check_daily_counts_readable(370, None).is_ok(),
        "这一年不在这个窗口里，不该让打卡条整块变红"
    );

    // 窗口**里**的那一年坏了：必须拒绝并点名是哪一年
    std::fs::write(paths::year_db_path(prev), b"not a database at all").unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let msg = check_daily_counts_readable(370, None)
        .expect_err("窗口里坏一年时必须拒绝，否则那一年会被静默读成每天 0")
        .to_string();
    assert!(
        msg.contains(&prev.to_string()) && msg.contains("打不开"),
        "要说清是哪一年读不出来，实得: {msg}"
    );

    // 反向腿：把它修回来，同一个调用就必须通过（这条判据不是恒真）
    std::fs::remove_file(paths::year_db_path(prev)).unwrap();
    let conn = connection::open_rw(&paths::year_db_path(prev)).unwrap();
    connection::ensure_schema(&conn, prev).unwrap();
    conn.execute(
        "INSERT INTO daily_counts (date_key, count, seconds) VALUES (1, 1, 1)",
        [],
    )
    .unwrap();
    drop(conn);
    invalidate_years_cache();
    connection::clear_ro_cache();
    assert!(
        check_daily_counts_readable(370, None).is_ok(),
        "坏文件移走之后必须放行"
    );

    // 首启那一头：一个库都没有（年份清单会退回"今年"，而今年还没建库）——
    // "文件不存在"是"没有数据"，不是"读不出来"，这道闸不许把全新安装拦掉。
    for y in [this, prev, far] {
        let _ = std::fs::remove_file(paths::year_db_path(y));
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    assert!(
        check_daily_counts_readable(370, None).is_ok(),
        "没有任何年度库的首启必须放行（读出来就是全零）"
    );
    assert!(
        get_daily_counts(370, None).iter().all(|(_, c)| *c == 0),
        "同一批读数交回全零，而不是错误"
    );
}

/// 另一半：**库头合法、页却是坏的**。这种文件 `open_ro` 是成功的，失败发生在查询时。
///
/// 上面 2033 那条走的是"整个文件都是垃圾 → 打不开"的分支，盖不住这一半：
/// 逐表探测的 Err 以前被 `unwrap_or(false)` 折成"这一张表没行"，六张全折完之后
/// 该年就被 `available_years()` 剔除 —— 于是总计/排行/趋势/启动自愈/备份/VACUUM
/// 都不再经过那一年，`--list-years` 也不列它，而且一条日志都没有。
/// 截断与位翻转是真实损坏形状（掉电、同步盘半截文件、坏道），不是假想的。
#[test]
fn available_years_keeps_dbs_whose_pages_are_corrupt() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("years_corrupt");
    invalidate_years_cache();

    let path = paths::year_db_path(2034);
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, 2034).unwrap();
        // 数据必须铺到第 2 页之后，否则"只坏第 1 页之外"什么也测不到
        for k in 1..4001i64 {
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 1)",
                [k],
            )
            .unwrap();
        }
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    // 第 1 页（文件头 + `sqlite_master` 的根页）留着，后面的页全部打成垃圾
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(
        bytes.len() > 4096 * 4,
        "夹具太小，坏不到东西：{} 字节",
        bytes.len()
    );
    for b in bytes.iter_mut().skip(4096) {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();

    // 先证明夹具真的落在"打得开、读不出"这一族，否则这条断言什么也没钉住
    let conn = connection::open_ro(&path).expect("库头合法，连接本身该打得开");
    assert!(
        conn.query_row("SELECT COUNT(*) FROM daily_counts", [], |r| r
            .get::<_, i64>(0))
            .is_err(),
        "夹具必须真的读不出行，否则测不到损坏分支"
    );

    invalidate_years_cache();
    assert!(
        available_years().contains(&2034),
        "读不出来的年份必须保留（宁可多扫一趟），实际: {:?}",
        available_years()
    );
}

/// 设备实例路径里混进非 ASCII 时不能把进程弄没。
///
/// `parse_vid_pid` 原来按**字节**切（`len() < 4` 之后 `&rest[..4]`），而 Windows 的
/// HID 路径里驱动是可以带产品名的（`HID#VID_罗技&PID_1464` 这类形状），一个汉字
/// 占 3 字节 → 索引 4 不是字符边界 → slice panic。它在读侧：`fallback_device_name`
/// 每次设备查询都走，`device_alias::model_key` 对可手改的 `device_aliases.json`
/// 每个键也走，而 release 是 `panic = "abort"` 且无控制台 —— 症状是设备页一刷新
/// 整个程序消失。修法是 `.get(..)?`（蓝牙分支本来就是这么写的）。
#[test]
fn non_ascii_device_keys_are_rejected_not_fatal() {
    assert_eq!(parse_vid_pid("HID#VID_罗技&PID_1464"), None);
    assert_eq!(parse_vid_pid("HID#VID_日本語のデバイス&PID_0001"), None);
    // 蓝牙那条路的变长字段同样按字节切过：`n - 4` 落在汉字中间
    assert_eq!(parse_vid_pid(r"BTHENUM#VID&012罗技_PID&c52b"), None);
    // 正常形状必须照旧解析出来，别把修 panic 做成修功能
    assert_eq!(
        parse_vid_pid(r"HID#VID_24AE&PID_1464&MI_00#7&1a2b&0&0000"),
        Some(("24AE".to_string(), "1464".to_string()))
    );
    assert_eq!(
        parse_vid_pid("BTHENUM\\VID&046d_PID_c52b"),
        Some(("046D".to_string(), "C52B".to_string()))
    );
    // 太短的路径走 None，不是 panic
    assert_eq!(parse_vid_pid("HID#VID_1"), None);
}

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

/// 窗口的年份跨度必须是「含今天共 N 天」：起点减 N-1。
///
/// 旧写法减 N：1 月 1 日的「今日」会把上一年也拉进清单去问，那一年的读失败就被记到
/// 一个根本不含它任何一天的窗口头上（面板报"没读全"，CLI 直接退 1）。
#[test]
fn a_window_span_never_reaches_a_year_it_does_not_contain() {
    let d = |y, m, day| chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap();
    assert_eq!(years_span(d(2027, 1, 1), 1), vec![2027]);
    assert_eq!(years_span(d(2027, 1, 7), 7), vec![2027]);
    assert_eq!(years_span(d(2027, 1, 8), 7), vec![2027]);
    // 窗口真的跨年时，上一年必须在清单里（别把跨年那两天漏掉）
    assert_eq!(years_span(d(2027, 1, 1), 2), vec![2026, 2027]);
    assert_eq!(years_span(d(2027, 1, 7), 8), vec![2026, 2027]);
    // 越界天数先收敛，不许 panic
    assert_eq!(years_span(d(2027, 5, 1), 0), vec![2027]);
    assert_eq!(
        years_span(d(2027, 5, 1), i64::MAX),
        years_span(d(2027, 5, 1), MAX_QUERY_DAYS)
    );
}

/// 「总计」那一档的年度清单读不出来时，不许把整段历史念成 0 且什么都不说。
#[test]
fn the_alltime_year_list_failure_is_a_gap_not_an_empty_answer() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("queries_years_unlistable");
    // 把数据目录换成同名文件：read_dir 必然失败（与"没有年度库"是两件事）
    let data = app.path().join("data");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::write(&data, b"not a dir").unwrap();
    invalidate_years_cache();
    let r = stats_totals(None, None);
    assert_eq!(r.total, 0);
    assert!(
        r.unreadable.iter().any(|g| g.contains("年度库列不出来")),
        "清单没列出来必须说出来，实得 {:?}",
        r.unreadable
    );
}

/// 设备详情页的排行/分母读不全时，详情页那份 `unreadable` 必须响。
#[test]
fn the_device_detail_rank_read_keeps_the_unreadable_gaps() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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
        2,
        "两条周期分支都要把缺读并进详情页那份账"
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
}

/// 含当天共 N 天：N=1 只含今天，N=200 跨 200 个日期。
#[test]
fn daily_counts_span_includes_today() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("daily_span");

    assert_eq!(get_daily_counts(1, None).len(), 1);
    assert_eq!(get_daily_counts(200, None).len(), 200);
    assert_eq!(get_daily_counts(0, None).len(), 1, "非法天数收敛为 1 天");
}

/// VID/PID 解析：USB 形态、蓝牙形态、大小写、残缺格式。
#[test]
fn parse_vid_pid_variants() {
    assert_eq!(
        parse_vid_pid(r"\\?\HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000"),
        Some(("046D".to_string(), "C52B".to_string()))
    );
    assert_eq!(
        parse_vid_pid("hid#vid_1234&pid_5678#x"),
        Some(("1234".to_string(), "5678".to_string()))
    );
    // 蓝牙 HID（真机实测形态）：VID& 后 6 位（含 2 位 vendor id source）
    assert_eq!(
        parse_vid_pid(
            r"\\?\HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&0107d7_PID&efff_REV&0120_d46d51083b12&Col03#9&20337b89&0&0002#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
        ),
        Some(("07D7".to_string(), "EFFF".to_string()))
    );
    // 蓝牙形态无 source 前缀 / 枚举器分隔符混用（& 与 _）
    assert_eq!(
        parse_vid_pid(r"BTHENUM#VID&046d_PID_c52b#x"),
        Some(("046D".to_string(), "C52B".to_string()))
    );
    assert_eq!(
        parse_vid_pid(r"BTHENUM\Dev_VID&0000046D&PID_C52B"),
        Some(("046D".to_string(), "C52B".to_string()))
    );
    assert_eq!(
        parse_vid_pid("HID#VID_GGGG&PID_C52B"),
        None,
        "非十六进制 VID"
    );
    assert_eq!(parse_vid_pid("HID#VID_046D"), None, "缺 PID");
    assert_eq!(
        parse_vid_pid("HID#MSFT0001&Col01#5&36f79095&0&0000"),
        None,
        "无 VID 段"
    );
    assert_eq!(
        parse_vid_pid("ACPI#MSFT0001#4&f25ce6e&0"),
        None,
        "ACPI 无 VID 段"
    );
}

/// 回退显示名：无登记名时用 VID/PID 段，取不到时截断长路径。
#[test]
fn fallback_device_name_uses_vid_pid() {
    assert_eq!(
        fallback_device_name("HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000"),
        "HID 设备 · 046D/C52B"
    );
    let long = "X".repeat(60);
    assert!(fallback_device_name(&long).starts_with(&"X".repeat(40)));
    assert!(fallback_device_name(&long).ends_with('…'));
    assert_eq!(fallback_device_name("short#path"), "short#path");
}

/// 跨年归档的占位 device_key 必须显示成人话，不能把 `device-id:3` 端给用户。
///
/// 这类行在 `merge_device_rows` 里会因为「name == device_key」走回退，
/// 但回退本身若认不出这个前缀就会原样返回 —— 这条断言锁住后半段。
#[test]
fn fallback_device_name_handles_archived_placeholder() {
    // 现形：带来源年份
    assert_eq!(
        fallback_device_name("device-id:2025:3"),
        "未知设备 · 2025 年归档 #3",
        "归档占位要说明来历，不能显示机器串"
    );
    // 旧形：库还没跑过 ensure_schema 时文件里仍是裸 id，也得能显示
    assert_eq!(fallback_device_name("device-id:3"), "未知设备 · 归档 #3");
    assert_eq!(
        fallback_device_name("device-id:127"),
        "未知设备 · 归档 #127"
    );
    // 前缀必须一致：改了常量而忘记改生成侧会让这条失效
    assert_eq!(ARCHIVED_DEVICE_KEY_PREFIX, "device-id:");
    // 生成侧有两份实现（Rust 与 SQL 内联），飘开了同一台设备就会分成两行
    assert_eq!(
        archived_device_key(2025, 3),
        "device-id:2025:3",
        "Rust 侧的拼法"
    );
    assert_eq!(
        archived_device_key_sql_prefix(2025),
        "'device-id:2025:'",
        "SQL 侧的内联前缀"
    );
    // SQL 拼出来的串必须能被 Rust 侧同一个解析认出来（展示与归组同一份真相）
    let from_sql = format!(
        "{}{}",
        archived_device_key_sql_prefix(2026).trim_matches('\''),
        7
    );
    assert_eq!(from_sql, archived_device_key(2026, 7));
    assert!(fallback_device_name(&from_sql).contains("2026 年归档 #7"));
    // 不能误伤正常短 key
    assert_eq!(fallback_device_name("short#path"), "short#path");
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
        let dk = day_key_of_date(chrono::NaiveDate::from_ymd_opt(year, 6, 1).expect("date"));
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
    let prev_year = this_year - 1;
    // 两个库各插一条"只有统计行、没有登记行"的孤儿，并且故意用同一个 id=3
    for (year, n) in [(prev_year, 40i64), (this_year, 60)] {
        let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
        crate::db::connection::ensure_schema(&conn, year).unwrap();
        let dk = day_key_of_date(chrono::NaiveDate::from_ymd_opt(year, 6, 1).expect("date"));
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
    let dk = day_key_of_date(chrono::NaiveDate::from_ymd_opt(year, 6, 1).expect("date"));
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

/// 今日计数读不出来时不许交一个裸 0：库坏了/打不开要带原因。
///
/// 这是面板与悬浮窗的头号数字，0 与"今天真的没打字"在屏上长得一模一样。
#[test]
fn an_unreadable_today_count_is_a_gap_not_zero() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("today_count_gap");
    let year = Local::now().year();
    let dk = day_key_of_date(Local::now().date_naive());
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO daily_counts (date_key, count) VALUES (?1, 5)",
            [dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let (n, why) = get_today_count(None);
    assert_eq!(n, 5, "读得动时照旧给数");
    assert!(why.is_none(), "读全了不该有原因: {why:?}");

    // 把库换成一份不是 SQLite 的字节：打不开就必须带原因，0 不能冒充答案。
    // 先放掉只读池里的句柄，否则 Windows 上 -wal 还握着，边车清不掉。
    let path = paths::year_db_path(year);
    connection::clear_ro_cache();
    strip_db_sidecars(&path);
    std::fs::write(&path, b"not a sqlite database").unwrap();
    connection::clear_ro_cache();
    let (n, why) = get_today_count(None);
    assert_eq!(n, 0);
    assert!(
        why.as_deref()
            .is_some_and(|w| w.contains("今日计数读不出来")),
        "打不开要说出是哪一年的今日计数: {why:?}"
    );
}

/// 回归：`get_daily_counts(1)` 返回的是**昨天**。
///
/// `date_minus_days` 拿 [`clamp_query_days`]（"窗口含几天"的口径、下界 1）去钳
/// "往回减几天"这个增量，于是 `days - 1 == 0` 被抬成 1 ⇒ 起点=昨天、map 里只有
/// 昨天那一格，今天的那一行在 `daily_map.get_mut` 那一步被直接丢掉。而函数自己的
/// 文档写着"含当天共 N 天"，`maintenance.rs` 那边的口径也是"早于本年"。
/// 可达入口：`plugins/host.rs` 的 `focusflow.stats.daily_counts(days.max(1))`
/// —— 传 1（或 0/负数）就拿不到今天。
///
/// 与已有的 `daily_counts_span_includes_today` 的区别：那条只断言**长度**
/// （1 格 / 200 格），不判日期 ⇒ 非区分性用例，所以这个错位它照不出来。
#[test]
fn one_day_window_ends_today_not_yesterday() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("daily_one");
    invalidate_years_cache();

    let today = Local::now().date_naive();
    let y = today.year();
    let today_s = today.format("%Y-%m-%d").to_string();
    {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO daily_counts (date_key, count, seconds) VALUES (?1, 777, 10)",
            [day_key_of_date(today)],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    invalidate_years_cache();

    let one = get_daily_counts(1, None);
    assert_eq!(one.len(), 1, "窗口 1 天就该只有一格，实得 {one:?}");
    assert_eq!(
        one[0].0, today_s,
        "那一格必须是**今天**（旧写法给的是昨天）"
    );
    assert_eq!(one[0].1, 777, "今天那行的数必须带出来，实得 {:?}", one[0]);

    // 对照腿：2 天窗口本来就是 [昨天, 今天] —— 证明不是我把 end_dk 读反了
    let two = get_daily_counts(2, None);
    assert_eq!(two.len(), 2, "实得 {two:?}");
    assert_eq!(
        two.last().map(|p| p.0.as_str()),
        Some(today_s.as_str()),
        "两天窗口的最后一格也必须是今天"
    );
}

/// 某一年打不开时必须**报出是哪一年**，而不是让调用方拿着少一年的总数当结论。
///
/// 夹具形态就是真机会遇到的那一种：文件名是年度库，内容却不是 SQLite 库（同步盘
/// 换成占位文件、半截下载、被别的进程独占）。`available_years()` 保守地把它列出来
/// （"读不了就按有数据处理"，见 `year_has_aggregates`），而 `stats_multi_year`
/// 会静默跳过那一年 —— 两边都不出声，导出的报告就少一年而界面报成功。
#[test]
fn an_unopenable_year_is_named_instead_of_silently_dropped() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("readable_years");
    invalidate_years_cache();
    crate::db::connection::clear_ro_cache();

    let good = 2031;
    let broken = 2032;
    {
        let conn = crate::db::connection::open_rw(&paths::year_db_path(good)).unwrap();
        crate::db::connection::ensure_schema(&conn, good).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 5, 60)",
            rusqlite::params![day_key_of_date(
                chrono::NaiveDate::from_ymd_opt(good, 6, 1).expect("夹具日期")
            )],
        )
        .unwrap();
    }
    std::fs::write(paths::year_db_path(broken), b"not a sqlite file at all").unwrap();

    // 前提：坏的那一年确实被列出来了（它没有被"当作没有数据"悄悄抹掉）
    assert_eq!(
        available_years(),
        vec![broken, good],
        "列表是降序的，且打不开那一年也在里面"
    );
    let e = check_years_readable().unwrap_err().to_string();
    assert!(
        e.contains(&broken.to_string()) && e.contains("打不开"),
        "要报出是哪一年，不能只说\"读不出来\"：{e}"
    );
    // 那一轮用户什么数字都没拿到，手里只剩一件事可做 ⇒ 这句话要点名文件、并说清下一步
    assert!(
        e.contains(&format!("focusflow_{broken}.db")),
        "要报出是哪个文件（只给年份的话，用户不知道该去动哪一份）：{e}"
    );
    assert!(
        e.contains("再跑一次就有数"),
        "要说出处理完之后怎么办，而不是把一个死路当结论：{e}"
    );

    // 修好之后同一句话就不再响 —— 这条判据不是恒真
    std::fs::remove_file(paths::year_db_path(broken)).unwrap();
    invalidate_years_cache();
    crate::db::connection::clear_ro_cache();
    assert_eq!(
        check_years_readable().expect("都能打开时不该报错"),
        vec![good]
    );
}

/// 接线腿：插件的 `today_count` 也走"按日对一次"的显示口径。
///
/// 午夜后、今天还没输入时，写线程缓存仍是昨天的 —— 直接照抄会让插件面板把
/// 昨天一整天的数当成"今日"。纯函数用例在 writer.rs，这条钉调用点。
#[test]
fn get_today_count_uses_the_day_checked_cache() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let at = src
        .find("pub fn get_today_count")
        .expect("get_today_count 找不到了");
    let body = &src[at..at + src[at..].find("\n}").expect("函数体切不出来")];
    assert!(
        body.contains("today_count_for_display()"),
        "get_today_count 直接照抄了今日缓存（午夜后会把昨天当成今日）"
    );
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

/// 「某一年读不出来」不许在「最高单日」里等于「那一年没纪录」。
///
/// 原先打不开、没有 `daily_counts` 表、表在但查询失败三件事都折成同一个"没有"：
/// 一次瞬时的文件锁（别的实例握着库、移动盘还没醒、同步盘放的是占位）就把屏上那句
/// "最高单日"念小，而一个字不吭。
///
/// ⚠ 这一趟原来还算一个全历史总次数并交回 `total`，而生产侧一个读者都没有
/// （屏上「总计」念的是 `stats_totals(...).total + pending`），已随那一刀摘掉。
/// "跨库遍历不许漏年份"这条口径并没有失去归宿：它由 [`stats_totals`]／[`get_stats`]
/// 在 `aggregation_test.rs` 与 `real_data.rs` 里继续守着 —— 那两条是有真读者的尺子。
/// 年度库**名单本身**问不出来时，这一趟要交出「不完整」，不许念成"这台机器没记过东西"。
///
/// 旧形状：循环吃的是 `available_years()`（`read_dir` 失败 ⇒ 空名单），于是一行都不跑、
/// `unreadable` 也是空的 ⇒ 屏上「最高单日 —」与「日均分母 0」和真的零历史长得一模一样。
#[test]
fn the_alltime_read_speaks_up_when_the_year_list_cannot_be_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_alltime_list_fail");
    let data = paths::data_dir();
    // 夹具：把数据目录的位置占成一个普通文件 ⇒ `read_dir` 必失败（自愈那笔用的是同款）
    let _ = std::fs::remove_dir_all(&data);
    std::fs::write(&data, "这不是目录").expect("占住数据目录的位置");
    invalidate_years_cache();
    let got = get_alltime_max_day();
    assert!(
        got.unreadable.iter().any(|u| u.contains("年度库列不出来")),
        "名单读不出来这件事要留在 unreadable 里，实际: {:?}",
        got.unreadable
    );
    assert!(got.max_day.is_none(), "名单都没读出来，不许报出一个纪录");
    assert_eq!(got.active_days, 0, "一天都不该被数进分母");
    // 对照带：目录正常、只是库里没东西 ⇒ 那是"问得出、答案是零"，不许有怨言
    std::fs::remove_file(&data).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    invalidate_years_cache();
    let empty = get_alltime_max_day();
    assert!(
        empty.unreadable.is_empty(),
        "空目录是答得出来的零，不该混进同一句抱怨: {:?}",
        empty.unreadable
    );
}

#[test]
fn an_unreadable_year_is_not_read_as_no_record_in_the_alltime_max_day() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_alltime_totals");
    let day_a = day_key_of_date(chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
    let day_b = day_key_of_date(chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap());
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, chrono::Local::now().year()).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 3)",
            [day_a],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 5)",
            [day_b],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let clean = get_alltime_max_day();
    assert!(
        clean.unreadable.is_empty(),
        "夹具前提：这里只有一个能读的库，实得 {:?}",
        clean.unreadable
    );
    assert_eq!(clean.max_day, Some(("2026-01-02".to_string(), 5)));

    // 一整年变成一个不是 SQLite 的文件 ⇒ 那一年**没有答案**
    let broken = 2031;
    std::fs::write(paths::year_db_path(broken), b"not a sqlite file at all").unwrap();
    // 另一年表在、列却不全（旧库里手工拼出来的形状）：那一行 `count = 7` 比已读的
    // 纪录 5 还大，可这一年**查不动**（`date_key` 那一列不存在）。
    // 于是它既不许被念成纪录（7 上不了屏），也不许被念成"那一年没纪录"——
    // 只能点名说它没答上来。旧形状里这一年是"算进总数、不给纪录"的半条答案，
    // 两张卡片来自同一个遍历时那种形态比整条没有更难查。
    let half_baked = 2030;
    {
        let conn = connection::open_rw(&paths::year_db_path(half_baked)).unwrap();
        conn.execute("CREATE TABLE daily_counts (count INTEGER)", [])
            .unwrap();
        conn.execute("INSERT INTO daily_counts(count) VALUES (7)", [])
            .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let partial = get_alltime_max_day();
    assert_eq!(
        partial.max_day,
        Some(("2026-01-02".to_string(), 5)),
        "读不出来的那些年一律不许参与最大值：7 那个假纪录不能上屏，\
         而把这一年折成「没纪录」就等于屏上念小了还一个字不吭"
    );
    let said = partial.unreadable.join("；");
    assert!(
        said.contains(&broken.to_string()),
        "要说出是哪一年连不上连接，实得 {said}"
    );
    assert!(
        said.contains(&half_baked.to_string()) && said.contains("最高单日"),
        "半拉子那一年要按年份＋卡在哪一步说清，实得 {said}"
    );

    // 反向腿：两份坏文件都拿走 ⇒ 同一次遍历回到「读全了」，上面几条不是恒真
    // 先放掉只读池里的句柄：半拉子那一年是**能打开**的，连接还握在这个线程的池里，
    // Windows 上握着句柄就删不掉文件。
    connection::clear_ro_cache();
    std::fs::remove_file(paths::year_db_path(broken)).unwrap();
    std::fs::remove_file(paths::year_db_path(half_baked)).unwrap();
    invalidate_years_cache();
    let back = get_alltime_max_day();
    assert!(back.unreadable.is_empty(), "实得 {:?}", back.unreadable);
    assert_eq!(back.max_day, Some(("2026-01-02".to_string(), 5)));
}

/// 同一趟交回的「有记录的天数」：跨年度库相加，且次数为 0 的那天不算有记录。
///
/// 它是原生端「总计」那一档「日均」的分母（`desktop-native/src/data.rs` 的 `avg_of`）。
/// 立这条的理由是那一档过去拿的是**图上那 30 天**里有行的天数去除全部历史的次数，
/// 所以这一趟必须真能交出"全历史干了事的那几天"，分母才有的可换。
/// 每库仍然只有原来那一条语句（天数挂在同一句的标量子查询里），没有为它多排一次队。
#[test]
fn the_alltime_day_count_adds_up_across_years_and_skips_zero_days() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_alltime_days");
    let y_now = chrono::Local::now().year();
    // 本年：两天记到过次数（3 与 5），另有一天是 0 —— 那天没干过事，不该进分母
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, y_now).unwrap();
        conn.execute_batch(
            "INSERT INTO daily_counts(date_key, count) VALUES
             (1, 3), (2, 5), (3, 0)",
        )
        .unwrap();
    }
    // 上一年只有一天有记录：跨库要相加
    let y_prev = y_now - 1;
    {
        let conn = connection::open_rw(&paths::year_db_path(y_prev)).unwrap();
        connection::ensure_schema(&conn, y_prev).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (10, 4)",
            rusqlite::params![],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let got = get_alltime_max_day();
    assert!(
        got.unreadable.is_empty(),
        "夹具前提：两个库都读得动，实得 {:?}",
        got.unreadable
    );
    assert_eq!(
        got.active_days, 3,
        "本年两天 + 上一年一天，次数为 0 的那天不算（实得 {}）",
        got.active_days
    );
    // 反向对照：最大值仍来自同一次遍历，两个数不是各查各的
    assert_eq!(got.max_day.map(|(_, c)| c), Some(5));
}

/// 「没有这张表」是真答案，「有表但查询失败」不是。
#[test]
fn a_missing_aggregate_table_is_an_answer_but_a_failed_query_is_not() {
    let conn = Connection::open_in_memory().unwrap();
    assert!(
        matches!(year_max_day_in_conn(&conn), YearMaxDay::NoTable),
        "库里压根没有 daily_counts：这就是「没有可汇总的数据」，按「没有纪录」算是对的"
    );

    conn.execute("CREATE TABLE daily_counts (count INTEGER)", [])
        .unwrap();
    conn.execute("INSERT INTO daily_counts(count) VALUES (7)", [])
        .unwrap();
    match year_max_day_in_conn(&conn) {
        YearMaxDay::Unreadable(why) => {
            assert!(why.contains("最高单日"), "要说清卡在哪一步，实得 {why}")
        }
        other => panic!("缺列的表要落成「读不出来」，实得 {other:?}"),
    }
}

/// 第一次问出「没有」之后别人把那张表建出来了 ⇒ 第二次问必须看得见。
///
/// 这条钉的是 `connection::table_presence_cached` **只记「有」、不记「没有」**那一半。
/// 加记忆本身是有实测依据的：读侧每拍为每个库重复问一次存在性，现量今日档 10 条、
/// 总计档 13 条全是这一问（`crates/core/tests/perf_probe.rs`「每一臂自己几条语句」）。
/// 但一旦顺手把「没有」也记下来，症状不是红、是**安静**：导入补建的 `key_log`、
/// 按日期删空后重建的表，本线程再也看不见，屏上永远念"这一栏没有数据"——
/// 而省掉的那 10 条查询不会让任何用例因为"少查了一次"而响。
/// 所以这条腿必须自己把顺序摆出来：先问出没有 → 不清池地补建 → 再问。
/// 中间那句「不清池」是全部区分性所在：清了池就等于把记忆绕过去，用例恒绿。
#[test]
fn a_table_created_after_the_first_asking_is_still_seen() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_presence_memo_sees_late_tables");
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let today_dk = day_key_of_date(Local::now().date_naive());
    // 只建 `daily_counts` 并放一行（`available_years` 要认这一年），**故意不建 app_usage**
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL,
                seconds INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 4)",
            [today_dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    // 第一趟：这张表确确实实没有 ⇒ 空榜，而且**不许**被说成"读不出来"
    let first = app_stats_totals(None, None);
    assert!(
        first.unreadable.is_empty(),
        "夹具前提：这是「没有这张表」这个真答案，实得 {:?}",
        first.unreadable
    );
    assert_eq!(first.total, 0, "没有 app_usage 这张表时总时长就是 0");
    assert!(first.rows.is_empty(), "空榜，实得 {:?}", first.rows);

    // 补建：**不清池、不失效代次** —— 上面那次查询已经把只读连接留在这个线程的池里，
    // 这一条测的就是"池还是那张池"的时候，新表看不看得见。
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_usage (
                date_key INTEGER NOT NULL,
                app_name TEXT NOT NULL,
                seconds INTEGER NOT NULL,
                PRIMARY KEY (date_key, app_name)) WITHOUT ROWID;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO app_usage (date_key, app_name, seconds) VALUES (?1, 'note.exe', 90)",
            [today_dk],
        )
        .unwrap();
    }
    let second = app_stats_totals(None, None);
    assert_eq!(
        second.total, 90,
        "把「没有」记下来 ⇒ 本线程永远看不见这张后建出来的表，这里会是 0"
    );
    assert_eq!(second.rows.get("note.exe").copied(), Some(90));

    // 反向控制带（两条，各挡一种写法）：同一张**始终没建过**的表，
    // ①第一次问要回「没有」—— 名单不许把它当成"这张我有"；
    // ②**连着第二次问仍要回「没有」**—— 上面那条主腿只走得到"先没有、后建出来"，
    //    挡不住"把『没有』也塞进名单、下次直接答复『有』"那种写法（主腿照样会绿，
    //    因为那时表真的在了）。这条是那条的对照带，不是重复。
    let never = connection::open_ro(&path).unwrap();
    assert_eq!(
        connection::table_presence_cached(&never, "device_key_counts"),
        connection::Presence::No,
        "没建过的表要答得出「没有」"
    );
    assert_eq!(
        connection::table_presence_cached(&never, "device_key_counts"),
        connection::Presence::No,
        "第二次问不许因为名单里躺着一个「没有」就改口答「有」"
    );
}

/// 打卡条那一趟扫到的坏年份，不许算到"只画今天那一格"的图头上。
///
/// 每日序列现在**一趟查两段**（`read_daily_pair`）：窄的给趋势图、宽的给打卡条。
/// 合并带来一个必须当场处理的后果 —— 宽窗口够得着的那一年如果读不出来，它的点名
/// 会跟着这一趟一起回来；而面板是按域名分栏念的，「每日趋势」那一栏于是会指控一张
/// 根本没画那一年的图。**数字没错，指控错了人**，所以"按各自窗口的年份清单分头交回"
/// 这一条得钉住。
///
/// 夹具的两个前提都是构造出来的、不靠今天的日期：窄段取 1 天（年份集必然只有今年），
/// 宽段取 `GOAL_LOOKBACK_DAYS` = 370 天（任一起点往回数 370 天必然跨进上一年）。
/// 反向腿在下一段：宽段自己必须**点名得到**那一年 —— 少了它，上面那条
/// 「图里不许有」会被"整串都丢了"这种更坏的写法满足掉。
#[test]
fn the_daily_trend_only_blames_the_years_it_actually_draws() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_daily_pair_gaps");
    let today = Local::now().date_naive();
    let this_year = today.year();
    let prev = this_year - 1;
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, this_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 11)",
            [day_key_of_date(today)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count) VALUES (?1, 5)",
            [day_key_of_date(today - chrono::Duration::days(200))],
        )
        .unwrap();
    }
    // 上一年变成一个不是 SQLite 的文件 ⇒ 这一年**答不上来**。它同时留在
    // `available_years()` 里（打不开的文件保守地算"有数据"），所以宽窗口够得着它。
    std::fs::write(paths::year_db_path(prev), b"not a sqlite file at all").unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();

    let (chart, goal) = daily_counts_windows(1, crate::stats::GOAL_LOOKBACK_DAYS);
    assert_eq!(chart.series.len(), 1, "窄段就今天一格");
    assert!(
        chart
            .unreadable
            .iter()
            .all(|g| !g.contains(&prev.to_string())),
        "只画今天那一格的图，不许指控去年：{:?}",
        chart.unreadable
    );
    // 反向腿：宽段确实够着去年，那句点名要留在它自己那份里（丢了就是上面那条恒真）
    assert_eq!(
        goal.series.len(),
        crate::stats::GOAL_LOOKBACK_DAYS as usize,
        "宽段还是 370 格，合并没把窗口自己改小"
    );
    assert!(
        goal.unreadable
            .iter()
            .any(|g| g.contains(&prev.to_string())),
        "去年那一年要在宽段点名，实得 {:?}",
        goal.unreadable
    );
}

/// 「这一年读不出来」与「这一年没数据」必须是两件事：前者要在 `unreadable` 里点名，
/// 后者才允许安静地按 0 计。
///
/// 旧写法把三件事（库打不开、表读不出来、真没这张表）全折成 `(0, 空榜)`，而面板吃的
/// 就是那个二元组 ⇒ "2026 年库此刻打不开"念出来跟"你今天一次键盘都没敲"一模一样；
/// 跨年合并更糟：坏掉那一年被 `if let Some(..)` 直接跳过，报出来的总数看着像完整值。
#[test]
fn a_rank_reading_separates_cannot_read_from_no_data() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_rank_gaps");
    let year = Local::now().year();
    let path = paths::year_db_path(year);

    // 一、库里没有 `daily_counts`：真没有可汇总的数据 ⇒ 0，且不该被说成读不出来
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (a INTEGER);")
            .unwrap();
    }
    let empty = stats_totals(None, Some(year));
    assert_eq!(empty.total, 0);
    assert!(
        empty.unreadable.is_empty(),
        "确认没有这张表不该进 gap，实得 {:?}",
        empty.unreadable
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");

    // 二、这个文件不是一份 SQLite（同步盘占位、半截写入那一族）⇒ 必须点名
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    let broken = stats_totals(None, Some(year));
    assert_eq!(broken.total, 0, "读不出来时不许凭空报出数");
    assert_eq!(
        broken.unreadable.len(),
        1,
        "那一年要被点名，实得 {:?}",
        broken.unreadable
    );
    let gap = &broken.unreadable[0];
    assert!(gap.contains("按键统计"), "gap 要说清是哪个域，实得 {gap}");
    assert!(
        gap.contains(&year.to_string()),
        "gap 要带年份，不然用户不知道该拿哪个库怎么办，实得 {gap}"
    );
    // 这三串都要能被消费侧认出域名（旧前端按域名挑栏位，现在周报把它们逐条列进正文），
    // 应用时长那一栏走同一条合并路径
    let apps_broken = app_stats_totals(None, Some(year));
    assert!(
        apps_broken
            .unreadable
            .iter()
            .any(|g| g.contains("应用时长")),
        "应用时长的 gap 要能认出域名，实得 {:?}",
        apps_broken.unreadable
    );
    // 旧的二元组口子照旧给 0：它分不出这两件事 ⇒ 面板不许再用它
    assert_eq!(get_stats(None, Some(year)).0, 0);
    // 换文件之前必须作废只读池：那条连接还握着这个路径，Windows 上删不掉
    // （旧写法 `.ok()` 吞掉失败，于是下面写进去的还是那份坏文件 —— 测的就不是第三件事了）
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");

    // 三、跨年合并：坏掉那一年不许被静默丢掉，读到的那一年照原样进总数
    connection::open_rw(&path)
        .and_then(|conn| connection::ensure_schema(&conn, year))
        .unwrap();
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    let good = year + 1;
    let good_path = paths::year_db_path(good);
    {
        let conn = connection::open_rw(&good_path).unwrap();
        connection::ensure_schema(&conn, good).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 11, 0)",
            [day_key_of_date(Local::now().date_naive())],
        )
        .unwrap();
    }
    let merged = stats_totals(None, None);
    assert_eq!(
        merged.total, 11,
        "好的那一年要照常计入，实得 {} / gap {:?}",
        merged.total, merged.unreadable
    );
    assert!(
        merged
            .unreadable
            .iter()
            .any(|g| g.contains(&year.to_string())),
        "坏掉那一年必须出现在 gap 里，实得 {:?}",
        merged.unreadable
    );

    // 四、**库头合法、页坏**：`open_ro` 打得开，是"问有没有这张表 / 读榜"那一步失败。
    // 上面几条用的是没有 SQLite 魔数的文件，走的是"打不开"那一臂 —— 探针把
    // `YearRead::Unreadable` 折成"没有这张表"时，只有这一条会红，另三条照绿。
    //
    // 三份榜都要铺到文件后半段：取行是 `collect::<Result<Vec<_>, _>>()`，坏页落在
    // 哪张表上就只有那张表报错。夹具只喂 `key_counts` 的话，把应用榜或设备榜的
    // 取行改回 `rows.flatten()`（错误折成"数据到此为止"）这一条照绿 —— 探针实测过。
    let tail = year + 2;
    let tail_path = paths::year_db_path(tail);
    connection::clear_ro_cache();
    if let Err(e) = std::fs::remove_file(&tail_path) {
        // 这一年本来就还没建库（NotFound 可以安静），别的失败都是"没删掉"——
        // 留着旧文件往下写，测的就不是这份夹具了
        assert!(
            crate::data_location::is_confirmed_absent(&e),
            "换夹具前删不掉这一年的库（不是「本来就没有」）: {e}"
        );
    }
    {
        let conn = connection::open_rw(&tail_path).unwrap();
        connection::ensure_schema(&conn, tail).unwrap();
        let dk = day_key_of_date(Local::now().date_naive());
        for i in 0..12_000i64 {
            // 交错写入：让三张表的叶子页都摊到文件的前后两半
            conn.execute(
                "INSERT INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, 1)",
                rusqlite::params![dk, format!("KK{i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO app_usage (date_key, app_name, seconds) VALUES (?1, ?2, 1)",
                rusqlite::params![dk, format!("AA{i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO device_counts (date_key, device_id, count) VALUES (?1, ?2, 1)",
                rusqlite::params![dk, i],
            )
            .unwrap();
        }
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    connection::clear_ro_cache();
    // 刷坏页之前必须让边车先走：见 [`strip_db_sidecars`]。
    strip_db_sidecars(&tail_path);
    let mut bytes = std::fs::read(&tail_path).unwrap();
    assert!(
        bytes.len() > 4096 * 40,
        "夹具太小，三份榜没铺到文件后半段（实得 {} 字节）",
        bytes.len()
    );
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&tail_path, &bytes).unwrap();
    connection::clear_ro_cache();
    let half_broken = stats_totals(None, Some(tail));
    assert_eq!(
        half_broken.total, 0,
        "这一年没读全，总数不许报出半个数（实得 {}）",
        half_broken.total
    );
    assert_eq!(
        half_broken.unreadable.len(),
        1,
        "「打得开、读不出来」也必须点名（这条测的就是 `Unreadable` 那一臂）",
    );
    assert!(
        !half_broken.unreadable[0].contains("打不开"),
        "这一臂不是打不开，原因别说错：{}",
        half_broken.unreadable[0]
    );
    // 三个榜 × 两种取参（全表 / 带日期窗口）各一条腿：`query_*_in_conn` 的
    // `param` 两个分支是两段取行代码，只喂一边时另一边的 fold 探针照绿（实测）。
    //
    // ⚠ 应用榜这两条盯的是"取行之前那句聚合先报错"那一臂：`app_usage` 的
    // `SUM(seconds)` 与按应用聚合读的是同一批页，页坏时聚合就先失败，取行处的
    // `collect` 永远轮不到出声 —— 探针（把应用榜的取行改回 flatten()）只有形状
    // 守卫红、这六条全绿，实测过。设备榜不同：它只有那一条聚合查询，探针把取行
    // 改回 flatten() 时这里会红（「设备 榜那一年读不出来…实得 []」），所以设备
    // 这两条是真腿。应用那两条留在这是为了口径齐，别把它当成 flatten 的守卫。
    let mut arms: Vec<(&str, Vec<String>)> = Vec::new();
    for (domain, got) in [
        ("按键", stats_totals(Some(30), Some(tail))),
        ("应用", app_stats_totals(None, Some(tail))),
        ("应用", app_stats_totals(Some(30), Some(tail))),
    ] {
        arms.push((domain, got.unreadable));
    }
    for (domain, got) in [
        ("设备", device_totals(None, Some(tail))),
        ("设备", device_totals(Some(30), Some(tail))),
    ] {
        arms.push((domain, got.unreadable));
    }
    for (domain, gaps) in arms {
        assert_eq!(
            gaps.len(),
            1,
            "{domain} 榜那一年读不出来，必须点名（实得 {gaps:?}）"
        );
    }
}

/// 上面那些"库头合法、页坏"夹具的守门人：`rows.flatten()` 一旦回到取行处，
/// 榜会短一截、趋势全是 0，而交回的数组看起来是"读全了"。
///
/// 圈这几处：三个榜的单库读数、每日／每小时共用的 `read_pairs`、
/// 设备详情的两条 helper，以及它们都要问的登记表 `device_ids_of_identity_checked`。
///
/// **实测过的"只有这条守得住"**（别把它当冗余删掉）：
/// - 应用榜的取行 —— 它前面那句 `SUM(seconds)` 与聚合读同一批页，坏页先撞聚合，取行轮不到出声。
///   探针实测：把 `flatten()` 折回放回设备榜 ⇒ 行为用例红；放回应用榜 ⇒ 只有这条红。
///
/// 登记表的扫描（`device_ids_of_identity_checked`）原先也只有这一条守着：详情那份夹具只把
/// `device_counts` 铺到后半段，而 `devices` 就一两行住在合法页里，取行换回 `flatten()` 时
/// 行为用例照绿（第 212 轮探针实测）。**这一轮它有第二只眼睛了**：
/// `the_device_kind_question_names_the_year_it_cannot_ask` 把 `devices` 自己铺到后半段，
/// 同一个探针现在两条一起红（已现量）。形状判据仍留着 —— 它管的是"以后新加一处取行也得
/// 走这条路"，那不在任何行为夹具的射程里。
///
/// `registered_kind`（类型那一格背后的那一问）本轮也从四道折收进三态，由上面那条行为用例与
/// `the_device_detail_readers_ask_the_three_state_rulers` 一起守。留在**这条**判据之外的
/// 只剩 `get_hourly_stats`：它是 `hourly_stats_totals` 的薄包装，自己不再有取行可折，
/// 归另一条"三个二元组口子必须是薄包装"的判据管。
/// 把一份年度库的 WAL 边车（`-wal` / `-shm`）清干净。
///
/// 为什么这几条"刷坏页"的夹具都要它：生产场景是**拷来的一份 `.db`**，本来就没有边车；
/// 而夹具是先用真连接写完再刷字节的，那份 `-wal` 还躺在旁边。留着它，"库头合法、读到
/// 一半坏页"与"整份不是数据库"这两臂到底走哪一条，就由开库时 WAL 回不回得来决定 ——
/// 同一份字节上偶发换臂。现量：整道门禁第一跑红的正是这条用例换到了后者
/// （`… focusflow_2027.db 打不开: file is not a database`），而单跑与整包重跑都不复现。
/// 只在"问出来确实是本来就没有"时放过，别的结局直接红 —— 这条腿不许替夹具圆场。
fn strip_db_sidecars(path: &std::path::Path) {
    for suffix in ["-wal", "-shm"] {
        let p = format!("{}{}", path.display(), suffix);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) => assert!(
                crate::data_location::is_confirmed_absent(&e),
                "边车问不出在不在（不是「本来就没有」）: {p} {e}"
            ),
        }
    }
}

#[test]
fn the_rank_readings_do_not_fold_a_broken_page_into_a_short_list() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    for header in [
        "fn query_stats_in_conn(",
        "fn query_apps_in_conn(",
        "fn query_devices_in_conn(",
        "fn read_pairs(",
        "fn hourly_stats_totals(",
        "fn device_ids_of_identity_checked(",
        "fn device_date_series(",
    ] {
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
            !body.contains("rows.flatten()"),
            "{header} 又用 flatten() 收行 —— 它会把「读到一半坏了」折成「数据就到这里为止」"
        );
        assert!(
            body.contains("collect::<Result<Vec<_>"),
            "{header} 必须让取行错误变成 Err，而不是凑出一个能用的 Vec"
        );
    }
}

/// 每日与每小时那两个单库读数的三态接线：`table_exists` 那把 bool 尺子不许回来。
///
/// 这条是**形状**判据不是行为判据：`Presence::Unreadable` 那一臂要一份"表问得出、
/// 内容问不出"的库才触发得了，本轮没造出那种夹具（行为腿覆盖的是 NoTable／
/// 打不开／扫到坏页三臂）。留这条是为了把"问不出＝没有"那次回退挡在编译之外。
#[test]
fn the_window_readers_ask_the_three_state_table_ruler() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    for header in [
        "fn query_daily_window_in_conn(",
        "fn query_hourly_window_in_conn(",
        "pub fn hourly_stats_totals(",
    ] {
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
            "{header} 又用 bool 那把尺子问表 —— 「问不出」会被折成「没有这张表」"
        );
        assert!(
            body.contains("connection::table_presence_cached(conn,"),
            "{header} 必须问三态那把尺子（读侧走带记忆的那一条）"
        );
        assert!(
            !body.contains("connection::table_presence(conn,"),
            "{header} 回到了不记忆的那一条 ⇒ 每拍为同一个库重复问同一张表\
             （现量：今日档 10 条、总计档 13 条全是这一问）"
        );
        assert!(
            body.contains("Presence::Unreadable(why) => return YearRead::Unreadable(why)"),
            "{header} 问不出那一臂必须原样交出去，不许落进 NoTable"
        );
    }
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
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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

/// 单日那一问同一条口径：没这张表＝安静 24 个 0；问不出／打不开／读到坏页＝点名。
///
/// 周报的时段直方图问的就是这一问（`hourly_window_totals` 是跟着顶部周期的另一问）。
/// 旧写法把四道折全收成 24 个 0，于是"读不动"在文件里长成"这一周夜里什么都没发生"。
#[test]
fn the_single_day_hourly_reading_names_the_year_it_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_hourly_day_gaps");
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    let today = Local::now().date_naive();
    let year = today.year();
    let dk = day_key_of_date(today);
    let path = paths::year_db_path(year);

    // 一、`hourly_counts` 真没有：安静交回 24 个 0，不许造一句"读不出来"
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (a INTEGER);")
            .unwrap();
    }
    connection::clear_ro_cache();
    let none = hourly_stats_totals(Some(today));
    assert!(
        none.unreadable.is_empty() && none.hours.len() == 24 && none.hours.iter().all(|v| *v == 0),
        "没这张表是真没有记录，实得 {:?}",
        none.unreadable
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");
    // 一之二、**那一年根本没有库**（首启那年、整年没记录）：这也是一个正确答案，
    // 不是"读不出来"。少了这一腿，桌面端那条"没有数据的周要交回 Ok(None)"会被
    // 一份「打不开」的拒绝顶掉 —— 本轮真实撞上过一次。
    let absent = hourly_stats_totals(Some(today));
    assert!(
        absent.unreadable.is_empty() && absent.hours.iter().all(|v| *v == 0),
        "没有这一年的库要安静交回 24 个 0，实得 {:?}",
        absent.unreadable
    );

    // 二、文件根本不是库：那一栏与那一年都要被点名，旧的数组口子在这一支还是念 0
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    connection::clear_ro_cache();
    let broken = hourly_stats_totals(Some(today));
    assert_eq!(
        broken.unreadable.len(),
        1,
        "打不开也要点名，实得 {:?}",
        broken.unreadable
    );
    assert!(
        broken.unreadable[0].contains("当日小时分布")
            && broken.unreadable[0].contains(&year.to_string()),
        "gap 要认出域名与年份，实得 {:?}",
        broken.unreadable[0]
    );
    assert!(
        get_hourly_stats(Some(today)).iter().all(|v| *v == 0),
        "二元组那个旧口子在这一支还是把读不出来念成 0"
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("换夹具前要删掉这一年的库（先 clear_ro_cache）");

    // 三、**库头合法、那一天那几页坏**：seek 落在文件后半段才会露头。
    // 先用 12000 个更早的 date_key 把叶子页往后推（它们的键都比今天小，不进这一问的账），
    // 再写今天那两格 —— 这样 `date_key = ?1` 那一问读的正是被写坏的那半段。
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        for k in 1..12_000i64 {
            conn.execute(
                "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 0, 1)",
                [k],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 21, 5)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 22, 3)",
            [dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    connection::clear_ro_cache();
    let healthy = hourly_stats_totals(Some(today));
    assert!(
        healthy.unreadable.is_empty() && healthy.hours[21] == 5 && healthy.hours[22] == 3,
        "夹具得真被读进来，坏页那一腿红才有意义，实得 {:?}",
        healthy.hours
    );
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(
        bytes.len() > 4096 * 40,
        "夹具太小，那一天那几页没铺到文件后半段（实得 {} 字节）",
        bytes.len()
    );
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();
    connection::clear_ro_cache();
    let half = hourly_stats_totals(Some(today));
    assert_eq!(
        half.unreadable.len(),
        1,
        "「打得开、扫到坏页」也必须点名（这条测的就是取行那一臂）",
    );
    assert!(
        !half.unreadable[0].contains("打不开"),
        "这一臂不是打不开，原因别说错：{}",
        half.unreadable[0]
    );
    assert!(
        half.hours.iter().all(|v| *v == 0),
        "读不全时 24 个格子只是下界，不许把读到的半格当结论"
    );
}

/// 「那一年根本没有库」是一个**答案**，不是"读不出来"：五处读数都要安静交回 0 而不造 gap。
///
/// 这条腿守的是本轮真实制造过的那个缺陷：逐日问榜时把"没有 2020 年的库"说成读不出来，
/// 于是周报拒绝生成一份本来正常的文件。三小段按"没有 → 有但读不动 → 又拿走"排，
/// 中间那段是区分度：少了它，"安静"可能只是整段根本没去读。
#[test]
fn a_missing_year_db_is_an_answer_not_a_refusal() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_absent_answers");
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    let today = Local::now().date_naive();
    let gone = today.year() + 7;
    let gone_day = chrono::NaiveDate::from_ymd_opt(gone, 6, 15).unwrap();
    let path = paths::year_db_path(gone);
    connection::clear_ro_cache();

    // 一、文件不存在：四处都安静
    assert!(!path.exists(), "夹具前提：这一年不该有库");
    let keys = stats_totals(None, Some(gone));
    let apps = app_stats_totals(None, Some(gone));
    let devices = device_totals(None, Some(gone));
    let daily = daily_counts_totals(30, Some(gone));
    let hours = hourly_stats_totals(Some(gone_day));
    assert!(
        keys.unreadable.is_empty()
            && apps.unreadable.is_empty()
            && devices.unreadable.is_empty()
            && daily.unreadable.is_empty()
            && hours.unreadable.is_empty(),
        "没有那一年库要被当成答案，实得 {:?} / {:?} / {:?}",
        keys.unreadable,
        daily.unreadable,
        hours.unreadable
    );
    assert_eq!(keys.total, 0);
    assert_eq!(daily.series.len(), 30, "缺库那一年仍然交回稠密的 30 格");
    assert!(daily.series.iter().all(|(_, c)| *c == 0));
    assert!(hours.hours.iter().all(|v| *v == 0));

    // 二、同一路径换成一份不是 SQLite 的文件：同一批读数必须立刻改口
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    connection::clear_ro_cache();
    for (domain, got) in [
        ("按键统计", stats_totals(None, Some(gone)).unreadable),
        ("应用时长", app_stats_totals(None, Some(gone)).unreadable),
        ("设备统计", device_totals(None, Some(gone)).unreadable),
        ("每日趋势", daily_counts_totals(30, Some(gone)).unreadable),
        (
            "当日小时分布",
            hourly_stats_totals(Some(gone_day)).unreadable,
        ),
    ] {
        assert!(
            got.iter()
                .any(|g| g.contains(domain) && g.contains(&gone.to_string())),
            "{domain} 在文件存在却读不动时要点名，实得 {got:?}"
        );
    }

    // 三、再把文件拿走：又要安静回去（证明上面那个"安静"不是缓存或一次性跳过）
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");
    assert!(
        hourly_stats_totals(Some(gone_day)).unreadable.is_empty()
            && stats_totals(None, Some(gone)).unreadable.is_empty(),
        "文件消失后回到「确认没有」，gap 不许留着"
    );
}

/// 「说不出这一年的库在不在」不许被念成「那一年没有库」：这一臂第一次拿到真实
/// 系统调用下的行为见证（此前只有形状判据与按错误码钉的那张映射表守着）。
///
/// 夹具形状是把这一年的库位置做成**自指目录 junction**。本机现量：
/// `std::fs::metadata` 对它报 os error 1921（`FilesystemLoop`），既不是"在"也不是
/// `NotFound`，三态那把尺子于是只剩「说不出」这一条路。上一版这里登记成"无头造不出、
/// 只能眼验"，理由是"要 ACL 拒绝或杀软握着句柄"——两条都不必：`mklink /J` 不要管理员
/// （符号链接要，本机实测 os error 1314 拒建），而这一臂要的只是"stat 回来的码不是 2/3"。
/// ⚠ 同一次现量还量出一条与本用例无关的读数：UNC 死共享（os error 67/53）与不存在的
/// 盘符（os error 3）在本机都报 **NotFound** ⇒ "网络位置整个够不着"落在的是
/// 「确认没有」那一臂，不是这一臂。那条另记台账，别以为这条用例把它也守住了。
#[cfg(windows)]
#[test]
fn an_unanswerable_presence_question_is_not_read_as_no_database() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_presence_unanswerable");
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    let today = Local::now().date_naive();
    let gone = today.year() + 7;
    let gone_day = chrono::NaiveDate::from_ymd_opt(gone, 6, 15).unwrap();
    let path = paths::year_db_path(gone);

    // 夹具：自指 junction（工装与预热／归档那两条眼验账共用 `paths::test_self_loop_junction`）。
    // 建不上就跳过并出声 —— 那是这台机器的环境限制，不是产品的失败；静默跳过会把这一臂
    // 重新变回没人守。
    if !paths::test_self_loop_junction(&path) {
        eprintln!("mklink /J 建不出自指 junction，跳过（夹具做不出来）");
        return;
    }
    // 断言失败也要摘掉这个重解析点：留着它，用例收尾删的是链接而不是我们建的那格
    struct JunctionGuard<'a>(&'a std::path::Path);
    impl Drop for JunctionGuard<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(self.0);
        }
    }
    let _loop = JunctionGuard(&path);
    connection::clear_ro_cache();

    // 一、夹具前提：这一问在真实 stat 之下确实"说不出"。少了这条腿，下面每一腿
    // 都可能落在"stat 其实成功了"的库上空跑，而读起来照样一片绿。
    let presence = year_db_presence(&path);
    assert!(
        presence.is_err(),
        "自指 junction 的 stat 该报错，实得 {presence:?} —— 夹具没生效，这条用例是空跑"
    );
    let stat_err = presence.unwrap_err();
    assert!(
        !crate::data_location::is_confirmed_absent(&stat_err),
        "stat 报回来的码（{:?}）不许被读成「确认没有」",
        stat_err.kind()
    );

    // 二、闸本身走的是第三条路：既不是「确认没有」也不是「确认在」
    match gate_year(gone, &path, "按键统计") {
        YearGate::CannotTell(why) => assert!(
            why.contains("说不出这一年的库在不在"),
            "原因要说的是「在不在问不出」，实得 {why}"
        ),
        YearGate::SkipAbsent => panic!("「问不出在不在」被折成了「那一年没有库」"),
        YearGate::Read => panic!("这一臂没被真实 stat 触发，夹具的形状变了"),
    }

    // 三、四个调用方各自把它拼成点名（`gate_year` 的四个调用点一处处过）
    for (domain, gaps) in [
        ("按键统计", stats_totals(None, Some(gone)).unreadable),
        ("设备统计", device_totals(None, Some(gone)).unreadable),
        ("每日趋势", daily_counts_totals(30, Some(gone)).unreadable),
        (
            "当日小时分布",
            hourly_stats_totals(Some(gone_day)).unreadable,
        ),
    ] {
        assert_eq!(gaps.len(), 1, "{domain} 该只点这一年的名，实得 {gaps:?}");
        assert!(
            gaps[0].contains(domain)
                && gaps[0].contains(&gone.to_string())
                && gaps[0].contains("说不出这一年的库在不在"),
            "{domain} 的 gap 要说清域名、年份与「在不在问不出」，实得 {}",
            gaps[0]
        );
        assert!(
            !gaps[0].contains("打不开"),
            "这一臂连库都没去开，原因别说成打不开：{}",
            gaps[0]
        );
    }

    // 四、数字那头照旧交回 0：把这一轮与"那一年真没数据"分开的只有上面那条 gap，
    // 所以断言落在"0 与 gap 同时在场"，不是落在 0 本身。
    assert_eq!(stats_totals(None, Some(gone)).total, 0);
    assert!(
        daily_counts_totals(30, Some(gone))
            .series
            .iter()
            .all(|(_, c)| *c == 0),
        "说不出在不在那一年，趋势仍交回稠密全零——区分它的是 gap，不是形状"
    );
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

/// 看板「活跃时长」读的那一列：`daily_counts.seconds`，且与次数那一列共用同一趟窗口。
///
/// 这一列此前**没有任何窗口读者**（只有写侧的单日聚合与迁移碰过它），所以这里三条腿
/// 都是新的：① 取的必须是 `seconds` 而不是 `count` —— 拿错列的症状是「活跃 1234 小时」，
/// 数字看着完全合理而整个是错的；② 窗口算术与补零必须与次数那一列同一条尺子
/// （问 30 天就得拿 30 个点，否则趋势与 KPI 的分母不同）；③ 读不出来的那一年要点名。
#[test]
fn the_active_seconds_column_reads_the_same_window_as_the_counts() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_dash_seconds");
    let year = Local::now().year();
    let today = Local::now().date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let path = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (date_key INTEGER PRIMARY KEY, count INTEGER, seconds INTEGER);",
        )
        .unwrap();
        // 两列给完全不同的量级，拿错列才不会被"看着合理"蒙过去
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1234, 600)",
            [day_key_of_date(today)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 3600)",
            [day_key_of_date(yesterday)],
        )
        .unwrap();
    }
    invalidate_years_cache();

    let two = daily_seconds_totals(2, Some(year));
    assert!(
        two.unreadable.is_empty(),
        "读得动时不该挂一句: {:?}",
        two.unreadable
    );
    assert_eq!(two.series.len(), 2, "两天窗口要交回两天");
    let sum: i64 = two.series.iter().map(|(_, v)| *v).sum();
    assert_eq!(
        sum, 4_200,
        "合计必须来自 seconds 那一列（600 + 3600），不是 count: {:?}",
        two.series
    );

    let one = daily_seconds_totals(1, Some(year));
    assert_eq!(one.series.len(), 1, "只问一天 ⇒ 昨天不进窗口");
    assert_eq!(one.series[0].1, 600, "窗口最后一格必须是今天");

    let wide = daily_seconds_totals(30, Some(year));
    assert_eq!(
        wide.series.len(),
        30,
        "补零那条尺子必须与次数那一列共用，否则趋势与 KPI 的分母不同"
    );
    assert_eq!(
        wide.series.iter().map(|(_, v)| *v).sum::<i64>(),
        4_200,
        "宽窗口只是把没有的那几天按 0 补上，不该重复计"
    );
    // 同一趟机制的另一半：问同一天的次数时，那一列读到的还是次数，两列不互相污染
    let counts = daily_counts_totals(2, Some(year));
    assert_eq!(
        counts.series.iter().map(|(_, v)| *v).sum::<i64>(),
        1_235,
        "加了 seconds 这一列之后，次数那一列的读数不能跟着变: {:?}",
        counts.series
    );

    // 没有这张表 = 安静按 0（与次数那一列同一口径）
    connection::clear_ro_cache();
    std::fs::remove_file(&path).unwrap();
    invalidate_years_cache();
    let absent = daily_seconds_totals(2, Some(year));
    assert!(
        absent.unreadable.is_empty() && absent.series.iter().all(|(_, v)| *v == 0),
        "没有这张表是真没有数据，实得 {:?}",
        absent.unreadable
    );

    // 库整个读不动 ⇒ 点名那一年（"0 秒"与"没读出来"不能同形）
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    connection::clear_ro_cache();
    invalidate_years_cache();
    let broken = daily_seconds_totals(2, Some(year));
    assert!(
        broken
            .unreadable
            .iter()
            .any(|g| g.contains(&year.to_string()) && g.contains("读不出来")),
        "读不出来的那一年必须点名是哪一年，实得 {:?}",
        broken.unreadable
    );
    assert!(
        broken.series.iter().all(|(_, v)| *v == 0),
        "读不出来时交回的只是下界，而这里连下界都没有"
    );

    // 只有这一列问不出来（旧格式库里没有 `seconds` 那一列）⇒ 次数照旧是实数，
    // 挂的那一句必须说的是秒数这一列，不能把整年判成读不出来
    connection::clear_ro_cache();
    std::fs::remove_file(&path).unwrap();
    {
        let conn = connection::open_rw(&path).unwrap();
        // 行必须落在窗口内（今天），否则那条"次数那一列没被连累"读的是空窗口。
        // `execute_batch` 不吃绑定参数，所以这里的 date_key 是我们自己算出来的整数。
        conn.execute_batch(&format!(
            "CREATE TABLE daily_counts (date_key INTEGER PRIMARY KEY, count INTEGER);
             INSERT INTO daily_counts (date_key, count) VALUES ({}, 7);",
            day_key_of_date(today)
        ))
        .unwrap();
    }
    connection::clear_ro_cache();
    invalidate_years_cache();
    let no_column = daily_seconds_totals(2, Some(year));
    assert!(
        no_column
            .unreadable
            .iter()
            .any(|g| g.contains("秒数") || g.contains("seconds")),
        "只坏在一列上时，那句话要说是哪一列，实得 {:?}",
        no_column.unreadable
    );
    assert_eq!(
        daily_counts_totals(2, Some(year))
            .series
            .iter()
            .map(|(_, v)| *v)
            .sum::<i64>(),
        7,
        "次数那一列不该被秒数的坏读法连累"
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

/// 每日趋势与每小时分布同一条口径：没这张表＝安静按 0；问不出／打不开／读到一半坏页＝点名。
///
/// 这一支以前有四道各自为政的折（`year_db_presence` 说不出只留一行日志、`with_ro_conn`
/// 把打不开折成 `None`、`table_exists` 把问不出折成"没有"、`rows.flatten()` 把坏页折成
/// "到这儿为止"），面板那两条曲线与导出那两段切面都把"读不出来"画成了 0。
#[test]
fn the_daily_and_hourly_readings_name_the_year_they_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_window_gaps");
    std::fs::create_dir_all(crate::paths::data_dir()).unwrap();
    let year = Local::now().year();
    let path = paths::year_db_path(year);
    let dk = day_key_of_date(Local::now().date_naive());

    // 一、两张表都真没有：安静按 0，不许凭空造一句"读不出来"
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (a INTEGER);")
            .unwrap();
    }
    connection::clear_ro_cache();
    let none = daily_counts_totals(7, Some(year));
    assert!(
        none.unreadable.is_empty() && none.series.len() == 7,
        "没这张表是真没有数据，实得 {:?}",
        none.unreadable
    );
    let none_hourly = hourly_window_totals(7, Some(year));
    assert!(
        none_hourly.unreadable.is_empty() && none_hourly.hours.iter().all(|v| *v == 0),
        "每小时那一栏同理，实得 {:?}",
        none_hourly.unreadable
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("删掉这一年的库（先 clear_ro_cache）");

    // 二、文件根本不是库（同步盘占位、移动盘没醒那一类）：两个域都要说出是哪一年
    std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
    connection::clear_ro_cache();
    for (domain, gaps) in [
        ("每日趋势", daily_counts_totals(7, Some(year)).unreadable),
        ("每小时分布", hourly_window_totals(7, Some(year)).unreadable),
    ] {
        assert_eq!(
            gaps.len(),
            1,
            "{domain} 那一年读不出来该只点一条名，实得 {gaps:?}"
        );
        assert!(
            gaps[0].contains(domain) && gaps[0].contains(&year.to_string()),
            "gap 要能认出域名与年份，实得 {:?}",
            gaps[0]
        );
    }
    // 二元组那个旧口子照旧交回全零数组 —— 它分不出这两件事，所以面板不许再用它
    assert!(
        get_daily_counts(7, Some(year)).iter().all(|(_, c)| *c == 0),
        "旧口子在这一支还是把读不出来念成 0"
    );
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("换夹具前要删掉这一年的库（先 clear_ro_cache）");

    // 三、**库头合法、窗口那几页坏**：`open_ro` 打得开，是扫描那一步失败。
    // 先把窗口要读的那几行放在文件的**后半段**（填 12000 行小 date_key 把页往前推，
    // 再写今天这一行），否则 range seek 只碰前半段，坏页永远轮不到出声（假绿）。
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        for k in 1..12_000i64 {
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 1, 1)",
                [k],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 8, 1)",
                [k],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 77, 60)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 21, 5)",
            [dk],
        )
        .unwrap();
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    connection::clear_ro_cache();
    // 夹具自检（改前先跑）：库好的时候这两笔数确实读得出来，坏页那一腿红才有意义
    let healthy = daily_counts_totals(7, Some(year));
    assert!(
        healthy.unreadable.is_empty() && healthy.series.last().map(|(_, c)| *c) == Some(77),
        "夹具没被读进来说不出回归： {:?}",
        healthy.series.last()
    );
    assert_eq!(
        hourly_window_totals(7, Some(year)).hours[21],
        5,
        "每小时那份夹具同样要真被读进来"
    );
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(
        bytes.len() > 4096 * 40,
        "夹具太小，窗口那几行没铺到文件后半段（实得 {} 字节）",
        bytes.len()
    );
    let cut = bytes.len() / 2;
    for b in bytes.iter_mut().skip(cut) {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();
    connection::clear_ro_cache();
    let broken = daily_counts_totals(7, Some(year));
    assert_eq!(
        broken.unreadable.len(),
        1,
        "「打得开、扫到坏页」也必须点名（这条测的就是取行那一臂）",
    );
    assert!(
        !broken.unreadable[0].contains("打不开"),
        "这一臂不是打不开，原因别说错：{}",
        broken.unreadable[0]
    );
    assert!(
        broken.series.iter().all(|(_, c)| *c == 0),
        "读不全时数组只是下界，不许把窗口里那半截行算成数"
    );
    let broken_hourly = hourly_window_totals(7, Some(year));
    assert_eq!(
        broken_hourly.unreadable.len(),
        1,
        "每小时那一栏同一条口径，实得 {:?}",
        broken_hourly.unreadable
    );
}

/// 窗口内的每小时合计：只数窗口里那几天，越界的小时值不进任何一格。
#[test]
fn hourly_totals_sum_the_window_and_ignore_out_of_range_hours() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_hourly_totals");
    let year = Local::now().year();
    let today = Local::now().date_naive();
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        let dk = day_key_of_date(today);
        // 窗口内（今天、3 天前）与窗口外（40 天前）各一条同一小时的记录：
        // 上界写错就是把 40 天前那笔也加进来
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 5)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 7)",
            [dk - 3],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 9)",
            [dk - 40],
        )
        .unwrap();
        // 越界的小时值历史上真存过：不能进账，也不能把 24 格撑爆
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 99, 1000)",
            [dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let win = get_hourly_totals(4, None);
    assert_eq!(win.len(), 24, "交回的永远是 24 格");
    assert_eq!(win[10], 12, "窗口内那两天要相加，实得 {}", win[10]);
    assert_eq!(
        win.iter().sum::<i64>(),
        12,
        "越界的小时值一分都不许进账，实得 {win:?}"
    );

    // 窗口拉到 60 天，40 天前那笔才算数（这条防的是"永远只数今天"那种修法）
    let wide = get_hourly_totals(60, None);
    assert_eq!(
        wide[10], 21,
        "近 60 天要含上 40 天前那笔，实得 {}",
        wide[10]
    );
}

/// 排名尺子只许有一份：本文件那两处榜必须走 `crate::format::cmp_rank_desc`，
/// 不许再各自手写"次数降序、同分按名字升序"。
///
/// 为什么值得钉：`cmp_rank_desc` 抽出来防的正是"同一把尺子抄两处就会分叉"，而分叉的
/// 症状是**谁进榜**都变（榜的输入是 HashMap，排序只比次数时稳定排序把随机原样留下，
/// 后面紧跟着 `truncate`）。少一份手抄，就少一处没人认领的分叉。
#[test]
fn the_core_boards_use_the_one_comparator() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let prod = &src[..cut];
    // 针要拼出来，否则这条用例自己的字面量会被它正在查的样式数进去。
    let hand_tuple = [".cmp(&a.", "1).then_with"].concat();
    let hand_struct = [".cmp(&a.count)", ".then_with"].concat();
    let wired = ["cmp_rank_desc", "("].concat();
    assert!(
        !prod.contains(hand_tuple.as_str()) && !prod.contains(hand_struct.as_str()),
        "core 里又手写了一遍排名尺子 ⇒ 它与 cmp_rank_desc 分叉时没有任何用例会红"
    );
    assert_eq!(
        prod.matches(wired.as_str()).count(),
        2,
        "排名尺子的接线数变了：设备详情那一列（键名明细）随 `keys` 一起撤掉后，\
         core 里只剩设备榜这一列走它 —— 再少一处或有人开始手抄都要红。\
         第二处是 `query_range` 的榜那一支（插件侧 `focusflow.query`），\
         它与设备榜同为「合法消费者」，不是手抄。"
    );
}

/// 给区间那一问铺一段数据：只建 `daily_counts` 与 `key_counts`，别的维度各自另说。
/// 一格 = `(日期, 当日次数, 当日秒数, 这一天的键名榜)`。
type DaySeed<'a> = (chrono::NaiveDate, i64, i64, &'a [(&'a str, i64)]);

fn seed_daily_keys(year: i32, rows: &[DaySeed<'_>]) {
    let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
    crate::db::connection::ensure_schema(&conn, year).unwrap();
    for (date, count, seconds, keys) in rows {
        let dk = day_key_of_date(*date);
        conn.execute(
            "INSERT OR REPLACE INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, ?3)",
            rusqlite::params![dk, count, seconds],
        )
        .unwrap();
        for (name, n) in keys.iter() {
            conn.execute(
                "INSERT OR REPLACE INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, name, n],
            )
            .unwrap();
        }
    }
    invalidate_years_cache();
}

/// 按日那一问交出**区间里的每一天**：库里缺的那一天补 0，不是把那一行丢掉。
///
/// 缺一天与缺一年是两件事：前者是"那天真没数据"（答案），后者必须进 `unreadable`
/// （问不出）。这一条同时钉住标签的写法（`YYYY-MM-DD`）与升序。
#[test]
fn a_day_range_carries_every_day_of_the_window_and_zero_fills_the_gaps() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_day");
    let y = Local::now().year();
    let d = |m: u32, day: u32| chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap();
    seed_daily_keys(
        y,
        &[
            (d(3, 2), 100, 300, &[("Space", 60)]),
            // 3 月 3 日库里没有行 = 那天真没数据
            (d(3, 4), 7, 20, &[("Space", 7)]),
        ],
    );
    let got = query_range(GroupBy::Day, Metric::Count, d(3, 2), d(3, 5), 0);
    let want: Vec<String> = (0..4)
        .map(|i| d(3, 2 + i).format("%Y-%m-%d").to_string())
        .collect();
    let got_labels: Vec<String> = got.rows.iter().map(|(l, _)| l.clone()).collect();
    assert_eq!(
        got_labels, want,
        "区间含首含尾、缺日补一行 0、按日期升序，实得 {got_labels:?}"
    );
    assert_eq!(
        got.rows.len(),
        4,
        "四天该四行，缺的那天是一行 0 而不是少一行"
    );
    assert_eq!(
        got.rows
            .iter()
            .find(|(l, _)| l.ends_with("-03-03"))
            .unwrap()
            .1,
        0
    );
    assert_eq!(got.total, 107, "总数 = 100 + 0 + 7 + 0");
    assert!(
        got.unreadable.is_empty(),
        "读全了就不该有点名: {:?}",
        got.unreadable
    );
    // 同一问要 seconds 那一列走的是同一张表的另一列
    let secs = query_range(GroupBy::Day, Metric::Seconds, d(3, 2), d(3, 5), 0);
    assert_eq!(secs.total, 320, "活跃秒数 = 300 + 20");
}

/// 跨年那一问由这里合并，调用方只给一段日期（口径第 2 条）。
#[test]
fn a_range_spanning_two_years_adds_both_year_dbs() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_cross_year");
    let this = Local::now().year();
    let prev = this - 1;
    let d = |year: i32, m: u32, day: u32| chrono::NaiveDate::from_ymd_opt(year, m, day).unwrap();
    seed_daily_keys(prev, &[(d(prev, 12, 31), 40, 10, &[("A", 40)])]);
    seed_daily_keys(this, &[(d(this, 1, 1), 2, 5, &[("A", 2)])]);
    let got = query_range(
        GroupBy::Day,
        Metric::Count,
        d(prev, 12, 31),
        d(this, 1, 1),
        0,
    );
    assert_eq!(got.rows.len(), 2, "两天跨两个年度库，实得 {:?}", got.rows);
    assert_eq!(got.total, 42, "跨年必须两边都算进来");
    assert!(got.unreadable.is_empty(), "{:?}", got.unreadable);
}

/// 表里没有那一列的组合，必须在**查库之前**说清楚，而不是回一片 0。
///
/// 这是本仓最硬的那一族症状：`metric=seconds` 问按键榜，SQL 报错被折成 0，
/// 面板就写"这段时间活跃 0 秒"—— 而真实情况是"这一问问不出"。
#[test]
fn asking_a_column_the_table_does_not_have_names_the_table_instead_of_returning_zero() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_unsupported");
    let today = Local::now().date_naive();
    let cases = [
        (GroupBy::Hour, Metric::Seconds, "hourly_counts"),
        (GroupBy::Key, Metric::Seconds, "key_counts"),
        (GroupBy::App, Metric::Count, "app_usage"),
        (GroupBy::Device, Metric::Seconds, "device_counts"),
    ];
    for (group, metric, table) in cases {
        let got = query_range(group, metric, today, today, 0);
        assert!(
            !got.unreadable.is_empty(),
            "{:?}/{:?} 问不出却不出声",
            group,
            metric
        );
        let why = &got.unreadable[0];
        assert!(
            why.contains(table) && why.contains("没有查库"),
            "要点名是哪张表、并且说清没查库: {why}"
        );
        assert!(
            got.rows.is_empty() && got.total == 0,
            "问不出的那一问不许交出任何数: {got:?}"
        );
    }
    // 反问：支持的那几组不许被同一把尺子误伤
    for (group, metric) in [
        (GroupBy::Day, Metric::Count),
        (GroupBy::Day, Metric::Seconds),
        (GroupBy::Hour, Metric::Count),
        (GroupBy::Key, Metric::Count),
        (GroupBy::App, Metric::Seconds),
        (GroupBy::Device, Metric::Count),
    ] {
        assert!(
            supports(group, metric),
            "{:?}/{:?} 是有的那一半，不该判成问不出",
            group,
            metric
        );
    }
}

/// `limit` 截的是榜的尾巴，不是窗口里的数；同分那一堆里进榜的是谁由那把唯一的尺子定。
///
/// 两条各挡一种写法：拿截断后的行求和当 total ⇒ 面板的"总计"跟着变小（这族修过两轮）；
/// 榜按 HashMap 序排 ⇒ 同分时谁进前 N 每进程一变。
#[test]
fn a_limited_rank_keeps_the_window_total_and_breaks_ties_by_name() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_limit");
    let y = Local::now().year();
    let day = chrono::NaiveDate::from_ymd_opt(y, 5, 6).unwrap();
    let keys: Vec<(&str, i64)> = vec![("B", 50), ("A", 50), ("Space", 90), ("C", 50), ("D", 1)];
    let refs: &[(&str, i64)] = &keys;
    seed_daily_keys(y, &[(day, 200, 10, refs)]);
    let full = query_range(GroupBy::Key, Metric::Count, day, day, 0);
    assert_eq!(full.rows[0].0, "Space", "次数降序第一");
    assert_eq!(
        full.rows
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>(),
        vec!["Space", "A", "B", "C", "D"],
        "同分那一堆必须按名字定序"
    );
    let cut = query_range(GroupBy::Key, Metric::Count, day, day, 2);
    assert_eq!(cut.rows.len(), 2, "截到前 2");
    assert_eq!(cut.total, full.total, "limit 只截榜，窗口总数不许跟着变小");
}
