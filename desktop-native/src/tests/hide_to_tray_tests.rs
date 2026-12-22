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

/// 每一块主窗口渲染目标都**先试合成** —— 它是唯一在隐藏时真能收回 GPU 分配的那条。
///
/// 现量（2026-12-12，release，tmp\memprobe，同一台机器）：
/// · 静默启动的首帧（Mica 还没贴）以前按 mica 选路落到 Hwnd 目标：面板画过一次再收托盘，
///   私有提交停在 **46 MB**；改走合成后同一状态 **9 MB**（正常启动对照 8.6 MB）。
/// · FOCUSFLOW_NO_GLASS=1（模拟 Win10 / 远程桌面 / 关掉透明效果）更直接：旧选路在首显
///   之后逐次上涨 9.5 → 48.9 → 54.4 MB；改成「先试合成」后每次隐藏都回到约 9.5 MB。
///
/// 判据钉两处：
/// ① ensure_target 无条件先调 Target::new_comp（不许再出现 if self.mica 的闸；
///    Hwnd 只做建不起来时的退路）；
/// ② 首显贴完 Mica 仍要走 glass_ready_after_first_show：首帧是按不透明档画的，目标
///    对了档没换的话，这台机器上 Mica 就白贴。
#[test]
fn every_target_prefers_composition_and_falls_back_to_hwnd() {
    let src = crate::src_scan_util::prod_src();

    let at = src
        .find("pub(crate) fn ensure_target(&mut self, hwnd: HWND)")
        .expect("ensure_target 不见了：渲染目标选路没人定");
    let body = &src[at..at
        + src[at..]
            .find("\n    }")
            .expect("ensure_target 函数体没收尾")];
    assert!(
        body.contains("Target::new_comp_for_device("),
        "ensure_target 不再无条件先试合成目标：Win10 / 关透明那条路会退回 Hwnd 并漏内存"
    );
    assert!(
        body.contains("render_device") && body.contains("new_comp_for_device("),
        "设备档位没接线：[gui] render_device 成了没人读的死值"
    );
    assert!(
        !body.contains("if self.mica"),
        "合成路径又被 if self.mica 挡住了：Mica 不可用时单靠 Hwnd 目标，隐藏时收不回内存"
    );
    assert!(
        body.contains("Target::new_hwnd(&self.d2d, hwnd, dpi, w, h)"),
        "合成建不起来时的 Hwnd 退路不见了：那会让整个窗口画不出来"
    );

    let at = src
        .find("pub(crate) unsafe fn bring_to_front(hwnd: HWND)")
        .expect("bring_to_front 不见了：首帧没人画");
    let body = &src[at..at + src[at..].find("\n}").expect("bring_to_front 函数体没收尾")];
    assert!(
        body.contains("app.glass_ready_after_first_show()"),
        "贴完 Mica 没换玻璃档：目标建对了，首帧之后整页仍按不透明档画"
    );
}

/// 空闲回收工作集的门槛是纯函数：三个条件缺一不可，冷却窗也不能省。
///
/// 实测（2026-12-12，release，隐藏 + 键鼠空 300 s）：工作集 35.3 → **1.4 MB**，
/// 私有提交 8.4 不变；唤出多约 4 千次缺页、耗时仍在 100 ms 上下。
#[test]
fn working_set_trim_needs_hidden_idle_and_the_cooldown() {
    use std::time::Duration;
    assert!(crate::should_trim_working_set(true, 300_000, 300, None));
    assert!(
        !crate::should_trim_working_set(false, 300_000, 300, None),
        "面板还显示着就交工作集：下一次重画立刻又缺页回来，白折腾"
    );
    assert!(
        !crate::should_trim_working_set(true, 299_999, 300, None),
        "没到门槛就回收：正在用机器的人会被这一下拖慢下一次唤出"
    );
    assert!(
        !crate::should_trim_working_set(true, 900_000, 0, None),
        "配置 0 是关，不许当成'立刻回收'"
    );
    assert!(
        !crate::should_trim_working_set(true, 900_000, 300, Some(Duration::from_secs(599))),
        "冷却窗内又回收一次：空转时会把同一份工作集反复交回"
    );
    assert!(crate::should_trim_working_set(
        true,
        900_000,
        300,
        Some(Duration::from_secs(600))
    ));
}

/// 定时器必须真的问这件事；方法里必须真的调 `EmptyWorkingSet`、真的读那个配置键。
#[test]
fn the_timer_asks_for_the_idle_working_set_trim() {
    let src = crate::src_scan_util::prod_src();
    assert!(
        src.contains("app.maybe_trim_idle_working_set(hwnd)"),
        "定时器不再问空闲回收：配置键就成了没人读的死值"
    );
    let at = src
        .find("pub(crate) fn maybe_trim_idle_working_set(&mut self, hwnd: HWND)")
        .expect("maybe_trim_idle_working_set 不见了");
    let body = &src[at..at
        + src[at..]
            .find("\n    }")
            .expect("maybe_trim_idle_working_set 函数体没收尾")];
    assert!(
        body.contains("EmptyWorkingSet("),
        "方法里没有真的交回工作集：那只是一个看起来像回收的空函数"
    );
    assert!(
        body.contains("get_int(\"gui\", \"idle_trim_after_secs\", 300)"),
        "门槛不读配置键：默认 300 秒与 0=关 这两条都没人兑现"
    );
    assert!(
        body.contains("should_trim_working_set("),
        "判据没走纯函数：边界就没法单测，只能靠真等五分钟"
    );
}

/// 收进托盘必须把剪贴板管理页的数据一起放下，唤回时若还停在那页要先重查。
///
/// 现量（2026-12-12，release，500 条 × 8 KB 历史）：开过这一页再收起，隐藏态私有提交
/// **17.1 MB**，没开过那一页是 **8.3 MB** —— 差 8.8 MB 全是那 500 条正文与缩略图缓存。
#[test]
fn hiding_to_tray_unloads_the_clipboard_page_and_showing_reloads_it() {
    let src = crate::src_scan_util::prod_src();
    let at = src
        .find("fn hide_to_tray(app: &mut App, hwnd: HWND)")
        .expect("hide_to_tray 不见了");
    let body = &src[at..at + src[at..].find("\n}").expect("函数体没收尾")];
    assert!(
        body.contains("app.clip_page.unload()"),
        "收进托盘不再放下剪贴板页的数据：开过一次这一页就多背最多 8.8 MB"
    );
    assert!(
        body.contains("clear_aux_cache()"),
        "没清附属库连接池：SQLite 页缓存里那约 4 MB 正文还挂着"
    );

    // 重查放在 `draw`：收托盘唤回、最小化还原、DPI 重建最后都走它，一处兜住三条路。
    let at = src
        .find("pub(crate) fn draw(&mut self, hwnd: HWND)")
        .expect("draw 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("draw 函数体没收尾")];
    assert!(
        body.contains("self.clip_page.needs_reload()"),
        "画之前不再检查剪贴板页是不是被放下了"
    );
    assert!(
        body.contains("self.reload_clip_page(hwnd,"),
        "画之前没先重查剪贴板页：会画出一张假的空列表"
    );

    // `clipboard_page.rs` 不在 `src_scan_util::prod_src()` 的清单里（那份清单是
    // 源码扫描守卫的公共口径，往里面加文件会动到别处的计数）—— 这一条单独读它。
    let clip_src = include_str!("../clipboard_page.rs").replace("\r\n", "\n");
    let at = clip_src
        .find("pub fn unload(&mut self)")
        .expect("ClipPage::unload 不见了");
    let body = &clip_src[at..at + clip_src[at..].find("\n    }").expect("unload 函数体没收尾")];
    assert!(
        body.contains("self.thumbs.borrow_mut().clear()"),
        "unload 没清缩略图缓存：图片那一路最多 6 MB 还在"
    );
    assert!(
        body.contains("self.items = Vec::new()"),
        "unload 没放下历史正文"
    );
}

/// 最小化也要放下渲染目标，还原那一拍要先把目标建好再交表面。
///
/// 现量（2026-12-12，release，48.9 MB 可见 → 最小化 8 s）：改前最小化仍占 48.9 MB，
/// 因为只有"收进托盘"才放目标；用户点最小化把那扇窗留在任务栏一下午，就一下午背着它。
#[test]
fn minimizing_drops_the_render_target_and_restoring_draws() {
    let src = crate::src_scan_util::prod_src();
    let at = src.find("WM_SIZE =>").expect("WM_SIZE 不见了");
    let end = src[at..]
        .find("WM_ENTERSIZEMOVE")
        .expect("WM_SIZE 的下一支不见了");
    let body = &src[at..at + end];
    assert!(
        body.contains("app.drop_target()"),
        "最小化不再放下渲染目标：点一下最小化就把 40 MB 级别的私有提交留在后台"
    );
    assert!(
        body.contains("IsIconic(hwnd)"),
        "放目标的那个分支不再判最小化：窗口一旦不可见就把目标拆了"
    );
    assert!(
        body.contains("app.draw(hwnd)"),
        "还原那一拍没先把目标建好：用户会看到一闪的空面板"
    );
    assert!(
        body.contains("app.clip_page.unload()"),
        "最小化没放下剪贴板页：从那一页最小化会多背最多 10 MB"
    );
    let draw_at = src
        .find("pub(crate) fn draw(&mut self, hwnd: HWND)")
        .expect("draw 不见了");
    let draw_body =
        &src[draw_at..draw_at + src[draw_at..].find("\n    }").expect("draw 函数体没收尾")];
    assert!(
        draw_body.contains("needs_reload()"),
        "还原时没有地方检查剪贴板页是不是被放下了：会画出一张假空列表"
    );

    // 最小化的窗口仍会收到 WM_PAINT；draw 里不早退的话，刚放下的目标会立刻被重建。
    let at = src
        .find("pub(crate) fn draw(&mut self, hwnd: HWND)")
        .expect("draw 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("draw 函数体没收尾")];
    assert!(
        body.contains("IsIconic(hwnd)"),
        "draw 没在最小化时早退：WM_SIZE 放掉的目标会立刻被 WM_PAINT 重建"
    );
}

/// 收进托盘或最小化必须撤掉带预演读数的确认框和待二次确认的破坏性按钮：
/// 唤回后若还弹着旧确认框，直接确认就会按藏起来前的过期计划清文件/恢复备份。
#[test]
fn hiding_or_minimizing_cancels_stale_settings_confirmations() {
    let src = crate::src_scan_util::prod_src();
    let at = src
        .find("fn hide_to_tray(app: &mut App, hwnd: HWND)")
        .expect("hide_to_tray 不见了");
    let body = &src[at..at + src[at..].find("\n}").expect("hide_to_tray 没收尾")];
    assert!(
        body.contains("app.dismiss_settings_confirmations();"),
        "收进托盘没有撤掉清理/截图清理/恢复/清空归类的确认态"
    );

    let at = src.find("WM_SIZE =>").expect("WM_SIZE 不见了");
    let body = &src[at..at + src[at..].find("WM_ENTERSIZEMOVE").expect("WM_SIZE 没收尾")];
    assert!(
        body.contains("app.dismiss_settings_confirmations();"),
        "最小化没有撤掉带旧预演计划的确认框"
    );

    let at = src
        .find("pub(crate) fn dismiss_settings_confirmations(&mut self)")
        .expect("dismiss_settings_confirmations 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("方法没收尾")];
    for field in [
        "self.cleanup_confirm = false;",
        "self.shot_cleanup = None;",
        "self.restore_confirm = None;",
        "self.cats_clear_armed = false;",
    ] {
        assert!(
            body.contains(field),
            "隐藏/最小化撤确认态的集合漏了 {field}"
        );
    }
}

/// `[gui] render_device` 只有写成 warp 才换软件设备；其它任何值都退回 hardware。
///
/// 这是给"宁可用 CPU 换内存"的机器留的口子（§十六 现量），默认路径必须一个字节不变。
#[test]
fn only_the_word_warp_selects_the_software_render_device() {
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    let kind = crate::ui::render::Target::comp_driver_type;
    assert_eq!(kind("warp").0, D3D_DRIVER_TYPE_WARP.0);
    assert_eq!(kind(" WARP ").0, D3D_DRIVER_TYPE_WARP.0);
    assert_eq!(kind("hardware").0, D3D_DRIVER_TYPE_HARDWARE.0);
    assert_eq!(kind("").0, D3D_DRIVER_TYPE_HARDWARE.0);
    assert_eq!(kind("warpy").0, D3D_DRIVER_TYPE_HARDWARE.0);
}

/// WARP 建不起来时必须退回硬件合成，而不是一路掉到 Hwnd（那条会漏）。
#[test]
fn a_failed_warp_target_falls_back_to_hardware_before_hwnd() {
    let src = crate::src_scan_util::prod_src();
    let at = src
        .find("pub(crate) fn new_comp_for_device(")
        .expect("new_comp_for_device 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("函数体没收尾")];
    assert!(
        body.contains("D3D_DRIVER_TYPE_WARP") && body.contains("D3D_DRIVER_TYPE_HARDWARE"),
        "warp 建不起来没有退回硬件设备：失败路径会落到会漏内存的 Hwnd 目标"
    );
}

/// 拆掉合成目标之后要顺手让驱动 Trim：硬件档反复开关每次会留下约 0.2 MB 的
/// 驱动分配（WARP 档不涨），Trim 能把平台压低约 1 MB —— 现量见 §十七。
#[test]
fn dropping_a_target_trims_the_hardware_device() {
    let src = crate::src_scan_util::prod_src();
    let at = src
        .find("pub(crate) fn drop_target(&mut self)")
        .expect("drop_target 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("函数体没收尾")];
    assert!(
        body.contains("dxgi_device()"),
        "drop_target 不再取驱动设备：Trim 没地方可调"
    );
    assert!(
        body.contains(".Trim()"),
        "drop_target 没让驱动 Trim：反复开关会一层层留下设备分配"
    );
}
