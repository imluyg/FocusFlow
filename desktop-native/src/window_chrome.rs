//! 主窗的窗框与 DPI（从 `main.rs` 抽出，逻辑未改）。
//!
//! 客户区尺寸/DIP 换算、最小尺寸夹取、主窗几何的存取、边框厚度、Mica/亚克力与标题栏深浅。
//! 全是「窗口长什么样」的那一层，不碰状态机也不碰绘制内容。
use crate::*;

/// 客户区尺寸（DIP）。窗口边框那几条消息里没有 `App`，画图那边走 `App::client_dip`。
pub(crate) fn client_dip_of(hwnd: HWND) -> (f32, f32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
    let s = if dpi <= 0.0 { 1.0 } else { dpi / 96.0 };
    (
        (rc.right - rc.left) as f32 / s,
        (rc.bottom - rc.top) as f32 / s,
    )
}

/// DPI → 缩放倍数。0（取不到）按 100% 算，别让一次失败的查询把窗口缩成一条缝。
pub(crate) fn dpi_scale_from(dpi: u32) -> f64 {
    if dpi == 0 {
        1.0
    } else {
        dpi as f64 / 96.0
    }
}

/// 窗口所在显示器当前的缩放倍数（PMv2：每块屏可以不同）。
pub(crate) fn dpi_scale_of(hwnd: HWND) -> f64 {
    dpi_scale_from(unsafe { GetDpiForWindow(hwnd) })
}

/// 用户可调下限的物理像素：按缩放换算后**再夹进工作区**。
///
/// 夹工作区这一步是 1366×768@125% 那一档的关键：换算出来的 1200×600 比工作区
/// 的 1092×582 还大时，窗口仍会被撑出屏外；取 min 之后至少能完整放进屏幕。
pub(crate) fn min_track_px(scale: f64, work_w: i32, work_h: i32) -> (i32, i32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let want_w = (MAIN_MIN_W as f64 * s).round() as i32;
    let want_h = (MAIN_MIN_H as f64 * s).round() as i32;
    (
        want_w.min(work_w.max(1)).max(1),
        want_h.min(work_h.max(1)).max(1),
    )
}

/// 存档（逻辑像素 + 存盘时那块屏的缩放）→ 物理像素矩形。
///
/// 缩放取自存档而不是"建完窗再问"：多屏缩放不同时，逻辑坐标可能先落在另一块屏上，
/// 那时问到的 DPI 是另一块的，窗口会还原到错误的屏、错误的尺寸。
pub(crate) fn physical_rect_of(st: &MainWindowState) -> (i32, i32, i32, i32) {
    let s = if st.scale.is_finite() && st.scale > 0.0 {
        st.scale
    } else {
        1.0
    };
    (
        (st.left * s).round() as i32,
        (st.top * s).round() as i32,
        (st.width * s).round() as i32,
        (st.height * s).round() as i32,
    )
}

/// 把窗口矩形夹进工作区：**先**让尺寸不超过工作区，**再**把左上角收进来。
///
/// 次序不能反：先夹坐标再夹尺寸的话，"存档比屏幕还宽"那种窗口会把左边顶到屏外。
/// 拆成纯函数是为了能测 —— 换分辨率、拔掉副屏、把窗口拖到只剩一条边这些情形，
/// 靠的全是这一条规则（窗口一旦整个落在屏幕外就再也拖不回来）。
pub(crate) fn clamp_main_rect(
    work: (i32, i32, i32, i32),
    rect: (i32, i32, i32, i32),
    min_w: i32,
    min_h: i32,
) -> (i32, i32, i32, i32) {
    let (wl, wt, wr, wb) = work;
    let work_w = (wr - wl).max(1);
    let work_h = (wb - wt).max(1);
    let w = rect.2.clamp(min_w.min(work_w).max(1), work_w);
    let h = rect.3.clamp(min_h.min(work_h).max(1), work_h);
    let x = rect.0.clamp(wl, wr - w);
    let y = rect.1.clamp(wt, wb - h);
    (x, y, w, h)
}

/// 主窗口上一次的矩形与最大化状态，按逻辑像素写回 `window_state.ini`。
///
/// 连"量这组坐标时那块屏的缩放"一起存（与悬浮窗 `[floating] pos_x/pos_y` 同为逻辑像素）：
/// 还原按存档里那个倍数换回物理像素，不依赖"建完窗问到的 DPI" —— 多屏缩放不同时那一问
/// 会问到错误的屏。
///
/// 最小化时不写：那一拍的 `GetWindowRect` 是 (-32000, -32000) 那一套，存下去下次启动
/// 窗口就在屏幕外（而且没有入口能把它拖回来）。
pub(crate) fn save_main_geometry(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return;
        }
        let zoomed = IsZoomed(hwnd).as_bool();
        // 存档与"这一趟的最大化意图"在这一处对齐：拖到屏幕顶自动最大化那种收尾只走
        // `WM_EXITSIZEMOVE`，`WM_SIZE` 那一拍在拖拽循环里被跳过了，不在这记一笔，
        // 下一次还原就会拿着旧档位判断"没换档"而不写。
        MAIN_MAXIMIZED.store(zoomed, std::sync::atomic::Ordering::Relaxed);
        // 最大化时 `GetWindowRect` 给的是最大化矩形，正常位置沿用上一次存档里那份。
        let mut st = focusflow_core::window_state::load().unwrap_or_else(MainWindowState::defaults);
        if !zoomed {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_err() {
                tracing_note("主窗口几何读不出来，这次没有写回 window_state.ini");
                return;
            }
            let scale = dpi_scale_of(hwnd);
            st.left = (rc.left as f64 / scale).round();
            st.top = (rc.top as f64 / scale).round();
            st.width = ((rc.right - rc.left) as f64 / scale).round();
            st.height = ((rc.bottom - rc.top) as f64 / scale).round();
            // 这组逻辑坐标是在"这块屏这个缩放"下量的；还原时按同一个倍数换回物理像素。
            st.scale = scale;
        }
        st.maximized = zoomed;
        if let Err(e) = focusflow_core::window_state::save(&st) {
            // 写失败就是"下次启动跳回上一次的位置"——用户会以为是软件不稳。
            tracing_note(&format!(
                "主窗口位置没能写回 window_state.ini（{e}）：下次启动会回到上一次存下的位置"
            ));
        }
    }
}

/// 可缩放边框的厚度（DIP）：与系统同一个口径（`SM_CXSIZEFRAME + SM_CXPADDEDBORDER`），
/// 否则高 DPI 下手指按在边上却拖不动。
pub(crate) fn frame_thickness(hwnd: HWND) -> (f32, f32) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let s = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let fx = unsafe {
        GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    };
    let fy = unsafe {
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    };
    (fx as f32 / s, fy as f32 / s)
}

/// window-vibrancy 只收 `raw_window_handle::HasWindowHandle`；原生窗口手里只。
pub(crate) struct HwndWrap(HWND);

impl raw_window_handle::HasWindowHandle for HwndWrap {
    fn window_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        let raw = raw_window_handle::Win32WindowHandle::new(
            std::num::NonZeroIsize::new(self.0 .0 as isize)
                .ok_or(raw_window_handle::HandleError::Unavailable)?,
        );
        Ok(unsafe {
            raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(
                raw,
            ))
        })
    }
}

/// 贴系统材质：成功就整窗透明 + 卡片半透明；失败（Win10 / 远程桌面 / 关了透明效果）
/// 就保持不透明深色 —— 与旧 Tauri 版的 `apply_window_vibrancy` 同一口径。
///
/// 注意：让整窗透明只是手段，材质真透得出来才算成功（返回值说的就是这件事）。
pub(crate) fn apply_glass(hwnd: HWND) -> bool {
    // 测试钩子：Win10 / 远程桌面 / 关掉透明效果时拿不到 Mica，走的是不透明那一档。
    // 有了它，自动化才能把那条路也跑一遍 —— 否则"退回档也能看"永远只是一句话。
    if std::env::var("FOCUSFLOW_NO_GLASS").is_ok() {
        tracing_note("FOCUSFLOW_NO_GLASS：强制不走 Mica/DComp，走不透明档");
        apply_title_theme(hwnd);
        return false;
    }
    if window_vibrancy::apply_mica(HwndWrap(hwnd), Some(true)).is_err() {
        tracing_note("Mica 不可用，退回不透明深色");
        apply_title_theme(hwnd);
        return false;
    }
    // 标题栏深浅跟着 `[gui] theme` 走 —— 浅色界面顶着一条深色标题栏是最扎眼的不一致。
    apply_title_theme(hwnd);
    extend_frame(hwnd);
    tracing_note("Mica 已启用");
    true
}

/// 把 DWM 的玻璃区域铺满整个窗口。拆掉原生标题条之后这件事要**在尺寸变化后重做**：
/// 背板只按上一次调用时的窗口矩形铺，最大化/拉伸后旧背板会留在原地，屏上就是
/// "页面底色只铺到旧窗口右边、其余一片黑"。
pub(crate) fn extend_frame(hwnd: HWND) {
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

/// 逼 DWM 按**当前**窗口矩形重算 Mica 背板。
///
/// 实测：拆掉原生标题条之后，重设 `SYSTEMBACKDROP_TYPE`、重贴扩展边框、cloak、
/// `SWP_FRAMECHANGED`、重建交换链都不会让背板跟着新尺寸走；只有窗口重新"显示"一次
/// 才会重算。所以藏一下再显示（同一个消息里，通常不会真的闪一帧），再把前台还给它 ——
/// `ShowWindow(SW_SHOW)` 本身不激活窗口。
pub(crate) fn fix_backdrop(hwnd: HWND) {
    if BACKDROP_FIX.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let was_fg = unsafe { GetForegroundWindow() } == hwnd;
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    if was_fg {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
    BACKDROP_FIX.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// 标题栏深浅（DWM 的 immersive dark mode）。
///
/// 贴材质时调一次，主题切换时再调一次：否则浅色界面会顶着一条深色标题栏。
/// 注：这条只影响**非客户区**（标题栏、边框），客户区是自己画的。
pub(crate) fn apply_title_theme(hwnd: HWND) {
    let dark: u32 = u32::from(theme_name().trim() == "dark");
    unsafe {
        let set = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const core::ffi::c_void,
            4,
        );
        tracing_note(&format!("标题栏深浅已设置（dark={dark}）：{set:?}"));
    }
}
