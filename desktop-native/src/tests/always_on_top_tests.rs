/// 主窗口不置顶、悬浮窗与贴图仍置顶 —— 两半各钉一条。
///
/// 主窗口那句 `SetWindowPos(hwnd, Some(HWND_TOPMOST), …)` 是原型期为了让自动化截图
/// 不被浏览器盖住留下的，代价是用户切到别的窗口时这块界面永远压在上面（他 2026-10-30
/// 点掉的）。而"悬浮窗压在任务栏上面"是另一条产品口径，不能跟着一起删。
#[test]
fn the_main_window_is_normal_and_the_card_still_floats_on_top() {
    // O1.1：贴图那段已拆到 `pin.rs`，这条扫 `prod_src()`（main.rs + ui/ + pin.rs）。
    let src = super::src_scan_util::prod_src();
    let prod = &src[..];
    assert!(
        !prod.contains("Some(HWND_TOPMOST)"),
        "主窗口又被置顶了：切到别的窗口时它会一直压在人家上面"
    );
    let pins = prod
        .find("WS_EX_TOPMOST | WS_EX_TOOLWINDOW")
        .expect("贴图窗的置顶样式不见了");
    assert!(pins > 0, "贴图窗仍要置顶");
    let floating = include_str!("../floating.rs").replace("\r\n", "\n");
    let fcut = floating
        .find("#[cfg(test)]")
        .expect("悬浮窗的测试模块找不到了");
    assert!(
        floating[..fcut].contains("wm::WS_EX_TOPMOST.0"),
        "悬浮窗不再置顶：任务栏会把它盖住"
    );
}
