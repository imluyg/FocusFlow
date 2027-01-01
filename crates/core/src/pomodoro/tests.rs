use super::*;

/// 开始还不满一秒就停：不该留下一条"完成了一个番茄"的记录。
///
/// `build_session` 原先把 0 秒垫成 `(planned - remaining).max(1)`，于是
/// actual_seconds=1 → 落库计数那一步的 `>= 1` 判定通过 → `work_finished` +1，
/// `today_summary` 也把它算成一个番茄：手一抖点了开始又点停止，今天就多一个番茄。
#[test]
fn stopping_before_the_first_tick_records_nothing() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_zero");
    init_db().ok();

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    t.stop();
    t.shutdown();

    assert_eq!(
        today_summary(),
        (0, 0, 0, String::new()),
        "不到一秒的番茄不该被记成今天完成了一个"
    );
    assert!(get_recent_sessions(10).0.is_empty(), "不该落进历史记录");
    assert_eq!(t.get_state_info()["work_finished"], 0, "不该算完成一个番茄");
}

/// 计时线程没起来时，开始工作/休息必须报错，不能把状态改成"计时中"。
///
/// `new()` 原先用 `.map_err(日志).ok()` 吞掉 spawn 失败，实例照样被缓存：
/// 点开始后状态变成 work、倒计时却永远停在 25:00，而 `record_key` 照常累加；
/// 用户停止时 `elapsed` 还是 0，`take_current` 直接丢掉这一段 —— 一场空，且零提示。
#[test]
fn starting_without_a_tick_thread_is_refused_not_faked() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_no_tick");
    init_db().ok();

    let t = PomodoroTimer::without_tick_thread();
    let err = t.start_work().expect_err("没有计时线程必须拒绝开始工作");
    assert!(
        err.contains("计时线程"),
        "错误要说清是计时线程的问题: {err}"
    );
    assert_eq!(t.get_state(), STATE_IDLE, "拒绝之后不许停在 work 状态");
    assert_eq!(
        t.get_state_info()["remaining"],
        0,
        "不许留下一个冻住的倒计时"
    );

    let err = t.start_break().expect_err("没有计时线程必须拒绝开始休息");
    assert!(err.contains("计时线程"));
    assert_eq!(t.get_state(), STATE_IDLE);

    // 反向腿：同一条闸不能把活着的计时器也拒掉（上面的用例都依赖它放行）。
    let live = PomodoroTimer::new();
    live.start_work().expect("线程活着时必须允许开始");
    assert_eq!(live.get_state(), STATE_WORK);
    live.shutdown();
}

/// 插件递进来的批次增量不可信（Lua i64 可以是 `i64::MAX`）：累加要饱和，
/// 不能绕成负数 —— 那个数会落进会话记录并加进「今日键鼠」。
#[test]
fn a_plugin_batch_cannot_wrap_the_key_count_negative() {
    let t = PomodoroTimer {
        state: Arc::new(Mutex::new(TimerState {
            state: STATE_WORK.to_string(),
            ..Default::default()
        })),
        stop: Arc::new(AtomicBool::new(false)),
        tick_alive: Arc::new(AtomicBool::new(false)),
        spawn_lock: Mutex::new(()),
    };
    t.record_key("A", i64::MAX);
    t.record_key("A", 5);
    assert_eq!(
        t.state.lock().unwrap_or_else(|e| e.into_inner()).key_count,
        i64::MAX,
        "饱和相加不许把计数翻到负轴"
    );
}

/// 锁中毒之后计时必须继续按秒推进。
///
/// `tick_once` 原先是全文件唯一写成 `match state.lock() { Err(_) => continue }` 的
/// 取锁处，而 std 的中毒是**永久**的：一次持锁 panic 之后计时线程从此每轮空转 ——
/// 倒计时卡住、永不落库、零日志，其余取锁处照常工作，界面上只剩"番茄钟不动了"。
#[test]
fn tick_advances_after_the_state_lock_is_poisoned() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_poison");
    init_db().ok();

    let state = Mutex::new(TimerState {
        state: STATE_WORK.to_string(),
        planned: 30 * 60,
        remaining: 30 * 60,
        ..Default::default()
    });
    // 夹具：持锁时 panic，把 Mutex 打成中毒（之后每次 lock() 都返回 Err）
    let panicked = std::panic::catch_unwind(|| {
        let _g = state.lock().unwrap();
        panic!("用例制造的中锁 panic");
    });
    assert!(
        panicked.is_err() && state.is_poisoned(),
        "夹具没造出中毒状态，后面的断言就没有意义"
    );

    for _ in 1..=3 {
        tick_once(&state, 1, Local::now());
    }
    let remaining = state.lock().unwrap_or_else(|e| e.into_inner()).remaining;
    assert_eq!(
        remaining,
        30 * 60 - 3,
        "锁中毒后倒计时仍要按秒推进（旧写法会永久停在 1800）"
    );
}

/// 开始工作或从暂停继续后的第一拍，不能把开始前的空闲/暂停时间算进本段。
///
/// 计时线程每拍按“上一拍锚点 → 现在”求差；空闲时锚点虽已跟到当下，
/// 但用户在两拍之间开始/继续时，上一拍锚点仍早于本段真正起点。
/// 若不按 running_since 扣掉这段，开始后不到一秒就停止也会被记成 1 秒并算完成一个番茄。
#[test]
fn starting_or_resuming_does_not_count_the_idle_time_before_it() {
    use chrono::TimeZone as _;
    let base = Local
        .with_ymd_and_hms(2026, 12, 28, 12, 0, 0)
        .single()
        .expect("固定测试时刻");

    // 上一拍是空闲拍（t=0.00），用户在 t=0.95 点开始，下一拍 t=1.00 才到。
    let started = base + chrono::Duration::milliseconds(950);
    let now = base + chrono::Duration::milliseconds(1000);
    let (delta, anchor) = tick_step(base, Some(started), now);
    assert_eq!(delta, 0, "开始后只过了 50ms，这一拍不能计成 1 秒");

    // 再等一整秒，才应开始按实际经过的整秒计。
    let later = now + chrono::Duration::milliseconds(1000);
    let (delta_next, _) = tick_step(anchor, Some(started), later);
    assert_eq!(delta_next, 1, "从起点 0.95 到 2.00 已过一整秒");

    // 暂停后继续同理：10.00 的暂停拍，10.90 继续，11.00 的这一拍应为 0。
    let resumed = base + chrono::Duration::seconds(10) + chrono::Duration::milliseconds(900);
    let pause_tick = base + chrono::Duration::seconds(10);
    let next_after_resume = base + chrono::Duration::seconds(11);
    let (delta, _) = tick_step(pause_tick, Some(resumed), next_after_resume);
    assert_eq!(delta, 0, "暂停期间的时间不能补进恢复后的第一拍");

    // 同拍内停止再重新开始：以重新开始的时刻为准，停着的空白段不能算。
    let restart = base + chrono::Duration::seconds(20) + chrono::Duration::milliseconds(850);
    let tick_before = base + chrono::Duration::seconds(20);
    let next_tick = base + chrono::Duration::seconds(21);
    let (delta, _) = tick_step(tick_before, Some(restart), next_tick);
    assert_eq!(delta, 0, "重新开始前的空白段不能算进本段");
}

/// 落库失败的那一段不算「今日完成」。
///
/// 原来 `take_current` 在锁内先 `work_finished += 1`，再由调用方写库，写库失败只留
/// 一句 `tracing::error!`：内存计数与库里的行数从此永久分叉 —— 卡片上 4 个、库里
/// 3 行，重启后按库行数读数就无声缩水。现在两边同轨：库里有这一行才算一个。
#[test]
fn save_failure_does_not_credit_a_pomodoro() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_savefail");
    init_db().ok();
    // 把会话表打掉：open_local 仍建得起库，INSERT 必失败 —— 这就是"写库失败"的形状
    {
        let conn = open_local().unwrap();
        conn.execute("DROP TABLE pomodoro_sessions", []).unwrap();
    }

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    // 真的推进 5 秒：零秒会话在 take_current 里就被拦掉，绕不开要验的这条路径
    tick_once(&t.state, 5, Local::now());
    t.stop();
    t.shutdown();

    assert_eq!(
        t.get_state_info()["work_finished"],
        0,
        "没落进库的一段不该算完成一个番茄"
    );
}

/// 反面对照：保证上一条不是"根本没走到落库"造成的假红 —— 表在、落库成功时，
/// 同一条路径必须正好计出一个番茄、库里正好一行。
#[test]
fn saved_session_credits_one_pomodoro() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_saveok");
    init_db().ok();

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    tick_once(&t.state, 5, Local::now());
    t.stop();
    t.shutdown();

    assert_eq!(
        t.get_state_info()["work_finished"],
        1,
        "落库成功要计一个番茄"
    );
    assert_eq!(get_recent_sessions(10).0.len(), 1, "库里要留下那一行");
}

/// 读会话必须按**列名**问，不能拿 `SELECT *` 的下标去猜。
///
/// 两条查询原先都写 `SELECT *` 再 `row.get(0..7)`：下标对的是**建表时的列序**，
/// 而这个库可能是 Python 时代那张（那一版把 key_count 放在 actual_seconds 之前完全
/// 说得通）。列序一不同，"计划时长/实际时长/按键数"三个数就整体错位 —— 面板照样
/// 出数字，只是每个都是别的字段；如果那张表少一列，则是每一行都转换失败，
/// `flatten()` 把它们全丢掉，看上去"今天没做过番茄"。
#[test]
fn sessions_are_read_by_name_not_by_column_position() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_legacy_order");
    let today = Local::now().format("%Y-%m-%d").to_string();
    {
        let conn = open_local().unwrap();
        // 旧形态：列名一样、顺序不同（key_count 夹在 planned 之前）
        conn.execute_batch(
            "CREATE TABLE pomodoro_sessions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                type TEXT NOT NULL,
                start_time TEXT NOT NULL,
                end_time TEXT NOT NULL,
                key_count INTEGER NOT NULL DEFAULT 0,
                planned_seconds INTEGER NOT NULL,
                actual_seconds INTEGER NOT NULL,
                created_at TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pomodoro_sessions
             (type, start_time, end_time, key_count, planned_seconds, actual_seconds, created_at)
             VALUES ('work', ?1, ?2, 42, 1500, 900, ?2)",
            rusqlite::params![format!("{today} 09:00:00"), format!("{today} 09:25:00")],
        )
        .unwrap();
    }

    for (got, gap) in [get_sessions_by_date(&today, 100), get_recent_sessions(10)] {
        assert!(gap.is_empty(), "两条读路都该答得上来，实得: {gap}");
        let s = got
            .first()
            .expect("旧形态那张表的行必须读得出来，不能变成「今天没做过番茄」");
        let mut wrong: Vec<String> = Vec::new();
        if s.rtype != "work" {
            wrong.push(format!("type 读成 {:?}", s.rtype));
        }
        if s.planned_seconds != 1500 {
            wrong.push(format!("planned_seconds 读成 {}", s.planned_seconds));
        }
        if s.actual_seconds != 900 {
            wrong.push(format!("actual_seconds 读成 {}", s.actual_seconds));
        }
        if s.key_count != 42 {
            wrong.push(format!("key_count 读成 {}", s.key_count));
        }
        assert!(wrong.is_empty(), "按位置猜列，实得: {}", wrong.join("、"));
    }

    // 今日汇总吃的是同一条读路：错位的三个数会直接变成卡片上的键数与时长
    let (count, keys, secs, sum_gap) = today_summary();
    assert!(
        sum_gap.is_empty(),
        "读得出来的日子不该带「没读全」那句：{sum_gap}"
    );
    assert!(
        count == 1 && keys == 42 && secs == 900,
        "今日汇总要按字段本来的意思算，实得 count={count} keys={keys} secs={secs}"
    );
}

/// 接线守卫：两条读路都得走那份列清单，且不许再把行"折叠"掉。
///
/// 上面那条用例钉的是读出来的值；它盯不到有人把 SQL 改回 `SELECT *`（只要列序
/// 恰好对上，用例照样绿），也盯不到"少一行没人说"（少的那一行本来就是被 `flatten()`
/// 静默吞掉的形状）。所以这两半各钉一条字面判据。
#[test]
fn the_session_reads_name_their_columns_and_count_their_losses() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let prod = src[..cut]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut wrong: Vec<String> = Vec::new();
    if prod.contains("SELECT * FROM pomodoro_sessions") {
        wrong.push("又有查询用 SELECT * 猜列的位置".to_string());
    }
    let n = prod.matches("SELECT {SESSION_COLS}").count();
    if n != 2 {
        wrong.push(format!("两条读路必须都用那份列清单，实得 {n} 处"));
    }
    if prod.contains("rows.flatten()") {
        wrong.push("行又被 flatten() 静默吞掉了（少几行没人知道）".to_string());
    }
    for (needle, what) in [
        (
            "report_dropped(date_str, dropped, why.as_deref())",
            "按日期那条读路",
        ),
        (
            "report_dropped(\"最近\", dropped, why.as_deref())",
            "最近会话那条读路",
        ),
    ] {
        if !prod.contains(needle) {
            wrong.push(format!(
                "{what}没把「少读了几行」说出来（needle 对不上＝被改写了）"
            ));
        }
    }
    assert!(wrong.is_empty(), "读路守卫红:\n{}", wrong.join("\n"));
}

/// 一天最后一秒里开始的会话必须查得到。
///
/// 上界原先写成 `start_time < '<date> 23:59:59'`，把 23:59:59 这一秒整个排除在外。
#[test]
fn last_second_of_the_day_is_included() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_edge");
    init_db().ok();
    let today = Local::now().format("%Y-%m-%d").to_string();
    save_session(&Session {
        id: 0,
        rtype: "work".into(),
        start_time: format!("{today} 23:59:59"),
        end_time: format!("{today} 23:59:59"),
        planned_seconds: 1500,
        actual_seconds: 1,
        key_count: 3,
        created_at: format!("{today} 23:59:59"),
    })
    .unwrap();

    let (got, gap) = get_sessions_by_date(&today, 100);
    assert!(gap.is_empty(), "这一天读得出来，实得: {gap}");
    assert_eq!(got.len(), 1, "23:59:59 开始的会话被查询边界吃掉了");
}

/// 库读不动时交回的是"没读到"，不是干干净净的一串 0。
///
/// 病状：`get_recent_sessions` / `get_sessions_by_date` / `today_summary` 三种失败
/// （库被别的进程握着、表读不出来、若干行读不动）从前一律只回空值 ⇒ 面板照那两个 0 念
/// 「今日完成 0 个 / 今日键鼠 0」和一张空的「历史记录（最近 20 条）」，与真的一天没做过
/// 长得一模一样，而用户会照着它决定要不要重来一段。日志那句"打不开"要开着
/// `[gui] trace_log` 才看得见（默认关）。
///
/// 夹具是本仓那一族的常用造法：把库的位置换成**同名目录** ⇒ `Connection::open` 必然失败。
/// 四条腿：库好时原因必须是空串（写成"总在"就红）；换成目录后交回的原因要点名"打不开"；
/// 三个数照旧是 0（这一条不改，改的是"只有 0 没有话"）；且不许凭空造出读出来的行。
#[test]
fn an_unreadable_pomodoro_db_is_reported_instead_of_becoming_zero() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("pomo_unreadable");
    init_db().expect("番茄钟库该能建起来");
    let path = db_path();

    let (_, gap) = get_recent_sessions(10);
    assert!(gap.is_empty(), "库好好的时候不该有「没读全」那句：{gap}");
    let (_, _, _, sum_gap) = today_summary();
    assert!(sum_gap.is_empty(), "同上，今日汇总那一问: {sum_gap}");

    // 先放掉本线程池里那份句柄：Windows 上句柄还握着的时候，删除与同名占位都会失败
    crate::db::connection::clear_aux_cache();
    std::fs::remove_file(&path).expect("先撤掉真库");
    std::fs::create_dir_all(&path).expect("在同一位置摆一个目录");

    let (rows, gap) = get_recent_sessions(10);
    assert!(rows.is_empty(), "读不出来时不许凭空造出行: {rows:?}");
    assert!(
        gap.contains("打不开") && !gap.contains("没做过"),
        "要说清是读不出来，而不是替用户下结论：{gap}"
    );

    let (count, keys, secs, sum_gap) = today_summary();
    assert_eq!(
        (count, keys, secs),
        (0, 0, 0),
        "三个数照旧（这一笔改的是「只有数、没有话」）"
    );
    assert!(
        sum_gap.contains("打不开"),
        "今日汇总必须同时交出「为什么没读到」，否则屏上那两个 0 就是假话: {sum_gap}"
    );

    std::fs::remove_dir_all(&path).expect("清掉夹具目录");
    // 撤掉障碍后要重新建一次库：上一次 `init_db` 建的那份文件已经连着目录一起被删了，
    // 只剩一个空路径。此时"没有这张表"是真·没数据，而我们的读路会照实说"表读不出来"——
    // 那句在这个前提下是对的（`ensure_pomodoro_db` 的闩落下过就不再来一次），
    // 所以这一腿要先把它建回来，再验"话说回去了"。
    init_db().expect("障碍清掉后该能重新建库");
    let (rows, gap) = get_recent_sessions(10);
    assert!(gap.is_empty(), "障碍清掉后同一问要立刻恢复说得出来: {gap}");
    assert!(rows.is_empty(), "障碍清掉后表本来是空的（不是读不出来）");
}

/// 今日汇总不是「最近 1000 条里数一数」：当天超过 1000 段时必须全算。
///
/// `today_summary` 走的是带 `LIMIT 1000` 的列表查询：工作+休息一共超过 1000 段后，
/// 较早的当天会话被截掉，而第四个返回值（缺读原因）只报「行读不出来」，截断不报 ——
/// 面板于是把偏小的完成数/键鼠数当成确定答案。
#[test]
fn today_summary_counts_more_than_a_thousand_sessions() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_many");
    init_db().ok();
    let today = Local::now().format("%Y-%m-%d").to_string();
    let n: i64 = 1005;
    for i in 0..n {
        let stamp = format!("{today} 09:00:{:02}", i % 60);
        save_session(&Session {
            id: 0,
            rtype: "work".into(),
            start_time: stamp.clone(),
            end_time: stamp.clone(),
            planned_seconds: 1500,
            actual_seconds: 2,
            key_count: 1,
            created_at: stamp,
        })
        .unwrap();
    }
    let (count, keys, secs, gap) = today_summary();
    assert!(gap.is_empty(), "读得全时不该有缺读原因: {gap}");
    assert_eq!(
        (count, keys, secs),
        (n, n, n * 2),
        "当天超过 1000 段时汇总被截断，而且没有任何一句提示"
    );
}

/// 退出路径必须把**进行中的一段**落库。
///
/// 旧版这条链是 `PluginManager::drop` → `unload_plugin` → 番茄钟插件 `cleanup()`
/// （`pomodoro_stop` + `pomodoro_shutdown`）；P5 拆掉插件运行时之后，全仓没有任何生产代码
/// 调 `pomodoro::runtime::shutdown()` —— 而进行中的段落只在 `stop()`、阶段完成、
/// `shutdown()` 三处落库，于是正常退出/重启把已计时的时间与键鼠数一起丢掉（屏上、日志里
/// 都没有痕迹）。这里钉的是 `runtime::shutdown()` 这个出口本身：退出路径调的就是它。
#[test]
fn quitting_persists_an_in_progress_pomodoro_session() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_exit_save");
    runtime::reset_for_test();
    init_db().expect("番茄钟库该能建起来");

    let t = runtime::timer();
    t.start_work().expect("计时线程应可用");
    // 真的推进 42 秒：零秒会话在 take_current 里就被拦掉，绕不开要验的这条路径。
    tick_once(&t.state, 42, Local::now());
    runtime::shutdown();

    let (rows, gap) = get_recent_sessions(10);
    assert!(gap.is_empty(), "读历史不该有缺口：{gap}");
    assert_eq!(rows.len(), 1, "退出时这一段必须留在库里: {rows:?}");
    assert_eq!(rows[0].rtype, STATE_WORK);
    assert_eq!(rows[0].actual_seconds, 42, "已计时的时间要一起落库");
    runtime::reset_for_test();
}

/// 番茄钟表没有非负约束：手改、坏导入或旧备份留下的负时长/负键数行，
/// 读出来不许在历史表里显示成「-5s / -7 键鼠」，也不许把同一天的合计抵小；
/// 零秒工作行（`take_current` 明确不落库）同样不能被数成一个完成的番茄 ——
/// 但这一行里已经记下的键数照实计入「今日键鼠」。
#[test]
fn dirty_pomodoro_rows_are_clamped_and_zero_second_work_is_not_a_finished_session() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_dirty_rows");
    init_db().expect("番茄钟库该能建起来");
    let today = Local::now().format("%Y-%m-%d").to_string();
    {
        let conn = open_local().unwrap();
        for (hour, rtype, actual, keys) in [
            ("09", "work", 900i64, 42i64),
            ("10", "work", 0, 7),
            ("11", "work", -500, -7),
            ("12", "break", 300, 500),
        ] {
            let stamp = format!("{today} {hour}:00:00");
            conn.execute(
                "INSERT INTO pomodoro_sessions
                 (type, start_time, end_time, planned_seconds, actual_seconds, key_count, created_at)
                 VALUES (?1, ?2, ?2, 1500, ?3, ?4, ?2)",
                rusqlite::params![rtype, stamp, actual, keys],
            )
            .unwrap();
        }
    }

    let (rows, gap) = get_recent_sessions(10);
    assert!(gap.is_empty(), "行都读得动时不该有缺读原因: {gap}");
    let dirty = rows
        .iter()
        .find(|s| s.start_time.contains(" 11:00:00"))
        .expect("负时长/负键数那一行应钳成 0 后仍可读");
    assert_eq!(
        (dirty.actual_seconds, dirty.key_count),
        (0, 0),
        "负时长/负键数读出来必须钳成 0，不能原样上屏或进合计"
    );

    let (count, keys, secs, gap) = today_summary();
    assert!(gap.is_empty(), "读得全时不该有缺读原因: {gap}");
    assert_eq!(
        (count, keys, secs),
        (1, 49, 900),
        "只有 900 秒那一段算完成；负行不许抵小键数/时长，零秒行不算一个番茄"
    );
}

/// 极大值行不能让「今日键鼠 / 今日时长」的相加在 debug 下 panic、release 下绕成负数。
#[test]
fn pomodoro_summary_saturates_instead_of_overflowing() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_sum_saturate");
    init_db().expect("番茄钟库该能建起来");
    let today = Local::now().format("%Y-%m-%d").to_string();
    {
        let conn = open_local().unwrap();
        for (hour, actual, keys) in [
            ("09", i64::MAX, 1i64),
            ("10", 900i64, 42i64),
            ("11", 900i64, i64::MAX),
        ] {
            let stamp = format!("{today} {hour}:00:00");
            conn.execute(
                "INSERT INTO pomodoro_sessions
                 (type, start_time, end_time, planned_seconds, actual_seconds, key_count, created_at)
                 VALUES ('work', ?1, ?1, 1500, ?2, ?3, ?1)",
                rusqlite::params![stamp, actual, keys],
            )
            .unwrap();
        }
    }

    let (count, keys, secs, gap) = today_summary();
    assert!(gap.is_empty(), "读得全时不该有缺读原因: {gap}");
    assert_eq!(count, 3, "三段都是实际时长 > 0 的工作段");
    assert_eq!(keys, i64::MAX, "键数合计要饱和在 i64::MAX，不许绕成负数");
    assert_eq!(secs, i64::MAX, "时长合计要饱和在 i64::MAX，不许绕成负数");
}
