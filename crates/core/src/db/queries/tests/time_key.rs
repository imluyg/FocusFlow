#![allow(unused_imports)]

use super::super::*;
use super::support::*;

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
    let src = include_str!("../mod.rs").replace("\r\n", "\n");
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
