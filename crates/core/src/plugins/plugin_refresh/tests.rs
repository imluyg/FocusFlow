use super::*;

fn at(offset_ms: u64) -> Instant {
    // Instant 不能构造绝对时间：从同一个起点往前推，就够用整段用例
    let base = Instant::now();
    base + Duration::from_millis(offset_ms)
}

/// 缺省那一档就是"别自动刷"：作者没写 `PLUGIN_REFRESH_MS` 时，视图停在加载与动作后那一份。
///
/// 这一条挡住的是今天的行为（面板打开就每秒全量重算）。加载与"打开这一页"那两处
/// 本来就会算一遍（`load_plugin` 里的 `read_view` 与 `open_plugin_view` 里的
/// `refresh_view`），所以这一格连第一次都不必点头。
#[test]
fn declared_zero_never_refreshes_on_its_own() {
    let base = Instant::now();
    let mut c = Cadence::new(0);
    assert!(
        !c.due(base),
        "声明 0 就不该自己刷：第一次是加载与开页那两步给的，不是这一格点的头"
    );
    c.invalidate();
    assert!(
        c.due(base + Duration::from_secs(60)),
        "invalidate 之后要立刻刷"
    );
    c.record(base + Duration::from_secs(60), Duration::from_millis(1));
    assert!(
        !c.due(base + Duration::from_secs(120)),
        "刷过之后回到不自动刷"
    );
    assert!(!c.is_dirty(), "刷过之后那面旗要落下来");
}

/// 按声明的间隔到点才刷；差 1 ms 不算到点。
#[test]
fn a_declared_interval_fires_on_the_tick_not_before() {
    let base = Instant::now();
    let mut c = Cadence::new(1_500);
    assert!(c.due(base));
    c.record(base, Duration::from_millis(2));
    assert!(
        !c.due(base + Duration::from_millis(1_499)),
        "差 1 ms 不该刷"
    );
    assert!(c.due(base + Duration::from_millis(1_500)));
    // 没跑过一次 record 之前，时间戳不该自己前进（否则刷失败就永远不再重算）
    assert!(c.due(base + Duration::from_millis(9_000)));
}

/// 慢熔断：最近 20 次里 3 次超 5 ms ⇒ 间隔至少 5 s，并在页面上该标"较慢"。
///
/// 两侧都要断：第 2 次不许触发（偶发抖动），第 3 次必须触发（否则这一格白设）；
/// 触发之后样本滚掉要能自动解除（方案只给"坏"那一档写了终止条件）。
#[test]
fn three_slow_runs_out_of_twenty_trip_the_throttle_and_the_window_clears_it() {
    let mut c = Cadence::new(1_000);
    let slow = Duration::from_millis(SLOW_MS + 1);
    let fast = Duration::from_millis(1);
    c.record(at(0), fast);
    c.record(at(0), slow);
    assert!(!c.is_slow(), "两次慢不该降频（偶发抖动）");
    assert_eq!(c.interval_ms(), 1_000);
    c.record(at(0), slow);
    c.record(at(0), slow);
    assert!(c.is_slow(), "第三次慢该降频");
    assert_eq!(
        c.interval_ms(),
        THROTTLED_MS,
        "降频到 5 s，实得 {}",
        c.interval_ms()
    );
    // 恰好等于阈值不算慢（"> 5 ms" 那句是写死的）
    let mut edge = Cadence::new(1_000);
    for _ in 0..3 {
        edge.record(at(0), Duration::from_millis(SLOW_MS));
    }
    assert!(!edge.is_slow(), "等于 5 ms 不该判成慢");
    // 窗口只有 20 格：往后再灌 20 个快样本，那 3 个慢的就该滚掉
    for _ in 0..20 {
        c.record(at(0), fast);
    }
    assert_eq!(c.samples_len(), SAMPLE_WINDOW, "样本窗口不许无限长");
    assert!(!c.is_slow(), "慢样本滚掉之后要自动解除");
    assert_eq!(c.interval_ms(), 1_000, "解除后回到声明值");
}

/// 降频是"往慢的方向挪"，不是把声明值覆盖掉：声明 8 s 的插件不该被刷得更勤。
#[test]
fn the_throttle_never_makes_a_slower_declaration_faster() {
    let mut c = Cadence::new(8_000);
    let slow = Duration::from_millis(9_000);
    for _ in 0..SLOW_TRIPS {
        c.record(at(0), slow);
    }
    assert!(c.is_slow());
    assert_eq!(
        c.interval_ms(),
        8_000,
        "声明比 5 s 还慢，降频不该反过来催它: {}",
        c.interval_ms()
    );
}

/// 件口只记名字不记 VM：同一个插件连着要求重算也只排一格。
///
/// 这一条是防"每秒 push 一条"：取件那一跳按名字去重，攒久了就是一片重复重算。
#[test]
fn the_dirty_slot_carries_one_entry_per_plugin() {
    let _lock = crate::paths::test_app_dir_lock();
    let before = take_dirty();
    mark_dirty("refresh_probe_a");
    mark_dirty("refresh_probe_a");
    mark_dirty("refresh_probe_b");
    let got = take_dirty();
    assert_eq!(got, vec!["refresh_probe_a", "refresh_probe_b"], "{got:?}");
    assert!(
        take_dirty().is_empty(),
        "取过就该空，第二遍拿到的是重复投递: {:?}",
        take_dirty()
    );
    let _ = before;
}

/// 阈值那几个数字是判断"插件慢不慢"的唯一尺子：改动必须在这里被看见。
#[test]
fn the_ruler_names_its_own_numbers() {
    assert_eq!(SLOW_MS, 5, "方案 3.9 定的是 5 ms");
    assert_eq!((SAMPLE_WINDOW, SLOW_TRIPS), (20, 3), "20 次里 3 次");
    assert_eq!(THROTTLED_MS, 5_000, "降频到 5 s");
    assert_eq!(DEFAULT_REFRESH_MS, 0, "缺省只在动作后刷");
}
