//! 窗口过程（window procedure）：主窗口 `wndproc` 与贴图窗口 `pin_proc`。
//!
//! O1.1 从 `main.rs` 纯搬出、不改逻辑。两个回调都通过 crate 根上的 `app_ptr` / `pin_app`
//! 之类的状态工作；子模块能看见父模块的私有项与 `use` 别名，所以这里 `use crate::*;` 就够，
//! 除了这两个回调本身要 `pub(crate)`（`main.rs` 要拿它们注册窗口类）。
use crate::*;

pub(crate) unsafe extern "system" fn pin_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if let Some(p) = pin_find(hwnd.0 as isize) {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let mut info = BITMAPINFO::default();
                    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                    info.bmiHeader.biWidth = p.w;
                    info.bmiHeader.biHeight = -p.h;
                    info.bmiHeader.biPlanes = 1;
                    info.bmiHeader.biBitCount = 32;
                    info.bmiHeader.biCompression = BI_RGB.0;
                    // 画满客户区：窗口尺寸就是"原图 × 缩放档"，所以这里不需要再乘一遍。
                    let _ = StretchDIBits(
                        hdc,
                        0,
                        0,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        0,
                        0,
                        p.w,
                        p.h,
                        Some(p.img.as_ptr() as *const _),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                    let cw = rc.right - rc.left;
                    let ch = rc.bottom - rc.top;
                    let dpi = GetDpiForWindow(hwnd);
                    // 悬停才显示 ✕：贴图常常一排贴在桌面角落，常驻的关闭按钮会挡住图本身。
                    let hovered = PIN_HOVER
                        .lock()
                        .map(|h| *h == Some(hwnd.0 as isize))
                        .unwrap_or(false);
                    if hovered {
                        let (bx, by, bs, _) = pin_close_box(cw, ch, dpi);
                        let bg = CreateSolidBrush(COLORREF(0x0020_2020));
                        let oldb = SelectObject(hdc, bg.into());
                        let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00E0_E0E0));
                        let oldp = SelectObject(hdc, pen.into());
                        let _ = Rectangle(hdc, bx, by, bx + bs, by + bs);
                        let pad = (bs / 4).max(2);
                        let _ = MoveToEx(hdc, bx + pad, by + pad, None);
                        let _ = LineTo(hdc, bx + bs - pad, by + bs - pad);
                        let _ = MoveToEx(hdc, bx + bs - pad, by + pad, None);
                        let _ = LineTo(hdc, bx + pad, by + bs - pad);
                        SelectObject(hdc, oldp);
                        SelectObject(hdc, oldb);
                        let _ = DeleteObject(pen.into());
                        let _ = DeleteObject(bg.into());
                    }
                    // 缩放角标：只在滚轮之后的一秒二里出现（旧版同款，量完就自己抹掉）。
                    let show_badge = p
                        .badge
                        .map(|t| {
                            t.elapsed() < std::time::Duration::from_millis(PIN_BADGE_MS as u64)
                        })
                        .unwrap_or(false);
                    if show_badge {
                        let text = pin_badge_text(p.scale);
                        let badge = pin_badge_layout(cw, ch, dpi, &text);
                        let font = CreateFontW(
                            badge.font_px,
                            0,
                            0,
                            0,
                            FW_NORMAL.0 as i32,
                            0,
                            0,
                            0,
                            DEFAULT_CHARSET,
                            OUT_DEFAULT_PRECIS,
                            CLIP_DEFAULT_PRECIS,
                            CLEARTYPE_QUALITY,
                            DEFAULT_PITCH.0 as u32,
                            w!("Microsoft YaHei UI"),
                        );
                        let oldf = SelectObject(hdc, font.into());
                        let bg = CreateSolidBrush(COLORREF(0x0020_2020));
                        let oldb = SelectObject(hdc, bg.into());
                        let (bx0, by0, bx1, by1) = badge.rect;
                        let _ = Rectangle(hdc, bx0, by0, bx1, by1);
                        let null = GetStockObject(NULL_BRUSH);
                        let _ = SelectObject(hdc, null);
                        let _ = SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                        let _ = SetBkMode(hdc, TRANSPARENT);
                        let wide: Vec<u16> = text.encode_utf16().collect();
                        let (tx, ty) = badge.text_pos;
                        let _ = TextOutW(hdc, tx, ty, &wide);
                        SelectObject(hdc, oldb);
                        SelectObject(hdc, oldf);
                        let _ = DeleteObject(bg.into());
                        let _ = DeleteObject(font.into());
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                let cur = (
                    (l.0 & 0xFFFF) as i16 as i32,
                    ((l.0 >> 16) & 0xFFFF) as i16 as i32,
                );
                let mut cr = RECT::default();
                let _ = GetClientRect(hwnd, &mut cr);
                let (bx, by, bs, _) = pin_close_box(
                    cr.right - cr.left,
                    cr.bottom - cr.top,
                    GetDpiForWindow(hwnd),
                );
                let hovered = PIN_HOVER
                    .lock()
                    .map(|h| *h == Some(hwnd.0 as isize))
                    .unwrap_or(false);
                if hovered && cur.0 >= bx && cur.0 < bx + bs && cur.1 >= by && cur.1 < by + bs {
                    // 点 ✕ = 关掉这一张：与右键、Esc 是同一条退路，只多了一个看得见的入口。
                    // 只有按钮**画出来了**的那一张才认这一下 —— 否则用户想拖贴图、
                    // 按在右上角就把它关掉了，那是不存在的按钮咬人。
                    tracing_note("贴图 pin-close-btn 点了 ✕");
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                let _ = SetCapture(hwnd);
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                // 基准取**屏幕坐标**：客户区坐标会跟着窗口自己漂（见 `PinDrag` 那段）。
                let mut screen = POINT::default();
                let _ = GetCursorPos(&mut screen);
                let origin = (rc.left, rc.top);
                if let Ok(mut d) = PIN_DRAG.lock() {
                    *d = Some(PinDrag {
                        hwnd: hwnd.0 as isize,
                        origin,
                        press: (screen.x, screen.y),
                        last: origin,
                    });
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let cx = (l.0 & 0xFFFF) as i16 as i32;
                let cy = ((l.0 >> 16) & 0xFFFF) as i16 as i32;
                // 在拖：目标位置每一步都按**当前真实光标**重算，不用这条消息里的客户区坐标
                // —— 那两格是相对窗口当时的左上角算的，而窗口自己正被这条消息挪走。
                let mut dragging = false;
                let mut drag_to = None;
                if let Ok(mut g) = PIN_DRAG.lock() {
                    if let Some(d) = g.as_mut().filter(|d| d.hwnd == hwnd.0 as isize) {
                        dragging = true;
                        let mut screen = POINT::default();
                        if GetCursorPos(&mut screen).is_ok() {
                            let t = (
                                d.origin.0 + (screen.x - d.press.0),
                                d.origin.1 + (screen.y - d.press.1),
                            );
                            if t != d.last {
                                d.last = t;
                                drag_to = Some(t);
                            }
                        }
                    }
                }
                if dragging {
                    if let Some((x, y)) = drag_to {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    return LRESULT(0);
                }
                // 不在拖动：这一趟只判"光标是不是压在 ✕ 上"，压着才把按钮画出来。
                if pin_find(hwnd.0 as isize).is_none() {
                    return LRESULT(0);
                }
                let mut cr = RECT::default();
                let _ = GetClientRect(hwnd, &mut cr);
                let (bx, by, bs, _) = pin_close_box(
                    cr.right - cr.left,
                    cr.bottom - cr.top,
                    GetDpiForWindow(hwnd),
                );
                let over = cx >= bx && cx < bx + bs && cy >= by && cy < by + bs;
                let changed = PIN_HOVER
                    .lock()
                    .map(|mut h| {
                        let prev = *h;
                        *h = if over {
                            Some(hwnd.0 as isize)
                        } else if prev == Some(hwnd.0 as isize) {
                            None
                        } else {
                            prev
                        };
                        prev != *h
                    })
                    .unwrap_or(false);
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let changed = PIN_HOVER
                    .lock()
                    .map(|mut h| {
                        if *h == Some(hwnd.0 as isize) {
                            *h = None;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                // 只挂了一个定时器（角标到期重画），id 照样要对上：别的 WM_TIMER 不该被当成它。
                if w.0 == PIN_BADGE_TIMER {
                    let _ = KillTimer(Some(hwnd), PIN_BADGE_TIMER);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                clear_pin_drag_for(hwnd.0 as isize);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // 拖动途中被 Alt+Tab/别的窗口抢走捕获：收不到 WM_LBUTTONUP，
                // 必须在这里结束拖动，否则之后普通悬停也会把贴图跟着光标搬走。
                clear_pin_drag_for(hwnd.0 as isize);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let notches = (w.0 >> 16) as i16 as f32 / 120.0;
                // 高精度滚轮/触摸板的 delta 可以不足 120：先累计零头，攒够整档才缩放，
                // 不再每来一条小消息就跳一整档。
                if let Some((base, steps)) = pin_take_wheel(hwnd.0 as isize, notches) {
                    if steps != 0 {
                        let next = pin_next_scale(base, steps as f32);
                        pin_set_scale(hwnd, next);
                        // 角标开一秒二：缩放档只有配着数字才知道现在是多少。
                        if let Ok(mut v) = PINS.lock() {
                            if let Some(item) = v.iter_mut().find(|x| x.hwnd == hwnd.0 as isize) {
                                item.badge = Some(std::time::Instant::now());
                            }
                        }
                        let _ = SetTimer(Some(hwnd), PIN_BADGE_TIMER, PIN_BADGE_MS, None);
                        tracing_note(&format!(
                            "贴图 pin-scale {}%",
                            (next * 100.0).round() as i32
                        ));
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN if w.0 == 0x1B => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // 拖动中销毁窗口/句柄会被系统复用：这一张的拖动状态不能留给下一张。
                clear_pin_drag_for(hwnd.0 as isize);
                if let Ok(mut v) = PINS.lock() {
                    v.retain(|p| p.hwnd != hwnd.0 as isize);
                }
                // 悬停标记必须跟着清：句柄数值会被系统复用，留着它会让**下一张**贴图
                // 一开出来就顶着 ✕（而这张贴图还没被碰过）。
                if let Ok(mut h) = PIN_HOVER.lock() {
                    if *h == Some(hwnd.0 as isize) {
                        *h = None;
                    }
                }
                let _ = KillTimer(Some(hwnd), PIN_BADGE_TIMER);
                tracing_note("贴图 pin-close");
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

/// `WM_DPICHANGED` 的 wParam 低 16 位是 X 方向新 DPI，高 16 位是 Y 方向。
/// 0 表示消息里没带（旧系统/手工投递），调用方回退问窗口。
pub(crate) fn dpi_from_wparam(wparam: usize) -> u32 {
    (wparam & 0xFFFF) as u32
}

pub(crate) unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.draw(hwnd);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_NCCALCSIZE => {
            // wParam=0 是"问窗口矩形"，照系统默认；TRUE 才是"算客户区"。
            if w.0 == 0 {
                return unsafe { DefWindowProcW(hwnd, msg, w, l) };
            }
            // 客户区 = 整个窗口：原生标题条与可见边框一起让出来，顶栏自己当标题栏。
            // 最大化时窗口矩形比工作区大出一圈看不见的边框，不削掉就会把内容裁掉。
            if unsafe { IsZoomed(hwnd) }.as_bool() {
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let fx = unsafe {
                    GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                };
                let fy = unsafe {
                    GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                        + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                };
                let params = unsafe { &mut *(l.0 as *mut NCCALCSIZE_PARAMS) };
                params.rgrc[0].left += fx;
                params.rgrc[0].right -= fx;
                params.rgrc[0].top += fy;
                params.rgrc[0].bottom -= fy;
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (l.0 & 0xFFFF) as u16 as i16 as i32,
                y: ((l.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
            };
            let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
            let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
            let s = if dpi <= 0.0 { 1.0 } else { dpi / 96.0 };
            let (cw, ch) = client_dip_of(hwnd);
            let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
            let (bx, by) = frame_thickness(hwnd);
            let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
            LRESULT(nc_hit_code(zoomed, cw, ch, bx, by, x, y) as isize)
        }
        WM_NCACTIVATE => {
            // 没有非客户区要画；返回 TRUE 告诉系统"边框已更新"，顺手重画一次。
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(1)
        }
        WM_NCMOUSEMOVE => {
            // 从按钮（客户区）移到标题带（非客户区）不会再来 WM_MOUSEMOVE：
            // 悬停状态要在这里撤掉，否则按钮会一直亮着。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.ctl.take().is_some() {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_SIZE => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.cats_clear_armed = false;
                // 最小化：窗口长期不可见，把渲染目标放下（与收进托盘同一笔账 —— 目标
                // 活着就是 40 MB 级别的私有提交）。还原这一拍先把目标建好、画一帧，
                // 再让后面的 WM_PAINT 交表面，否则用户会看到一闪的空面板。
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    // 最小化与收托盘同一笔：确认框的预演读数/计划在藏起来后都会过期。
                    app.dismiss_settings_confirmations();
                    if app.target.is_some() {
                        app.drop_target();
                        tracing_note("最小化：放下渲染目标");
                    }
                    // 剪贴板管理页那 500 条正文/缩略图也放下（与收托盘同一条账，见
                    // `ClipPage::unload`）。还原那一拍会先重查再画。
                    if app.clip_page.unload() {
                        focusflow_core::db::connection::clear_aux_cache();
                    }
                } else if app.target.is_none() {
                    // `draw` 会先重查被放下的剪贴板页，再把首帧画好。
                    app.draw(hwnd);
                }
                // 拖拽循环里先不动：那会把用户正在进行的拖拽打断，等 `WM_EXITSIZEMOVE`。
                if !app.in_size_move {
                    let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
                    // 最大化/还原有两类来源不经过 `WM_EXITSIZEMOVE`：标题栏双击、标题栏那两颗
                    // 按钮，以及静默启动后第一次唤出。这一拍不记下来，下次启动就不知道上次
                    // 是最大化的。最小化那一拍跳过（见 `save_main_geometry`）。
                    if !unsafe { IsIconic(hwnd) }.as_bool()
                        && zoomed != MAIN_MAXIMIZED.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        MAIN_MAXIMIZED.store(zoomed, std::sync::atomic::Ordering::Relaxed);
                        save_main_geometry(hwnd);
                    }
                    if app.mica && zoomed != app.was_maximized {
                        app.was_maximized = zoomed;
                        fix_backdrop(hwnd);
                    }
                    // 搜索框那块底框是按客户区宽度**右边**定位的（`search_box_rect`），
                    // 而叠在上面的原生 EDIT 从前只在点「设置」页签那一下摆位：窗口一改变
                    // 尺寸（拖大、最大化、换缩放）两者就分家 —— 屏上剩一个没有输入窗口的
                    // 底框，点下去没反应，占位文案留在原地跟每一拍重绘一起闪。
                    // 摆位不能挪到画图那条路上（在 WM_PAINT 里动窗位会重入）。
                    app.place_search_edit(hwnd);
                    // 剪贴板页那个搜索框同一形状：不在剪贴板页时自己会早退。
                    app.place_clip_search_edit(hwnd);
                    // 行内编辑宿主也钉在客户区的一格里：最大化/改尺寸后不重摆就会
                    // 悬在旧屏幕位置。最小化时不动它（等还原那拍再重算）。
                    if !unsafe { IsIconic(hwnd) }.as_bool() {
                        app.reposition_edit_cell(hwnd);
                    }
                }
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.cats_clear_armed = false;
                app.in_size_move = true;
                app.size_at_enter = client_dip_of(hwnd);
            }
            LRESULT(0)
        }
        WM_SIZING => {
            // 拖拽缩放开始：临时回不透明档（DWM 背板不跟尺寸，半透明页会露旧边界）。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if !app.resizing {
                    app.resizing = true;
                    tracing_note("拖拽缩放：临时切不透明档");
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_EXITSIZEMOVE => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.in_size_move = false;
                let sized = app.resizing;
                if sized {
                    app.resizing = false;
                    tracing_note("拖拽结束：贴回玻璃并重算背板");
                }
                // 纯移动（没改大小）不重算背板：那会白闪一下。
                let now = client_dip_of(hwnd);
                let resized = sized || now != app.size_at_enter;
                if app.mica && resized {
                    fix_backdrop(hwnd);
                }
                if resized {
                    // 拖拽期间 WM_SIZE 那一条被 `in_size_move` 挡下了，摆位要在这一拍补：
                    // 不然用户拖着边框把窗口改宽，设置页那个搜索框的输入窗口还留在老位置，
                    // 底框与输入框分家之后的症状与「点搜索框没反应」是同一条。
                    app.place_search_edit(hwnd);
                    app.place_clip_search_edit(hwnd);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                // 纯移动（没改大小）同样要让在编的宿主跟着主窗走。
                app.reposition_edit_cell(hwnd);
            }
            // 拖完（移动或缩放）就把矩形记下来：重启与退出都从这一份恢复。
            // 放在 `if let` 外面 —— 拿不到 `App` 时几何照样该记。
            save_main_geometry(hwnd);
            LRESULT(0)
        }
        WM_MOVE => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if !app.in_size_move {
                    app.reposition_edit_cell(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // 换屏/改缩放：渲染目标里钉着。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.drop_target();
                // GDI 那一套字体不跟着渲染目标走：D2D 的字号会自动换算，EDIT 与日期
                // 选择器的字不会。不重建就会「框按新 DPI 摆好、字还是旧 DPI 的」。
                let old = app.ui_font;
                // wParam 低 16 位就是这条消息携带的新 DPI。GetDpiForWindow 在这条
                // 消息里可能还没切到新档（依窗口管理器时序），拿它重建字体就会
                // 按旧 DPI 建一次 —— 屏上是“框按新 DPI 摆好、字还是旧字号”。
                let from_msg = dpi_from_wparam(w.0);
                let dpi = if from_msg > 0 {
                    from_msg as f32
                } else {
                    (unsafe { GetDpiForWindow(hwnd) }) as f32
                };
                app.ui_font = make_ui_font(dpi);
                for edit in [app.search_edit, app.clip_search_edit, app.edit]
                    .into_iter()
                    .flatten()
                {
                    unsafe {
                        // 先给还活着的控件换上新字体，再删旧句柄：顺序反了会画不出字。
                        let _ = SendMessageW(
                            edit,
                            WM_SETFONT,
                            Some(WPARAM(app.ui_font.0 as usize)),
                            Some(LPARAM(1)),
                        );
                    }
                }
                if !old.0.is_null() {
                    unsafe {
                        let _ = DeleteObject(old.into());
                    }
                }
            }
            let suggested = unsafe { &*(l.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 字体已换新、主窗已按建议矩形摆好：行内宿主要按新缩放重摆。
                app.reposition_edit_cell(hwnd);
                if app.mica {
                    // 换屏同时换了尺寸：背板同样要按新矩形重算。
                    fix_backdrop(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // 先让系统填一遍（最大化尺寸/位置就在里面），再只补一条下限：
            // 窗口再窄下去，固定矩形版面会开始互相压字。下限还要夹当前工作区：
            // 1366×768@125% 下 960×480 DIP 换算成物理像素后仍可能比工作区宽/高。
            let r = unsafe { DefWindowProcW(hwnd, msg, w, l) };
            let scale = dpi_scale_from(unsafe { GetDpiForWindow(hwnd) });
            let (wl, wt, wr, wb) = work_area_near_window(hwnd);
            let (min_w, min_h) = min_track_px(scale, (wr - wl).max(1), (wb - wt).max(1));
            let mmi = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = min_w;
            mmi.ptMinTrackSize.y = min_h;
            r
        }
        WM_TIMER if w.0 == TIMER_EVENTS => {
            // 心跳：只留证据，不刷屏（。
            static TICKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n.is_multiple_of(50) {
                tracing_note(&format!("timer tick {n}"));
            }
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 同一个悬停目标停满一小会儿才出 tooltip：扫过去的鼠标不该每次弹框。
                if !app.tooltip_ready
                    && app.ctl.is_some()
                    && app.hover_since.elapsed() >= std::time::Duration::from_millis(600)
                {
                    app.tooltip_ready = true;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            // 验收模式（FOCUSFLOW_ACCEPTANCE=1）下每秒写一行机器可读的状态：
            // 脚本不用 OCR 就能断言「今日涨了几个」「暂停期间有没有停」。
            // 键名用 ASCII，值也只有数字/on-off，解析起来不用管编码。
            if n.is_multiple_of(10) && ACCEPTANCE.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(app) = unsafe { app_ptr(hwnd) } {
                    let today = app.snap.lock().map(|s| s.today).unwrap_or(0);
                    tracing_note(&format!(
                        "验收状态 today={today} cpm={} collector={} paused={}",
                        collect::cpm(),
                        if collect::is_listening() { "on" } else { "off" },
                        if collect::is_paused() {
                            "true"
                        } else {
                            "false"
                        }
                    ));
                }
            }
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 剪贴板监听线程交来的复制件在这一拍入附属库（写库留在 UI 线程）。
                app.pump_clipboard(hwnd);
                // 长时间没人看、键鼠也空了：把工作集交回系统。一秒问一次 ——
                // 问的代价只是一次 GetLastInputInfo；判据是纯函数（见
                // `should_trim_working_set`），回收本身有 10 分钟起的冷却。
                if n.is_multiple_of(10) {
                    app.maybe_trim_idle_working_set(hwnd);
                }
            }
            // 托盘点击 / 菜单 / 热键只在事件通道里，靠这 100ms 一拍取出来。
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                // 悬停那一刻现问一次"今日"。隐藏期间快照线程不查（见 `watching`），
                // tooltip 会停在最后一次显示时的数；而他读到那句话的时机正是鼠标压上去
                // 这一瞬 ⇒ 用采集侧那个原子计数当场补一次（一条原子读，不碰 SQL）。
                // 采集没开着就沿用最后一次快照的值——那时今日这一格本来也不会再动。
                if matches!(ev, TrayIconEvent::Enter { .. }) {
                    if let Some(app) = unsafe { app_ptr(hwnd) } {
                        let today = match collect::today_total() {
                            Some(n) => n,
                            None => app.snap.lock().map(|s| s.today).unwrap_or(0),
                        };
                        if let Some(t) = app.tray.as_ref() {
                            let _ = t.set_tooltip(Some(tray_tooltip(today)));
                        }
                    }
                }
                if let TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } = ev
                {
                    unsafe { bring_to_front(hwnd) };
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                match ev.id.as_ref() {
                    "show" => unsafe { bring_to_front(hwnd) },
                    "snip" => snip::start(hwnd, true),
                    // 松手即存：与快速那条热键同一个入口（`wparam = 0` 的 `WM_SNIP_START` 走的就是它）
                    "snip_quick" => snip::start(hwnd, false),
                    // 并贴图：框选松手直接钉到桌面（跳过工具条、不能标注）
                    "snip_pin" => snip::start_pinned(hwnd),
                    "snip_folder" => {
                        // 成与败都写日志：托盘点下去"没反应"是这条功能唯一的故障形态，
                        // 不吭声就等于把失败吞掉（旧 Webview 版同一条口径）。
                        match focusflow_core::reveal::reveal_last_screenshot() {
                            Ok(msg) => tracing_note(&format!("截图目录：{msg}")),
                            Err(e) => tracing_note(&format!("截图目录打不开：{e}")),
                        }
                    }
                    "floating" => {
                        let msg = toggle_floating(hwnd, None);
                        // 托盘那一下点在主窗口之外：状态行要落在主窗口上，下次开窗才看得见。
                        if let Some(app) = unsafe { app_ptr(hwnd) } {
                            app.status = Some(msg);
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    "clipboard_history" => {
                        tracing_note("托盘：打开剪贴板历史");
                        clipboard_popup::toggle(hwnd);
                    }
                    "clipboard_pause" => {
                        if let Some(app) = unsafe { app_ptr(hwnd) } {
                            app.toggle_clipboard(hwnd);
                        }
                    }
                    "clipboard_pause_15" => {
                        pause_clipboard(hwnd, 15);
                    }
                    "clipboard_pause_60" => {
                        pause_clipboard(hwnd, 60);
                    }
                    "clipboard_resume" => {
                        resume_clipboard(hwnd);
                    }
                    "pause" => {
                        if let Some(app) = unsafe { app_ptr(hwnd) } {
                            app.toggle_pause(hwnd);
                        }
                    }
                    "quit" => quit_app(hwnd),
                    _ => {}
                }
            }
            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                // 一次按键会来两条事件（按下 + 松开）。只认按下：两条都处理的话热键会
                // 触发两次 —— 弹窗开了又关、唤出窗开一下又藏，屏上看起来像"没反应"。
                if !hotkey_is_press(ev.state) {
                    continue;
                }
                // 各条热键共用一个通道：按 id 分流，否则截图的键会把窗口唤出来。
                // 组合键现在能被用户改掉，所以只响应"此刻真正注册着的那三个 id"，
                // 刚注销/换掉的旧 id 投过来的事件一律不认。
                let role = unsafe { app_ptr(hwnd) }.and_then(|app| {
                    if app
                        .snip_annotate_hk
                        .map(|h| h.id() == ev.id)
                        .unwrap_or(false)
                    {
                        Some("snip-annotate")
                    } else if app.snip_hk.map(|h| h.id() == ev.id).unwrap_or(false) {
                        Some("snip")
                    } else if app.snip_pin_hk.map(|h| h.id() == ev.id).unwrap_or(false) {
                        Some("snip-pin")
                    } else if app.clipboard_hk.map(|h| h.id() == ev.id).unwrap_or(false) {
                        Some("clipboard")
                    } else if app.hotkey_hk.map(|h| h.id() == ev.id).unwrap_or(false) {
                        Some("toggle")
                    } else {
                        None
                    }
                });
                match role {
                    Some("snip-annotate") => {
                        tracing_note("收到标注截图热键：选区后进标注窗");
                        snip::start(hwnd, true);
                    }
                    Some("snip") => {
                        tracing_note("收到截图热键：松手即存");
                        snip::start(hwnd, false);
                    }
                    Some("snip-pin") => {
                        tracing_note("收到并贴图热键：松手即钉到桌面");
                        snip::start_pinned(hwnd);
                    }
                    Some("clipboard") => {
                        tracing_note("收到剪贴板历史热键：唤出弹窗");
                        clipboard_popup::toggle(hwnd);
                    }
                    Some("toggle") => {
                        tracing_note("收到热键事件，唤出窗口");
                        unsafe { bring_to_front(hwnd) };
                    }
                    _ => tracing_note(&format!("收到没注册的热键事件 id={}", ev.id)),
                }
            }
            // 内置页面按**这一页自己声明的节奏**重算（`Panel::refresh_ms`，0 = 只在动作之后刷）。
            // 番茄钟的倒计时在 `view()` 里算，不重算就停在那儿；而"打开面板就每秒全量重算"
            // 是把记账本那一页的库查询每秒往主线程挖一次。判断只在 `App::panel_view_due`
            // 一处（`refresh_ms()==0` 明确表示不自刷），这一头只管跑与记。
            // 旧插件宿主的慢熔断/耗时台账按**有意简化**保留在文档里（R-19），没有搬过来：
            // 内置页的 p95 都在预算内，为它恢复整套插件 health 系统不划算。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.panel_view_due() {
                    app.refresh_panel_view();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            // 关掉或换页的那一转变：让**上一**页自己收尾（清提示与草稿）。
            // 只认上一页，是为了切换页面时不会把刚打开的那一页一起收掉。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                let now_open = app.plugin_open.clone();
                if let Some(was) = app.panel_was.clone() {
                    if Some(was.clone()) != now_open && app.panels.has(&was) {
                        if let Some(panel) = app.panels.get(&was) {
                            panel.action(focusflow_core::panels::PANEL_CLOSED);
                        }
                    }
                }
                app.panel_was = now_open;
            }
            // 「当前速度」跟这 100ms 一拍走：数值变了才重画（否则等于 10Hz 全窗重绘）。
            let cpm_now = if collect::is_listening() && !collect::is_paused() {
                collect::cpm()
            } else {
                0
            };
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.last_cpm != cpm_now {
                    app.last_cpm = cpm_now;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_REFRESH => {
            // 设置页里改的 `[listener] *` 要真的生效：listener 读的是原子快照，
            // 不重拍就得重启（而界面上写着"改完立即生效"）。
            collect::refresh_config();
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                let n = app.snap.lock().map(|s| s.today).unwrap_or(0);
                if let Some(t) = &app.tray {
                    // tooltip 里带上采集状态：暂停时界面上看得出来。
                    // 文本没变就不发 `NIM_MODIFY`：常驻态这一拍每 2 秒来一次，而那串字
                    // 大多数时候一个字都没变（暂停态、采集状态也都在里面）。
                    let tip = tray_tooltip(n);
                    if app.tray_tip.as_deref() != Some(tip.as_str()) {
                        let _ = t.set_tooltip(Some(&tip));
                        app.tray_tip = Some(tip);
                    }
                }
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (l.0 & 0xFFFF) as u16 as i16 as f32;
            let y = ((l.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
            let mut changed = false;
            let mut dragging = false;
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.scroll_drag.is_some() {
                    dragging = app.drag_scroll(hwnd, x, y);
                }
                if !dragging {
                    changed = app.on_move(hwnd, x, y);
                }
            }
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            // 没有这一条就收不。
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.tooltip_ready = false;
                app.tooltip_text = None;
                if app.hover.take().is_some()
                    | app.ctl.take().is_some()
                    | app.pv_hover.take().is_some()
                {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // 标题栏/边框交给系统（缩放、移动那几种光标不能抢）；只接管客户区。
            if ((l.0 & 0xFFFF) as u32) != HTCLIENT {
                return unsafe { DefWindowProcW(hwnd, msg, w, l) };
            }
            let mut hand = false;
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                    let s = app.scale(hwnd);
                    let (cw, ch) = app.client_dip(hwnd);
                    hand = app
                        .control_at(cw, ch, pt.x as f32 / s, pt.y as f32 / s)
                        // 窗口按钮保持箭头：系统标题栏上那三颗也不是手型；
                        // 热力图日格只出悬停读数、点不动，同样不给手型。
                        .is_some_and(|c| !matches!(c, Ctl::WinBtn(_) | Ctl::PvTip));
                }
            }
            let cur = if hand { IDC_HAND } else { IDC_ARROW };
            let _ = unsafe { SetCursor(Some(LoadCursorW(None, cur).unwrap_or_default())) };
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let x = (l.0 & 0xFFFF) as u16 as i16 as f32;
            let y = ((l.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 落在滑块上就是拖滚动条：这一下不该同时当成一次行点击。
                if !app.begin_scroll_drag(hwnd, x, y) {
                    app.on_click(hwnd, x, y);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.end_scroll_drag() {
                    let _ = unsafe { ReleaseCapture() };
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // 捕获被别人拿走（切窗、弹系统框）：拖动到此为止，别拿旧轨道继续换算。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.end_scroll_drag();
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            // 右键压在"被截断的那一格"上 = 复制它的全文（提示框里看到什么就复制什么）。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.cats_clear_armed = false;
                // 右键同样会激活主窗、把键盘焦点从行内编辑宿主拿走；不先收掉的话，
                // 编辑框留在屏幕上却再也收不到按键，Esc 也会被 edit_target 挡住。
                if app.edit_target.is_some() {
                    app.finish_edit(hwnd, true);
                }
                // 应用排行上先问归类菜单：压在行上就开菜单，不落到下面那条复制路上。
                let s = app.scale(hwnd);
                let x = (l.0 & 0xFFFF) as u16 as i16 as f32 / s;
                let y = ((l.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / s;
                if app.open_cat_menu(hwnd, x, y) {
                    return LRESULT(0);
                }
                if let Some(text) = app.tooltip_text.clone() {
                    match copy_text_to_clipboard(hwnd, &text) {
                        Ok(()) => app.status = Some(format!("已复制：{text}")),
                        Err(e) => app.status = Some(format!("复制失败：{e}")),
                    }
                    tracing_note(app.status.as_deref().unwrap_or(""));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            // 原生 EDIT 不认 D2D 主题：文字色/底色只能走这条老路。
            // 值跟着主题走（`ensure_brushes` 每次换主题时把它们与刷子一起重建）。
            let hdc = HDC(w.0 as *mut core::ffi::c_void);
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                unsafe {
                    SetTextColor(hdc, app.edit_fg);
                    SetBkColor(hdc, app.edit_bg_color);
                }
                return LRESULT(app.edit_bg.0 as isize);
            }
            LRESULT(0)
        }
        WM_SEARCH_FOCUS => {
            // 焦点进/出搜索框：重画一帧，让提示文案跟着让位或回来。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.search_focused != (w.0 != 0) {
                    app.search_focused = w.0 != 0;
                    if app.view == V_SETTINGS {
                        if app.search_focused {
                            // 输入层是顶层弹窗：拿到焦点才叫出来（平时藏着，
                            // 让主窗画的提示文案留在框里）。
                            app.place_search_edit(hwnd);
                        } else {
                            app.hide_search_edit();
                        }
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_CLIP_SEARCH_FOCUS => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.clip_search_focused != (w.0 != 0) {
                    app.clip_search_focused = w.0 != 0;
                    if app.view == V_CLIPBOARD {
                        if app.clip_search_focused {
                            app.place_clip_search_edit(hwnd);
                        } else {
                            app.hide_clip_search_edit();
                        }
                    }
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_EDIT_DONE => {
            tracing_note(&format!("收到 WM_EDIT_DONE code={}", w.0));
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 剪贴板页的搜索框与行内改名共用同一条回执：看焦点的那个 EDIT 是谁。
                let clip_search = app.view == V_CLIPBOARD
                    && app
                        .clip_search_edit
                        .is_some_and(|e| unsafe { GetFocus() } == e);
                if clip_search {
                    app.commit_clip_search(hwnd, w.0 == 1);
                } else {
                    app.finish_edit(hwnd, w.0 == 1);
                }
            }
            LRESULT(0)
        }
        WM_EDIT_CHANGED => {
            // 宿主窗只转"哪个 EDIT 的字变了"；设置搜索框与剪贴板搜索框都在这里分流。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 开始改搜索词或框内文字：用户已经离开那颗待确认的按钮。
                app.cats_clear_armed = false;
                let edit = HWND(w.0 as *mut core::ffi::c_void);
                match edit_changed_route(
                    edit.0 as isize,
                    app.search_edit.map(|h| h.0 as isize),
                    app.clip_search_edit.map(|h| h.0 as isize),
                ) {
                    EditChangedRoute::SettingsSearch => {
                        // 长度现问：固定缓冲会把长筛选词静默截掉，框里看着是全的、
                        // 列表却按前半截筛（粘贴一条长路径当筛选词时最明显）。
                        let text = read_hosted_edit_text(edit);
                        if app.search != text {
                            app.search = text;
                            app.scroll = 0;
                            // 行选择与键盘焦点都是按**旧筛选结果**的下标记的。
                            // 不改字只清滚动的话，同一个下标会落到新列表里另一条设置上：
                            // 屏幕上亮错行，回车还会写到用户根本没选的那一项。
                            app.sel = None;
                            app.hover = None;
                            app.kbd_focus = None;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    EditChangedRoute::ClipSearch => app.live_clip_search(hwnd, edit),
                    EditChangedRoute::Ignore => {}
                }
            }
            LRESULT(0)
        }
        WM_SNIP_START => {
            // WPARAM: 0 = 松手即存，1 = 选区后进标注窗，2 = 松手即贴图。
            match w.0 {
                1 => snip::start(hwnd, true),
                2 => snip::start_pinned(hwnd),
                _ => snip::start(hwnd, false),
            }
            LRESULT(0)
        }
        WM_SEL_TEST => {
            run_plugin_sel_test(hwnd);
            LRESULT(0)
        }
        WM_WEEKLY_REPORT => {
            ensure_weekly_report();
            LRESULT(0)
        }
        WM_PIN_TEST => {
            open_test_pins(l.0.max(0) as usize);
            LRESULT(0)
        }
        WM_PIN_CLOSE_ALL => {
            close_all_pins();
            LRESULT(0)
        }
        WM_SNIP_NOTE => {
            // 截图刚出完一张（或没出成）：把那一句话说给状态读数。这里不改快照、不重画数据——
            // 截图跟库里的数字无关，动一下反而会把用户正在看的那页刷掉。
            if let Some(line) = SNIP_NOTE.lock().ok().and_then(|mut q| q.take()) {
                // `snip-note` 是给验收脚本找的 ASCII 探针：状态读数那行是 D2D 画的，脚本读不到字，
                // 但"有没有把这句话递给主窗口"这件事必须能在独立进程里判。
                tracing_note(&format!("snip-note {line}"));
                if let Some(app) = unsafe { app_ptr(hwnd) } {
                    app.status = Some(line);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_OP_DONE => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                let lines: Vec<String> = app
                    .ops
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                if let Some(last) = lines.last() {
                    tracing_note(&format!("数据操作：{last}"));
                    app.status = Some(last.clone());
                }
                app.busy = false;
                tracing_note(&format!("OP_DONE 前 scroll={}", app.scroll));
                // 备份/压缩/清理都可能改了库，重读一遍快照。
                app.refresh_now();
                tracing_note(&format!("OP_DONE 后 scroll={}", app.scroll));
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // delta 。
            let delta = ((w.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                // 滚轮只要落到主窗，就不算「紧接着再点同一颗钮」。
                app.cats_clear_armed = false;
                // 剪贴板管理页自己有列表：滚轮先给它，别被下面那条"非排行/设置页"的闸吞掉。
                if app.view == V_CLIPBOARD {
                    // 收藏页也可能开着行内重命名：滚轮滚走列表前先把这一笔提交掉，
                    // 否则编辑框留在旧行上、回车仍改原 snippet，而屏幕上的行已经换了。
                    if app.edit_target.is_some() {
                        app.finish_edit(hwnd, true);
                    }
                    let (cw, ch) = app.client_dip(hwnd);
                    let rows = clipboard_page::layout_for(cw, ch).rows;
                    app.clip_page
                        .scroll_by(if delta > 0 { 1 } else { -1 }, rows);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
                // 弹窗打开时滚动归弹窗（它自己没内容可滚，直接吞掉）；
                // 分析/插件的图表页没有可滚动的列表。
                if app.detail.is_some()
                    || app.cat_menu.is_some()
                    || app.cleanup_confirm
                    || app.shot_cleanup.is_some()
                    || app.restore_confirm.is_some()
                    || !matches!(
                        app.view,
                        V_KEYS..=V_DEVICES | V_HANZI | V_PLUGINS | V_SETTINGS
                    )
                {
                    return LRESULT(0);
                }
                if app.edit_target.is_some() {
                    app.finish_edit(hwnd, true);
                }
                // 下拉开着时滚轮是滚选项，不是滚正文。
                if app.pv_select.is_some() {
                    if let Some(sel) = app.pv_select.as_mut() {
                        let visible = sel.options.len().min(SELECT_MAX_VISIBLE);
                        let max = sel.options.len().saturating_sub(visible);
                        let step = if delta > 0 { -1 } else { 1 };
                        let next = (sel.scroll as i32 + step).clamp(0, max as i32) as usize;
                        if next != sel.scroll {
                            sel.scroll = next;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    return LRESULT(0);
                }
                // 某一页开着时：滚的是视图内容，不是清单
                if app.view == V_PLUGINS || app.view == V_HANZI {
                    if app.plugin_open.is_some() {
                        let (cw, ch) = app.client_dip(hwnd);
                        let view = app.open_view().map(|(_, v)| v);
                        if let Some(view) = view {
                            // 弹窗开着：滚轮不滚正文。弹窗里嵌了控件（分类管理两张表）时，
                            // 内容超高就滚弹窗自己那块控件区，与正文的滚动是两套状态。
                            if let Some(m) = find_modal(&view, app.pv_modal.as_deref()) {
                                let g = modal_geom(&m, cw, ch);
                                if g.widgets.is_some() && g.widgets_scroll_max > 0.0 {
                                    let step = if delta > 0 { -60.0 } else { 60.0 };
                                    let next = (app.pv_modal_scroll as f32 + step)
                                        .clamp(0.0, g.widgets_scroll_max)
                                        as i32;
                                    if next != app.pv_modal_scroll {
                                        app.pv_modal_scroll = next;
                                        unsafe {
                                            let _ = InvalidateRect(Some(hwnd), None, false);
                                        }
                                    }
                                }
                                return LRESULT(0);
                            }
                            let content = plugin_content_height(&view, plugin_scroll_area(cw, ch));
                            let step = if delta > 0 { -60 } else { 60 };
                            let next = clamp_plugin_scroll(
                                app.pv_scroll + step,
                                content,
                                plugin_scroll_visible(ch),
                            );
                            if next != app.pv_scroll {
                                app.pv_scroll = next;
                                unsafe {
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                            }
                        }
                        return LRESULT(0);
                    }
                    // 清单页没有可滚的内容（只有内置页列表）。
                    return LRESULT(0);
                }
                let (cw, ch) = app.client_dip(hwnd);
                let g = table_geom(left_card(cw, ch));
                let sg = settings_geom(cw, ch);
                let count = app
                    .snap
                    .lock()
                    .map(|snap| match app.view {
                        V_SETTINGS => settings_items(&snap, &app.search, app.settings_cat).len(),
                        V_APPS => snap.apps.len(),
                        V_DEVICES => snap.devices.len(),
                        // 与滚动条/绘制/点击同一把尺子：筛选与分组会少掉行，
                        // 按未筛选的 `rank.len()` 算上限会让滚轮在到底后继续空转。
                        V_KEYS => left_rows(&snap, V_KEYS, app.rank_tab, app.rank_filter).len(),
                        _ => snap.rank.len(),
                    })
                    .unwrap_or(0);
                let max_rows = match app.view {
                    V_SETTINGS => sg.max_rows,
                    _ => g.max_rows,
                };
                let max_scroll = count.saturating_sub(max_rows);
                let step = 3usize;
                let next = if delta > 0 {
                    app.scroll.saturating_sub(step)
                } else {
                    (app.scroll + step).min(max_scroll)
                };
                if next != app.scroll {
                    app.scroll = next;
                    // 键盘焦点表含滚出视口的行：滚轮滚走列表后旧焦点会落到看不见的行上，
                    // 清掉它，免得焦点框画在列表外、Enter 点到看不见的条目。
                    app.kbd_focus = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        // 从别的窗口/任务栏切回主窗时，行内编辑宿主已经丢了键盘焦点，而它的
        // WM_KILLFOCUS 刻意不提交（见 edit_host 里“刚建出来会收到假失焦”的注释）。
        // 主窗重新拿到焦点就按“点了编辑框外面”处理：提交并收起，别留一个收不到按键的半开框。
        WM_SETFOCUS => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.edit_target.is_some() {
                    app.finish_edit(hwnd, true);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        // 录入态下焦点被抢走 ⇒ 当场取消。屏上写着"请按下组合"而键打到别的应用，
        // 是这一族里最容易让人以为"程序吃了我一下键"的形状。
        WM_KILLFOCUS => {
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.cats_clear_armed = false;
                if app.capturing.take().is_some() {
                    app.status = Some("录入已取消：窗口失去了焦点".to_string());
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        // 录入态要接住 Alt 组合：带 Alt 的那一击系统发的是 `WM_SYSKEYDOWN`，
        // 只接 `WM_KEYDOWN` 的话"ctrl+alt+f1"永远录不出来（而且 Alt 还会顺手叫出菜单）。
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            // 除 Enter（等于激活焦点那一格，下面可能真正点中那颗钮）外，任何按键都撤掉
            // 「清空归类」的待确认。Enter 的点击仍走 on_click 的同一份连点裁决。
            if w.0 != 0x0D {
                if let Some(app) = unsafe { app_ptr(hwnd) } {
                    app.cats_clear_armed = false;
                }
            }
            // 归类菜单开着 = 模态：只认 Esc（关菜单），其余键一律吞掉。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                if app.cat_menu.is_some() {
                    if w.0 == 0x1B {
                        app.cat_menu = None;
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return LRESULT(0);
                }
            }
            let handled = unsafe {
                match app_ptr(hwnd) {
                    Some(app) => app.capture_key(hwnd, w.0),
                    None => false,
                }
            };
            if handled {
                return LRESULT(0);
            }
            // Ctrl+F：切到设置页并聚焦搜索框（任何一个页面都能按）。
            let ctrl = (unsafe { GetKeyState(0x11) } as u16 & 0x8000) != 0;
            if ctrl && w.0 == 0x46 {
                if let Some(app) = unsafe { app_ptr(hwnd) } {
                    app.focus_search(hwnd);
                }
                return LRESULT(0);
            }
            // Tab / 上下 / 左右 / Enter：焦点在页面里走，弹层开着时不接。
            let nav = unsafe {
                match app_ptr(hwnd) {
                    Some(app) => app.handle_nav_key(hwnd, w.0),
                    None => false,
                }
            };
            if nav {
                return LRESULT(0);
            }
            // Esc：先关弹层；再撤键盘焦点；都没有才收进托盘（与现有版本同一口径）。
            if w.0 == 0x1B {
                if let Some(app) = unsafe { app_ptr(hwnd) } {
                    if app.detail.is_some() {
                        app.close_detail(hwnd);
                    } else if app.restore_confirm.take().is_some() {
                        // 恢复确认框开着时 Esc = 取消（不写标记、不重启）。
                        tracing_note("restore-cancel=1");
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if app.cleanup_confirm {
                        // 确认框开着时 Esc = 取消（那一颗是默认结局）。
                        app.cleanup_confirm = false;
                        tracing_note("cleanup-cancel=1");
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if app.shot_cleanup.take().is_some() {
                        // 截图清理确认框开着时 Esc = 取消（一颗都不删）。
                        tracing_note("shot-cleanup-cancel=1");
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if app.pv_select.take().is_some() {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if let Some(name) =
                        app.plugin_open.clone().filter(|_| app.view != V_HANZI)
                    {
                        let view = app.open_view().map(|(_, v)| v);
                        let mut handled = false;
                        if let Some(v) = view.as_ref() {
                            if let Some(m) = find_modal(v, app.pv_modal.as_deref()) {
                                app.close_plugin_modal(hwnd, &name, &m);
                                handled = true;
                            }
                        }
                        if !handled {
                            // 与「返回」那颗钮走同一份清理：`plugin_sel` 里躺着的是这一场
                            // 点过的记录 id，只清 pv_scroll/pv_select/pv_modal 会把选中集留下 ——
                            // 下一次开面板时它读回自己那一组，高亮的是用户这次没点过的行，
                            // 而一颗 `sel` 按钮会把那串陈旧 id 直接拼进动作 id 交给插件。
                            app.close_panel_view("esc");
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    } else if app.view == V_CLIPBOARD && app.clip_page.multi {
                        // 多选是一种"正在批量操作"的状态，Esc 先退出它；页脚一直是这么
                        // 承诺的，而以前这句话后面直接落到 hide_to_tray。
                        app.clip_page.exit_multi();
                        app.clip_page.status = Some("已退出多选".to_string());
                        tracing_note("clip_page_multi_off_by_esc");
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if app.kbd_focus.take().is_some() {
                        // 有键盘焦点时先撤焦点（弹层都关完了才轮到这一档），不直接藏进托盘。
                        app.tooltip_ready = false;
                        app.tooltip_text = None;
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if app.edit_target.is_none() {
                        hide_to_tray(app, hwnd);
                    }
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            // 关窗口 = 收进托盘（真正退出走托盘菜单），与旧版同一口径。
            // 收起来顺手放掉渲染目标：见 `hide_to_tray` 那一段现量（开过一次面板就全天
            // 多占 16.2 MB 私有提交 + 三十几条图形栈线程）。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                hide_to_tray(app, hwnd);
            } else {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            // 关机/注销不是点托盘退出：不接这一条，退出备份、插件存储的最后一次
            // 去抖落盘和窗口几何都会被系统直接掐掉。先同步存一次配置，再走与托盘
            // 退出同一条路，最后允许系统继续关机。
            tracing_note("系统关机/注销：退出前落盘");
            if let Err(e) = focusflow_core::config::instance().save() {
                tracing_note(&format!("关机前配置落盘失败：{e:#}"));
            }
            quit_app(hwnd);
            LRESULT(1)
        }
        WM_ACCEPTANCE_SHOW if ACCEPTANCE.load(std::sync::atomic::Ordering::Relaxed) => {
            tracing_note("验收消息：唤出窗口");
            unsafe { bring_to_front(hwnd) };
            LRESULT(0)
        }
        WM_SHOW_MAIN => {
            // 悬浮窗上双击。产品行为，不受验收开关约束。
            tracing_note("悬浮窗双击：唤出主窗口");
            unsafe { bring_to_front(hwnd) };
            LRESULT(0)
        }
        WM_SECOND_INSTANCE => {
            // 另一个进程又启动了一次：在本进程里完成"建目标 + 画首帧 + 显示"。
            tracing_note("第二个实例：唤出已有窗口");
            unsafe { bring_to_front(hwnd) };
            LRESULT(0)
        }
        WM_ACCEPTANCE_PAUSE if ACCEPTANCE.load(std::sync::atomic::Ordering::Relaxed) => {
            tracing_note("验收消息：切换暂停采集");
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.toggle_pause(hwnd);
            }
            LRESULT(0)
        }
        WM_ACCEPTANCE_QUIT if ACCEPTANCE.load(std::sync::atomic::Ordering::Relaxed) => {
            tracing_note("验收消息：退出（走与托盘菜单同一条路）");
            quit_app(hwnd);
            LRESULT(0)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN => {
            // 标题栏/边框上的点击不进客户区 on_click：同样算是离开了那颗待确认的按钮。
            if let Some(app) = unsafe { app_ptr(hwnd) } {
                app.cats_clear_armed = false;
                // 标题栏/边框点击也会激活主窗、夺走编辑宿主的焦点。
                if app.edit_target.is_some() {
                    app.finish_edit(hwnd, true);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}
