#![allow(unused_imports)]

use super::super::*;
use super::support::*;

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

/// 窗口读数（每日两段/每小时/打卡闸）和有限周期的排行也共享同一份年度名单：
/// read_dir 失败时不能悄悄只读当年或按空名单跳过，必须把「名单读不出来」带出来；
/// 目录恢复后同一入口要重新读全（反向腿）。
#[test]
fn window_queries_and_gates_report_year_list_failure_instead_of_silent_zero() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("window_year_list_fail");
    let data = paths::data_dir();
    let _ = std::fs::remove_dir_all(&data);
    std::fs::write(&data, b"not a directory").expect("把数据目录位置占成文件");
    invalidate_years_cache();
    connection::clear_ro_cache();

    let daily = daily_counts_totals(30, None);
    assert_eq!(daily.series.len(), 30, "窗口仍补齐日期，只是数不可信");
    assert!(
        daily
            .unreadable
            .iter()
            .any(|g| g.contains("年度库名单读不出来")),
        "每日趋势不能把名单失败折成全零而不报缺口: {:?}",
        daily.unreadable
    );
    let (goal, goal_trend) = daily_counts_windows(30, 370);
    assert!(
        goal_trend
            .unreadable
            .iter()
            .any(|g| g.contains("年度库名单读不出来")),
        "打卡条/宽段也必须带名单缺口: {:?}",
        goal_trend.unreadable
    );
    assert!(goal
        .unreadable
        .iter()
        .any(|g| g.contains("年度库名单读不出来")));

    let hourly = hourly_window_totals(30, None);
    assert_eq!(hourly.hours.len(), 24);
    assert!(
        hourly
            .unreadable
            .iter()
            .any(|g| g.contains("年度库名单读不出来")),
        "小时分布不能把名单失败说成没有数据: {:?}",
        hourly.unreadable
    );

    let gate = check_daily_counts_readable(30, None)
        .expect_err("名单列不出来时打卡闸必须拒绝，不能把连续打卡念成 0 天");
    assert!(gate.to_string().contains("年度库名单读不出来"), "{gate}");

    let rank = stats_totals(Some(7), None);
    assert!(
        rank.unreadable.iter().any(|g| g.contains("年度库列不出来")),
        "有限周期的排行也丢了名单缺口: {:?}",
        rank.unreadable
    );

    // 反向腿：恢复成真实目录并放一个能读的今年库，同一批入口要回到无缺口。
    std::fs::remove_file(&data).expect("移走占位文件");
    std::fs::create_dir_all(&data).expect("重建数据目录");
    let year = Local::now().year();
    let dk = day_key_of_date(Local::now().date_naive());
    {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 2, 5)",
            [dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let daily_ok = daily_counts_totals(30, None);
    assert!(
        daily_ok.unreadable.is_empty(),
        "名单读得出来之后不该还挂着缺口: {:?}",
        daily_ok.unreadable
    );
    assert!(
        daily_ok.series.iter().any(|(_, c)| *c > 0),
        "恢复后今天的计数应回来"
    );
    assert!(check_daily_counts_readable(30, None).is_ok());
    let rank_ok = stats_totals(Some(7), None);
    assert!(rank_ok.unreadable.is_empty(), "{:?}", rank_ok.unreadable);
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

/// 接线腿：插件的 `today_count` 也走"按日对一次"的显示口径。
///
/// 午夜后、今天还没输入时，写线程缓存仍是昨天的 —— 直接照抄会让插件面板把
/// 昨天一整天的数当成"今日"。纯函数用例在 writer.rs，这条钉调用点。
#[test]
fn get_today_count_uses_the_day_checked_cache() {
    let src = super::support::prod_src();
    let at = src
        .find("pub fn get_today_count")
        .expect("get_today_count 找不到了");
    let body = &src[at..at + src[at..].find("\n}").expect("函数体切不出来")];
    assert!(
        body.contains("today_count_for_display()"),
        "get_today_count 直接照抄了今日缓存（午夜后会把昨天当成今日）"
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

/// 跨年最高单日并列时必须与单年度查询同一条规则：取最早的那一天。
/// 年份列表是降序遍历，原实现只在 `c > bc` 时更新，等于把并列判给了较晚的年份。
#[test]
fn alltime_max_day_tie_across_years_picks_the_earliest_date() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_alltime_tie");
    let y_now = chrono::Local::now().year();
    let y_prev = y_now - 1;
    let new_day = chrono::NaiveDate::from_ymd_opt(y_now, 1, 2).unwrap();
    let old_day = chrono::NaiveDate::from_ymd_opt(y_prev, 12, 31).unwrap();
    for (year, day) in [(y_now, new_day), (y_prev, old_day)] {
        let conn = connection::open_rw(&paths::year_db_path(year)).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 7)",
            [day_key_of_date(day)],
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
        got.max_day,
        Some((old_day.format("%Y-%m-%d").to_string(), 7)),
        "并列最高单日要取较早的那一天，而不是年份倒序遍历先遇到的那一天"
    );
}

/// 只有 0/负计数的坏行时「最高单日」与活跃天数都该是“没有记录”，
/// 不能因为 `ORDER BY count DESC LIMIT 1` 把 0 或负数念成最高单日。
#[test]
fn the_alltime_max_day_ignores_zero_and_negative_rows() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("q_alltime_nonpositive");
    let y_now = chrono::Local::now().year();
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, y_now).unwrap();
        conn.execute_batch(
            "INSERT INTO daily_counts(date_key, count) VALUES
             (1, 0), (2, -3), (3, -5)",
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();

    let got = get_alltime_max_day();
    assert!(
        got.unreadable.is_empty(),
        "夹具前提：库读得动，实得 {:?}",
        got.unreadable
    );
    assert_eq!(got.max_day, None, "0 与负数都不算最高单日");
    assert_eq!(got.active_days, 0, "非正计数的日子不算活跃天");

    // 补一天正数：最高单日只能从正数里选，活跃天数也只数这一天。
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (4, 2)",
            rusqlite::params![],
        )
        .unwrap();
    }
    connection::clear_ro_cache();
    let got = get_alltime_max_day();
    assert_eq!(got.max_day, Some(("1970-01-05".to_string(), 2)));
    assert_eq!(got.active_days, 1);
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

#[test]
fn the_rank_readings_do_not_fold_a_broken_page_into_a_short_list() {
    // O1.2：`device_ids_of_identity_checked`/`device_date_series` 已抽到 `../device_detail.rs`，生产段拼起来扫。
    let src = super::support::prod_src();
    let prod = &src[..];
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
    let src = super::support::prod_src();
    let prod = &src[..];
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
    // 用上一年的最后一天：`year=Some(当年)` 在元旦会把窗口钳成 1 天，
    // 本题要验证的 2 天/30 天窗口与补零就测不到了。
    let year = Local::now().year() - 1;
    let today = chrono::NaiveDate::from_ymd_opt(year, 12, 31).expect("date");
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
    assert_eq!(
        one.series[0].1, 600,
        "窗口最后一格必须是对齐的年末（夹具把今天放在这里）"
    );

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
    // 用上一年最后一天：7 天窗口才完整落在同一年里（元旦的当年窗口只有 1 天）。
    let year = Local::now().year() - 1;
    let path = paths::year_db_path(year);
    let dk = day_key_of_date(chrono::NaiveDate::from_ymd_opt(year, 12, 31).expect("date"));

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
    let src = super::support::prod_src();
    let prod = &src[..];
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
        6,
        "排名尺子的接线数变了：设备榜、设备详情的键名明细（2026-12-09 补回）、\
         应用详情的排名（2026-12-11 新增）、单日详情的键名榜与应用榜\
         （2026-12-12 新增），以及 `query_range` 的榜那一支\
         （插件侧 `focusflow.query`）—— 再少一处或有人开始手抄都要红。"
    );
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

/// 按日那一支的 `limit` 截的是**最旧**那一段还是**最近**那一段：口径定死为最近。
///
/// 旧写法与榜共用 `take(limit)`，而按日是升序 ⇒ 90 天窗口 + limit=30 交回的是 9 月，
/// `total` 却是 90 天的和，`unreadable` 为空、作者没有任何办法看出自己看的是哪一段。
#[test]
fn a_limited_day_range_keeps_the_newest_days_and_the_window_total() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_day_limit");
    let y = Local::now().year();
    let d = |day: u32| chrono::NaiveDate::from_ymd_opt(y, 6, day).unwrap();
    let empty: &[(&str, i64)] = &[];
    let rows: Vec<DaySeed<'_>> = (1..=10u32)
        .map(|day| (d(day), i64::from(day) * 10, 0, empty))
        .collect();
    seed_daily_keys(y, &rows);
    let full = query_range(GroupBy::Day, Metric::Count, d(1), d(10), 0);
    let cut = query_range(GroupBy::Day, Metric::Count, d(1), d(10), 3);
    let labels: Vec<String> = cut.rows.iter().map(|(l, _)| l.clone()).collect();
    let want: Vec<String> = [d(8), d(9), d(10)]
        .iter()
        .map(|x| x.format("%Y-%m-%d").to_string())
        .collect();
    assert_eq!(
        labels, want,
        "limit=3 必须留最近三天，而不是 6 月 1 日起的三天"
    );
    assert_eq!(
        cut.total, full.total,
        "limit 只截显示的行，窗口总数不许跟着变小"
    );
    assert_eq!(cut.total, 550, "1..=10 各乘 10 的和");
}

/// 按小时那一支不吃 `limit`：0..23 是一圈，没有“最近的 N 个小时”。
#[test]
fn an_hour_range_always_carries_all_24_slots_even_with_a_limit() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("range_hour_limit");
    let y = Local::now().year();
    let day = chrono::NaiveDate::from_ymd_opt(y, 6, 1).unwrap();
    {
        let conn = connection::open_rw(&paths::year_db_path(y)).unwrap();
        connection::ensure_schema(&conn, y).unwrap();
        let dk = day_key_of_date(day);
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, 5)",
            [dk],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 10, 7)",
            [dk],
        )
        .unwrap();
    }
    invalidate_years_cache();
    connection::clear_ro_cache();
    let got = query_range(GroupBy::Hour, Metric::Count, day, day, 5);
    assert_eq!(
        got.rows.len(),
        24,
        "limit=5 不许把按小时截成前 5 格，实得 {:?}",
        got.rows
    );
    assert_eq!(got.rows[9].1, 5);
    assert_eq!(got.rows[10].1, 7);
    assert_eq!(got.total, 12);
}

/// `days + year` 同时给出时，窗口是“**那一年的**最后 N 天”，不是“今天往前 N 天
/// 却去读那一年的库”。旧写法后者会让过去年份的读数静默全 0（`unreadable` 还是空的）。
#[test]
fn a_day_window_with_a_past_year_reads_the_end_of_that_year() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("year_window_tail");
    invalidate_years_cache();
    let this = Local::now().year();
    let prev = this - 1;
    let jan1 = chrono::NaiveDate::from_ymd_opt(prev, 1, 1).unwrap();
    let dec30 = chrono::NaiveDate::from_ymd_opt(prev, 12, 30).unwrap();
    let dec31 = chrono::NaiveDate::from_ymd_opt(prev, 12, 31).unwrap();
    seed_daily_keys(
        prev,
        &[
            (jan1, 5, 5, &[("A", 5)]),
            (dec30, 7, 7, &[("A", 7)]),
            (dec31, 9, 9, &[("A", 9)]),
        ],
    );
    {
        let conn = connection::open_rw(&paths::year_db_path(prev)).unwrap();
        for (d, n) in [(dec30, 7), (dec31, 9)] {
            conn.execute(
                "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, ?2)",
                rusqlite::params![day_key_of_date(d), n],
            )
            .unwrap();
        }
    }
    connection::clear_ro_cache();

    let daily = daily_counts_totals(2, Some(prev));
    assert_eq!(
        daily.series,
        vec![(format!("{prev}-12-30"), 7), (format!("{prev}-12-31"), 9),],
        "窗口该落在那一年的最后两天，而不是今天往前两天"
    );
    assert!(daily.unreadable.is_empty(), "{:?}", daily.unreadable);
    assert_eq!(
        stats_totals(Some(2), Some(prev)).total,
        16,
        "榜的总数也走同一段窗口"
    );
    assert_eq!(
        hourly_window_totals(2, Some(prev)).hours[9],
        16,
        "每小时分布也走同一段窗口"
    );

    // 今年还是按今天收口：同一组合不能把今年的读数也搬到年末去。
    let this_daily = daily_counts_totals(2, Some(this));
    assert!(
        this_daily
            .series
            .iter()
            .all(|(d, _)| d.starts_with(&this.to_string())),
        "今年窗口不该越出今年: {:?}",
        this_daily.series
    );
}

/// 未来年份（时钟被拨快过再回拨、恢复旧备份都会留下未来年库）给了 `year=Some(y)` 与
/// 有限窗口时，窗口必须落在 `y` 年那最后 N 天，而不是落进今年、却拿 `y` 年库的
/// `date_key` 一个都对不上（静默全 0，`unreadable` 还是空的）。
#[test]
fn a_day_window_with_a_future_year_reads_the_end_of_that_year() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("year_window_future");
    invalidate_years_cache();
    let future = Local::now().year() + 1;
    let dec30 = chrono::NaiveDate::from_ymd_opt(future, 12, 30).unwrap();
    let dec31 = chrono::NaiveDate::from_ymd_opt(future, 12, 31).unwrap();
    seed_daily_keys(
        future,
        &[(dec30, 7, 7, &[("A", 7)]), (dec31, 9, 9, &[("A", 9)])],
    );
    {
        let conn = connection::open_rw(&paths::year_db_path(future)).unwrap();
        for (d, n) in [(dec30, 7), (dec31, 9)] {
            conn.execute(
                "INSERT INTO hourly_counts (date_key, hour, count) VALUES (?1, 9, ?2)",
                rusqlite::params![day_key_of_date(d), n],
            )
            .unwrap();
        }
    }
    connection::clear_ro_cache();

    let daily = daily_counts_totals(2, Some(future));
    assert_eq!(
        daily.series,
        vec![
            (format!("{future}-12-30"), 7),
            (format!("{future}-12-31"), 9)
        ],
        "未来年份的窗口该落在那一年的最后两天，而不是今年"
    );
    assert!(daily.unreadable.is_empty(), "{:?}", daily.unreadable);
    assert_eq!(
        stats_totals(Some(2), Some(future)).total,
        16,
        "榜的总数也走同一段窗口"
    );
    assert_eq!(
        hourly_window_totals(2, Some(future)).hours[9],
        16,
        "每小时分布也走同一段窗口"
    );
}

/// 「较上期」那两段必须**首尾相接、等长、零重叠**；今日/总计没有等长上期。
///
/// 卡片角上那句小字的分子与分母都从这里来：差一天、多一天、或两段叠一天，屏上只会显示
/// 一个看起来很正常的百分比 —— 没有第二处会跟它打架。
#[test]
fn the_prior_window_is_adjacent_equal_length_and_never_overlaps() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    for n in [7i64, 15, 30, 365] {
        let [(cs, ce), (ps, pe)] =
            period_windows(n, today).unwrap_or_else(|| panic!("{n} 天这一档必须有上期"));
        assert_eq!(ce, today, "本期要收在今天");
        assert_eq!(ce.signed_duration_since(cs).num_days() + 1, n, "本期长度");
        assert_eq!(pe.signed_duration_since(ps).num_days() + 1, n, "上期长度");
        assert_eq!(
            pe.checked_add_days(Days::new(1)),
            Some(cs),
            "上期末必须紧贴本期第一天的前一天（{ps}..{pe} vs {cs}..{ce}）"
        );
    }
    assert!(period_windows(0, today).is_none(), "总计档没有等长上期");
    assert!(
        period_windows(-1, today).is_none(),
        "今日档走昨日同时段，不在这里"
    );

    // 跨年也不能少一天：2026-01-01 往前 7 天整段落在 2025 年。
    let jan1 = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let [(cs, ce), (ps, pe)] = period_windows(7, jan1).unwrap();
    assert_eq!(
        (cs, ce),
        (chrono::NaiveDate::from_ymd_opt(2025, 12, 26).unwrap(), jan1)
    );
    assert_eq!(
        (ps, pe),
        (
            chrono::NaiveDate::from_ymd_opt(2025, 12, 19).unwrap(),
            chrono::NaiveDate::from_ymd_opt(2025, 12, 25).unwrap()
        )
    );
}

/// 任意区间只数它自己那两天：端点含不含从行为上钉死，`rows` 恒空（这条口子只回答总数）。
#[test]
fn a_between_total_counts_only_its_two_ends() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("between_ends");
    invalidate_years_cache();
    // 固定在年中：元旦时`day(2)`会落到上一年，而夹具只铺了今年这一本库。
    let today = chrono::NaiveDate::from_ymd_opt(2026, 6, 15).expect("date");
    let this = 2026;
    let day = |back: u64| today - Days::new(back);
    seed_daily_keys(
        this,
        &[
            (day(0), 100, 100, &[("A", 100)]),
            (day(1), 10, 10, &[("A", 10)]),
            (day(2), 1, 1, &[("A", 1)]),
        ],
    );

    let [(cs, ce), (ps, pe)] = period_windows(2, today).unwrap();
    assert_eq!((cs, ce), (day(1), day(0)), "本期含今天与昨天");
    assert_eq!((ps, pe), (day(3), day(2)), "上期是再往前同样两天");
    assert_eq!(stats_total_between(cs, ce).total, 110, "两端都算进来");
    assert_eq!(
        stats_total_between(ps, pe).total,
        1,
        "上期只剩 day(2) 那一行"
    );
    let both = stats_total_between(ps, ce);
    assert_eq!(both.total, 111);
    assert!(both.rows.is_empty(), "这一问只交总数，不再扫 key_counts");
    assert!(both.unreadable.is_empty(), "{:?}", both.unreadable);

    // 反区间是空账：不 panic，也不许把两段倒着拼起来。
    let backward = stats_total_between(ce, cs);
    assert_eq!(backward.total, 0);
    assert!(backward.unreadable.is_empty());
}

/// 跨年那一问要把两年的库都读到；其中一年坏掉时必须点名，而不是静默少算那一年。
#[test]
fn a_between_total_crosses_the_year_library_and_names_a_bad_year() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("between_cross_year");
    invalidate_years_cache();
    let a = chrono::NaiveDate::from_ymd_opt(2025, 12, 30).unwrap();
    let b = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
    seed_daily_keys(2025, &[(a, 5, 5, &[("A", 5)])]);
    seed_daily_keys(2026, &[(b, 7, 7, &[("B", 7)])]);
    let got = stats_total_between(a, b);
    assert_eq!(got.total, 12, "跨年两段都要读到");
    assert!(got.unreadable.is_empty(), "{:?}", got.unreadable);

    // 先把只读连接缓存放掉：夹具刚写完，WAL 边车还被那份连接握着，删不掉也刷不进去。
    invalidate_years_cache();
    connection::clear_ro_cache();
    strip_db_sidecars(&paths::year_db_path(2025));
    std::fs::write(paths::year_db_path(2025), b"not a database").unwrap();
    invalidate_years_cache();
    connection::clear_ro_cache();
    let broken = stats_total_between(a, b);
    assert_eq!(
        broken.total, 7,
        "读得动的那一年照给，读不动的当 0 只许是下界"
    );
    assert!(
        broken.unreadable.iter().any(|g| g.contains("2025")),
        "坏掉的那一年必须点名: {:?}",
        broken.unreadable
    );
}
