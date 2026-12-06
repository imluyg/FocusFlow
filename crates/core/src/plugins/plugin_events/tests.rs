use super::*;

#[test]
fn clipboard_events_keep_order_and_drain_once() {
    reset_clipboard_events();
    assert!(post_clipboard_text("一"));
    assert!(post_clipboard_text("二"));
    assert_eq!(
        take_clipboard_texts(),
        vec!["一".to_string(), "二".to_string()],
        "顺序就是复制发生的顺序"
    );
    assert!(take_clipboard_texts().is_empty(), "取走之后再取是空");
    reset_clipboard_events();
}

#[test]
fn clipboard_queue_is_bounded_and_drops_the_oldest() {
    reset_clipboard_events();
    for i in 0..CLIP_QUEUE_MAX {
        assert!(post_clipboard_text(&i.to_string()));
    }
    assert!(
        !post_clipboard_text("overflow"),
        "满了要交回 false，让调用方有机会出声"
    );
    let got = take_clipboard_texts();
    assert_eq!(got.len(), CLIP_QUEUE_MAX);
    assert_eq!(
        got.first().map(String::as_str),
        Some("1"),
        "最旧的那条被丢掉"
    );
    assert_eq!(got.last().map(String::as_str), Some("overflow"));
    reset_clipboard_events();
}

/// 去重与"取走不清 current"这两件事必须一起成立：
/// 停在同一个应用上时不该每一拍都回调，而切走再切回来要能再投一次。
#[test]
fn the_same_app_is_posted_once_until_it_changes() {
    // 件口是进程级的：本模块的用例串行跑，起头都先清一次
    reset_app_change();
    assert!(post_app_change("甲.exe"), "第一次投该算变了");
    assert!(!post_app_change("甲.exe"), "同名再投不算变");
    assert_eq!(take_app_change().as_deref(), Some("甲.exe"));
    assert!(
        take_app_change().is_none(),
        "取走之后再取是空，不是把同一个名字再给一遍"
    );
    assert!(
        !post_app_change("甲.exe"),
        "前台没换过，取走也不算又变了一次"
    );
    assert!(post_app_change("乙.exe"), "换成别的应用就是变了");
    assert_eq!(take_app_change().as_deref(), Some("乙.exe"));
    reset_app_change();
    assert!(post_app_change("甲.exe"), "清过件口之后重新算一次");
    reset_app_change();
}

/// 件口只留最新那一个：投三次不同名字，取到的是第三次那个事实。
#[test]
fn the_slot_keeps_the_latest_fact_not_the_history() {
    reset_app_change();
    for name in ["一.exe", "二.exe", "三.exe"] {
        assert!(post_app_change(name));
    }
    assert_eq!(
        take_app_change().as_deref(),
        Some("三.exe"),
        "排队给插件的是十个早已切走的名字，不是「现在是谁」"
    );
    assert!(take_app_change().is_none());
    reset_app_change();
}
