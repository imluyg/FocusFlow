use super::*;

/// 下限要按缩放换算，再被工作区夹住；两种夹法缺一不可。
#[test]
fn the_min_track_fits_inside_the_work_area() {
    assert_eq!(min_track_px(1.0, 1920, 1040), (960, 480));
    assert_eq!(min_track_px(1.25, 1366, 728), (1200, 600));
    assert_eq!(
        min_track_px(1.25, 1000, 500),
        (1000, 500),
        "工作区比换算后的下限还小时，必须退到工作区"
    );
    assert_eq!(min_track_px(2.0, 1920, 1040), (1920, 960));
    assert_eq!(min_track_px(f64::NAN, 800, 600), (800, 480));
}

/// 小到抓不住的存档要抬到新的 960×480 下限，而不是旧的 480×360。
#[test]
fn a_saved_tiny_window_is_lifted_to_the_new_minimum() {
    let work = (0, 0, 1920, 1040);
    assert_eq!(
        clamp_main_rect(work, (100, 100, 10, 10), 960, 480),
        (100, 100, 960, 480)
    );
}

/// 分析页四张图读同一份矩形：矮窗口下不许伸到窗口下面，高窗口下四张一样高。
///
/// 从前 `chart_card` 压着 300 这一刀，而热力板自己拿整块内容区 —— 默认窗口（内容区 552 高）
/// 下前三张只有 300、切到热力跳到 552。这条现在钉的是**四张一致**：任何一个再长出自己
/// 那一套高度，这里就红。
#[test]
fn the_chart_card_never_exceeds_the_content_band() {
    let short = chart_card(rect(16.0, 292.0, 928.0, 172.0));
    assert_eq!(
        short.bottom - short.top,
        172.0,
        "矮窗口下卡片就是内容区那么高"
    );
    let tall = chart_card(rect(16.0, 292.0, 928.0, 860.0));
    assert_eq!(tall.bottom - tall.top, 860.0, "高窗口下卡片撑满内容区");
    // 四张图与命中测试读的是同一个函数：热力板也必须走它，不许自己拿 `content`。
    let src = crate::src_scan_util::prod_src();
    assert!(
        src.contains("draw_heat(p, card, snap, vs.heat_hover)"),
        "热力板又绕开 chart_card 自己拿内容区了"
    );
    assert!(
        !src.contains("draw_heat(p, content, snap, vs.heat_hover)"),
        "热力板绕开 chart_card：四张图的卡片高度会再次分家"
    );
}

/// 插件详情的错误历史在 480/520 下没有位置，改为并在顶部说明里报条数。
#[test]
fn the_plugin_detail_hides_the_error_list_when_there_is_no_room() {
    assert!(!detail_errors_have_room(rect(0.0, 208.0, 800.0, 296.0)));
    assert!(!detail_errors_have_room(rect(0.0, 208.0, 800.0, 261.0)));
    assert!(detail_errors_have_room(rect(0.0, 208.0, 800.0, 336.0)));
}
