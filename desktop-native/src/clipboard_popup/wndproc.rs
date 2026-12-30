//! 剪贴板弹窗的窗口过程与键盘/鼠标入口（从 `clipboard_popup.rs` 抽出，逻辑未改）。
//!
//! `popup_proc` 收消息分发；`handle_key`/`handle_sys_key`/`popup_shortcut` 是两张焦点入口共用的
//! 键盘判定；`edit_key_*`、`row_at`、`mouse_xy`、`on_query_changed`、`delete_row` 等是它们的手脚。
//! 窗口的创建/显隐/DPI 仍在 `clipboard_popup.rs`，绘制在 `draw.rs`，粘贴回执在 `restore.rs`。
use super::*;

// ---------------------------------------------------------------------------
// 窗口过程
// ---------------------------------------------------------------------------

pub(super) unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            place_edit(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            let is_edit = with_state(hwnd, |st| st.edit.0 as isize == l.0).unwrap_or(false);
            if is_edit && ((w.0 as u32 >> 16) as u16) == EN_CHANGE {
                on_query_changed(hwnd);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let brush = with_state(hwnd, |st| {
                let hdc = HDC(w.0 as *mut core::ffi::c_void);
                unsafe {
                    SetTextColor(hdc, st.pal.text);
                    SetBkColor(hdc, st.pal.card);
                }
                st.edit_bg
            });
            LRESULT(brush.map(|b| b.0 as isize).unwrap_or(0))
        }
        WM_KEYDOWN => {
            let vk = w.0 as u32;
            let ctrl = (unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0;
            // 焦点在弹窗本身时（收藏页 / 统计页 / 点过空白处）也接同一组快捷键。
            match popup_shortcut(ctrl, vk) {
                Some(shortcut) => run_popup_shortcut(hwnd, shortcut),
                None => {
                    handle_key(hwnd, vk);
                }
            }
            LRESULT(0)
        }
        WM_SYSKEYDOWN => {
            if handle_sys_key(hwnd, w.0 as u32) {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, w, l)
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 as u32 >> 16) as u16) as i16 as i32;
            with_state(hwnd, |st| {
                let len = st.rows().len();
                let (cw, ch) = client_size(hwnd);
                let lay = layout_for(cw, ch, st.dpi);
                let max_scroll = len.saturating_sub(lay.rows);
                let step = if delta > 0 { -2 } else { 2 };
                let next = (st.scroll as i32 + step).clamp(0, max_scroll as i32) as usize;
                st.scroll = next;
                if len > 0 {
                    // 滚动之后选中项必须还在可视区，否则 Enter 会复制到看不见的那一行。
                    let last = (next + lay.rows).saturating_sub(1).min(len - 1);
                    st.sel = st.sel.clamp(next, last);
                }
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // 单击只选中：窗口不关、剪贴板不动。执行粘贴要双击或回车 ——
            // 与列表类软件的通用习惯一致，也避免想看一眼却误粘进原窗口。
            let (x, y) = mouse_xy(l);
            if let Some(idx) = row_at(hwnd, x, y) {
                with_state(hwnd, |st| {
                    st.sel = idx;
                    // 窗口不关了，键盘焦点必须留在搜索框：点完一行还能接着打字筛。
                    if st.mode == Mode::History {
                        unsafe {
                            let _ = SetFocus(Some(st.edit));
                        }
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = mouse_xy(l);
            if let Some(idx) = row_at(hwnd, x, y) {
                let copied = with_state(hwnd, |st| {
                    st.sel = idx;
                    st.copy_selected()
                })
                .unwrap_or(false);
                finish_copy(hwnd, copied);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let (x, y) = mouse_xy(l);
            // 空白处也要能开菜单：全部是列表项时，想清空历史/暂停记录还得先右键到
            // 某一行上，空列表里则根本没有入口。
            let hit_row = row_at(hwnd, x, y);
            if let Some(idx) = hit_row {
                with_state(hwnd, |st| st.sel = idx);
            }
            // 空白处拿到的只有全局项：别拿旧 sel 当「选中了行」，否则会弹出删除/
            // 固定/文本加工，作用在已经移走焦点的另一条记录上（普通历史还没确认）。
            open_menu(hwnd, x, y, hit_row.is_some());
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let code = w.0 as u32 & 0xFFFF;
            if code == WA_INACTIVE {
                let (activated, menu_open, modal_open) =
                    with_state(hwnd, |st| (st.activated, st.menu_open, st.modal_open))
                        .unwrap_or((false, false, false));
                // 第一次激活还没拿到时的失活不是"用户点走了"：那一下关窗，热键就像没反应。
                if should_hide_on_deactivate(activated, menu_open, modal_open) {
                    hide_inner(hwnd, false);
                }
            } else {
                with_state(hwnd, |st| st.activated = true);
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == RESTORE_TIMER => {
            restore_tick(hwnd);
            LRESULT(0)
        }
        WM_TIMER if w.0 == ACTIVATE_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), ACTIVATE_TIMER);
            }
            if unsafe { GetForegroundWindow() } != hwnd {
                claim_foreground(hwnd);
                if let Some(edit) = with_state(hwnd, |st| st.edit) {
                    unsafe {
                        let _ = SetFocus(Some(edit));
                    }
                }
                let left = with_state(hwnd, |st| {
                    st.activate_tries = st.activate_tries.saturating_sub(1);
                    st.activate_tries
                })
                .unwrap_or(0);
                if unsafe { GetForegroundWindow() } != hwnd {
                    if left > 0 {
                        unsafe {
                            let _ = SetTimer(Some(hwnd), ACTIVATE_TIMER, 80, None);
                        }
                    } else {
                        crate::tracing_note(
                            "剪贴板弹窗没能抢到前台：键盘搜索可能收不到（前台锁/提权窗口）",
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_inner(hwnd, true);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(p) = state_ptr(hwnd) {
                drop(Box::from_raw(p));
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PALETTE_HWND.store(0, Ordering::Release);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

/// 空搜索框里那句提示由我们自己画：`EM_SETCUEBANNER` 在本进程不生效
///（没有 comctl32 v6 的激活上下文，主窗那条已实测）。只由这个子窗在 WM_PAINT
/// 里写，不会出现"父子两块表面抢同一批像素"的闪烁。
pub(super) unsafe fn draw_search_hint(hwnd: HWND) {
    if GetWindowTextLengthW(hwnd).max(0) > 0 {
        return;
    }
    let parent = GetParent(hwnd).unwrap_or_default();
    let Some((font, color)) = with_state(parent, |st| (st.font_small, st.pal.muted)) else {
        return;
    };
    let hdc = GetDC(Some(hwnd));
    if hdc.0.is_null() {
        return;
    }
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, color);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    // 左边留 4px 给光标：空框有焦点时提示与光标同时在场，不互相压住。
    rc.left += 4;
    let mut text: Vec<u16> = SEARCH_HINT.encode_utf16().collect();
    DrawTextW(
        hdc,
        &mut text,
        &mut rc,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    SelectObject(hdc, old);
    ReleaseDC(Some(hwnd), hdc);
}

pub(super) unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_PAINT {
        let result = DefSubclassProc(hwnd, msg, w, l);
        draw_search_hint(hwnd);
        return result;
    }
    // Enter/Esc 的 WM_KEYDOWN 已交给列表（`edit_key_goes_to_list`）并 return 0，但系统仍会
    // 为这次按键生成 WM_CHAR('\r'/0x1B) 投给同一个 EDIT；单行编辑框收到它默认会 beep。
    // 行内/设置搜索框的同一子类（edit_host.rs 的 `WM_CHAR if w.0 == VK_RETURN || ...`）
    // 早就静默吞掉，这里补齐，只拦这两个控制字符、不影响正常打字/粘贴。
    if msg == WM_CHAR && (w.0 == VK_RETURN.0 as usize || w.0 == VK_ESCAPE.0 as usize) {
        return LRESULT(0);
    }
    if msg == WM_SYSKEYDOWN {
        let parent = GetParent(hwnd).unwrap_or_default();
        if handle_sys_key(parent, w.0 as u32) {
            return LRESULT(0);
        }
    }
    if msg == WM_KEYDOWN {
        let parent = GetParent(hwnd).unwrap_or_default();
        let vk = w.0 as u32;
        let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
        // Delete：Ctrl+Del 总是删当前行；空搜索框里的 Del 也是（空框里它本来什么
        // 都不做）；有字又没有 Ctrl 时留给文本框删字符；Shift+Del 整个不碰。
        if vk == VK_DELETE.0 as u32 {
            let shift = (GetKeyState(0x10) as u16 & 0x8000) != 0;
            let len = GetWindowTextLengthW(hwnd).max(0) as usize;
            if !shift && delete_key_goes_to_list(ctrl, len) {
                delete_row(parent);
                return LRESULT(0);
            }
        }
        // Ctrl+Enter / Ctrl+1..6 / Ctrl+P：与窗口本身的 `WM_KEYDOWN` 共用一张判定。
        // 必须在 `edit_key_goes_to_list` 之前：Ctrl+Enter 里的回车不能被当成粘贴。
        if let Some(shortcut) = popup_shortcut(ctrl, vk) {
            run_popup_shortcut(parent, shortcut);
            return LRESULT(0);
        }
        if edit_key_goes_to_list(vk) && handle_key(parent, vk) {
            return LRESULT(0);
        }
    }
    DefSubclassProc(hwnd, msg, w, l)
}

/// 搜索框里哪些键交给列表（导航与执行）。`Delete` 不在这一组：它自己有
/// `delete_key_goes_to_list` 的三档规则（空框 / Ctrl / Shift）。
pub(super) fn edit_key_goes_to_list(vk: u32) -> bool {
    [
        VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_HOME, VK_END, VK_RETURN, VK_ESCAPE, VK_TAB, VK_F1,
    ]
    .map(|k| k.0 as u32)
    .contains(&vk)
}

/// 搜索框里的 Delete 什么时候归列表：`Ctrl+Del` 总是归（有字也能删这一条）；
/// 不带修饰时只在搜索框为空才归 —— 空框里 Delete 在 EDIT 里本来就是空操作。
/// `Shift+Del` 由调用方先挡掉（保留文本框的剪切语义），所以这里不看 Shift。
pub(super) fn delete_key_goes_to_list(ctrl: bool, edit_len: usize) -> bool {
    ctrl || edit_len == 0
}

/// 删除这一条之前要不要问一句：收藏与固定记录会弹确认框，普通未固定历史直接删。
/// 以前一律不问，Del 一下少一条；现在固定项也不会被误删。
pub(super) fn needs_confirm(mode: Mode, pinned: bool) -> bool {
    mode == Mode::Snippets || pinned
}

/// 历史页底栏说的是**这一次真会发生的事**：自动粘贴关着时 Enter 只复制，
/// 旧文案却一直写着"粘贴"——用户按下去没反应，只会以为复制失败。
pub(super) fn history_footer(auto_paste: bool) -> &'static str {
    if auto_paste {
        "单击选中 · 双击/Enter 粘贴 · Ctrl+Enter 只复制 · Tab 收藏 · Esc 关闭"
    } else {
        "单击选中 · 双击/Enter 复制（自动粘贴已关） · Ctrl+Enter 只复制 · Tab 收藏 · Esc 关闭"
    }
}

/// 失活这一下到底是不是"用户点走了"。菜单与确认框都是本窗自己的模态子窗，
/// 它们出现时也会发失活；把这两类当成点走，窗会在用户还没回答前消失。
pub(super) fn should_hide_on_deactivate(
    activated: bool,
    menu_open: bool,
    modal_open: bool,
) -> bool {
    activated && !menu_open && !modal_open
}

/// 列表里的"删除当前行"唯一入口：键盘 Del、菜单「删除」都走这里。
pub(super) fn delete_row(hwnd: HWND) {
    let Some((ask, what)) = with_state(hwnd, |st| {
        let row = st.selected()?;
        let what = if st.mode == Mode::Snippets {
            "个收藏"
        } else if row.pinned {
            "条固定记录"
        } else {
            "条记录"
        };
        Some((needs_confirm(st.mode, row.pinned), what))
    })
    .flatten() else {
        return;
    };
    if ask {
        let msg = format!("删除这 1 {what}？");
        let text = windows::core::HSTRING::from(msg);
        // 确认框是本窗的模态子窗：它出现的失活不是"用户点走了"（见 `should_hide_on_deactivate`）。
        with_state(hwnd, |st| st.modal_open = true);
        let answer = unsafe {
            MessageBoxW(
                Some(hwnd),
                windows::core::PCWSTR(text.as_ptr()),
                w!("删除剪贴板内容"),
                MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0),
            )
        };
        with_state(hwnd, |st| st.modal_open = false);
        if answer != IDYES {
            return;
        }
    }
    with_state(hwnd, |st| st.delete_selected(hwnd));
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 返回 true = 这个键被弹窗吃掉了。
pub(super) fn handle_key(hwnd: HWND, vk: u32) -> bool {
    match vk {
        x if x == VK_UP.0 as u32 => {
            with_state(hwnd, |st| st.move_selection(hwnd, -1));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        x if x == VK_DOWN.0 as u32 => {
            with_state(hwnd, |st| st.move_selection(hwnd, 1));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        x if x == VK_PRIOR.0 as u32 || x == VK_NEXT.0 as u32 => {
            let dir = if x == VK_PRIOR.0 as u32 { -1 } else { 1 };
            with_state(hwnd, |st| {
                let step = st.visible_rows(hwnd).saturating_sub(1).max(1) as i32;
                st.move_selection(hwnd, dir * step);
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        x if x == VK_HOME.0 as u32 || x == VK_END.0 as u32 => {
            // 搜索框有文字时 Home/End 是光标键，不能抢。
            let caret = with_state(hwnd, |st| {
                !st.query.is_empty() && unsafe { GetFocus() } == st.edit
            })
            .unwrap_or(false);
            if caret {
                return false;
            }
            let end = x == VK_END.0 as u32;
            with_state(hwnd, |st| {
                let idx = if end {
                    st.rows().len().saturating_sub(1)
                } else {
                    0
                };
                st.move_selection_to(hwnd, idx);
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        x if x == VK_RETURN.0 as u32 => {
            let copied = with_state(hwnd, |st| st.copy_selected()).unwrap_or(false);
            crate::tracing_note(&format!("剪贴板弹窗回车 clip_enter copied={copied}"));
            finish_copy(hwnd, copied);
            true
        }
        x if x == VK_ESCAPE.0 as u32 => {
            hide_inner(hwnd, true);
            true
        }
        x if x == VK_TAB.0 as u32 => {
            with_state(hwnd, |st| {
                st.mode = match st.mode {
                    Mode::History => Mode::Snippets,
                    Mode::Snippets => Mode::Stats,
                    Mode::Stats => Mode::History,
                };
                st.sel = 0;
                st.scroll = 0;
                st.status = None;
                st.clamp_selection();
            });
            update_edit_visibility(hwnd);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        x if x == VK_DELETE.0 as u32 => {
            delete_row(hwnd);
            true
        }
        x if x == VK_F1.0 as u32 => {
            with_state(hwnd, |st| {
                st.mode = if st.mode == Mode::Stats {
                    Mode::History
                } else {
                    Mode::Stats
                };
                st.sel = 0;
                st.scroll = 0;
                // 与 Tab 同一口径：上一页那次操作的回执不是这一页的反馈。
                st.status = None;
            });
            update_edit_visibility(hwnd);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        }
        _ => false,
    }
}

/// 带 Ctrl 的快捷键。搜索框子类与弹窗自己的 `WM_KEYDOWN` 各收一半键：
/// 焦点在搜索框时走子类，焦点被点回弹窗本身（空白处、收藏/统计页）时走窗口，
/// 所以两张入口必须读同一份判定，否则同一组键会时灵时不灵。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PopupShortcut {
    CopyNoClose,
    Transform(Transform),
    TogglePin,
}

pub(super) fn popup_shortcut(ctrl: bool, vk: u32) -> Option<PopupShortcut> {
    if !ctrl {
        return None;
    }
    if vk == VK_RETURN.0 as u32 {
        return Some(PopupShortcut::CopyNoClose);
    }
    if (0x31..=0x36).contains(&vk) {
        return Transform::ALL
            .get((vk - 0x31) as usize)
            .copied()
            .map(PopupShortcut::Transform);
    }
    if vk == 0x50 {
        return Some(PopupShortcut::TogglePin);
    }
    None
}

pub(super) fn run_popup_shortcut(hwnd: HWND, shortcut: PopupShortcut) {
    match shortcut {
        PopupShortcut::CopyNoClose => {
            copy_without_closing(hwnd);
        }
        PopupShortcut::Transform(t) => {
            let copied = with_state(hwnd, |st| st.apply_transform(t)).unwrap_or(false);
            finish_copy(hwnd, copied);
        }
        PopupShortcut::TogglePin => {
            with_state(hwnd, |st| st.toggle_pin(hwnd));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

/// Ctrl+Enter：只复制、不关窗、不粘贴。给"还要接着翻历史"的人一个出口。
pub(super) fn copy_without_closing(hwnd: HWND) -> bool {
    let copied = with_state(hwnd, |st| {
        let ok = st.copy_selected();
        if ok {
            st.status = Some("已复制，窗口保持打开".to_string());
        }
        ok
    })
    .unwrap_or(false);
    crate::tracing_note(&format!("剪贴板弹窗 Ctrl+Enter copied={copied}"));
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// Alt+1..9：选中当前可视第 n 行并走正常复制路径。`WM_SYSKEYDOWN` 才收得到。
pub(super) fn handle_sys_key(hwnd: HWND, vk: u32) -> bool {
    if !(0x31..=0x39).contains(&vk) {
        return false;
    }
    let picked = with_state(hwnd, |st| {
        let visible = st.visible_rows(hwnd);
        let Some(idx) = sys_key_row(vk, st.scroll, st.rows().len(), visible) else {
            return false;
        };
        st.sel = idx;
        true
    })
    .unwrap_or(false);
    if !picked {
        return false;
    }
    let copied = with_state(hwnd, |st| st.copy_selected()).unwrap_or(false);
    crate::tracing_note(&format!("剪贴板弹窗 Alt+{} copied={copied}", vk - 0x30));
    finish_copy(hwnd, copied);
    true
}

/// Alt+数字键该落到哪一行（纯判据）：序号只认**当前画得出来**的那几行，
/// 被裁到屏外的行不能靠快捷键选中/复制/关窗。
pub(super) fn sys_key_row(
    vk: u32,
    scroll: usize,
    len: usize,
    visible_rows: usize,
) -> Option<usize> {
    if !(0x31..=0x39).contains(&vk) {
        return None;
    }
    let offset = (vk - 0x31) as usize;
    if offset >= visible_rows {
        return None;
    }
    let idx = scroll.checked_add(offset)?;
    (idx < len).then_some(idx)
}

pub(super) fn update_edit_visibility(hwnd: HWND) {
    if let Some((edit, mode)) = with_state(hwnd, |st| (st.edit, st.mode)) {
        unsafe {
            // 只有历史页有搜索框。收藏页与统计页把它藏起来：留着却不过滤收藏/统计，
            // 比看不见更像坏了。切回历史时顺手把焦点还给它。
            if mode == Mode::History {
                let _ = ShowWindow(edit, SW_SHOW);
                let _ = SetFocus(Some(edit));
            } else {
                let _ = ShowWindow(edit, SW_HIDE);
                let _ = SetFocus(Some(hwnd));
            }
        }
    }
}

pub(super) fn on_query_changed(hwnd: HWND) {
    let st = match unsafe { state_ptr(hwnd) } {
        Some(p) => p,
        None => return,
    };
    let text = unsafe { edit_text((*st).edit) };
    unsafe {
        (*st).query = text;
        (*st).sel = 0;
        (*st).scroll = 0;
        (*st).reload_history(hwnd, ReloadIntent::ResetTop);
        crate::tracing_note(&format!(
            "剪贴板搜索 clip_search qlen={} n={}",
            (*st).query.chars().count(),
            (*st).history.len()
        ));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

pub(super) unsafe fn edit_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd).max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(len)])
}

pub(super) fn mouse_xy(l: LPARAM) -> (i32, i32) {
    let raw = l.0 as u32;
    let x = (raw & 0xFFFF) as u16 as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

pub(super) fn row_at(hwnd: HWND, x: i32, y: i32) -> Option<usize> {
    with_state(hwnd, |st| {
        let (cw, ch) = client_size(hwnd);
        let lay = layout_for(cw, ch, st.dpi);
        let in_list = x >= lay.pad
            && x <= cw - lay.pad
            && y >= lay.list_top
            && y < lay.list_top + lay.row_h * lay.rows as i32;
        if !in_list {
            return None;
        }
        let idx = st.scroll + ((y - lay.list_top) / lay.row_h) as usize;
        if idx < st.rows().len() {
            Some(idx)
        } else {
            None
        }
    })
    .flatten()
}
