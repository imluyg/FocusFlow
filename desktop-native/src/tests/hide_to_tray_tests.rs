/// 收进托盘必须连渲染目标一起放掉。
///
/// 依据是现量（`.scratch/cpu_arms.ps1` 的 A7 臂）：面板被画过一次之后，隐藏 60 秒仍是
/// `私有 57.7 MB / 57 线程`，与"正显示着"那一读数一字不差；接上这一步之后同一臂是
/// `45.1 MB / 23 线程`。也就是说这两张 BGRA 背板与整条图形栈会全天陪着进程，只因为
/// 用户开过一次面板。
///
/// 判据钉**调用形态**而不是函数名：两条隐藏出口都得出现 `hide_to_tray(app, hwnd)`；
/// 而 `fix_backdrop` 那种"藏一下马上显示"的抖动补丁不许跟着学（它一藏一显在同一消息里，
/// 照做等于把图形栈白拆一次）。
#[test]
fn every_tray_hide_releases_the_render_target() {
    let src = crate::src_scan_util::prod_src();
    let prod: String = src.chars().filter(|c| !c.is_whitespace()).collect();
    let call = "hide_to_tray(app,hwnd)";
    let n = prod.matches(call).count();
    assert_eq!(
        n, 2,
        "Esc 与 WM_CLOSE 两条收进托盘的路径都要放掉渲染目标，实际 {n} 处"
    );
    // 函数体必须**收口**再比：本仓另有两处 `drop_target()`（掉设备重建、
    // `WM_DPICHANGED`），从定义处往后切一段无界文本的话，摘掉隐藏那一步的
    // `drop_target()` 照样绿 —— 2026-10-31 变异跑就是这么把这条假守卫抓出来的。
    let raw_at = src
        .find("fn hide_to_tray(app: &mut App, hwnd: HWND)")
        .expect("hide_to_tray 的定义不见了");
    let body = &src[raw_at..raw_at + src[raw_at..].find("\n}").expect("函数体没收尾")];
    assert!(
        body.contains("app.drop_target()"),
        "hide_to_tray 只剩个名字，不再放掉渲染目标了"
    );
    let bd_at = prod.find("fnfix_backdrop(").expect("fix_backdrop 不见了");
    let bd: String = prod[bd_at..].chars().take(1200).collect();
    assert!(
        !bd.contains(call),
        "fix_backdrop 不该放掉渲染目标：它只是闪一下就要还原回去"
    );
}
