//! 剪贴板弹窗的创建与显隐（从 `clipboard_popup.rs` 抽出，逻辑未改）。
//!
//! `show`/`create_and_show` 建窗、按光标显示器定 DPI 与位置、贴边那几拍；`apply_dpi`/
//! `apply_theme` 让复用窗口换档换色；`place_edit` 摆搜索框。窗口过程在 `wndproc.rs`。
use super::*;

pub fn show() {
    let existing = PALETTE_HWND.load(Ordering::Acquire);
    if existing != 0 {
        let hwnd = HWND(existing as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            reveal(hwnd);
            return;
        }
        PALETTE_HWND.store(0, Ordering::Release);
    }
    if let Err(e) = create_and_show() {
        crate::tracing_note(&format!("剪贴板弹窗打不开：{e}"));
    }
}

pub(super) fn create_and_show() -> Result<(), String> {
    register_class()?;
    let (x, y, w, h, placed_dpi) = placement();
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("取模块句柄失败：{e}"))?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("FocusFlowClipboardPalette"),
            w!("FocusFlow 剪贴板"),
            WS_POPUP | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("创建剪贴板弹窗失败：{e}"))?;

    // 窗口真正落在哪块屏、那块屏的 DPI 是多少，以窗口自己的读数为准；取不到才用前置估算。
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) };
    let dpi = if actual_dpi > 0 {
        actual_dpi as f32
    } else {
        placed_dpi
    };
    let lay = layout_for(w, h, dpi);
    let edit = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32),
            lay.search.left + 8,
            lay.search.top + 5,
            (lay.search.right - lay.search.left - 16).max(20),
            (lay.search.bottom - lay.search.top - 10).max(16),
            Some(hwnd),
            Some(HMENU(EDIT_ID as *mut core::ffi::c_void)),
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        format!("创建搜索框失败：{e}")
    })?;

    let font = create_font(15.0, dpi, FW_SEMIBOLD);
    let font_small = create_font(12.0, dpi, FW_NORMAL);
    let pal = Palette::for_theme(dark_theme());
    let edit_bg = unsafe { CreateSolidBrush(pal.card) };
    let state = Box::new(State {
        edit,
        prev_fg: unsafe { GetForegroundWindow() },
        mode: Mode::History,
        query: String::new(),
        history: Vec::new(),
        snippets: Vec::new(),
        stats: None,
        history_load_failed: false,
        snippets_load_failed: false,
        sel: 0,
        scroll: 0,
        status: None,
        menu_open: false,
        modal_open: false,
        activated: false,
        activate_tries: 0,
        restore: None,
        dpi,
        font,
        font_small,
        edit_bg,
        pal,
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
    }
    PALETTE_HWND.store(hwnd.0 as isize, Ordering::Release);

    with_state(hwnd, |st| {
        st.prev_fg = unsafe { GetForegroundWindow() };
        st.activated = false;
        st.activate_tries = 2;
        st.reload_all(hwnd, ReloadIntent::ResetTop);
        if let Some(msg) = take_restore_issue() {
            st.status = Some(msg);
        }
    });
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        claim_foreground(hwnd);
        let _ = SetFocus(Some(edit));
        let _ = SetTimer(Some(hwnd), ACTIVATE_TIMER, 80, None);
        let focus = GetFocus();
        crate::tracing_note(&format!(
            "剪贴板弹窗焦点 edit={} focus={}",
            edit.0 as isize, focus.0 as isize
        ));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    crate::tracing_note(&format!("剪贴板弹窗已创建 hwnd={}", hwnd.0 as isize));
    Ok(())
}

/// 把弹窗的 DPI 与两把字体换到新档；返回是否真的换了。
///
/// 窗口是复用对象：跨屏后再打开只走 `reveal`，不重建窗口，所以这里必须跟着
/// 光标所在显示器走，否则尺寸换了、字还在旧档。`WM_SIZE` 也读 `st.dpi`，
/// 因此换档要发生在 `SetWindowPos` 之前。
pub(super) fn apply_dpi(st: &mut State, dpi: f32) -> bool {
    if (st.dpi - dpi).abs() < 0.5 {
        return false;
    }
    st.dpi = dpi;
    let old_font = st.font;
    let old_small = st.font_small;
    st.font = create_font(15.0, dpi, FW_SEMIBOLD);
    st.font_small = create_font(12.0, dpi, FW_NORMAL);
    unsafe {
        let _ = SendMessageW(
            st.edit,
            WM_SETFONT,
            Some(WPARAM(st.font.0 as usize)),
            Some(LPARAM(1)),
        );
        // 先给还活着的控件换上新字体，再删旧句柄：顺序反了会画不出字。
        if !old_font.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(old_font.0));
        }
        if !old_small.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(old_small.0));
        }
    }
    true
}

/// 主题是主窗上的设置，而弹窗窗口是复用的：每次唤出都重取一次配色与 EDIT 底色，
/// 否则在设置页切到浅色后再开弹窗，它画的还是第一次创建时那一档深色。
pub(super) fn apply_theme(st: &mut State) {
    st.pal = Palette::for_theme(dark_theme());
    let old = st.edit_bg;
    st.edit_bg = unsafe { CreateSolidBrush(st.pal.card) };
    unsafe {
        if !old.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
        // 换刷子之后让搜索框按新底色重画一次（WM_CTLCOLOREDIT 会读 st.edit_bg）。
        let _ = InvalidateRect(Some(st.edit), None, true);
    }
}

/// 按当前客户区与 DPI 把搜索框摆到新位置（WM_SIZE 与换档后共用）。
pub(super) fn place_edit(hwnd: HWND) {
    if let Some((edit, lay)) = with_state(hwnd, |st| {
        let (cw, ch) = client_size(hwnd);
        (st.edit, layout_for(cw, ch, st.dpi))
    }) {
        unsafe {
            let _ = SetWindowPos(
                edit,
                None,
                lay.search.left + 8,
                lay.search.top + 5,
                (lay.search.right - lay.search.left - 16).max(20),
                (lay.search.bottom - lay.search.top - 10).max(16),
                Default::default(),
            );
        }
    }
}
