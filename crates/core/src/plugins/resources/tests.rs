use super::*;

/// 名册里每一份都能被叫到，且 `release_all` 交回的是"真的动过手"那几份。
///
/// 这一条同时是防"名册加了一份、它的 release 从来没人调"：叫一遍就叫到了，
/// 少一份就是 `done` 里少一格，而格子数与登记的份数必须对得上。
#[test]
fn the_roster_answers_for_every_registered_resource() {
    let _lock = crate::paths::test_app_dir_lock();
    let labels: Vec<&str> = registry().iter().map(|r| r.label()).collect();
    assert_eq!(
        labels,
        vec![SCHEDULER, POMODORO, TIMERS],
        "名册里的资源必须一个个数得出，实得 {labels:?}"
    );
    let owner = "roster_probe";
    acquire(TIMERS, owner);
    crate::plugins::plugin_timers::board_for(owner)
        .lock()
        .unwrap()
        .arm(
            crate::plugins::plugin_timers::Kind::Every,
            30,
            std::time::Instant::now(),
        )
        .expect("arm");
    acquire(POMODORO, owner);
    assert!(
        holds_for_test(POMODORO, owner),
        "番茄钟该登记在这个 owner 名下"
    );
    let released = release_all(owner);
    assert!(
        released.contains(&TIMERS) && released.contains(&POMODORO),
        "这两份都为它动过手，实得 {released:?}"
    );
    assert!(
        !released.contains(&SCHEDULER),
        "它没占过调度线程，不许报成「为它拆了线程」: {released:?}"
    );
    assert!(!holds_for_test(POMODORO, owner), "归还之后名字要没了");
    // 第二次归还必须是空操作：不许把别人的登记一起带走
    assert!(
        release_all(owner).is_empty(),
        "同一个 owner 第二次归还该是空的"
    );
}

/// 名册外的名字不许悄悄成功：拼错一份资源名的症状是"它永远不会被归还"。
#[test]
fn an_unknown_label_is_refused_loudly() {
    let _lock = crate::paths::test_app_dir_lock();
    // 只断"不 panic、且不登记到任何一份上"：出声那一侧走日志，用例里不抢日志闸
    acquire("没有这一份资源", "roster_typo");
    assert!(!holds_for_test("没有这一份资源", "roster_typo"));
}
