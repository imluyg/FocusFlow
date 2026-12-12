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

/// 静默启动（`--hidden` / `[gui] start_to_tray`）的第一帧必须建**合成**目标。
///
/// 现量（2026-12-12，release，`tmp\memprobe`，同一台机器）：静默启动 → 唤出面板 → 收进
/// 托盘 60 s，私有提交停在 **46 MB**，再唤出一次到 62 MB；而**正常启动**（同一份代码、
/// 同一条消息）走合成目标时，隐藏 6 s 就回到 **8.6 MB**。差别就在首帧选路：
/// Mica 要等窗口显示之后才贴，首帧却在显示之前画，照 `mica` 选路就落到 `Hwnd` 目标，
/// 而那一条隐藏时放掉目标也收不回 GPU 分配（NVIDIA 驱动不还）。
///
/// 判据钉三处接线，缺一处这条收益就没了：
/// ① `ensure_target` 把 `first_show_comp` 算进选路；
/// ② `bring_to_front` 在 `app.draw(hwnd)` **之前**置位、**之后**放下；
/// ③ 贴完 Mica 必须走 `glass_ready_after_first_show`，否则目标建对了、玻璃档却没换，
///    首帧之后整页还是按不透明档画（这台机器上 Mica 就白贴了）。
#[test]
fn the_first_show_prebuilds_a_composition_target() {
    let src = crate::src_scan_util::prod_src();

    let at = src
        .find("pub(crate) fn ensure_target(&mut self, hwnd: HWND)")
        .expect("ensure_target 不见了：首帧选路没人定");
    let body = &src[at..at
        + src[at..]
            .find("\n    }")
            .expect("ensure_target 函数体没收尾")];
    assert!(
        body.contains("if self.mica || self.first_show_comp"),
        "ensure_target 不再把 first_show_comp 算进选路：静默启动的首帧会退回 Hwnd 目标"
    );

    let at = src
        .find("pub(crate) unsafe fn bring_to_front(hwnd: HWND)")
        .expect("bring_to_front 不见了：首帧没人画");
    let body = &src[at..at + src[at..].find("\n}").expect("bring_to_front 函数体没收尾")];
    assert!(
        body.contains("GLASS_ON_FIRST_SHOW.load"),
        "bring_to_front 不再区分「这一趟是不是静默启动的首显」：那 first_show_comp 就没有主人"
    );
    let set = body
        .find("app.first_show_comp = true")
        .expect("bring_to_front 没把首帧标志置起来：合成目标不会预建");
    let draw = body
        .find("app.draw(hwnd)")
        .expect("bring_to_front 不再画首帧：白面板那一条又回来了");
    let clear = body
        .find("app.first_show_comp = false")
        .expect("bring_to_front 没把首帧标志放下：之后每次重建都会试着走合成");
    assert!(
        set < draw,
        "首帧标志必须在画之前置位（现在置位排在 draw 后面，第一帧还是 Hwnd 目标）"
    );
    assert!(
        draw < clear,
        "首帧标志必须在画完之后放下（现在没放下，之后的重建会一直强走合成）"
    );
    assert!(
        body.contains("app.glass_ready_after_first_show()"),
        "贴完 Mica 没换玻璃档：目标建对了，首帧之后整页仍按不透明档画"
    );
}
