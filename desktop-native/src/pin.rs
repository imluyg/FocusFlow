//! 贴图（pin）：把截图那一步烤好的 BGRA 摆到桌面上（从 `main.rs` 抽出，逻辑未改）。
//!
//! 贴图不落盘、不回头解码 PNG；滚轮按档位缩放（不是连乘），角标显示一秒二，关不掉就夹回工作区。
//! 会话里最多 `PIN_MAX_COUNT` 张，`close_all_pins` 是退出与「全部关闭」共用的一条。
use crate::*;

// ===== 贴图（pin） =====

/// 一张贴图：内存里那份烤好的 BGRA。贴图自己不落盘、也不回头解码 PNG ——
/// 截图那一步已经存过一次，这里只是把同一份像素再摆到桌面上。
#[derive(Clone)]
pub(crate) struct PinImage {
    pub(crate) hwnd: isize,
    pub(crate) img: Vec<u8>,
    pub(crate) w: i32,
    pub(crate) h: i32,
    /// 缩放档：滚轮按 [`PIN_ZOOM_STEPS`] 走档（不是连乘），夹在 [`PIN_MIN_SCALE`]..=[`PIN_MAX_SCALE`]。
    pub(crate) scale: f32,
    /// 缩放角标的显示起点：`None` = 不显示。滚轮每按一下重开一秒二。
    pub(crate) badge: Option<std::time::Instant>,
    /// 滚轮零头（单位：档）。高精度滚轮/触摸板一条 `WM_MOUSEWHEEL` 的 delta 未必是
    /// 120 的整数倍（30/60 之类），先攒在这里，累计够一整档才真的缩放 —— 否则轻轻
    /// 一滚每来一条消息就跳一整档，很快顶到上下限。
    pub(crate) wheel_accum: f32,
}

/// 正在被拖的那一张：窗口、按下时的窗口左上角、按下时的光标坐标。
///
/// 三格**全是屏幕坐标**。光标那一格不能记客户区坐标：窗口跟着光标走，客户区原点也在走，
/// 拿它当基准等于每挪一次就换一次坐标系 —— 窗口会在"该在的位置"与"按下时那一格"之间
/// 来回跳，屏上看到的就是拖动时一直在抖/闪（量法见 `dragging_a_pin_follows...` 那条探针）。
#[derive(Clone, Copy)]
pub(crate) struct PinDrag {
    pub(crate) hwnd: isize,
    pub(crate) origin: (i32, i32),
    pub(crate) press: (i32, i32),
    /// 上一次已经摆到的窗口左上角：高回报率鼠标在同一像素上会连着来好几条，
    /// 目标没变就不必再 `SetWindowPos` 一次。
    pub(crate) last: (i32, i32),
}

/// 截图出图那一句（成与败都出一句）：`snip` 把它填在这里，`WM_SNIP_NOTE` 让主窗口的 wndproc
/// 取走挂进状态读数那一行。旧 Webview 版是主窗口一个 toast 说同样的事——同一处地方已经在显示
/// "周报已生成 / 备份失败：…"，他要问"刚才那张去哪了"也是在那儿看。
pub(crate) static SNIP_NOTE: Mutex<Option<String>> = Mutex::new(None);

/// 把一句话递给主窗口的状态读数。`target` 是主窗口：截图覆盖层各处都是被它拉起来的
/// （`snip::start(hwnd, ..)` 传进来的就是它）。句柄为空（测试里那条独立会话）就什么都不做。
///
/// 走"填一格 + 投一条"而不是直接改 `App`：覆盖层的 wndproc 与主窗口跑在同一条线程上，
/// 正在处理自己消息的时候去改别人的状态就是重入——这套代码里已经吃过一次锁重入的亏。
pub(crate) fn note_snip_result(target: HWND, line: String) {
    unsafe {
        if target.0.is_null() {
            return;
        }
        if let Ok(mut q) = SNIP_NOTE.lock() {
            *q = Some(line);
        }
        let _ = PostMessageW(Some(target), WM_SNIP_NOTE, WPARAM(0), LPARAM(0));
    }
}

/// 桌面上开着的贴图。用 `Vec` 而不是 `HashMap`：`Mutex::new(Vec::new())` 才进得了 static。
pub(crate) static PINS: Mutex<Vec<PinImage>> = Mutex::new(Vec::new());
/// 屏上探针共用的串行锁：两条都会动**真实光标**、都往桌面上盖真窗口。
/// 并行跑时那条全屏覆盖层会把贴图挡在后面 —— 悬停判据于是假红（实测过）。
///
/// 这里用 `allow(dead_code)` 而不是"只在测试构建里存在"那个属性：main.rs 有一条守卫用例
/// 按文件里**第一次出现**那个属性来界定"生产代码到此为止"，在生产区中间写它（连注释里
/// 写出那个字面量都不行）会把它的扫描截短，两条不相干的用例一起红（实测踩过）。
#[allow(dead_code)] // 只有测试里的探针取它
pub(crate) static SCREEN_PROBE: Mutex<()> = Mutex::new(());
/// 取探针锁：前一位可能 panic 过，中毒不该把这一位也判死。
#[allow(dead_code)] // 同上
pub(crate) fn probe_guard() -> std::sync::MutexGuard<'static, ()> {
    SCREEN_PROBE.lock().unwrap_or_else(|e| e.into_inner())
}
pub(crate) static PIN_DRAG: Mutex<Option<PinDrag>> = Mutex::new(None);

/// 只清掉属于这个窗口的拖动状态。失去鼠标捕获/窗口销毁时调用：此时不会再有
/// `WM_LBUTTONUP` 送来，留着旧状态会让鼠标以后只要移过贴图就继续把它拖走。
pub(crate) fn clear_pin_drag_for(hwnd: isize) {
    if let Ok(mut drag) = PIN_DRAG.lock() {
        if drag.is_some_and(|d| d.hwnd == hwnd) {
            *drag = None;
        }
    }
}

/// 悬停在哪张贴图上：只有它显示 ✕（旧 Webview 版同一口径 —— 不悬停时不拿关闭按钮抢画面）。
pub(crate) static PIN_HOVER: Mutex<Option<isize>> = Mutex::new(None);

/// ✕ 的边长，以及它离右上角的内缩。
pub(crate) const PIN_CLOSE_SIZE: i32 = 24;
pub(crate) const PIN_CLOSE_INSET: i32 = 2;
/// 缩放角标显示多久（毫秒）：旧 Webview 版是 1.2 秒，跟着它。
pub(crate) const PIN_BADGE_MS: u32 = 1200;
/// 那个一次性定时器 id（`0x5042` = 'PB'）：时间到就重画一次，把角标抹掉。
pub(crate) const PIN_BADGE_TIMER: usize = 0x5042;

/// DIP → 物理像素。贴图的图像是 1:1 像素，只有 chrome（✕ 与角标）按屏 DPI 缩放。
pub(crate) fn dip_px(dip: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    ((dip as f32) * dpi as f32 / 96.0).round() as i32
}

/// ✕ 的落点（客户区左上角 + 边长）。图太小放不下就缩着贴，缩到 1 像素也仍在右上角，
/// 不许算出负坐标 —— 负坐标的按钮永远点不到，等于把这条退路偷偷关掉。
pub(crate) fn pin_close_box(w: i32, h: i32, dpi: u32) -> (i32, i32, i32, i32) {
    let side = dip_px(PIN_CLOSE_SIZE, dpi)
        .min((w / 3).max(1))
        .min((h / 3).max(1))
        .max(1);
    let inset = dip_px(PIN_CLOSE_INSET, dpi)
        .min((w - side).max(0))
        .min((h - side).max(0));
    (w - side - inset, inset, side, side)
}

/// 缩放角标在客户区里的整份布局（框、实际字号、文字起点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PinBadgeLayout {
    pub rect: (i32, i32, i32, i32),
    pub font_px: i32,
    pub text_pos: (i32, i32),
}

/// 缩放角标的布局：常规图上保持 96 DPI 的 `4 / (ch-26) / 74 / (ch-4)`、16px 字
/// 与 `(10, ch-22)` 起点；但**小图/高 DPI** 下宽高必须一起参与夹取。
///
/// 旧实现只看 `ch`（高），框宽固定 74 DIP、起点固定向右下偏移：40×20 的小贴图
/// 得到 `(4,-6,74,16)`，上边与右边都伸出客户区，GDI 把框和「100%」文字裁成半截，
/// 用户看不到当前缩放档。这里：
/// - 框先按图宽/图高缩到能放下，四边都留在 `[0,w] × [0,h]`；
/// - 字号同时受框高与文字可用宽限制（ASCII 按 0.7em、非 ASCII 按 1em 保守估宽），
///   保证 `text_pos` 非负且 `text_pos.y + font_px <= h`；
/// - 小图即使字号缩到几像素，也至少有 1px 的可画角标/文字，不产生负坐标。
pub(crate) fn pin_badge_layout(w: i32, h: i32, dpi: u32, text: &str) -> PinBadgeLayout {
    let w = w.max(1);
    let h = h.max(1);
    // 横向：优先左内缩 4 DIP、右缘在 74 DIP（宽 70）；放不下就占满可用宽并从 0 开始。
    let rect_w = dip_px(70, dpi).min(w).max(1);
    let left = dip_px(4, dpi).min(w - rect_w).max(0);
    let right = left + rect_w;
    // 纵向：优先底内缩 4 DIP、高 22 DIP；图比 26 DIP 还矮时占满整高。
    let rect_h = dip_px(22, dpi).min(h).max(1);
    let bottom = (h - dip_px(4, dpi)).max(rect_h).min(h);
    let top = bottom - rect_h;

    let desired_font = dip_px(16, dpi).max(1);
    // 文字左右留白随框宽一起缩，极窄时不超过框宽的四分之一。
    let left_pad = dip_px(6, dpi).min(rect_w / 4);
    let right_pad = dip_px(4, dpi).min(rect_w / 4);
    let avail_w = (rect_w - left_pad - right_pad).max(1);
    // 以 1/20 em 为单位估一行文字宽度：ASCII 14（0.7em，覆盖数字/% 的 YaHei 宽度），
    // 其它字符 20（1em）。只用于缩字号上界，宁可略小也不让文字越出角标框。
    let mut units20: i64 = 0;
    for ch in text.chars() {
        units20 += if ch.is_ascii() { 14 } else { 20 };
    }
    let width_fit = (i64::from(avail_w) * 20 / units20.max(1)).max(1);
    let font_px = i64::from(desired_font)
        .min(i64::from(rect_h))
        .min(width_fit)
        .max(1) as i32;
    let x = left + left_pad;
    // 常规位置为顶上内缩 4 DIP；字号占满框高时去掉顶距，保证 y + font <= bottom <= h。
    let top_pad = dip_px(4, dpi).min((rect_h - font_px).max(0));
    let y = top + top_pad;
    PinBadgeLayout {
        rect: (left, top, right, bottom),
        font_px,
        text_pos: (x, y),
    }
}

/// 角标上的字：`125%`（四舍五入到整百分点）。
pub(crate) fn pin_badge_text(scale: f32) -> String {
    format!("{}%", (scale * 100.0).round() as i32)
}

/// 放大之后把窗口拉回工作区，让右上角那颗 ✕ 还够得着。
///
/// 只夹"够得着"这一件事：贴住边就停，不强行整窗可见 —— 一张比屏还高的贴图本来就该
/// 能贴着上沿放，把整窗硬塞进来会让用户以为贴图跑掉了。
///
/// 比工作区还宽时左右不可能同时可见：优先贴住右沿（✕ 在右上角），左边允许出界。
pub(crate) fn pin_keep_close_visible(
    pos: (i32, i32),
    size: (i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32) {
    let mut x = pos.0;
    let mut y = pos.1;
    if size.0 <= work.2 - work.0 {
        // 装得下：夹回工作区，左右都不出界。
        if x + size.0 > work.2 {
            x = work.2 - size.0;
        }
        if x < work.0 {
            x = work.0;
        }
    } else {
        // 比工作区还宽：左右不可能同时可见。优先保右上角那颗 ✕（贴图可以左边出界）；
        // 旧写法先右对齐再夹回左边，结果 ✕ 永远在屏外，这颗按钮等于不存在。
        x = work.2 - size.0;
    }
    if y + size.1 > work.3 {
        y = work.3 - size.1;
    }
    if y < work.1 {
        y = work.1;
    }
    (x, y)
}

/// 窗口所在显示器的**工作区**（已经扣掉任务栏那一条）。贴图夹取与主窗口几何还原共用。
pub(crate) fn work_area_near_window(hwnd: HWND) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut mi = mi;
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            );
        }
        (
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        )
    }
}

/// 缩放的两个界**由档表首末导出**（[`PIN_ZOOM_STEPS`]）：写成两个字面量迟早会和档表漂开，
/// 漂开之后的症状是"滚到顶了，可界还没到"。
pub(crate) const PIN_MIN_SCALE: f32 = PIN_ZOOM_STEPS[0];
pub(crate) const PIN_MAX_SCALE: f32 = PIN_ZOOM_STEPS[PIN_ZOOM_STEPS.len() - 1];
/// 同时最多几张：每张都是一份完整像素，拍个上限免得贴满桌面后吃光内存。
pub(crate) const PIN_MAX_COUNT: usize = 12;

pub(crate) fn pin_find(hwnd: isize) -> Option<PinImage> {
    PINS.lock()
        .ok()
        .and_then(|v| v.iter().find(|p| p.hwnd == hwnd).cloned())
}

/// 开一张贴图：置顶、不进任务栏（toolwindow）、按住拖动、滚轮缩放、Esc / 右键关掉这一张。
pub(crate) fn open_pin(
    img: Vec<u8>,
    w: i32,
    h: i32,
    x: i32,
    y: i32,
) -> std::result::Result<HWND, String> {
    unsafe {
        if PINS.lock().map(|v| v.len()).unwrap_or(0) >= PIN_MAX_COUNT {
            tracing_note(&format!("贴图 pin-skip 已到上限 {PIN_MAX_COUNT} 张"));
            return Err(format!(
                "贴图最多同时钉 {PIN_MAX_COUNT} 张，先关掉几张（右键）再试"
            ));
        }
        let hinst = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let cls = HSTRING::from("FocusFlowPin");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pin_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            &cls,
            &HSTRING::from("FocusFlow 贴图"),
            WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        );
        match created {
            Ok(pin_hwnd) => {
                if let Ok(mut v) = PINS.lock() {
                    v.push(PinImage {
                        hwnd: pin_hwnd.0 as isize,
                        img,
                        w,
                        h,
                        scale: 1.0,
                        badge: None,
                        wheel_accum: 0.0,
                    });
                }
                let _ = SetFocus(Some(pin_hwnd));
                tracing_note(&format!("贴图 pin-open {w}x{h} at {x},{y}"));
                // 把 ✕ 的尺寸与角标时长告诉外面：验收脚本按这一行找那颗按钮，
                // 不自己抄第二把尺子（这仓里"同一个常量写两遍"栽过不止一次）。
                let dpi = GetDpiForWindow(pin_hwnd);
                tracing_note(&format!(
                    "贴图 pin-chrome close_size={} close_inset={} badge_ms={PIN_BADGE_MS}",
                    dip_px(PIN_CLOSE_SIZE, dpi),
                    dip_px(PIN_CLOSE_INSET, dpi)
                ));
                Ok(pin_hwnd)
            }
            Err(e) => {
                tracing_note(&format!("贴图 pin-fail 建窗失败：{e}"));
                Err(format!("建贴图窗口失败：{e}"))
            }
        }
    }
}

/// 滚轮走的是**档位**，不是"当前档 ×1.1"：连乘会让 100% 越走越回不去
/// （1.0 → 1.1 → 退一格是 0.99），而"图上一行像素＝屏上一行像素"这一档恰恰是最该能落准的。
/// 旧 Webview 版给的就是一串含 1.0 的离散档，这里按同一口径搬回来。
pub(crate) const PIN_ZOOM_STEPS: [f32; 13] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0, 3.0, 4.0,
];

/// 从 `current` 往上/下走 `notches` 格，一格＝**该方向上相邻的那一档**。
/// 值不在档上时（旧档位留下的、手改配置的、浮点误差的）先走到它前面的那一档，而不跨过——
/// 所以从 0.99 往上一格是 1.0，"退一格回到 100%"这句话现在是真的。
/// 首末两档就是 [`PIN_MIN_SCALE`] 与 [`PIN_MAX_SCALE`]，滚到头上停住。
pub(crate) fn pin_next_scale(current: f32, notches: f32) -> f32 {
    let steps = notches.abs().round().max(1.0) as usize;
    let top = PIN_MAX_SCALE;
    let bottom = PIN_MIN_SCALE;
    let mut v = current;
    for _ in 0..steps {
        v = if notches >= 0.0 {
            PIN_ZOOM_STEPS
                .iter()
                .copied()
                .find(|s| *s > v + 1e-6)
                .unwrap_or(top)
        } else {
            PIN_ZOOM_STEPS
                .iter()
                .copied()
                .rev()
                .find(|s| *s < v - 1e-6)
                .unwrap_or(bottom)
        };
    }
    v
}

/// 收下这条滚轮消息的 `notches`（`delta / 120`），累计进上一轮留下的零头 `accum`，
/// 交回 `(这次该走的整档数, 新零头)`。
///
/// 零头按符号保留在 `(-1, 1)` 里：往上滚 0.25 四次正好走一档；回到 0 不缩放；
/// 走「0.9 再往回 0.2」只剩 0.7 零头，不会把之前攒的抵成一次反向跳档。
/// 真按一整档滚（±1.0）仍是一格，与 [`pin_next_scale`] 的旧口径一致。
pub(crate) fn pin_wheel_steps(accum: f32, notches: f32) -> (i32, f32) {
    let total = accum + notches;
    let steps = total.trunc();
    (steps as i32, total - steps)
}

/// 把滚轮消息记到某张贴图头上：返回 `(当前缩放档, 这次该走几档)`；窗口不在名册里返回 `None`。
pub(crate) fn pin_take_wheel(hwnd: isize, notches: f32) -> Option<(f32, i32)> {
    let mut v = PINS.lock().ok()?;
    let item = v.iter_mut().find(|x| x.hwnd == hwnd)?;
    let (steps, rest) = pin_wheel_steps(item.wheel_accum, notches);
    item.wheel_accum = rest;
    Some((item.scale, steps))
}

/// 某档缩放下的窗口尺寸（像素）。至少 1×1，否则窗口建不出来、图也画不出。
pub(crate) fn pin_scaled_size(w: i32, h: i32, scale: f32) -> (i32, i32) {
    (
        ((w as f32 * scale).round() as i32).max(1),
        ((h as f32 * scale).round() as i32).max(1),
    )
}

pub(crate) fn pin_set_scale(hwnd: HWND, scale: f32) {
    let Some(p) = pin_find(hwnd.0 as isize) else {
        return;
    };
    if let Ok(mut v) = PINS.lock() {
        if let Some(item) = v.iter_mut().find(|x| x.hwnd == hwnd.0 as isize) {
            item.scale = scale;
        }
    }
    let (w, h) = pin_scaled_size(p.w, p.h, scale);
    unsafe {
        let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
        // 放大后右上角的 ✕ 可能顶到屏幕外：把窗口拉回工作区，让那颗按钮还够得着。
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let (nx, ny) =
            pin_keep_close_visible((rc.left, rc.top), (w, h), work_area_near_window(hwnd));
        if nx != rc.left || ny != rc.top {
            let _ = SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
            tracing_note(&format!("贴图 pin-move 为保证 ✕ 可见挪到 {nx},{ny}"));
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 验收钩子：开 N 张合成贴图（棋盘格）。数窗口、验「关掉所有贴图」与「贴图不落盘」用它，
/// 不需要真去拖一次框。
pub(crate) fn open_test_pins(count: usize) {
    let (w, h) = (120i32, 80i32);
    for i in 0..count {
        let mut img = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let on = ((x / 12) + (y / 12) + i as i32) % 2 == 0;
                let px: [u8; 4] = if on {
                    [0x5B, 0x9C, 0xF7, 0xFF]
                } else {
                    [0x1F, 0x28, 0x3B, 0xFF]
                };
                let o = ((y * w + x) * 4) as usize;
                img[o..o + 4].copy_from_slice(&px);
            }
        }
        let _ = open_pin(img, w, h, 420 + (i as i32) * 40, 320 + (i as i32) * 30);
    }
}

/// 关掉所有贴图（设置页那一行 / 验收钩子）。已存的 PNG 一个字都不动。
pub(crate) fn close_all_pins() -> usize {
    let list: Vec<isize> = PINS
        .lock()
        .map(|v| v.iter().map(|p| p.hwnd).collect())
        .unwrap_or_default();
    let n = list.len();
    for raw in list {
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut core::ffi::c_void));
        }
    }
    tracing_note(&format!("贴图 pin-close-all {n}"));
    n
}
