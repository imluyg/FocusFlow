//! 浮动卡片的位置与显示器判定（从 `floating.rs` 抽出，逻辑未改）。
//!
//! 落点、长高让位、锚点、跨屏与任务栏：一张卡片放在哪、长高往哪边顶、被拖走之后还认不认。
//! 判据一句话：用户放好的位置优先，被任务栏盖住用层级解决而不是改坐标。
use super::*;

pub(super) unsafe fn get_rect(hwnd: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe { wm::GetWindowRect(hwnd, &mut rc).is_ok() }.then_some(rc)
}

/// 一块屏幕的**整屏**矩形（`MONITORINFO.rcMonitor`），物理像素，另带工作区四条边。
///
/// 落点与"长高让位"都按整屏问；工作区只用来判断"这张卡片压没压在任务栏那一条上"，
/// 压着就改层级、不改坐标。任务栏可能停在上/下/左/右任一边，所以四条边都要留。
///
/// ⚠ 口径变更（2026-10-27 深夜他实测报的）：把卡片放到任务栏那一条上，它自己跑了 ⇒
/// "别乱动我放的位置"优先，"被任务栏盖住"那一格由 [`keep_above_bar`] 用层级解决。
/// 上一版把尺子换成工作区（`30aa624`）确实让卡片不再落进带里，代价是用户放好的位置会被
/// 启动与长高两条路悄悄抬走 —— 按现量撤回。没有停靠条的那块屏 `rcWork == rcMonitor`，
/// 所以 `bar_bottom` 那一格在那儿永远不会判成"压在栏上"。
#[derive(Clone, Copy)]
pub(super) struct Mon {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
    /// 工作区四条边（物理像素）：停靠条占掉的那一条就在整屏与它之间。
    pub(super) work_left: i32,
    pub(super) work_top: i32,
    pub(super) work_right: i32,
    pub(super) work_bottom: i32,
}

pub(super) unsafe fn monitor_at(px_x: i32, px_y: i32, flags: g::MONITOR_FROM_FLAGS) -> Option<Mon> {
    unsafe {
        let hmon = g::MonitorFromPoint(POINT { x: px_x, y: px_y }, flags);
        // MONITORINFO 靠 cbSize 自报版本，没有可用的 Default，先清零。
        let mut mi: g::MONITORINFO = std::mem::zeroed();
        mi.cbSize = core::mem::size_of::<g::MONITORINFO>() as u32;
        if hmon.is_invalid() || !g::GetMonitorInfoW(hmon, &raw mut mi).as_bool() {
            return None;
        }
        Some(Mon {
            x: mi.rcMonitor.left,
            y: mi.rcMonitor.top,
            w: (mi.rcMonitor.right - mi.rcMonitor.left).max(1),
            h: (mi.rcMonitor.bottom - mi.rcMonitor.top).max(1),
            work_left: mi.rcWork.left,
            work_top: mi.rcWork.top,
            work_right: mi.rcWork.right,
            work_bottom: mi.rcWork.bottom,
        })
    }
}

/// 离这个物理坐标最近的那块屏的整屏矩形；拿不到就退回主屏尺寸。
///
/// 退回那条只有 `SM_CXSCREEN`/`SM_CYSCREEN`（都是整屏），拿不到工作区，于是工作区按整屏
/// 填 ⇒ 那一刻不会去抢层级，但**也不会搬坐标**——宁可少压一层，不要乱动位置。
pub(super) fn nearest_monitor(px_x: i32, px_y: i32) -> Mon {
    unsafe { monitor_at(px_x, px_y, g::MONITOR_DEFAULTTONEAREST) }.unwrap_or_else(|| unsafe {
        let w = wm::GetSystemMetrics(wm::SM_CXSCREEN).max(1);
        let h = wm::GetSystemMetrics(wm::SM_CYSCREEN).max(1);
        Mon {
            x: 0,
            y: 0,
            w,
            h,
            work_left: 0,
            work_top: 0,
            work_right: w,
            work_bottom: h,
        }
    })
}

/// 卡片矩形有没有压到停靠条那一条（任务栏可能停在上/下/左/右任一边）。
pub(super) fn overlaps_taskbar(x: i32, y: i32, w: i32, h: i32, mon: &Mon) -> bool {
    x < mon.work_left || y < mon.work_top || x + w > mon.work_right || y + h > mon.work_bottom
}

/// 存过的坐标该落在哪：物理落点 `(x, y)` 与逻辑锚点 top。
pub(super) fn landed_position(
    x: f64,
    y: f64,
    scale: f64,
    mon: &Mon,
    win_w: f64,
    win_h: f64,
) -> (i32, i32, i32) {
    let (cx, cy) = fr::clamp_into_screen(
        x,
        y,
        &fr::Bounds {
            left: mon.x as f64 / scale,
            top: mon.y as f64 / scale,
            screen_w: mon.w as f64 / scale,
            screen_h: mon.h as f64 / scale,
            win_w,
            win_h,
        },
    );
    // 逻辑像素取整再乘倍数：`x as i32` 那种截断会让 1.5 倍屏上的落点比夹取值少半像素。
    let anchor = cy.round() as i32;
    (
        fr::px(cx.round() as i32, scale),
        fr::px(anchor, scale),
        anchor,
    )
}

/// 内容长高之后，这张卡片的 top 该落在哪（物理像素）。
pub(super) fn grown_top(anchor: i32, scale: f64, height: i32, mon: &Mon) -> i32 {
    fr::fit_top(
        fr::px(anchor, scale) as f64,
        height as f64,
        mon.y as f64,
        (mon.y + mon.h) as f64,
    ) as i32
}

/// 这一拍该用哪一个锚点（**逻辑像素**）。把判断从 `repaint` 里提出来，好让这几格有用例盯着。
///
/// - **别人搬走了**：矩形里的 top 既不是锚点那一行、也不是我们自己上一拍摆出去的那一格
///   ⇒ 认它，锚点跟着人走。不认的后果就是第十场量到的"拖到一半卡片自己跳回原高度"。
/// - **长高让位**：那一格正是我们自己摆的（`applied`）⇒ 别认，否则缩回时回不到用户放的那一行 ——
///   这是 [`ANCHOR_TOP`] 存在的理由，也是这条判断唯一不能顺手放宽的地方。
/// - **差不到 2 像素**：物理→逻辑→物理来回取整的误差，不是搬动（与 `pulled_position` 同一口径，
///   放宽到 1 像素就等于承认每拍挪一格的慢速漂移）。
/// - `applied == i32::MIN`（还没摆过）⇒ 不认：分不清是谁动的，宁可照锚点。
pub(super) fn anchor_now(cur_top: i32, anchor: i32, applied: i32, scale: f64) -> i32 {
    // 哨兵先挡掉：`cur_top - i32::MIN` 在 debug 里直接 panic、在 release 里**静默绕回**，
    // 绕回来的那个数看着像"差得很远"，于是这条判断就变成看运气的了。
    if applied == i32::MIN {
        return anchor;
    }
    // 差值按 i64 算：`cur_top` 与锚点/已摆值都来自外部（配置里的坐标、别的程序搬窗），
    // 两端相减可以超出 i32 —— 这里宁可算对，不要绕回。
    let d_anchor = cur_top as i64 - fr::px(anchor, scale) as i64;
    let d_applied = cur_top as i64 - applied as i64;
    if d_anchor.abs() >= 2 && d_applied.abs() >= 2 {
        (cur_top as f64 / scale).round() as i32
    } else {
        anchor
    }
}

/// 卡片的**逻辑**尺寸：重画那一拍与启动那一次钳位必须算同一个式子。
///
/// 两条路以前各写一遍自己的：宽的下限一边是 `MIN_W`（90）、一边是手写的 `40.0`；高的
/// 那一维一边抬到"至少和任务栏一样高"、一边根本没抬。后果是启动那次拿**较短**的高度去
/// 夹位置——大任务栏/缩放下卡片真高 64 而夹取按 48 算，存过的 `pos_y` 落在屏底以下，
/// 第一拍画出一截在屏外、下一拍真高度算出来才自己跳回去（正是「卡片自己跑位」那一族
/// 的形状），而手改 `width = 50` 的人每次启动都被按 40 而不是 90 夹。
pub(super) fn card_logical_size(
    width_cfg: f64,
    height_cfg: f64,
    rows: usize,
    taskbar_h: i32,
) -> (i32, i32) {
    // 宽的非有限值（手改 `inf`/`1e999`）以及 `1e12` 这类离谱大值：回落默认宽 / 夹到上限。
    // 直接 `as i32` 会饱和成 i32::MAX，与高度那条一样让 CreateDIBSection 永远失败。
    let width = if width_cfg.is_finite() {
        width_cfg.clamp(fr::MIN_W as f64, fr::MAX_DIM as f64) as i32
    } else {
        DEFAULT_W as i32
    };
    (
        width,
        // 高度取「配置值」与「内容需要值」的大者，再至少和任务栏一样高：两行内容 48
        // 正好对齐 100% 缩放下的任务栏，而分层窗口没有滚动条 —— 画不下就是看不见。
        fr::pill_height(height_cfg, rows).max(taskbar_h),
    )
}

/// 存档坐标该乘回的倍数：`pos_scale` 合理就用它，否则退回当前（建窗时是主屏）那一档。
///
/// 建窗那一刻窗口在 (0,0)，`GetDpiForWindow` 问到的永远是主屏；主屏 100%、卡片停在
/// 150% 副屏时，拿主屏倍数还原 150% 屏上存的逻辑坐标，落点会偏进另一块屏甚至屏幕外。
/// 旧配置没有 `pos_scale`，退回旧行为（当前倍数），不制造新的错位。
pub(super) fn saved_scale(pos_scale: f64, current: f64) -> f64 {
    if pos_scale.is_finite() && (0.5..=8.0).contains(&pos_scale) {
        pos_scale
    } else {
        current
    }
}

/// 初始位置：配置里的逻辑坐标；没存过就落右上角附近。
pub(super) fn initial_position(scale: f64) -> (i32, i32, i32) {
    let cfg = focusflow_core::config::instance();
    let x = cfg.get_float("floating", "pos_x", f64::NAN);
    let y = cfg.get_float("floating", "pos_y", f64::NAN);
    let has_saved = !x.is_nan() && !y.is_nan();
    // 存盘那块屏的倍数才是这对逻辑坐标的尺子；建窗时问到的只是主屏。
    let scale = if has_saved {
        saved_scale(cfg.get_float("floating", "pos_scale", f64::NAN), scale)
    } else {
        scale
    };
    // 卡片真宽必须跟着 `[floating] width` 走（与重画那一拍同一把尺子）。
    // 默认落点原来固定按 `DEFAULT_W + 16` 算 x，用户把宽度调大后整张卡片
    // 会从右侧伸出屏幕，而且 `ensure_visible_on_screen` 只在显示设置变化时才跑。
    let metric = fr::metric_from(&cfg.get("gui", "floating_metric"));
    let (win_w, win_h) = card_logical_size(
        cfg.get_float("floating", "width", DEFAULT_W),
        cfg.get_float("floating", "height", DEFAULT_H),
        fr::row_count(metric),
        taskbar_height_logical(scale),
    );
    if !has_saved {
        let sw = unsafe { wm::GetSystemMetrics(wm::SM_CXSCREEN) }.max(1) as f64;
        (
            fr::px(default_top_right_origin(sw / scale, win_w), scale),
            fr::px(60, scale),
            60,
        )
    } else {
        // 存过的坐标必须过一遍夹取：拔掉副屏再启动时那对数字可能整张落在屏幕之外，
        // 而卡片看不见就拖不到，界面上没有别的入口能把它召回来。
        let mon = nearest_monitor(
            fr::px(x.round() as i32, scale),
            fr::px(y.round() as i32, scale),
        );
        landed_position(x, y, scale, &mon, win_w as f64, win_h as f64)
    }
}

/// 无存档位置时右上角落点的逻辑 x：屏幕宽减卡片真宽与右侧留白，不小于 0。
pub(super) fn default_top_right_origin(screen_logical_w: f64, win_w: i32) -> i32 {
    (screen_logical_w - (win_w as f64 + 16.0)).max(0.0) as i32
}

/// 算出来的落点与现在这一刻差多少才算"真的需要搬"。
///
/// 落点要经过一次「物理→逻辑→取整→物理」的往返，倍数不是 1.0 时来回不一定严格相等；
/// 差一个像素就搬，等于每拍挪一像素的慢速漂移 —— 那正是"卡片自己跑位"。
pub(super) fn pulled_position(cur_x: i32, cur_y: i32, want_x: i32, want_y: i32) -> (i32, i32) {
    if (want_x - cur_x).abs() >= 2 || (want_y - cur_y).abs() >= 2 {
        (want_x, want_y)
    } else {
        (cur_x, cur_y)
    }
}

/// 卡片现在这个位置还看得见吗？看不见（或只剩一条边）就整张搬回最近那块屏。
///
/// 启动时那一次夹取只保得住启动那一刻：运行期拔掉那块屏，卡片就停在旧坐标上。
/// 这条可以每拍都跑 —— 已经"看得见"的位置原样返回，不会把用户放好的位置挪走。
///
/// # Safety
/// 必须在拥有 `hwnd` 的那个线程上调用。
pub(super) unsafe fn ensure_visible_on_screen(hwnd: HWND) -> bool {
    unsafe {
        let Some(rc) = get_rect(hwnd) else {
            return false;
        };
        let scale = scale_of(hwnd);
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let mon = nearest_monitor(rc.left, rc.top);
        let (x, y, _) = landed_position(
            rc.left as f64 / scale,
            rc.top as f64 / scale,
            scale,
            &mon,
            w as f64 / scale,
            h as f64 / scale,
        );
        let (x, y) = pulled_position(rc.left, rc.top, x, y);
        if x == rc.left && y == rc.top {
            return false;
        }
        let _ = wm::SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            wm::SWP_NOSIZE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
        );
        crate::tracing_note(&format!(
            "悬浮窗原本整个在屏幕之外（{}x{}），已搬回 ({},{})",
            rc.left, rc.top, x, y
        ));
        // 这一搬也是自己搬的：不登记的话，下一拍会把"拔屏找回"当成用户搬动而重设锚点。
        APPLIED_TOP.store(y, Ordering::SeqCst);
        true
    }
}

/// 把自己重新按到 topmost 队列的最前面：**不碰坐标、不碰大小、不抢焦点**。
///
/// 为什么每拍都要问一次：任务栏同为 topmost，谁后被按过谁就在上面 —— 只在 `WM_WINDOWPOSCHANGING`
/// 里答一次，等于赌"系统还会再问我们"，而卡片停在带里不动时它不再问。
///
/// # Safety
/// 必须在拥有 `hwnd` 的那个线程上调用。
pub(super) unsafe fn keep_above_bar(hwnd: HWND) {
    unsafe {
        let _ = wm::SetWindowPos(
            hwnd,
            Some(wm::HWND_TOPMOST),
            0,
            0,
            0,
            0,
            wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE,
        );
    }
}

pub(super) fn logical_position_value(physical: i32, scale: f64) -> i32 {
    (physical as f64 / scale).round() as i32
}
