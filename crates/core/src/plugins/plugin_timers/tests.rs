use super::*;
use std::time::{Duration, Instant};

fn at(seconds_from_now: u64) -> Instant {
    Instant::now() + Duration::from_secs(seconds_from_now)
}

/// 剪贴板订阅只由 `collect_clipboard` 回，墙钟那一轮不许把它当定时器跑掉。
#[test]
fn clipboard_subscriptions_are_not_wall_clock_timers() {
    let now = Instant::now();
    let mut board = Board::new();
    let clip = board.arm(Kind::Clipboard, 0, now).expect("clipboard");
    let tick = board.arm(Kind::Tick, 0, now).expect("tick");
    assert_eq!(board.collect_clipboard(), vec![clip]);
    let due = board.collect_due(now, 5, 3);
    assert!(due.contains(&tick));
    assert!(!due.contains(&clip), "剪贴板那一格不是墙钟决定的");
    assert_eq!(
        board.collect_clipboard(),
        vec![clip],
        "订阅是常驻的：每一条新事件都该回到它"
    );
}

/// 到点才跑；周期那格跑完自动排下一轮，一次性那格跑完就没了。
#[test]
fn every_refires_while_after_fires_once() {
    let now = Instant::now();
    let mut board = Board::new();
    let every = board.arm(Kind::Every, 2, now).expect("arm every");
    let after = board.arm(Kind::After, 2, now).expect("arm after");
    assert!(board.collect_due(now, 0, 0).is_empty(), "还没到点不该跑");
    let later = at(0);
    // 用同一时刻的"已过 2 秒"来推进：Instant 不能构造绝对时间，靠 now 的位移即可
    let due = board.collect_due(later + Duration::from_secs(2), 0, 0);
    assert_eq!(due, vec![every, after], "两格都该到期，且顺序是句柄序");
    assert_eq!(board.len(), 1, "一次性那格该自己消失");
    assert_eq!(board.fired(), 2);
    // 下一轮：周期的再次到期，一次性已经不在表里
    let due2 = board.collect_due(later + Duration::from_secs(4), 0, 0);
    assert_eq!(due2, vec![every]);
    assert_eq!(board.fired(), 3);
}

/// 一次性跑完就不再 armed：调用方据此清掉 Lua 那张回调表里的闭包
/// （插件反复 `after` 时那张表只增不减）。周期与事件那几格必须仍然 armed。
#[test]
fn a_fired_one_shot_is_no_longer_armed() {
    let now = Instant::now();
    let mut board = Board::new();
    let after = board.arm(Kind::After, 1, now).unwrap();
    let every = board.arm(Kind::Every, 1, now).unwrap();
    let tick = board.arm(Kind::Tick, 0, now).unwrap();
    assert!(board.is_armed(after) && board.is_armed(every) && board.is_armed(tick));
    let _ = board.collect_due(now + Duration::from_secs(2), 10, 20);
    assert!(!board.is_armed(after), "一次性跑完必须从排程表摘掉");
    assert!(board.is_armed(every), "周期那格要留着");
    assert!(board.is_armed(tick), "事件那格要留着");
}

/// 句柄顺序稳定：同一拍里先跑谁不能随哈希序变（挂了多格的插件每次跑的顺序不同，
/// 症状就是"有时候存了两次"这类没法复现的问题）。
#[test]
fn the_due_list_comes_back_in_handle_order() {
    let now = Instant::now();
    let mut board = Board::new();
    let a = board.arm(Kind::Every, 1, now).expect("a");
    let b = board.arm(Kind::Every, 1, now).expect("b");
    let c = board.arm(Kind::Every, 1, now).expect("c");
    for _ in 0..20 {
        let mut fresh = Board::new();
        let x = fresh.arm(Kind::Every, 1, now).unwrap();
        let y = fresh.arm(Kind::Every, 1, now).unwrap();
        let z = fresh.arm(Kind::Every, 1, now).unwrap();
        let _ = (x, y, z);
    }
    let due = board.collect_due(now + Duration::from_secs(1), 0, 0);
    assert_eq!(due, vec![a, b, c], "{due:?} 不是句柄序");
}

/// 两类事件按**桶**判：同一分钟重复问不再跑，跨过午夜那一次只跑一次。
#[test]
fn the_events_fire_once_per_bucket_not_once_per_poll() {
    let now = Instant::now();
    let mut board = Board::new();
    let tick = board.arm(Kind::Tick, 0, now).expect("tick");
    let day = board.arm(Kind::DayChange, 0, now).expect("day_change");
    // 第一拍就把当前桶记下来（与"已经跑过"同一含义），所以第一次是 2 格都跑
    let first = board.collect_due(now, 100, 7);
    assert_eq!(first, vec![tick, day], "{first:?}");
    assert!(
        board.collect_due(now, 100, 7).is_empty(),
        "同一分钟、同一天不该再跑一次"
    );
    assert_eq!(
        board.collect_due(now, 101, 7),
        vec![tick],
        "下一分钟只该跑 tick"
    );
    assert_eq!(
        board.collect_due(now, 102, 8),
        vec![tick, day],
        "跨天那一拍两格都该跑"
    );
    assert!(board.collect_due(now, 102, 8).is_empty());
}

/// 三种拒绝各有各的话，且都不许悄悄成功。
#[test]
fn arming_refuses_too_fast_and_the_ninth_slot_saying_which() {
    let now = Instant::now();
    let mut board = Board::new();
    let e = board.arm(Kind::Every, 0, now).unwrap_err();
    assert!(
        e.contains("最短") && e.contains("PLUGIN_REFRESH_MS"),
        "太密的间隔要说清边界在哪、该走哪一条：{e}"
    );
    for i in 1..=MAX_TIMERS_PER_PLUGIN {
        board
            .arm(Kind::Every, i as u64 + 1, now)
            .unwrap_or_else(|e| panic!("第 {i} 格该排得进去: {e}"));
    }
    assert_eq!(board.len(), MAX_TIMERS_PER_PLUGIN);
    let full = board.arm(Kind::Every, 30, now).unwrap_err();
    assert!(
        full.contains("最多") && full.contains("cancel"),
        "挂满要说清上限和出路，不能只说失败: {full}"
    );
    assert_eq!(board.len(), MAX_TIMERS_PER_PLUGIN, "被拒的那一格不许占位");
}

/// 秒数大到"现在 + 这一段"表示不了时，`arm` 要回一句可读的拒绝，而不是让
/// `Instant + Duration` 在插件回调里 panic（release 下 panic 跨 Lua/FFI 边界的结局是
/// 整个进程消失，插件作者只会看到程序没了）。
#[test]
fn an_interval_that_cannot_be_represented_is_refused_not_panicked() {
    let now = Instant::now();
    let mut board = Board::new();
    for kind in [Kind::Every, Kind::After] {
        let e = board.arm(kind, u64::MAX, now).unwrap_err();
        assert!(
            e.contains("太大") && e.contains("请改小"),
            "{kind:?} 的超大秒数要说清是哪一格、怎么改：{e}"
        );
    }
    assert_eq!(board.len(), 0, "被拒的格子不许占位");
    // 边界负腿：能表示的长间隔照常排得进去
    board
        .arm(Kind::Every, 24 * 3600, now)
        .expect("一天一次应当排得进去");
}

/// `cancel` 摘掉是真的少了格子，句柄不复用（拿旧句柄再 cancel 是 false 而不是误杀新格）。
#[test]
fn cancelling_removes_the_slot_and_handles_are_never_reused() {
    let now = Instant::now();
    let mut board = Board::new();
    let a = board.arm(Kind::Every, 5, now).expect("a");
    assert!(board.cancel(a), "刚排进去的该取消得掉");
    assert!(!board.cancel(a), "取消两次是空操作");
    assert_eq!(board.len(), 0);
    let b = board.arm(Kind::Every, 5, now).expect("b");
    assert_ne!(a, b, "句柄复用会让插件拿旧句柄杀掉新定时器");
}

/// 进程级那一份表按 owner 分格，而 `forget` 是**整格**摘掉 —— 这就是"卸载即取消"
/// 不依赖插件写 cleanup 的那一句。
#[test]
fn forgetting_an_owner_removes_the_whole_slot() {
    let _lock = crate::paths::test_app_dir_lock();
    let now = Instant::now();
    let board = board_for("timer_owner_a");
    board
        .lock()
        .unwrap()
        .arm(Kind::Every, 30, now)
        .expect("arm");
    board.lock().unwrap().arm(Kind::Tick, 0, now).expect("arm");
    let other = board_for("timer_owner_b");
    other
        .lock()
        .unwrap()
        .arm(Kind::Every, 30, now)
        .expect("arm");
    assert!(
        owners_for_test().contains(&"timer_owner_a".to_string()),
        "登记不进去，后面那两条断言都在测别的东西"
    );
    assert_eq!(forget("timer_owner_a"), 2, "该交回摘掉了几格");
    assert!(
        !owners_for_test().contains(&"timer_owner_a".to_string()),
        "摘完名字还留在表上"
    );
    assert!(
        owners_for_test().contains(&"timer_owner_b".to_string()),
        "摘自己那一格不许连别人的一起带走"
    );
    assert_eq!(forget("timer_owner_b"), 1);
    assert_eq!(forget("never_armed_owner"), 0, "本来就没有格子，不该报错");
}

/// 桶的算术：同一分钟同一天 ⇒ 同一对桶；跨分钟、跨天各自只动对应那一项。
///
/// `wall_buckets` 吃的是调用方给的墙钟，所以这些边界不用等日历走到那天。
#[test]
fn the_wall_buckets_move_by_minute_and_by_day_only() {
    use chrono::{TimeZone, Utc};
    let local = |y: i32, m: u32, d: u32, hh: u32, mm: u32| {
        chrono::Local
            .with_ymd_and_hms(y, m, d, hh, mm, 0)
            .single()
            .unwrap_or_else(|| panic!("{y}-{m}-{d} {hh}:{mm} 这个本地时刻取不出来"))
    };
    let (min_a, day_a) = wall_buckets(&local(2026, 11, 4, 23, 59));
    let (min_b, day_b) = wall_buckets(&local(2026, 11, 4, 23, 59));
    assert_eq!((min_a, day_a), (min_b, day_b), "同一分钟该给出同一对桶");
    let (min_c, day_c) = wall_buckets(&local(2026, 11, 5, 0, 0));
    assert_eq!(
        min_c,
        min_a + 1,
        "跨分钟桶 +1，实得 {min_c} vs {}",
        min_a + 1
    );
    assert_ne!(day_c, day_a, "跨过午夜日桶必须变");
    // 同一天的两次读数必须恰好差 1440 以内（日桶不变 ⇒ 分钟桶单调 +1）
    assert!(day_c > day_a);
    let _ = Utc::now();
}
