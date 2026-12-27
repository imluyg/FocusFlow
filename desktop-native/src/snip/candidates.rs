//! 窗口清单（单击选窗口 / 悬停预览）（从 `snip.rs` 抽出，逻辑未改）。
//!
//! 枚举可见窗口并记下 DWM 那份「看见的边界」（`GetWindowRect` 还带着透明可调边框，照它截会多带一截
//! 桌面）；命中时只排掉截图覆盖层本身与桌面（Progman/WorkerW），再把探出屏幕的那部分夹回虚拟屏幕。
use super::*;

// ===== 窗口清单（单击选窗口 / 悬停预览）=====

pub(super) fn collect_candidates() -> Vec<Candidate> {
    if let Ok(mut v) = SNIP_HITS.lock() {
        v.clear();
    }
    unsafe {
        let _ = EnumWindows(Some(collect_hit), LPARAM(0));
    }
    SNIP_HITS.lock().map(|v| v.clone()).unwrap_or_default()
}

pub(super) unsafe extern "system" fn collect_hit(hwnd: HWND, _l: LPARAM) -> BOOL {
    let mut rc = RECT::default();
    unsafe {
        // DWM 那份边界才是"看见的那块"：GetWindowRect 还带着一圈透明的可调边框，
        // 照它截会在窗口外面多带一截桌面。拿不到（非合成窗口）才退回窗口矩形。
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
    }
    let mut cbuf = [0u16; 64];
    let cn = unsafe { GetClassNameW(hwnd, &mut cbuf) }.max(0) as usize;
    let class = String::from_utf16_lossy(&cbuf[..cn]);
    if let Ok(mut v) = SNIP_HITS.lock() {
        let cloaked = unsafe {
            let mut value = 0u32;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut value as *mut u32 as *mut core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && value != 0
        };
        v.push(Candidate {
            visible: unsafe { IsWindowVisible(hwnd) }.as_bool(),
            cloaked,
            rect: (rc.left, rc.top, rc.right, rc.bottom),
            class,
        });
    }
    TRUE
}

/// 从候选里挑第一个"可见的、还有面积的、罩住光标"的窗口矩形，并夹回虚拟屏幕。
///
/// 只排掉截图覆盖层自己：它全屏、在最上面，不排掉就会每次都挑中蒙版本身。不能按整个进程号排 ——
/// 用户屏幕上完全可能摆着 FocusFlow 自己的主窗口/悬浮窗/贴图，点它们时应选中那块窗口，
/// 而不是越过它去选 Z 序下层的别的程序。
/// 夹回虚拟屏幕是因为窗口可以探出屏幕外（负原点的副屏、被拖出界的窗口），探出去的那部分
/// 屏幕上根本没有像素可截。夹完没有面积可截就接着往下找。
pub(super) fn window_hit(
    candidates: &[Candidate],
    screen: (i32, i32, i32, i32),
    x: i32,
    y: i32,
) -> Option<(i32, i32, i32, i32)> {
    for c in candidates {
        if c.class.eq_ignore_ascii_case(OVERLAY_CLASS) || !c.visible || c.cloaked {
            continue;
        }
        // 桌面本身不是"一个窗口"：单击壁纸在快速模式里会被当成整屏选区，
        // 直接存一张图并把剪贴板盖掉。跳过它，没别的窗口就落到 Cancel。
        if c.class.eq_ignore_ascii_case("Progman") || c.class.eq_ignore_ascii_case("WorkerW") {
            continue;
        }
        let (l, t, r, b) = c.rect;
        if r - l < 2 || b - t < 2 {
            continue;
        }
        if x < l || x >= r || y < t || y >= b {
            continue;
        }
        let l = l.max(screen.0);
        let t = t.max(screen.1);
        let r = r.min(screen.2);
        let b = b.min(screen.3);
        if r - l < 2 || b - t < 2 {
            continue;
        }
        return Some((l, t, r, b));
    }
    None
}

/// 客户区点 -> 命中的候选窗口（返回的也是客户区坐标，直接当亮区画）。
pub(super) fn hover_at(
    hits: &[Candidate],
    origin: (i32, i32),
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
) -> Option<(i32, i32, i32, i32)> {
    let screen = (origin.0, origin.1, origin.0 + cw, origin.1 + ch);
    window_hit(hits, screen, origin.0 + x, origin.1 + y).map(|(l, t, r, b)| {
        clamp_rect(
            (l - origin.0, t - origin.1, r - origin.0, b - origin.1),
            cw,
            ch,
        )
    })
}
