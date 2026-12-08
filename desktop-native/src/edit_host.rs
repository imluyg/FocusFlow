//! 行内 EDIT 的宿主窗与子类过程（从 `main.rs` 抽出，逻辑未改）。
//!
//! 主窗走 DirectComposition 合成，挂在它下面的子窗口会被合成内容盖住，所以输入框挂在**顶层**
//! 宿主窗下（宿主只画边框与底色）。Enter/Esc/失焦三条路与「提交给根属主」的口径见各函数注释。
use crate::*;

/// 行内 EDIT 的顶层宿主窗：画主题底 + 一圈描边，真正的 EDIT 是它的子窗口。
///
/// 主窗走 DirectComposition 合成，挂在主窗下面的子窗口会被那层合成内容盖住
/// （实测：原生按钮只透出一点、EDIT 整块看不见——字打进去了、光标也在，屏上一个像素都不变）。
/// 顶层弹出窗不受这层合成影响，所以输入框挂在它下面；宿主本身只负责那圈边框与底色。
pub(crate) unsafe extern "system" fn edit_host_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let owner = GetParent(hwnd).unwrap_or_default();
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                if let Some(app) = app_ptr(owner) {
                    if !app.edit_bg.is_invalid() {
                        let _ = FillRect(hdc, &rc, app.edit_bg);
                    }
                    if !app.edit_border.is_invalid() {
                        let _ = FrameRect(hdc, &rc, app.edit_border);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                // EDIT 的父子链是 主窗(属主) → 宿主 → EDIT，颜色问的是宿主；
                // 主题色在主窗那头。
                let owner = GetParent(hwnd).unwrap_or_default();
                if let Some(app) = app_ptr(owner) {
                    let hdc = HDC(w.0 as *mut core::ffi::c_void);
                    SetTextColor(hdc, app.edit_fg);
                    SetBkColor(hdc, app.edit_bg_color);
                    return LRESULT(app.edit_bg.0 as isize);
                }
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_COMMAND => {
                // EN_CHANGE = 0x0300。EDIT 的 id 是 0（建的时候没给），所以只认通知码。
                // 只转"字变了"这一种：EN_SETFOCUS/EN_UPDATE 每敲一下会来好几条。
                let code = ((w.0 >> 16) & 0xFFFF) as u32;
                if code == 0x0300 {
                    let owner = GetParent(hwnd).unwrap_or_default();
                    if !owner.0.is_null() {
                        let child = GetWindow(hwnd, GW_CHILD).unwrap_or_default();
                        let _ = PostMessageW(
                            Some(owner),
                            WM_EDIT_CHANGED,
                            WPARAM(child.0 as usize),
                            LPARAM(0),
                        );
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

/// 建一对「宿主 → EDIT」：宿主是顶层弹出窗，EDIT 缩在里面 2 px。
/// 行内编辑与搜索框各建一份（它们的子类 id 不同，焦点回执分得清）。
pub(crate) fn create_hosted_edit(parent: HWND, font: HFONT, subclass_id: usize) -> (HWND, HWND) {
    let hinst = unsafe { GetModuleHandleW(None) }
        .map(|m| m.into())
        .unwrap_or_default();
    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(edit_host_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_IBEAM).unwrap_or_default(),
            lpszClassName: EDIT_HOST_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    }
    let host = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            EDIT_HOST_CLASS,
            w!(""),
            WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
            0,
            0,
            100,
            24,
            Some(parent),
            None,
            None,
            None,
        )
    }
    .unwrap_or_default();
    let edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | 0x0080), // WS_CHILD | ES_AUTOHSCROLL
            2,
            2,
            96,
            20,
            Some(host),
            None,
            None,
            None,
        )
    }
    .unwrap_or_default();
    unsafe {
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(edit, Some(edit_proc), subclass_id, 0);
    }
    (host, edit)
}

/// `WM_EDIT_CHANGED`（宿主窗转来的"哪个 EDIT 变了"）该交给谁。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum EditChangedRoute {
    SettingsSearch,
    ClipSearch,
    Ignore,
}

pub(crate) fn edit_changed_route(
    edit: isize,
    search_edit: Option<isize>,
    clip_search_edit: Option<isize>,
) -> EditChangedRoute {
    if search_edit == Some(edit) {
        EditChangedRoute::SettingsSearch
    } else if clip_search_edit == Some(edit) {
        EditChangedRoute::ClipSearch
    } else {
        EditChangedRoute::Ignore
    }
}

/// 后台快照能不能落盘：周期没换，且期间 `refresh_now` 没落过新快照。
pub(crate) fn snapshot_is_current(
    period_at_load: i64,
    period_now: i64,
    gen_at_load: u64,
    gen_now: u64,
) -> bool {
    period_at_load == period_now && gen_at_load == gen_now
}

/// EDIT 的子类过程：Enter 提交、Esc 取消、失焦提交。
///
/// 为什么用子类化而不是在父窗口里接 `WM_COMMAND`：单个 EDIT 的 Enter 不会变成
/// `EN_*` 通知，Esc 更不会；这两个键只能靠自己截。
///
/// 回执投给**根属主**（主窗），不是 `GetParent`：行内 EDIT 挂在顶层宿主窗下
/// （`edit_host_proc`），`GetParent` 拿到的是宿主，主窗永远收不到提交。
/// 读宿主 EDIT 里的文字。用 `WM_GETTEXT` 而不是 `GetWindowTextW`：这一格是宿主窗下的
/// 子 EDIT，跨窗口取文本走消息更直白。实时筛与按 Enter 提交共用这一份。
pub(crate) fn read_hosted_edit_text(edit: HWND) -> String {
    // 长度现问：固定 256 会把更长的筛选词**静默截掉** —— 框里看着是全的，列表却按
    // 前半截筛（粘贴一条长路径时最明显）。
    let len = unsafe { GetWindowTextLengthW(edit) }.max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let n = unsafe {
        SendMessageW(
            edit,
            0x000D,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
        .0 as usize
    }
    .min(len);
    String::from_utf16_lossy(&buf[..n])
}

pub(crate) unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    const VK_RETURN: usize = 0x0D;
    const VK_ESCAPE: usize = 0x1B;
    unsafe {
        // 剪贴板页搜索框：导航键转给主窗（单行 EDIT 会把它们吞掉，页脚的
        //「Tab 切模式 / ↑↓ 选择」就成了空话）。
        if clip_search_key_goes_to_page(id, msg, w.0) {
            let owner = GetAncestor(hwnd, GA_ROOTOWNER);
            if !owner.0.is_null() {
                let _ = PostMessageW(Some(owner), WM_KEYDOWN, w, l);
            }
            return LRESULT(0);
        }
        match msg {
            WM_KEYDOWN if w.0 == VK_RETURN || w.0 == VK_ESCAPE => {
                let code = if w.0 == VK_RETURN { 1 } else { 2 };
                let owner = GetAncestor(hwnd, GA_ROOTOWNER);
                if !owner.0.is_null() {
                    let _ = PostMessageW(Some(owner), WM_EDIT_DONE, WPARAM(code), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_CHAR if w.0 == VK_RETURN || w.0 == VK_ESCAPE => LRESULT(0),
            // 焦点变化递回父窗：提示文案由父窗画，但只有控件没拿到焦点时才能画在那块矩形上
            // （见 `SEARCH_CUE` 与 `ensure_search_edit`）。哪个 EDIT 该递、哪条消息算"拿到"，
            // 全在 `search_focus_signal` 那一份判据里。
            WM_SETFOCUS | WM_KILLFOCUS => {
                if let Some(on) = search_focus_signal(id, msg) {
                    let owner = GetAncestor(hwnd, GA_ROOTOWNER);
                    if !owner.0.is_null() {
                        // 两页的搜索框各有一条回执：设置页与剪贴板页的提示文案分属两块矩形。
                        let out = if id == CLIP_SEARCH_EDIT_SUBCLASS {
                            WM_CLIP_SEARCH_FOCUS
                        } else {
                            WM_SEARCH_FOCUS
                        };
                        let _ = PostMessageW(Some(owner), out, WPARAM(on as usize), LPARAM(0));
                    }
                }
                DefSubclassProc(hwnd, msg, w, l)
            }
            // 不在这里做"失焦即提交"：窗口不是前台时 `SetFocus` 不会真正生效，
            // 而 EDIT 刚建出来就会收到一次假的 WM_KILLFOCUS，提交的会是预填的旧名字
            // （2026-10-26 实测）。提交由 Enter/Esc 和"点编辑框外面"两条路负责。
            _ => DefSubclassProc(hwnd, msg, w, l),
        }
    }
}
