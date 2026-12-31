use super::*;

/// 贴图窗口的主人是本线程，所以测试线程自己把消息跑掉一段**有界**时间。
unsafe fn pump(ms: u64) {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < until {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn lp(x: i32, y: i32) -> LPARAM {
    LPARAM((((y & 0xFFFF) as isize) << 16) | ((x & 0xFFFF) as isize))
}

fn post(h: HWND, msg: u32, wp: usize, l: LPARAM) {
    unsafe {
        let _ = PostMessageW(Some(h), msg, WPARAM(wp), l);
    }
}

/// 屏上判据之外，贴图这一族也要有机器证据：✕ 只在悬停时出现也只在悬停时咬人、
/// 点它只关那一张、滚轮放大同时把角标开起来、`close_all_pins` 收得干净。
/// 会真的在桌面上摆出贴图窗口，所以默认不跑：
/// `cargo test -p focusflow-native --bins -- --ignored a_pin_shows`
#[test]
#[ignore = "会真的在桌面上摆出贴图窗口"]
fn a_pin_shows_its_cross_on_hover_and_closes_only_itself() {
    unsafe {
        let _serial = probe_guard();
        open_test_pins(3);
        pump(400);
        let list = PINS
            .lock()
            .map(|v| v.iter().map(|p| p.hwnd).collect::<Vec<_>>())
            .unwrap();
        assert_eq!(list.len(), 3, "三张贴图没都开出来");
        let h0 = HWND(list[0] as *mut core::ffi::c_void);
        let mut rc = RECT::default();
        let _ = GetWindowRect(h0, &mut rc);
        let (bx, by, bs, _) = pin_close_box(rc.right - rc.left, rc.bottom - rc.top, 96);
        let (cx, cy) = (bx + bs / 2, by + bs / 2);

        // 悬停必须用**真实光标**驱动：只投合成的 WM_MOUSEMOVE 时，`TrackMouseEvent`
        // 会立刻补一个 WM_MOUSELEAVE（真光标本来不在窗上），刚点亮的悬停马上又被清掉。
        let mut home = POINT::default();
        let _ = GetCursorPos(&mut home);
        let (sx, sy) = (rc.left + cx, rc.top + cy);
        let _ = SetCursorPos(sx, sy);
        pump(400);
        let hov_now = PIN_HOVER.lock().map(|x| *x).unwrap_or(None);
        assert_eq!(hov_now, Some(list[0]), "光标压在 ✕ 上却没点亮悬停");
        post(h0, WM_LBUTTONDOWN, 0, lp(cx, cy));
        pump(120);
        post(h0, WM_LBUTTONUP, 0, lp(cx, cy));
        pump(400);
        let left = PINS
            .lock()
            .map(|v| v.iter().map(|p| p.hwnd).collect::<Vec<_>>())
            .unwrap();
        assert_eq!(left.len(), 2, "点 ✕ 没关掉这一张（或关多了）");
        assert!(!left.contains(&list[0]), "关掉的不是被点的那一张");

        // 没悬停的那一张：✕ 根本没画出来，点那个位置也不许关（不存在的按钮不许咬人）
        let _ = SetCursorPos(4, 4);
        pump(300);
        assert_eq!(
            PIN_HOVER.lock().map(|x| *x).unwrap_or(Some(0)),
            None,
            "光标离开后悬停标记没清"
        );
        let h1 = HWND(left[0] as *mut core::ffi::c_void);
        let _ = GetWindowRect(h1, &mut rc);
        let (bx2, by2, bs2, _) = pin_close_box(rc.right - rc.left, rc.bottom - rc.top, 96);
        post(h1, WM_LBUTTONDOWN, 0, lp(bx2 + bs2 / 2, by2 + bs2 / 2));
        pump(120);
        post(h1, WM_LBUTTONUP, 0, lp(bx2 + bs2 / 2, by2 + bs2 / 2));
        pump(300);
        assert_eq!(
            PINS.lock().map(|v| v.len()).unwrap_or(0),
            2,
            "没悬停时点 ✕ 的位置居然关掉了贴图"
        );

        // 滚轮往上：窗口变大，同时角标开起来（那个数与屏上角标同源）
        let _ = GetWindowRect(h1, &mut rc);
        let before = rc.right - rc.left;
        post(h1, WM_MOUSEWHEEL, (120usize) << 16, lp(0, 0));
        pump(300);
        let _ = GetWindowRect(h1, &mut rc);
        assert!(rc.right - rc.left > before, "滚轮往上没放大");
        assert!(
            PINS.lock()
                .map(|v| v.iter().any(|p| p.badge.is_some()))
                .unwrap_or(false),
            "缩放后角标没开"
        );

        let n = close_all_pins();
        assert_eq!(n, 2, "收尾时该只剩两张");
        pump(200);
        assert_eq!(
            PINS.lock().map(|v| v.len()).unwrap_or(0),
            0,
            "关掉所有贴图没清干净"
        );
        let _ = SetCursorPos(home.x, home.y);
    }
}

/// ✕ 的落点：常规尺寸贴右上角；图缩到放不下也必须还在窗内；chrome 随屏 DPI 缩放。
#[test]
fn the_close_box_stays_inside_even_a_tiny_pin() {
    assert_eq!(pin_close_box(120, 80, 96), (94, 2, 24, 24));
    assert_eq!(pin_close_box(30, 20, 96), (22, 2, 6, 6));
    let (x, y, s, _) = pin_close_box(1, 1, 96);
    assert!(s >= 1 && x >= 0 && y >= 0 && x + s <= 1 && y + s <= 1);
    // 150% / 200%：24 DIP 的按钮在物理像素上也要长大，否则高 DPI 下点不着。
    assert_eq!(pin_close_box(240, 160, 120), (207, 3, 30, 30));
    assert_eq!(pin_close_box(240, 160, 192), (188, 4, 48, 48));
}

#[test]
fn the_badge_chrome_scales_with_the_monitor_dpi() {
    assert_eq!(
        pin_badge_layout(80, 80, 96, "100%"),
        PinBadgeLayout {
            rect: (4, 54, 74, 76),
            font_px: 16,
            text_pos: (10, 58),
        }
    );
    assert_eq!(
        pin_badge_layout(200, 80, 144, "100%"),
        PinBadgeLayout {
            rect: (6, 41, 111, 74),
            font_px: 24,
            text_pos: (15, 47),
        }
    );
}

/// 小图/高 DPI：角标框与文字必须夹在客户区内，不出现负坐标或被右边裁掉的缩放档。
#[test]
fn a_badge_on_a_tiny_pin_stays_inside_the_window_and_shrinks_its_font() {
    for (w, h, dpi) in [
        (40, 20, 96),
        (60, 30, 144),
        (30, 30, 144),
        (25, 18, 192),
        (10, 10, 96),
        (1, 1, 96),
    ] {
        let text = pin_badge_text(1.25);
        let l = pin_badge_layout(w, h, dpi, &text);
        let (lft, top, r, b) = l.rect;
        assert!(
            lft >= 0 && top >= 0 && r <= w && b <= h && lft < r && top < b,
            "{w}x{h}@{dpi} 角标框越出客户区: {l:?}"
        );
        assert!(l.font_px >= 1, "{w}x{h}@{dpi} 字号必须可画: {l:?}");
        let (tx, ty) = l.text_pos;
        assert!(
            tx >= lft && tx < r && ty >= top && ty + l.font_px <= h && ty + l.font_px <= b,
            "{w}x{h}@{dpi} 文字起点/字高越界，缩放档会被裁掉: {l:?}"
        );
        // 用与布局同口径的保守字宽（ASCII 0.7em，其它 1em）核对文字不越右边。
        let units20: i64 = text
            .chars()
            .map(|c| if c.is_ascii() { 14 } else { 20 })
            .sum();
        let estimated = (i64::from(l.font_px) * units20 + 19) / 20;
        // 图宽连 1px 字的 4 个字符都放不下（1×1 这种退化窗口）时只要求框/文字原点不越界；
        // 其余小图都必须在缩字号后把整段缩放百分比留在右缘以内。
        if i64::from(w) * 20 >= units20 {
            assert!(
                i64::from(tx) + estimated <= i64::from(r),
                "{w}x{h}@{dpi} 字号 {} 下文字估宽 {estimated} 从 x={tx} 超出右缘 {r}: {l:?}",
                l.font_px
            );
        }
    }
    // 审计里的两个具体形状：40×20@96 与 60×30@144。
    let small = pin_badge_layout(40, 20, 96, "100%");
    assert_eq!(small.rect, (0, 0, 40, 20));
    assert!(small.text_pos.0 >= 0 && small.text_pos.1 >= 0);
    assert!(small.text_pos.1 + small.font_px <= 20);
    let hi = pin_badge_layout(60, 30, 144, "100%");
    assert_eq!(hi.rect, (0, 0, 60, 30));
    assert!(hi.text_pos.1 >= 0 && hi.text_pos.1 + hi.font_px <= 30);
}

#[test]
fn the_badge_reads_the_scale_as_whole_percent() {
    assert_eq!(pin_badge_text(1.0), "100%");
    assert_eq!(pin_badge_text(1.1), "110%");
    assert_eq!(pin_badge_text(0.25), "25%");
    assert_eq!(pin_badge_text(4.0), "400%");
}

/// 放大后把窗口拉回工作区，为的是右上角那颗 ✕ 还够得着。
#[test]
fn a_zoomed_pin_is_pulled_back_so_the_close_button_reaches() {
    let work = (0, 0, 1920, 1040);
    assert_eq!(
        pin_keep_close_visible((1700, 100), (400, 300), work),
        (1520, 100)
    );
    assert_eq!(
        pin_keep_close_visible((100, 900), (200, 300), work),
        (100, 740)
    );
    // 比工作区还宽：优先保右上角 ✕ 在屏内（左边允许出界），否则这颗按钮够不着
    let wide = pin_keep_close_visible((100, 100), (2400, 300), work);
    assert_eq!(wide, (1920 - 2400, 100));
    assert_eq!(wide.0 + 2400, 1920, "右上角（✕ 那一侧）必须贴住工作区右沿");
    // 本来就在里面：一动不动
    assert_eq!(
        pin_keep_close_visible((100, 100), (200, 200), work),
        (100, 100)
    );
}

/// 往上滚一格必须变大、往下滚一格必须变小：写反了症状是"想放大结果糊成一条线"。
#[test]
fn wheel_up_grows_and_wheel_down_shrinks() {
    assert!(pin_next_scale(1.0, 1.0) > 1.0, "向上滚要变大");
    assert!(pin_next_scale(1.0, -1.0) < 1.0, "向下滚要变小");
    assert!((pin_next_scale(1.0, 1.0) - 1.1).abs() < 1e-6);
    // 退回来必须**正好**落在 1.0 上：旧写法连乘会停在 0.99，
    // 于是"图上一行＝屏上一行"这一档再也滚不回去（角标显示 99%）。
    assert_eq!(pin_next_scale(1.1, -1.0), 1.0);
}

/// 高精度滚轮/触摸板的一条小 delta（30/60 之类）不许当整档：先攒零头，凑够 120 才走
/// 一格。旧实现 `round().max(1.0)` 把 0.25 档也当成 1 档，轻轻一滚就顶到上下限。
#[test]
fn fractional_wheel_deltas_accumulate_into_one_notch() {
    let mut accum = 0.0f32;
    let mut steps = 0i32;
    for _ in 0..3 {
        let (s, rest) = pin_wheel_steps(accum, 0.25);
        assert_eq!(s, 0, "零头不够一档不该走档（实得 rest={rest}）");
        accum = rest;
        steps += s;
    }
    assert!((accum - 0.75).abs() < 1e-6, "{accum}");
    let (s, rest) = pin_wheel_steps(accum, 0.25);
    steps += s;
    accum = rest;
    assert_eq!(steps, 1, "四次 1/4 档的消息才等于一格滚轮");
    assert!(accum.abs() < 1e-6, "整档走完零头归零: {accum}");

    let mut accum = 0.0f32;
    let mut steps = 0i32;
    for _ in 0..4 {
        let (s, rest) = pin_wheel_steps(accum, -0.25);
        accum = rest;
        steps += s;
    }
    assert_eq!(steps, -1, "向下也要攒满才走");
    assert!(accum.abs() < 1e-6);

    // 一整档仍立刻走一格（旧有行为不变）；delta=0 什么都不做。
    assert_eq!(pin_wheel_steps(0.0, 1.0), (1, 0.0));
    assert_eq!(pin_wheel_steps(0.0, -1.0), (-1, 0.0));
    assert_eq!(pin_wheel_steps(0.0, 0.0), (0, 0.0));
    assert_eq!(pin_wheel_steps(0.0, 2.5), (2, 0.5));
    // 攒了 0.9 再往回 0.2：净剩 0.7，不该把之前的零头抵成反向一步。
    let (s, rest) = pin_wheel_steps(0.9, -0.2);
    assert_eq!(s, 0);
    assert!((rest - 0.7).abs() < 1e-5, "{rest}");
}

/// 一整圈滚上去再滚回来，必须一格不差地回到 100%（离散档的意义就在这儿）。
#[test]
fn a_full_zoom_round_trip_lands_back_on_exactly_one() {
    let mut s = 1.0f32;
    for _ in 0..4 {
        s = pin_next_scale(s, 1.0);
    }
    assert_eq!(s, 2.0, "往上四格该走到 200%");
    for _ in 0..4 {
        s = pin_next_scale(s, -1.0);
    }
    assert_eq!(s, 1.0, "滚回来该正好是 100%，不是 0.99 那种");
    // 不在档上的值先吸到最近档：0.99 往上一格是 1.0，往下一格是 0.9
    assert_eq!(pin_next_scale(0.99, 1.0), 1.0);
    assert_eq!(pin_next_scale(0.99, -1.0), 0.9);
}

/// 连续滚不会滚成 0（窗口塌掉）也不会滚成天文数字（StretchDIBits 画不动）。
#[test]
fn the_scale_stays_inside_its_bounds() {
    let mut up = 1.0;
    for _ in 0..80 {
        up = pin_next_scale(up, 1.0);
    }
    assert_eq!(up, PIN_MAX_SCALE, "连滚 80 格要停在上限");
    let mut down = 1.0;
    for _ in 0..80 {
        down = pin_next_scale(down, -1.0);
    }
    assert_eq!(down, PIN_MIN_SCALE, "连滚 80 格要停在下限");
    // 已经在上/下限外面（手改配置、浮点误差）也要被夹回来。
    assert_eq!(pin_next_scale(99.0, 1.0), PIN_MAX_SCALE);
    assert_eq!(pin_next_scale(0.001, -1.0), PIN_MIN_SCALE);
    // 档表里必须有 1.0 这一档：整圈滚回来的判据靠它，删掉之后"回到原样"就只是句好听的话
    assert!(PIN_ZOOM_STEPS.contains(&1.0), "档表里丢了 100% 这一档");
}

/// 拖动中失去鼠标捕获或窗口被销毁：不会再有 WM_LBUTTONUP，必须当场清掉这张贴图的
/// 拖动状态；否则回到该窗口后普通悬停鼠标移动就会继续把它拖走。
#[test]
fn losing_capture_or_destroying_a_pin_clears_only_its_drag_state() {
    let _serial = probe_guard();
    let drag = |hwnd: isize| PinDrag {
        hwnd,
        origin: (0, 0),
        press: (10, 10),
        last: (0, 0),
    };
    *PIN_DRAG.lock().unwrap() = Some(drag(101));
    clear_pin_drag_for(202);
    assert!(
        PIN_DRAG.lock().unwrap().is_some(),
        "清另一个窗口的拖动不能误伤当前这张贴图"
    );
    clear_pin_drag_for(101);
    assert!(
        PIN_DRAG.lock().unwrap().is_none(),
        "捕获丢失/窗口销毁后拖动状态没清：之后普通悬停也会拖动贴图"
    );

    // 接线腿：两个会「永远等不到 WM_LBUTTONUP」的出口都要清，不能只在收尾那支清。
    let src = crate::src_scan_util::prod_src();
    let at = src.find("fn pin_proc(").expect("pin_proc 不见了");
    let body = &src[at..at + src[at..].find("\n}").expect("pin_proc 没收尾")];
    for needle in ["WM_CAPTURECHANGED =>", "WM_LBUTTONUP =>", "WM_DESTROY =>"] {
        let pos = body
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} 不见了"));
        let tail = &body[pos..];
        let next_arm = tail[needle.len()..]
            .find("\n            WM_")
            .map(|i| i + needle.len())
            .unwrap_or(tail.len());
        assert!(
            tail[..next_arm].contains("clear_pin_drag_for(hwnd.0 as isize)"),
            "{needle} 没清掉这张贴图的拖动状态"
        );
    }
}

/// 窗口尺寸 = 原图 × 档；四舍五入后至少 1×1，否则窗口建不出来。
#[test]
fn the_window_size_follows_the_scale_and_never_collapses() {
    assert_eq!(pin_scaled_size(120, 80, 1.0), (120, 80));
    assert_eq!(pin_scaled_size(120, 80, 0.5), (60, 40));
    assert_eq!(pin_scaled_size(120, 80, 4.0), (480, 320));
    assert_eq!(
        pin_scaled_size(1, 1, PIN_MIN_SCALE),
        (1, 1),
        "1×1 不能滚成 0×0"
    );
    assert_eq!(
        pin_scaled_size(3, 2, 0.25),
        (1, 1),
        "半像素要进到 1，不是截成 0"
    );
}

/// 拖动贴图必须 1:1 跟着光标走，一步一步都不许落后。
///
/// 这一条是量出来的：按下时如果记的是**客户区**坐标，之后又拿客户区坐标去减它，
/// 那这个基准会跟着窗口自己走 —— 每挪一次窗口就换一次坐标系，窗口于是在"该在的位置"
/// 与"按下时那一格"之间来回跳（屏上就是抖/闪）。
/// 这里按操作系统的规矩把每条 WM_MOUSEMOVE 的 lParam 算成"那一刻光标在当前客户区里的
/// 坐标"（窗口每步都会挪，所以这个值不是累计位移），再要求窗口落在 origin + 累计位移上。
///
/// 会真的在桌面上摆出贴图窗口、还会挪真实光标，所以默认不跑：
/// `cargo test -p focusflow-native --bins -- --ignored dragging_a_pin`
#[test]
#[ignore = "会真的在桌面上摆出贴图窗口并挪动真实光标"]
fn dragging_a_pin_follows_the_cursor_one_to_one() {
    unsafe {
        let _serial = probe_guard();
        open_test_pins(1);
        pump(400);
        let hwnd = PINS
            .lock()
            .ok()
            .and_then(|v| v.first().map(|p| p.hwnd))
            .map(|h| HWND(h as *mut core::ffi::c_void))
            .expect("贴图没开出来");
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let origin = (rc.left, rc.top);
        let mut home = POINT::default();
        let _ = GetCursorPos(&mut home);
        let press = (origin.0 + 10, origin.1 + 10);
        let _ = SetCursorPos(press.0, press.1);
        pump(150);
        post(hwnd, WM_LBUTTONDOWN, 0, lp(10, 10));
        pump(120);
        assert!(
            PIN_DRAG.lock().map(|d| d.is_some()).unwrap_or(false),
            "按下之后没进拖动状态：这条判据连控制点都没立起来"
        );

        let steps = 12;
        for i in 1..=steps {
            let target = (press.0 + 10 * i, press.1 + 6 * i);
            let _ = SetCursorPos(target.0, target.1);
            let mut cur = RECT::default();
            let _ = GetWindowRect(hwnd, &mut cur);
            // 操作系统算 lParam 的口径：光标这一刻在窗口客户区里的坐标。
            post(
                hwnd,
                WM_MOUSEMOVE,
                0,
                lp(target.0 - cur.left, target.1 - cur.top),
            );
            pump(60);
            let _ = GetWindowRect(hwnd, &mut rc);
            assert_eq!(
                (rc.left, rc.top),
                (origin.0 + 10 * i, origin.1 + 6 * i),
                "第 {i} 步没跟上：该在 origin + ({}, {})，实际 ({}, {})",
                10 * i,
                6 * i,
                rc.left - origin.0,
                rc.top - origin.1
            );
        }

        post(hwnd, WM_LBUTTONUP, 0, lp(0, 0));
        pump(120);
        assert_eq!(close_all_pins(), 1, "收尾时该只有这一张");
        let _ = SetCursorPos(home.x, home.y);
    }
}
