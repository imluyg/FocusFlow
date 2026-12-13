use super::*;

fn cfg(after: i64, gap: i64) -> RestConfig {
    RestConfig::from_values(true, after, gap)
}

/// 默认关：没开时坐一整天也不提醒（"/又替我决定"那条老账）。
#[test]
fn a_disabled_reminder_never_speaks() {
    let mut t = RestTracker::default();
    let off = RestConfig::from_values(false, 50, 5);
    let mut now = 0;
    while now <= 4 * 3600 {
        assert_eq!(t.observe(now, 0, &off), None, "关着时 {now}s 也不许提醒");
        now += 60;
    }
}

/// 阈值边界：差一秒不响，正好到点响；分钟数是"连续了多少分钟"。
#[test]
fn the_threshold_is_exact_and_reports_continuous_minutes() {
    let c = cfg(50, 5);
    let mut t = RestTracker::default();
    assert_eq!(t.observe(0, 0, &c), None, "刚坐下");
    assert_eq!(t.observe(50 * 60 - 1, 0, &c), None, "差一秒");
    assert_eq!(t.observe(50 * 60, 0, &c), Some(50), "正好五十分钟");
    assert_eq!(t.observe(63 * 60, 1, &c), Some(63), "卡片上的数跟着涨");
}

/// 休息过（空闲 ≥ break_gap）就清零；回来后从零起段，不能把上一段接上。
#[test]
fn a_real_break_starts_a_new_session() {
    let c = cfg(50, 5);
    let mut t = RestTracker::default();
    assert_eq!(t.observe(0, 0, &c), None, "坐下那一刻起段");
    assert_eq!(t.observe(60 * 60, 0, &c), Some(60));
    // 起身六分钟：这一拍就已经算休息（阈值 5 分钟），卡片那一行必须消失。
    assert_eq!(t.observe(66 * 60, 6 * 60, &c), None);
    // 回来刚坐下：从零起段，五十分钟之内不再响。
    assert_eq!(t.observe(66 * 60 + 1, 1, &c), None);
    assert_eq!(t.observe(66 * 60 + 49 * 60, 0, &c), None);
    assert_eq!(t.observe(66 * 60 + 50 * 60, 0, &c), Some(50));
}

/// 短暂停顿（< break_gap）不算休息：接杯水五秒不该把已经坐下的时间抹掉。
#[test]
fn a_short_pause_does_not_reset_the_session() {
    let c = cfg(50, 5);
    let mut t = RestTracker::default();
    assert_eq!(t.observe(0, 0, &c), None);
    assert_eq!(t.observe(40 * 60, 0, &c), None);
    assert_eq!(t.observe(40 * 60 + 4, 4, &c), None, "停四秒还在这一段里");
    assert_eq!(t.observe(50 * 60, 0, &c), Some(50), "整段仍从最初的起点算");
}

/// 暂停采集要把这一段清掉：暂停的那段不是"坐着"，恢复后也不该接着上一段。
#[test]
fn a_manual_pause_clears_the_session() {
    let c = cfg(50, 5);
    let mut t = RestTracker::default();
    assert_eq!(t.observe(45 * 60, 0, &c), None);
    t.reset();
    assert_eq!(t.observe(46 * 60, 0, &c), None, "恢复后要从零起段");
    assert_eq!(t.observe(46 * 60 + 49 * 60, 0, &c), None);
}

/// 手改出越界值（0 / 负数 / 荒唐大数）要退回默认，不许做成"永远不响"或"一开机就响"。
#[test]
fn broken_values_fall_back_to_the_defaults() {
    let d = RestConfig::from_values(true, 0, 0);
    assert_eq!(d.after_secs, DEFAULT_AFTER_MINUTES * 60);
    assert_eq!(d.break_gap_secs, DEFAULT_BREAK_GAP_MINUTES * 60);
    let big = RestConfig::from_values(true, 999_999, -3);
    assert_eq!(big.after_secs, DEFAULT_AFTER_MINUTES * 60);
    assert_eq!(big.break_gap_secs, DEFAULT_BREAK_GAP_MINUTES * 60);
}

/// 卡片那一行最多三位数：`久坐 999 分` 已经是最长的形态，四位数会把 104px 的卡片撑破。
#[test]
fn the_minute_count_stays_three_digits() {
    let c = cfg(1, 5);
    let mut t = RestTracker::default();
    assert_eq!(t.observe(0, 0, &c), None);
    assert_eq!(
        t.observe(1000 * 60, 0, &c),
        Some(999),
        "超过一千分钟也要夹到 999"
    );
}
