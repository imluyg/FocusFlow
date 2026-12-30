use super::*;
use std::time::{Duration, Instant};

/// 库被占住时，`stop()` 等 SQLite 没错，但不该把 `state` 锁一起拖着等。
///
/// `record_key()` 每个按键都要抢这把锁（rdev 钩子线程同步调用），而原先
/// start_work / start_break / stop / shutdown 四条路径在锁里做 I/O，
/// `open_local()` 的 busy_timeout 是 15 秒：库一被占住（WAL checkpoint、备份、
/// 杀软握着 -wal），整个界面跟着卡住，Windows 过了 LowLevelHooksTimeout 还会
/// 干脆不再回调钩子 —— 表现是"统计悄悄不涨了"。`tick_loop` 早就改成出锁再写了，
/// 这四条是漏下的那几条。
#[test]
fn stop_does_not_hold_the_state_lock_while_the_db_is_busy() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("pomo_busy_lock");
    init_db().expect("建库失败");
    let timer = PomodoroTimer::new();
    timer.start_work().expect("计时线程应可用");
    // 计时要真的走过一秒，stop() 才有东西要落库（零秒段刻意不写）
    std::thread::sleep(Duration::from_millis(1200));

    // 另一个连接占住写锁：WAL 下一个 IMMEDIATE 事务就足以挡住 INSERT
    let hold = open_local().expect("占位连接失败");
    hold.execute_batch("BEGIN IMMEDIATE").expect("占锁失败");

    let t = Arc::clone(&timer);
    let stopper = std::thread::spawn(move || t.stop());
    std::thread::sleep(Duration::from_millis(80));
    let mut lock_free = false;
    for _ in 0..25 {
        if timer.state.try_lock().is_ok() {
            lock_free = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    // 放掉写锁，让 stop() 里那次写落完
    let _ = hold.execute_batch("ROLLBACK");
    drop(hold);
    let waited = Instant::now();
    stopper.join().expect("stop 线程 panicked");
    timer.shutdown();
    assert!(
        lock_free,
        "库被占住期间 state 锁必须已经放开（等到 {:?} 才脱身）",
        waited.elapsed()
    );
    // 反向腿：这一段确实落了库，否则上面的"不卡"只是因为什么都没写
    assert_eq!(get_recent_sessions(10).0.len(), 1);
}

/// `[pomodoro]` 三键必须真的落到计时器上。
///
/// 以前是摆设：`config.rs` 把 `work_minutes/break_minutes/auto_break` 写进每个人的
/// config.ini，计时器却只用 `TimerState::default()`，而 `set_durations` /
/// `set_auto_break` 全仓零调用方 —— 改成 45 分钟仍然倒数 25:00。
#[test]
fn config_durations_reach_the_timer() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("pomodoro_cfg");
    let path = dir.path().join("config.ini");
    std::fs::write(
        &path,
        "[pomodoro]\nwork_minutes = 45\nbreak_minutes = 10\nauto_break = false\n",
    )
    .unwrap();
    let cfg = crate::config::FocusFlowConfig::load(&path).unwrap();
    let t = PomodoroTimer::new();
    t.apply_config(&cfg);
    let s = t.get_state_info();
    assert_eq!(s["work_minutes"], 45, "手改的工作时长必须生效");
    assert_eq!(s["break_minutes"], 10);
    assert_eq!(s["auto_break"], 0, "自动休息必须能关掉");

    // 越界要夹住：config.ini 是手改的，多写一位数不该变成 1666 小时的倒计时
    std::fs::write(&path, "[pomodoro]\nwork_minutes = 99999\n").unwrap();
    let cfg2 = crate::config::FocusFlowConfig::load(&path).unwrap();
    t.apply_config(&cfg2);
    assert_eq!(t.get_state_info()["work_minutes"], 180, "越界必须被夹住");

    // 反向腿：键没了要回到默认，而不是停在上一次的值
    std::fs::write(&path, "[pomodoro]\n").unwrap();
    let cfg3 = crate::config::FocusFlowConfig::load(&path).unwrap();
    t.apply_config(&cfg3);
    assert_eq!(t.get_state_info()["work_minutes"], 25);
}

/// `pomodoro_set_durations`（宿主 API，程序这条路）必须和配置那条路一样夹住。
///
/// 以前只有 `.max(1)`：一个天文数字进来后 `work_minutes * 60` 在 release
/// （不开 overflow-checks）里绕成负的/荒唐的 `planned`，倒计时就成了
/// "26358279…"或一秒"完成"，而且 stop 后每次 start_work 都重演。
#[test]
fn set_durations_clamps_like_apply_config() {
    let _lock = crate::paths::test_app_dir_lock();
    // start_work 会碰番茄钟自己的库，必须隔离到临时目录
    let _dir = crate::paths::test_app_dir("pomodoro_clamp");
    let t = PomodoroTimer::new();
    t.set_durations(i64::from(i32::MAX) * 1_000, 5);
    let s = t.get_state_info();
    assert_eq!(s["work_minutes"], 180, "程序入口也要夹 1..=180");
    t.start_work().expect("计时线程应可用");
    let s = t.get_state_info();
    assert_eq!(s["planned"], 180 * 60, "planned 不能绕成负数或荒唐值");
    assert!(s["remaining"] > 0, "倒计时不该一上来就是 0 或负数");

    // 反向腿：0 与负数也不能把计时器变成"立刻完成"
    t.set_durations(0, -30);
    let s = t.get_state_info();
    assert_eq!(s["work_minutes"], 1);
    assert_eq!(s["break_minutes"], 1);
}

/// 计时必须按**墙钟**推进，不是"每轮 tick 减一秒"。
///
/// 老实现合上盖睡 30 分钟回来，还要从"剩 20 分钟"再倒数 20 分钟，
/// 而落库的 end_time 用的是真实时刻 —— 同一行记录自相矛盾。
#[test]
fn tick_advances_by_wall_clock_not_by_iterations() {
    use chrono::TimeZone;
    let a = Local
        .with_ymd_and_hms(2026, 9, 23, 10, 0, 0)
        .single()
        .expect("合法本地时刻");
    let b = Local
        .with_ymd_and_hms(2026, 9, 23, 10, 30, 0)
        .single()
        .expect("合法本地时刻");
    assert_eq!(tick_delta_seconds(&a, &b), 1800, "睡 30 分钟要一次补齐");
    assert_eq!(tick_delta_seconds(&b, &a), 0, "时钟往回拨不能把进度吐回去");
    assert_eq!(tick_delta_seconds(&a, &a), 0);
}

/// 每轮 `sleep` 多出来的零头不能永久丢掉：25 分钟会被走成 25 分十几秒，
/// 而落库的 `actual_seconds` 仍按整秒写着 1500。
#[test]
fn the_tick_anchor_carries_the_sub_second_remainder() {
    use chrono::{Duration as ChronoDuration, TimeZone};
    let start = Local
        .with_ymd_and_hms(2026, 9, 23, 10, 0, 0)
        .single()
        .expect("合法本地时刻");
    // 每轮实际睡 1.2 秒：按旧写法每轮只计入 1 秒，5 轮会少算 1 秒。
    let mut anchor = start;
    let mut counted = 0;
    for step in 1..=5 {
        let now = start + ChronoDuration::milliseconds(1200 * step);
        let delta = tick_delta_seconds(&anchor, &now);
        counted += delta;
        anchor = next_tick_anchor(anchor, now, delta, true);
    }
    assert_eq!(counted, 6, "1.2 秒 × 5 轮的实际过去时间里应有 6 秒被计入");
    assert_eq!(
        anchor,
        start + ChronoDuration::seconds(6),
        "锚点只前进已计入的整秒，零头留给下一轮"
    );

    // 反向腿：空闲/暂停时锚点必须跟到当下，否则 resume 后第一轮会把暂停时间补计进来。
    let later = start + ChronoDuration::minutes(10);
    assert_eq!(next_tick_anchor(start, later, 600, false), later);
}

/// 墙钟被往回拨后，锚点不能留在未来：否则之后每轮 `delta` 都是 0，倒计时会冻结到
/// 墙钟重新追回回拨前的时刻（30 分钟的回拨 = 冻 30 分钟）。回拨掉的那一截不补，
/// 但必须从拨回后的当下继续走。
#[test]
fn a_backward_clock_jump_reanchors_instead_of_freezing_the_timer() {
    use chrono::{Duration as ChronoDuration, TimeZone};
    let before = Local
        .with_ymd_and_hms(2026, 9, 23, 10, 0, 0)
        .single()
        .expect("合法本地时刻");
    let rolled = before - ChronoDuration::minutes(30);
    let delta = tick_delta_seconds(&before, &rolled);
    assert_eq!(delta, 0, "回拨不把已走的进度吐回去");

    let anchor = next_tick_anchor(before, rolled, delta, true);
    assert_eq!(anchor, rolled, "锚点必须跟到回拨后的当下，不能留在未来");

    let next = rolled + ChronoDuration::seconds(1);
    assert_eq!(
        tick_delta_seconds(&anchor, &next),
        1,
        "回拨后的下一轮就要恢复计数，不能等墙钟走回 10:00"
    );
}

/// 回拨后的第一拍会把锚点重设到当下，但状态里的 `running_since` 还留在未来；
/// 后续 `tick_step` 不能每拍都取未来的 running_since 作 base，否则返回 0 秒要等墙钟
/// 追回旧起点才恢复 —— 倒计时等于冻结。
#[test]
fn backward_clock_jump_does_not_leave_running_since_freezing_future_ticks() {
    use chrono::{Duration as ChronoDuration, TimeZone};
    let started = Local
        .with_ymd_and_hms(2026, 9, 23, 10, 0, 0)
        .single()
        .expect("合法本地时刻");
    let rolled = started - ChronoDuration::minutes(30);

    // 回拨瞬间的那一拍：不计时，锚点跟到回拨后的当下（与已有用例一致）。
    let (delta, anchor) = tick_step(started, Some(started), rolled);
    assert_eq!(delta, 0, "回拨不把已走的进度吐回去");
    assert_eq!(anchor, rolled, "锚点跟到回拨后的当下");

    // 下一拍 running_since 仍是回拨前的未来时刻；锚点已回到过去，必须恢复整数。
    let next = rolled + ChronoDuration::seconds(1);
    let (delta, anchor) = tick_step(anchor, Some(started), next);
    assert_eq!(
        delta, 1,
        "回拨后的下一拍就要恢复计时，不能被仍然在未来的 running_since 压成 0"
    );
    assert_eq!(anchor, next, "恢复后锚点按已计入的整秒前进");

    // 即使仍处于 running_since 的“未来”区间，后续每一拍也要继续计时。
    let later = next + ChronoDuration::seconds(2);
    let (delta, anchor) = tick_step(anchor, Some(started), later);
    assert_eq!(delta, 2, "墙钟回拨后的时间仍要一秒一秒计入");
    assert_eq!(anchor, later);

    // 审计给出的直接形态：锚点在回拨后的 09:50，起点仍是回拨前的 10:00，
    // 09:50:01 这一拍应计入 1 秒。
    let old_anchor = Local
        .with_ymd_and_hms(2026, 9, 23, 9, 50, 0)
        .single()
        .expect("合法本地时刻");
    let (delta, _) = tick_step(
        old_anchor,
        Some(started),
        old_anchor + ChronoDuration::seconds(1),
    );
    assert_eq!(delta, 1);
}

/// 墙钟**向前**凭空跳，不能给本段造出没走过的时间。
///
/// 上面那条钉住了回拨方向，正方向只考虑了"合盖睡过去"这一种，可同一个 delta 也
/// 来自 NTP 校正、手工改时间、休眠后 RTC 对齐。不夹回本段剩余值，`build_session`
/// 会无条件把 `elapsed` 写进落库行（4800 秒的"25 分钟番茄"），`work_finished`
/// 跟着 +1，今日专注时长一起虚高，而且那行已经落库、事后无法修正。
#[test]
fn forward_clock_jump_cannot_inflate_a_stage_beyond_its_remaining() {
    // 正常一秒 tick：本段内怎么推进都不夹
    assert_eq!(advance_stage_seconds(900, 600, 1), (899, 601));
    // 合盖 30 分钟睡过整段：补齐到本段结束为止（1500 秒的番茄就是 1500）
    assert_eq!(advance_stage_seconds(900, 600, 1800), (0, 1500));
    assert_eq!(advance_stage_seconds(900, 600, 900), (0, 1500), "恰好走完");
    // 已经走完的段一步都不能再推进（remaining=0 时 elapsed 不再动）
    assert_eq!(advance_stage_seconds(0, 1500, 1800), (0, 1500));
    // 兜住符号：负 delta 不该把进度吐回去、也不该让 elapsed 倒退
    assert_eq!(advance_stage_seconds(900, 600, -5), (900, 600));
    // 计划外的畸形 remaining（历史状态里可能是负数）不能推进度
    assert_eq!(advance_stage_seconds(-30, 1500, 5), (-30, 1500));
}

/// 「停止」交出的结局要能撑起面板那句话：空闲时什么都没有落库。
/// 面板原先无条件说「这一段按完成落库，会算进今日完成」，开着面板直接点停止
/// 就是当着用户的面说一句没发生过的账。
#[test]
fn stopping_an_idle_timer_records_nothing() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_stop_idle");
    init_db().ok();

    let t = PomodoroTimer::new();
    assert_eq!(t.stop(), Stopped::Nothing, "没在计时时按停止不该有落库的段");
    t.shutdown();
}

/// 正向对照：真落了库的一段工作必须交出类型与秒数 —— 只有这种结局下
/// 「按完成落库、算进今日完成」那句才成立。
#[test]
fn a_landed_work_session_is_reported_as_work() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_stop_work");
    init_db().ok();

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    tick_once(&t.state, 5, Local::now());
    let out = t.stop();
    t.shutdown();

    assert!(
        matches!(out, Stopped::Recorded { ref rtype, seconds }
                 if rtype == STATE_WORK && seconds >= 1),
        "落了库的一段工作要交出类型与秒数，实际 {out:?}"
    );
    assert_eq!(
        today_summary().0,
        1,
        "夹具前提：这一段确实落进了库（面板那句「算进今日完成」才有依据）"
    );
}

/// 写库没成时不许说「按完成落库」：夹具把番茄库的路径做成同名目录
/// （本仓既有的"这截写不进去"形状）。
#[test]
fn an_unwritable_session_is_reported_as_save_failed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_stop_fail");
    init_db().ok();
    crate::db::connection::clear_aux_cache();
    std::fs::remove_file(db_path()).ok();
    std::fs::create_dir_all(db_path()).expect("夹具：把番茄库路径做成目录");

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    tick_once(&t.state, 5, Local::now());
    let out = t.stop();
    t.shutdown();

    assert!(
        matches!(out, Stopped::SaveFailed { ref rtype, .. } if rtype == STATE_WORK),
        "写不进去要报成「没落成」，实际 {out:?}"
    );
    assert_eq!(today_summary().0, 0, "没落库就不该计入今日完成");
}

#[test]
fn a_failed_stopped_session_is_retried_on_the_next_stop() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_retry_stopped");
    init_db().ok();
    crate::db::connection::clear_aux_cache();
    std::fs::remove_file(db_path()).ok();
    std::fs::create_dir_all(db_path()).unwrap();

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    tick_once(&t.state, 5, Local::now());
    assert!(matches!(t.stop(), Stopped::SaveFailed { .. }));
    assert_eq!(t.state.lock().unwrap().pending_sessions.len(), 1);

    // 库还打不开时再按一次停止：仍然失败，但要如实交出「重试仍失败」，不能假装没有这回事。
    let retry_failed = t.stop();
    assert_eq!(
        retry_failed,
        Stopped::Retried {
            saved: 0,
            saved_work: 0,
            saved_seconds: 0,
            failed: 1
        },
        "空闲停止重试仍失败时要交出失败计数"
    );
    assert_eq!(t.state.lock().unwrap().pending_sessions.len(), 1);
    assert_eq!(
        crate::panels::pomodoro::stop_hint(false, &retry_failed),
        "已停止：此前没落库的 1 段这次仍然没能写进库（库被占用或打不开），没有算作完成"
    );

    crate::db::connection::clear_aux_cache();
    std::fs::remove_dir_all(db_path()).unwrap();
    init_db().unwrap();
    let recovered = t.stop();
    assert_eq!(
        recovered,
        Stopped::Retried {
            saved: 1,
            saved_work: 1,
            saved_seconds: 5,
            failed: 0
        },
        "空闲停止也要重试旧会话，并把补存了几段交出去"
    );
    assert_eq!(today_summary().0, 1, "恢复后此前那段必须恰好落库一次");
    assert_eq!(t.last_save_error(), "");
    assert!(t.state.lock().unwrap().pending_sessions.is_empty());
    let hint = crate::panels::pomodoro::stop_hint(false, &recovered);
    assert!(
        hint.contains("补存进库") && hint.contains("计入「今日完成」"),
        "补存成功后不能再说「没有落库」: {hint}"
    );

    assert_eq!(t.stop(), Stopped::Nothing);
    assert_eq!(today_summary().0, 1, "重试队列清空后不能重复落库");
    t.shutdown();
}

#[test]
fn keys_are_counted_before_the_writer_flushes_or_the_plugin_pumps() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_key_tail");
    init_db().unwrap();
    let timer = PomodoroTimer::new();
    crate::pomodoro::runtime::set_for_test(timer.clone());
    timer.start_work().expect("计时线程应可用");
    tick_once(&timer.state, 5, Local::now());

    let writer = crate::db::DbWriter::start(std::time::Duration::from_secs(3600)).unwrap();
    for _ in 0..3 {
        writer.record("A", Local::now().timestamp());
    }
    assert!(writer.has_pending(), "夹具前提：按键还没落库");
    assert!(matches!(timer.stop(), Stopped::Recorded { .. }));
    let sessions = get_recent_sessions(10).0;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].key_count, 3, "停钟前尾批必须已计入当前阶段");

    writer.stop_and_wait();
    timer.shutdown();
    crate::pomodoro::runtime::reset_for_test();
}

#[test]
fn keys_after_auto_break_do_not_move_back_into_the_finished_work_session() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_key_phase");
    init_db().unwrap();
    let timer = PomodoroTimer::new();
    crate::pomodoro::runtime::set_for_test(timer.clone());
    timer.start_work().expect("计时线程应可用");
    tick_once(&timer.state, 5, Local::now());
    let writer = crate::db::DbWriter::start(std::time::Duration::from_secs(3600)).unwrap();
    writer.record("A", Local::now().timestamp());
    writer.record("B", Local::now().timestamp());
    if let Some(session) = tick_once(&timer.state, 1500, Local::now()) {
        persist_session(&timer.state, &session);
    }
    writer.record("C", Local::now().timestamp());
    tick_once(&timer.state, 5, Local::now());
    assert!(matches!(timer.stop(), Stopped::Recorded { .. }));

    let sessions = get_recent_sessions(10).0;
    let work = sessions.iter().find(|s| s.rtype == STATE_WORK).unwrap();
    let rest = sessions.iter().find(|s| s.rtype == STATE_BREAK).unwrap();
    assert_eq!(work.key_count, 2);
    assert_eq!(rest.key_count, 0, "休息阶段按键不能记回已完成的工作段");
    writer.stop_and_wait();
    timer.shutdown();
    crate::pomodoro::runtime::reset_for_test();
}

/// 落库失败要留下原因给面板，并且下一次成功落库后清掉这条旧账。
#[test]
fn a_failed_save_is_remembered_until_the_next_success() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("pomo_save_error");
    init_db().ok();
    crate::db::connection::clear_aux_cache();
    std::fs::remove_file(db_path()).ok();
    std::fs::create_dir_all(db_path()).expect("夹具：把番茄库路径做成目录");

    let t = PomodoroTimer::new();
    t.start_work().expect("计时线程应可用");
    tick_once(&t.state, 5, Local::now());
    let out = t.stop();
    t.shutdown();
    assert!(
        matches!(out, Stopped::SaveFailed { .. }),
        "前提：这一段写不进去，实际 {out:?}"
    );
    assert!(
        !t.last_save_error().is_empty(),
        "写库失败必须留下原因，否则面板无从说明这段为什么没进历史"
    );

    // 把库位换回来，再落一段：成功后这条旧账要清掉。
    crate::db::connection::clear_aux_cache();
    std::fs::remove_dir_all(db_path()).ok();
    init_db().expect("库应能重建");
    let session = Session {
        id: 0,
        rtype: STATE_WORK.to_string(),
        start_time: "2026-01-01 09:00:00".to_string(),
        end_time: "2026-01-01 09:25:00".to_string(),
        planned_seconds: 1500,
        actual_seconds: 1500,
        key_count: 0,
        created_at: "2026-01-01 09:25:00".to_string(),
    };
    assert!(persist_session(&t.state, &session), "恢复后的库应能落库");
    assert_eq!(t.last_save_error(), "", "下一次成功落库要清掉旧账");
}

/// 休眠超过本段剩余时间后，落库行必须满足 `end_time = start_time + actual_seconds`。
///
/// `advance_stage_seconds` 会把超出的 2 小时整段截掉，旧 `build_session` 却仍把
/// 真实唤醒时刻写进 `end_time` ⇒ “时长 1500 秒、跨了 2 小时”的自相矛盾行。
#[test]
fn an_overshoot_completion_keeps_end_time_equal_to_start_plus_actual() {
    use chrono::{NaiveDateTime, TimeZone};
    let state = Mutex::new(TimerState {
        state: STATE_WORK.to_string(),
        planned: 1500,
        remaining: 1500,
        elapsed: 0,
        start_time: "2026-01-01 09:00:00".to_string(),
        ..TimerState::default()
    });
    let woke = chrono::Local
        .with_ymd_and_hms(2026, 1, 1, 11, 0, 0)
        .single()
        .expect("合法本地时刻");
    let session = tick_once(&state, 7200, woke).expect("睡过整段必须完成一段");
    assert_eq!(session.actual_seconds, 1500, "实际时长被夹到本段剩余");
    let start = NaiveDateTime::parse_from_str(&session.start_time, "%Y-%m-%d %H:%M:%S")
        .expect("start_time 是标准格式");
    let end = NaiveDateTime::parse_from_str(&session.end_time, "%Y-%m-%d %H:%M:%S")
        .expect("end_time 是标准格式");
    assert_eq!(
        (end - start).num_seconds(),
        session.actual_seconds,
        "end_time 取真实唤醒时刻会得到 7200 秒跨度，与 actual 自相矛盾"
    );
    assert_eq!(end.to_string(), "2026-01-01 09:25:00");
}
