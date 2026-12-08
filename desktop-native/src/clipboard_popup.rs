//! 剪贴板历史弹窗（历史 / 收藏 / 统计；文本、图片与文件条目都能复制）。
//!
//! 形态：`WS_POPUP` + `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`，**不设 owner**。设了 owner 之后
//! 主窗藏进托盘会把弹窗一起藏掉；而主窗可能是隐藏的，热键仍应能把历史叫出来。
//!
//! 焦点：打开时记住 `GetForegroundWindow`，Enter/Esc 关闭时还回去；被别的窗口点走
//! （`WM_ACTIVATE` 失活）只隐藏、不抢回焦点。全局热键唤起时 `SetForegroundWindow`
//! 可能被前台锁拒绝，用 `AttachThreadInput` 兜一次。
//!
//! 搜索框必须是弹窗的 `WS_CHILD` EDIT，不能复用主窗那套 `create_hosted_edit`：
//! 那个 host 是顶层窗，`place_hosted_edit` 会 `SetForegroundWindow(host)`，弹窗会立刻
//! 收到失活而自动关闭；`edit_proc` 还会把 `WM_EDIT_DONE` 递给主窗。

use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    FrameRect, GetDC, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DRAW_TEXT_FORMAT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FONT_WEIGHT, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, GetKeyState, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN,
    VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_TAB, VK_UP, VK_V,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetForegroundWindow, GetParent, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, MessageBoxW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, ShowWindowAsync,
    TrackPopupMenu, CS_DBLCLKS, ES_AUTOHSCROLL, GWLP_USERDATA, HMENU, HWND_TOPMOST, IDYES,
    MB_ICONQUESTION, MB_YESNO, MESSAGEBOX_STYLE, MF_POPUP, MF_SEPARATOR, MF_STRING, SWP_SHOWWINDOW,
    SW_HIDE, SW_RESTORE, SW_SHOW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    TRACK_POPUP_MENU_FLAGS, WA_INACTIVE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use focusflow_core::clipboard::{self, ClipItem, ClipKind, ClipStats, Snippet, Transform};

use crate::clip_list::{self, ReloadIntent, Viewport};

mod draw;
mod menu;
mod restore;
mod wndproc;

use draw::*;
use menu::*;
use restore::*;
use wndproc::*;

const EDIT_ID: usize = 1;
/// 搜索框为空时我们自己画的提示。不用 `EM_SETCUEBANNER`：它要 comctl32 v6 的
/// 激活上下文，这个 exe 没带那份 manifest（主窗那条已实测发完什么都不画）。
const SEARCH_HINT: &str = "搜索：空格分词，可加 img:/file:/app:";
const EN_CHANGE: u16 = 0x0300;

const MENU_COPY: u32 = 1;
const MENU_PIN: u32 = 2;
const MENU_DELETE: u32 = 3;
const MENU_SNIPPET: u32 = 4;
const MENU_STATS: u32 = 5;
const MENU_CLEAR: u32 = 6;
const MENU_PAUSE_15: u32 = 7;
const MENU_PAUSE_60: u32 = 8;
const MENU_RESUME: u32 = 9;
const MENU_TRANSFORM_BASE: u32 = 100;
/// 抢前台的重试定时器（只给弹窗自己用，和主窗的 100ms 心跳不冲突）。
const ACTIVATE_TIMER: usize = 0x0C1A;
/// 关闭弹窗后"还焦点（并按需粘贴）"的重试定时器。
const RESTORE_TIMER: usize = 0x0C1B;
const RESTORE_TICK_MS: u32 = 25;
/// 12 跳 ≈ 300ms：足够前台锁松开或最小化窗口还原，又不会在用户已经走开时一直抢。
const RESTORE_MAX_TICKS: u8 = 12;
/// 连续这么多跳前台都是第三方窗口就放弃 —— 用户刚点了别处，不再把焦点硬拽回去。
const RESTORE_MAX_STRAY: u8 = 4;
/// 历史列表一次加载多少条。库默认上限也是 500；再往上只该靠搜索，不该靠滚动。
const HISTORY_LIMIT: i64 = 500;

/// 最近一次"没能把焦点还回去 / 没能粘贴"的原因。弹窗已经关了，写日志没人看；
/// 下次打开时放到状态条。
static LAST_RESTORE_ISSUE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

static PALETTE_HWND: AtomicIsize = AtomicIsize::new(0);

/// 弹窗改过剪贴板库的代数（收藏增删、历史固定/删除/清空）。管理页开着时主循环读它，
/// 变了就重查 —— 否则在弹窗里存一条收藏，回到已经开着的管理页还是旧列表。
static DATA_GEN: AtomicU64 = AtomicU64::new(1);

fn bump_data_gen() {
    DATA_GEN.fetch_add(1, Ordering::Release);
}

pub fn data_generation() -> u64 {
    DATA_GEN.load(Ordering::Acquire)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    History,
    Snippets,
    Stats,
}

#[derive(Clone)]
struct Row {
    id: i64,
    /// 历史条目是内容；收藏是收藏内容。
    content: String,
    /// 收藏名；历史条目为空。
    name: String,
    source: String,
    time: String,
    pinned: bool,
    kind: ClipKind,
    image_path: Option<String>,
    file_paths: Vec<String>,
    /// 文件条目里已经不在磁盘上的路径数。`None` = 还没查（只对可视行查，避免
    /// 500 行 × 每条最多 20 个路径 × 每次击键上万次磁盘 stat）。
    missing_files: Option<usize>,
}

/// 关闭弹窗后的还焦点任务：每一跳都确认目标还活着、前台真的换过去了，再决定粘不粘。
#[derive(Clone, Copy)]
struct RestoreJob {
    target: HWND,
    paste: bool,
    ticks_left: u8,
    stray_ticks: u8,
    /// 还能"硬抢"几次前台。正常粘贴第一跳必须抢一次；之后用户如果已经点去别处，
    /// 再每跳硬拽就是把焦点从人手里抢回来。
    claim_left: u8,
}

struct Palette {
    bg: COLORREF,
    card: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    line: COLORREF,
    selected: COLORREF,
}

impl Palette {
    fn for_theme(dark: bool) -> Self {
        fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
            COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
        }
        if dark {
            Self {
                bg: rgb(0x1B, 0x1F, 0x2A),
                card: rgb(0x23, 0x28, 0x38),
                text: rgb(0xE8, 0xEC, 0xF4),
                muted: rgb(0x9A, 0xA4, 0xB8),
                accent: rgb(0x5B, 0x9C, 0xF7),
                line: rgb(0x2E, 0x35, 0x48),
                selected: rgb(0x2A, 0x3B, 0x55),
            }
        } else {
            Self {
                bg: rgb(0xF5, 0xF7, 0xFB),
                card: rgb(0xFF, 0xFF, 0xFF),
                text: rgb(0x1B, 0x1F, 0x2A),
                muted: rgb(0x66, 0x70, 0x85),
                accent: rgb(0x25, 0x63, 0xEB),
                line: rgb(0xD6, 0xDC, 0xE6),
                selected: rgb(0xE3, 0xEC, 0xFC),
            }
        }
    }
}

struct State {
    edit: HWND,
    prev_fg: HWND,
    mode: Mode,
    query: String,
    history: Vec<Row>,
    snippets: Vec<Row>,
    stats: Option<ClipStats>,
    /// 两份清单这一轮是不是读失败了：列表为空时必须说读不出来，不能说"还没有"。
    history_load_failed: bool,
    snippets_load_failed: bool,
    sel: usize,
    scroll: usize,
    status: Option<String>,
    /// 右键菜单开着时不要把 `WM_ACTIVATE` 失活当成"用户点走了" —— 菜单自己的弹开会
    /// 让弹窗短暂失去激活，不挡一下会在菜单出现的同时把窗藏掉。
    menu_open: bool,
    /// 确认框（`MessageBoxW`）开着时同理：它也是本窗自己的模态子窗，
    /// 失活那一下不是用户点走了。不挡的话弹窗会连同确认框一起消失，
    /// 删除在看不见的地方继续，用户只看到"按 Del 后程序卡住"。
    modal_open: bool,
    /// 这一轮显示里有没有真正拿到过激活。没有的话，刚 `ShowWindow` 时那条失活消息
    /// 不是"用户点走了"，不能据此关窗（否则热键按下去只会闪一个隐藏窗）。
    activated: bool,
    /// 抢前台的重试还剩几次。
    activate_tries: u8,
    /// 关闭弹窗后的还焦点/粘贴任务。
    restore: Option<RestoreJob>,
    dpi: f32,
    font: HFONT,
    font_small: HFONT,
    /// 搜索框的底色刷子：EDIT 自己画背景，父窗在 `WM_CTLCOLOREDIT` 里把这把刷子交给它。
    edit_bg: HBRUSH,
    pal: Palette,
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.font.0));
            let _ = DeleteObject(HGDIOBJ(self.font_small.0));
            let _ = DeleteObject(HGDIOBJ(self.edit_bg.0));
        }
    }
}

impl State {
    fn rows(&self) -> &[Row] {
        match self.mode {
            Mode::History => &self.history,
            Mode::Snippets => &self.snippets,
            Mode::Stats => &[],
        }
    }

    /// 当前这一屏的空列表是不是"没读出来"。
    fn load_failed(&self) -> bool {
        match self.mode {
            Mode::History => self.history_load_failed,
            Mode::Snippets => self.snippets_load_failed,
            Mode::Stats => false,
        }
    }

    fn selected(&self) -> Option<&Row> {
        self.rows().get(self.sel)
    }

    fn clamp_selection(&mut self) {
        let len = self.rows().len();
        if len == 0 {
            self.sel = 0;
            self.scroll = 0;
        } else {
            self.sel = self.sel.min(len - 1);
            self.scroll = self.scroll.min(self.sel);
        }
    }

    fn reload_history(&mut self, hwnd: HWND, intent: ReloadIntent) {
        let visible = self.visible_rows(hwnd);
        let prev_id = self.history.get(self.sel).map(|r| r.id);
        let prev = Viewport {
            sel: self.sel,
            scroll: self.scroll,
        };
        let was_at_top = self.scroll == 0;
        let old = std::mem::take(&mut self.history);
        match load_history(&self.query) {
            Ok(mut rows) => {
                inherit_missing(&old, &mut rows);
                self.history = rows;
                self.history_load_failed = false;
                self.status = None;
            }
            Err(e) => {
                self.history.clear();
                self.history_load_failed = true;
                self.status = Some(e);
            }
        }
        if self.mode == Mode::History {
            let ids: Vec<i64> = self.history.iter().map(|r| r.id).collect();
            let vp = clip_list::settle(&ids, prev_id, prev, was_at_top, visible, intent);
            self.sel = vp.sel;
            self.scroll = vp.scroll;
        }
    }

    fn reload_all(&mut self, hwnd: HWND, intent: ReloadIntent) {
        self.reload_history(hwnd, intent);
        let visible = self.visible_rows(hwnd);
        let prev_id = self.snippets.get(self.sel).map(|r| r.id);
        let prev = Viewport {
            sel: self.sel,
            scroll: self.scroll,
        };
        let was_at_top = self.scroll == 0;
        let old = std::mem::take(&mut self.snippets);
        match clipboard::snippets() {
            Ok(items) => {
                let mut rows: Vec<Row> = items.into_iter().map(row_from_snippet).collect();
                inherit_missing(&old, &mut rows);
                self.snippets = rows;
                self.snippets_load_failed = false;
            }
            Err(e) => {
                self.snippets.clear();
                self.snippets_load_failed = true;
                // core 返回的正文已经带「读收藏失败：」，这里只转发，别叠第二层。
                self.status = Some(e);
            }
        }
        if self.mode == Mode::Snippets {
            let ids: Vec<i64> = self.snippets.iter().map(|r| r.id).collect();
            let vp = clip_list::settle(&ids, prev_id, prev, was_at_top, visible, intent);
            self.sel = vp.sel;
            self.scroll = vp.scroll;
        }
        self.stats = clipboard::stats(7).ok();
        self.clamp_selection();
    }

    fn move_selection(&mut self, hwnd: HWND, delta: i32) {
        let len = self.rows().len();
        if len == 0 {
            self.sel = 0;
            self.scroll = 0;
            return;
        }
        let next = (self.sel as i32 + delta).clamp(0, len as i32 - 1) as usize;
        self.sel = next;
        let (w, h) = client_size(hwnd);
        let lay = layout_for(w, h, self.dpi);
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + lay.rows {
            self.scroll = self.sel + 1 - lay.rows;
        }
    }

    fn move_selection_to(&mut self, hwnd: HWND, idx: usize) {
        let len = self.rows().len();
        if len == 0 {
            self.sel = 0;
            self.scroll = 0;
            return;
        }
        let idx = idx.min(len - 1);
        let delta = idx as i32 - self.sel as i32;
        self.move_selection(hwnd, delta);
    }

    /// 当前布局一次能画多少行（翻页与滚轮夹取都按它算）。
    fn visible_rows(&self, hwnd: HWND) -> usize {
        let (w, h) = client_size(hwnd);
        layout_for(w, h, self.dpi).rows
    }

    /// 只补**可视行**的失效检查：`Path::exists` 是磁盘 IO，不能跟着每一条历史走。
    fn fill_missing_visible(&mut self, first: usize, visible: usize) {
        let rows = match self.mode {
            Mode::History => &mut self.history,
            Mode::Snippets => &mut self.snippets,
            Mode::Stats => return,
        };
        for row in rows.iter_mut().skip(first).take(visible) {
            if row.kind == ClipKind::File && row.missing_files.is_none() {
                row.missing_files = Some(clipboard::split_alive_paths(&row.file_paths).1.len());
            }
        }
    }

    fn copy_selected(&mut self) -> bool {
        let Some(row) = self.selected().cloned() else {
            return false;
        };
        // 文本/图片/文件三条路都在 core：图片写回会顺带报出实际交了哪几种格式。
        match clipboard::copy_parts(
            row.kind,
            &row.content,
            row.image_path.as_deref(),
            &row.file_paths,
        ) {
            Ok(_) => {
                if self.mode == Mode::Snippets {
                    let _ = clipboard::touch_snippet(row.id);
                }
                true
            }
            Err(e) => {
                self.status = Some(format!("复制失败：{e}"));
                crate::tracing_note(&format!("剪贴板弹窗复制到剪贴板失败：{e}"));
                false
            }
        }
    }

    fn toggle_pin(&mut self, hwnd: HWND) {
        if self.mode != Mode::History {
            self.status = Some("收藏不能固定".to_string());
            return;
        }
        let Some(row) = self.selected().cloned() else {
            return;
        };
        match clipboard::set_pinned(row.id, !row.pinned) {
            Ok(true) => {
                bump_data_gen();
                self.reload_all(hwnd, ReloadIntent::Keep);
                self.status = Some(if row.pinned {
                    "已取消固定".to_string()
                } else {
                    "已固定（裁剪时不会删）".to_string()
                });
            }
            Ok(false) => self.status = Some("这一条已经不在了".to_string()),
            Err(e) => self.status = Some(format!("更新固定状态失败：{e}")),
        }
    }

    fn delete_selected(&mut self, hwnd: HWND) {
        let Some(row) = self.selected().cloned() else {
            return;
        };
        let result = match self.mode {
            Mode::Snippets => clipboard::delete_snippet(row.id),
            _ => clipboard::delete(row.id),
        };
        match result {
            Ok(true) => {
                bump_data_gen();
                self.reload_all(hwnd, ReloadIntent::Keep);
                self.status = Some("已删除".to_string());
            }
            Ok(false) => self.status = Some("这一条已经不在了".to_string()),
            Err(e) => self.status = Some(format!("删除失败：{e}")),
        }
    }

    fn save_snippet(&mut self, hwnd: HWND) {
        let Some(row) = self.selected().cloned() else {
            return;
        };
        if row.kind != ClipKind::Text {
            self.status = Some("图片/文件条目不能存为收藏".to_string());
            return;
        }
        match clipboard::add_snippet("", &row.content) {
            Ok(_) => {
                bump_data_gen();
                self.reload_all(hwnd, ReloadIntent::Keep);
                self.status = Some("已存为收藏（Tab 切到收藏列表）".to_string());
            }
            Err(e) => self.status = Some(format!("存为收藏失败：{e}")),
        }
    }

    fn apply_transform(&mut self, t: Transform) -> bool {
        let Some(row) = self.selected().cloned() else {
            return false;
        };
        if row.kind != ClipKind::Text {
            self.status = Some("只有文本条目能加工".to_string());
            return false;
        }
        match t.apply(&row.content) {
            Ok(text) => match clipboard::write_text(&text) {
                Ok(()) => true,
                Err(e) => {
                    self.status = Some(format!("加工后写入剪贴板失败：{e}"));
                    false
                }
            },
            Err(e) => {
                self.status = Some(e);
                false
            }
        }
    }
}

fn row_from_item(item: ClipItem) -> Row {
    Row {
        id: item.id,
        content: item.content,
        name: String::new(),
        source: if item.source_app.is_empty() {
            "未知来源".to_string()
        } else {
            item.source_app
        },
        time: short_time(item.copied_at),
        pinned: item.pinned,
        kind: item.kind,
        image_path: item.image_path,
        file_paths: item.file_paths,
        // 失效与否只对可视行现查（见 `fill_missing_visible`）。
        missing_files: None,
    }
}

/// 历史列表的唯一读入口。抽出来是为了让"一次加载 500 条"能被单测看见
/// （旧实现把 100 写死在这里）。
fn load_history(query: &str) -> Result<Vec<Row>, String> {
    clipboard::search(query, HISTORY_LIMIT)
        .map(|items| items.into_iter().map(row_from_item).collect())
        .map_err(|e| format!("读剪贴板库失败：{e}"))
}

fn row_from_snippet(s: Snippet) -> Row {
    Row {
        id: s.id,
        content: s.content,
        name: if s.name.trim().is_empty() {
            "(未命名收藏)".to_string()
        } else {
            s.name
        },
        source: String::new(),
        time: short_time(s.created_at),
        pinned: false,
        kind: ClipKind::Text,
        image_path: None,
        file_paths: Vec::new(),
        missing_files: None,
    }
}

/// 重建 Row 时按 id 继承上一轮的失效检查结果。新复制每来一条都会重查整份列表，
/// 不继承的话可视的文件行每次都要重新 stat 一遍 —— 那正是"每复制一下就卡"的来源。
fn inherit_missing(old: &[Row], rows: &mut [Row]) {
    let mut known: std::collections::HashMap<i64, Option<usize>> =
        old.iter().map(|r| (r.id, r.missing_files)).collect();
    for row in rows.iter_mut() {
        if let Some(v) = known.remove(&row.id) {
            row.missing_files = v;
        }
    }
}

/// 行内文案：图片/文件在预览前加一个类型词；文件失效时把失效数放在**行首**，
/// 否则窄弹窗里右端的省略号会把它吃掉（实测 560 px 宽就看不见了）。
fn row_label(row: &Row) -> String {
    let text = preview_text(&row.content);
    match row.kind {
        ClipKind::Text => text,
        ClipKind::Image => format!("［图］{text}"),
        ClipKind::File if row.missing_files.unwrap_or(0) > 0 => {
            format!("［件·{} 个失效］{text}", row.missing_files.unwrap_or(0))
        }
        ClipKind::File => format!("［件］{text}"),
    }
}

fn short_time(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// 行里只画一行：换行折成空格，超长交给 `DT_END_ELLIPSIS`。纯函数，便于单测。
fn preview_text(content: &str) -> String {
    content.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Copy)]
struct Layout {
    pad: i32,
    search: RECT,
    list_top: i32,
    row_h: i32,
    rows: usize,
    footer_top: i32,
}

fn layout_for(w: i32, h: i32, dpi: f32) -> Layout {
    let s = |v: f32| (v * dpi / 96.0).round().max(1.0) as i32;
    let pad = s(16.0);
    let search = RECT {
        left: pad,
        top: s(46.0),
        right: (w - pad).max(pad + s(80.0)),
        bottom: s(80.0),
    };
    let list_top = s(92.0);
    let footer_top = (h - s(34.0)).max(list_top);
    let row_h = s(36.0);
    let rows = (((footer_top - list_top) / row_h).max(1)) as usize;
    Layout {
        pad,
        search,
        list_top,
        row_h,
        rows,
        footer_top,
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    ((r.right - r.left).max(1), (r.bottom - r.top).max(1))
}

unsafe fn state_ptr(hwnd: HWND) -> Option<*mut State> {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if p.is_null() {
        None
    } else {
        Some(p)
    }
}

/// 取弹窗自己的状态。调用方必须传本模块创建的弹窗句柄（`PALETTE_HWND`）；
/// 拿别的窗口来问只会得到 `None`，不会解引用到别处。
fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    unsafe { state_ptr(hwnd) }.map(|p| f(unsafe { &mut *p }))
}

fn dark_theme() -> bool {
    !focusflow_core::config::instance()
        .get_or("gui", "theme", "dark")
        .eq_ignore_ascii_case("light")
}

fn create_font(size_pt: f32, dpi: f32, weight: FONT_WEIGHT) -> HFONT {
    unsafe {
        CreateFontW(
            -((size_pt * dpi / 96.0).round() as i32),
            0,
            0,
            0,
            weight.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn register_class() -> Result<(), String> {
    static CLASS: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    CLASS
        .get_or_init(|| {
            let hinstance =
                unsafe { GetModuleHandleW(None) }.map_err(|e| format!("取模块句柄失败：{e}"))?;
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(popup_proc),
                hInstance: hinstance.into(),
                lpszClassName: w!("FocusFlowClipboardPalette"),
                ..Default::default()
            };
            if unsafe { RegisterClassW(&class) } == 0 {
                return Err("注册剪贴板弹窗类失败".to_string());
            }
            Ok(())
        })
        .clone()
}

/// 光标所在显示器的工作区里居中；尺寸按系统 DPI 缩放。
/// 弹窗该按哪个 DPI 排：优先光标所在显示器的有效 DPI，取不到再退回系统 DPI；
/// 两个都不可用时按 96 处理。纯函数，便于单测混合缩放的三种输入。
fn pick_dpi(monitor_dpi: Option<u32>, system_dpi: u32) -> f32 {
    match monitor_dpi.filter(|d| *d > 0).unwrap_or(system_dpi) {
        0 => 96.0,
        d => d as f32,
    }
}

fn placement() -> (i32, i32, i32, i32, f32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 800,
        }
    };
    // 程序是 PerMonitorV2：光标在副屏时按那块屏的有效 DPI 取尺寸，不能读系统 DPI
    // （它永远是主屏的）。混合缩放下读错会让弹窗整块偏小/偏大，字也跟着错档。
    let system_dpi = unsafe { GetDpiForSystem() };
    let mut mx = 0u32;
    let mut my = 0u32;
    let monitor_dpi = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut mx, &mut my) }
        .ok()
        .map(|_| mx);
    let dpi = pick_dpi(monitor_dpi, system_dpi);
    let w = ((560.0 * dpi / 96.0).round() as i32).min(work.right - work.left);
    // 560 高在 96/120dpi 下都是 12 行（旧 440 只有 8 行）；工作区太矮时仍按工作区截断。
    let h = ((560.0 * dpi / 96.0).round() as i32).min(work.bottom - work.top);
    let x = work.left + ((work.right - work.left - w) / 2).max(0);
    let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
    (x, y, w, h, dpi)
}

pub fn is_open() -> bool {
    let hwnd = PALETTE_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return false;
    }
    unsafe { IsWindowVisible(HWND(hwnd as *mut core::ffi::c_void)).as_bool() }
}

pub fn toggle(_main_hwnd: HWND) {
    if is_open() {
        // 热键再按一次是"收起来"：与 Esc 一样要把前台还给打开前那个窗口。
        // 走 `hide()` 的 false 分支会把焦点留在被藏起来的弹窗上，系统随后
        // 随便挑一个窗口激活——用户下一次按键就打到别的应用里去了。
        let raw = PALETTE_HWND.load(Ordering::Acquire);
        if raw != 0 {
            hide_inner(HWND(raw as *mut core::ffi::c_void), true);
        }
    } else {
        show();
    }
}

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

fn create_and_show() -> Result<(), String> {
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
fn apply_dpi(st: &mut State, dpi: f32) -> bool {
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
fn apply_theme(st: &mut State) {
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
fn place_edit(hwnd: HWND) {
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

fn reveal(hwnd: HWND) {
    // 上一次复制后的还焦点/粘贴任务不能让它在这次重开后突然发一发 Ctrl+V。
    cancel_restore(hwnd);
    let (x, y, w, h, dpi) = placement();
    // 先记焦点再显示：`SWP_SHOWWINDOW` 之后 `GetForegroundWindow` 可能已经是弹窗自己。
    let prev_fg = unsafe { GetForegroundWindow() };
    // 复用的窗口可能是在另一块屏、另一档缩放下建的：先把 DPI 换到光标这块屏。
    let _ = with_state(hwnd, |st| apply_dpi(st, dpi));
    // 复位必须在上屏**之前**：`SWP_SHOWWINDOW` 可能当场就把窗口激活（见上面 prev_fg 的
    // 注释），那条 WM_ACTIVATE 已经把 `activated` 置成 true；若上屏之后再清一次，
    // 之后真正点走时 `should_hide_on_deactivate` 会判成"还没激活过"，弹窗留在最前面不消失。
    let _ = with_state(hwnd, |st| {
        st.activated = false;
        st.activate_tries = 2;
    });
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
    }
    // 窗口已上屏：此时换配色与 EDIT 底色，再让搜索框按新底色重画。
    let _ = with_state(hwnd, apply_theme);
    let actual = unsafe { GetDpiForWindow(hwnd) };
    if actual > 0 {
        let swapped = with_state(hwnd, |st| apply_dpi(st, actual as f32)).unwrap_or(false);
        if swapped {
            // 尺寸已经换过、WM_SIZE 那一拍用的还是旧档：按新档再摆一次搜索框。
            place_edit(hwnd);
        }
    }
    if let Some(edit) = with_state(hwnd, |st| {
        st.mode = Mode::History;
        st.sel = 0;
        st.scroll = 0;
        st.query.clear();
        st.prev_fg = prev_fg;
        // `activated` / `activate_tries` 已在上屏之前复位（那一序决定失焦能不能收起）。
        // 上一次打开时留下的「已删除」「已固定」不是这一次的反馈，重开就清掉。
        st.status = None;
        st.reload_all(hwnd, ReloadIntent::ResetTop);
        // 先清搜索框再写原因：SetWindowTextW 会同步投 EN_CHANGE → on_query_changed →
        // reload_history，而它的成功分支把 status 置 None —— 顺序反了，上一次还焦点
        // 失败的解释就永远上不了屏（这条消息只在"下次打开"时才说）。
        unsafe {
            let _ = SetWindowTextW(st.edit, w!(""));
        }
        if let Some(msg) = take_restore_issue() {
            st.status = Some(msg);
        }
        st.edit
    }) {
        update_edit_visibility(hwnd);
        unsafe {
            claim_foreground(hwnd);
            let _ = SetFocus(Some(edit));
            let _ = SetTimer(Some(hwnd), ACTIVATE_TIMER, 80, None);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn claim_foreground(hwnd: HWND) {
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == hwnd {
            return;
        }
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != me && AttachThreadInput(fg_thread, me, true).as_bool() {
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(fg_thread, me, false);
        }
    }
}

/// 复制成功后的收尾：关窗，然后由 `RESTORE_TIMER` 一跳一跳地把焦点还给原窗口，
/// 确认前台真的换过去了才注入 Ctrl+V。
///
/// 失败不回滚、也不重开弹窗：内容已经在剪贴板里，退路就是让用户自己按一下 Ctrl+V；
/// 失败原因写日志，并在下次打开弹窗时放到状态条（弹窗已经关了，当场没人看得到）。
fn finish_copy(hwnd: HWND, copied: bool) {
    if !copied {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return;
    }
    let auto = clipboard::auto_paste_enabled();
    let prev = with_state(hwnd, |st| st.prev_fg).unwrap_or_default();
    let has_target = !prev.0.is_null() && unsafe { IsWindow(Some(prev)) }.as_bool();
    let is_self = has_target && clipboard::window_belongs_to_us(prev.0 as isize);
    if auto {
        if let Err(why) = autopaste_gate(has_target, is_self, true) {
            // 拒绝时窗口留着：原因要当场看得见，而且内容已经在剪贴板了 ——
            // 藏起来的唯一后果是用户以为没复制上，下次打开才看到一句话。
            crate::tracing_note(&format!("clip_autopaste ok=false why={why} kept=1"));
            let msg = kept_message(why);
            with_state(hwnd, |st| st.status = Some(msg));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
    } else if !has_target {
        // auto_paste 关着且没有目标：复制完就关窗（保持既有行为）。
        hide_palette(hwnd);
        return;
    }
    hide_palette(hwnd);
    start_restore(hwnd, prev, auto);
}

pub fn hide() {
    let hwnd = PALETTE_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    hide_inner(HWND(hwnd as *mut core::ffi::c_void), false);
}

pub fn destroy() {
    let hwnd = PALETTE_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = DestroyWindow(HWND(hwnd as *mut core::ffi::c_void));
    }
    PALETTE_HWND.store(0, Ordering::Release);
}

pub fn notify_changed() {
    let hwnd = PALETTE_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return;
    }
    with_state(hwnd, |st| st.reload_all(hwnd, ReloadIntent::Keep));
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 隐藏弹窗的唯一入口。顺手停掉"抢前台"重试定时器：只 `ShowWindow(SW_HIDE)`
/// 会让那个定时器继续每 80ms 抢一次前台，用户看不到窗却觉得键盘被抢走。
fn hide_palette(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), ACTIVATE_TIMER);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn hide_inner(hwnd: HWND, restore_focus: bool) {
    let prev = with_state(hwnd, |st| st.prev_fg).unwrap_or_default();
    hide_palette(hwnd);
    if restore_focus
        && !prev.0.is_null()
        && prev != hwnd
        && unsafe { IsWindow(Some(prev)) }.as_bool()
    {
        start_restore(hwnd, prev, false);
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 弹窗这块的生产码：`clipboard_popup.rs` 本体 + `clipboard_popup/` 下的子模块。
    ///
    /// 每份文件在自己的 `#[cfg(test)]` 之前切一刀再拼 —— 扫描口径与拆分成单文件时一致；
    /// 新拆一个文件时这里必须跟着加。
    fn prod_src() -> String {
        let mut out = String::new();
        for f in [
            include_str!("clipboard_popup.rs"),
            include_str!("clipboard_popup/draw.rs"),
            include_str!("clipboard_popup/restore.rs"),
            include_str!("clipboard_popup/menu.rs"),
            include_str!("clipboard_popup/wndproc.rs"),
        ] {
            let s = f.replace("\r\n", "\n");
            let cut = s.find("#[cfg(test)]").unwrap_or(s.len());
            out.push_str(&s[..cut]);
            out.push('\n');
        }
        out
    }

    #[test]
    fn layout_leaves_room_for_rows_and_footer() {
        let lay = layout_for(1120, 880, 192.0);
        assert!(lay.rows >= 3, "高 DPI 下也要留出至少三行");
        assert!(lay.search.bottom < lay.list_top);
        assert!(lay.footer_top > lay.list_top);
        assert!(lay.search.right > lay.search.left);
    }

    #[test]
    fn layout_survives_a_tiny_window() {
        let lay = layout_for(10, 10, 96.0);
        assert_eq!(lay.rows, 1);
        assert!(lay.search.right > lay.search.left);
    }

    /// 标题的「N 条」不许把读失败折成 0：正文写着没读出来，右上角却说 0 条。
    #[test]
    fn the_header_count_never_turns_a_failed_read_into_zero() {
        assert_eq!(header_count(Mode::History, 0, true), "读不出来");
        assert_eq!(header_count(Mode::Snippets, 0, true), "读不出来");
        assert_eq!(header_count(Mode::History, 0, false), "0 条", "真没记录");
        assert_eq!(header_count(Mode::Snippets, 7, false), "7 条");
        assert_eq!(header_count(Mode::Stats, 0, false), "");
    }

    #[test]
    fn preview_flattens_newlines_and_spaces() {
        assert_eq!(preview_text("  a\n\n b\tc  "), "a b c");
        assert_eq!(preview_text("没有空白"), "没有空白");
        assert_eq!(preview_text("   "), "");
    }

    #[test]
    fn short_time_has_a_readable_shape() {
        let t = short_time(1_700_000_000_000);
        assert_eq!(t.len(), 11, "MM-DD HH:MM");
        assert_eq!(&t[2..3], "-");
        assert_eq!(&t[5..6], " ");
        assert_eq!(&t[8..9], ":");
    }

    #[test]
    fn autopaste_gate_names_each_refusal() {
        assert_eq!(autopaste_gate(true, false, true), Ok(()));
        assert_eq!(
            autopaste_gate(false, false, true),
            Err("没有可粘贴的目标窗口")
        );
        assert_eq!(
            autopaste_gate(true, true, true),
            Err("目标是本程序自己的窗口")
        );
        assert_eq!(
            autopaste_gate(true, false, false),
            Err("焦点没能还给原窗口（前台锁或提权窗口）")
        );
    }

    #[test]
    fn delete_in_the_search_box_edits_text_instead_of_deleting_history() {
        assert!(
            !edit_key_goes_to_list(VK_DELETE.0 as u32),
            "Delete 在搜索框里必须留给文本框；交给列表会在改字时删掉一条历史（无确认框）"
        );
        for key in [
            VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_HOME, VK_END, VK_RETURN, VK_ESCAPE, VK_TAB, VK_F1,
        ] {
            assert!(
                edit_key_goes_to_list(key.0 as u32),
                "导航/执行键 {} 应当交给列表",
                key.0
            );
        }
    }

    fn label_row(kind: ClipKind, missing: usize) -> Row {
        Row {
            id: 1,
            content: "1 个文件：a.txt".to_string(),
            name: String::new(),
            source: String::new(),
            time: String::new(),
            pinned: false,
            kind,
            image_path: None,
            file_paths: vec!["C:\\a.txt".to_string()],
            missing_files: Some(missing),
        }
    }

    #[test]
    fn layout_at_the_new_default_height_shows_twelve_rows() {
        let lay = layout_for(560, 560, 96.0);
        assert_eq!(lay.rows, 12, "560 高应比旧 440 多出四行");
    }

    #[test]
    fn history_loads_past_the_old_hundred_item_cap() {
        let _lock = focusflow_core::paths::test_app_dir_lock();
        let _dir = focusflow_core::paths::test_app_dir("clip_popup_limit");
        focusflow_core::clipboard::init_db().unwrap();
        let t = focusflow_core::clipboard::now_ms();
        for i in 0..120 {
            focusflow_core::clipboard::ingest(&format!("item {i}"), "", t + i).unwrap();
        }
        assert_eq!(
            load_history("").unwrap().len(),
            120,
            "旧实现把上限写死成 100，这里必须是 120"
        );
    }

    #[test]
    fn restore_action_covers_every_exit() {
        assert_eq!(
            next_restore_action(false, false, false, 5, 0, false),
            RestoreAction::TargetGone
        );
        assert_eq!(
            next_restore_action(true, true, false, 5, 0, false),
            RestoreAction::ForegroundReady
        );
        assert_eq!(
            next_restore_action(true, false, false, 5, RESTORE_MAX_STRAY, false),
            RestoreAction::GiveUpStray,
            "用户已经点了别的窗口就不再抢"
        );
        assert_eq!(
            next_restore_action(true, false, false, 0, 0, false),
            RestoreAction::GiveUpTimeout
        );
        assert_eq!(
            next_restore_action(true, false, true, 5, 0, false),
            RestoreAction::Wait,
            "前台还是刚隐藏的弹窗：等它让位"
        );
        assert_eq!(
            next_restore_action(true, false, false, 5, 0, false),
            RestoreAction::WaitStray
        );
    }

    #[test]
    fn the_restore_job_claims_the_foreground_exactly_once() {
        // 第一跳无条件抢一次：正常粘贴靠它。
        assert_eq!(
            next_restore_action(true, false, true, 5, 0, true),
            RestoreAction::ClaimAndWait
        );
        assert_eq!(
            next_restore_action(true, false, false, 5, RESTORE_MAX_STRAY, true),
            RestoreAction::ClaimAndWait,
            "抢的那一跳比 stray 上限优先"
        );
        // 抢过之后（claim_left = 0）不再每跳硬拽：第三方窗口只累计 stray。
        assert_eq!(
            next_restore_action(true, false, false, 5, 0, false),
            RestoreAction::WaitStray
        );
        assert_eq!(
            next_restore_action(true, false, false, 5, RESTORE_MAX_STRAY, false),
            RestoreAction::GiveUpStray
        );
    }

    #[test]
    fn a_refused_autopaste_says_why_the_palette_stayed() {
        assert_eq!(
            kept_message("目标是本程序自己的窗口"),
            "已复制 · 目标是本程序窗口，未自动粘贴（Ctrl+V 粘贴，Esc 关闭）"
        );
        assert_eq!(
            kept_message("没有可粘贴的目标窗口"),
            "已复制 · 没有可粘贴的窗口（Esc 关闭）"
        );
        assert_eq!(
            kept_message("焦点没能还给原窗口（前台锁或提权窗口）"),
            "已复制 · 未自动粘贴：焦点没能还给原窗口（前台锁或提权窗口）；请按 Ctrl+V"
        );
    }

    #[test]
    fn the_delete_key_routing_has_three_tiers() {
        assert!(
            delete_key_goes_to_list(false, 0),
            "空搜索框里的 Del 在文本框里什么也不做，归列表"
        );
        assert!(
            !delete_key_goes_to_list(false, 3),
            "有字又没有 Ctrl：留给文本框删字符"
        );
        assert!(
            delete_key_goes_to_list(true, 3),
            "Ctrl+Del 总是删当前行，搜索框有字也一样"
        );
        assert!(delete_key_goes_to_list(true, 0));
    }

    #[test]
    fn only_pinned_rows_and_snippets_ask_before_deleting() {
        assert!(!needs_confirm(Mode::History, false), "普通历史直接删");
        assert!(
            needs_confirm(Mode::History, true),
            "固定项要问一句：删了就没了"
        );
        assert!(needs_confirm(Mode::Snippets, false), "收藏要问一句");
        assert!(needs_confirm(Mode::Snippets, true));
    }

    /// `EM_SETCUEBANNER` 在这个 exe 里什么都不画（没有 comctl32 v6 的激活上下文），
    /// 提示只能由搜索框子窗自己补；别再退回那条死路。
    #[test]
    fn the_search_hint_is_drawn_ourselves_since_the_cue_banner_is_dead() {
        let src = prod_src();
        let prod = &src[..src.len()];
        assert!(
            !prod.contains("EM_SETCUEBANNER,"),
            "这个 exe 没有 comctl32 v6，cue banner 不会画任何字"
        );
        assert!(
            prod.contains("draw_search_hint(hwnd)"),
            "空搜索框的提示没人画，等于框里什么都没有"
        );
        assert!(
            SEARCH_HINT.contains("img:") && SEARCH_HINT.contains("app:"),
            "提示要写清可用的前缀：{SEARCH_HINT}"
        );
    }

    #[test]
    fn ctrl_shortcuts_are_the_same_whether_the_edit_or_the_popup_has_focus() {
        assert_eq!(
            popup_shortcut(true, VK_RETURN.0 as u32),
            Some(PopupShortcut::CopyNoClose)
        );
        assert_eq!(
            popup_shortcut(true, 0x31),
            Some(PopupShortcut::Transform(Transform::Trim))
        );
        assert_eq!(
            popup_shortcut(true, 0x36),
            Some(PopupShortcut::Transform(Transform::Lower))
        );
        assert_eq!(popup_shortcut(true, 0x50), Some(PopupShortcut::TogglePin));
        for vk in [VK_RETURN.0 as u32, 0x31, 0x36, 0x50] {
            assert_eq!(popup_shortcut(false, vk), None, "没有 Ctrl 就不是快捷键");
        }
        // 搜索框子类与弹窗 WM_KEYDOWN 各收一半焦点，两张入口必须问同一个判定。
        let src = prod_src();
        let prod = &src[..src.len()];
        assert_eq!(
            prod.matches("popup_shortcut(ctrl, vk)").count(),
            2,
            "两张键盘入口要共用 popup_shortcut，否则焦点换个地方就不灵"
        );
    }

    /// 还焦点失败的原因只在"下次打开"时才说。`reveal` 里清空搜索框会同步触发
    /// EN_CHANGE → `reload_history`，成功分支把 status 置 None；先写原因再清框，
    /// 这条解释就被冲掉了。
    #[test]
    fn the_restore_issue_is_written_after_the_search_box_is_cleared() {
        let src = prod_src();
        let prod = &src[..src.len()];
        let reveal = &prod[prod.find("fn reveal(").expect("reveal 找不到了")..];
        let clear = reveal
            .find("SetWindowTextW(st.edit")
            .expect("reveal 里没有清空搜索框");
        let issue = reveal
            .find("take_restore_issue()")
            .expect("reveal 里没有还焦点的原因");
        assert!(
            issue > clear,
            "清空搜索框引起的重查会把原因冲掉：先清框，再写这条消息"
        );
    }

    #[test]
    fn the_activation_flag_is_reset_before_the_window_is_shown_again() {
        let src = prod_src();
        let prod = &src[..src.len()];
        let start = prod.find("fn reveal(hwnd: HWND)").expect("reveal 找不到了");
        let rest = &prod[start..];
        let end = rest.find("\nfn ").unwrap_or(rest.len());
        let body = &rest[..end];
        let reset = body
            .find("st.activated = false")
            .expect("reveal 里没有复位 activated");
        let show = body
            .find("SetWindowPos(hwnd, Some(HWND_TOPMOST)")
            .expect("reveal 里没有上屏那一句");
        assert!(
            reset < show,
            "activated 必须在上屏之前复位：SWP_SHOWWINDOW 当场激活产生的 WM_ACTIVATE \
             会被后面的复位抹掉，点走时弹窗就不收了"
        );
    }

    #[test]
    fn reopening_the_popup_follows_the_cursor_monitor_dpi() {
        // 窗口是复用对象：跨屏后再打开只走 `reveal`，必须在那里换 DPI 与字体。
        let src = prod_src();
        let prod = &src[..src.len()];
        let start = prod.find("fn reveal(hwnd: HWND)").expect("reveal 找不到了");
        let rest = &prod[start..];
        let end = rest.find("\nfn ").unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(
            body.contains("placement()") && body.contains("apply_dpi"),
            "reveal 要按光标所在显示器换 DPI，否则复用窗口跨屏后仍是旧档"
        );
    }

    #[test]
    fn popup_dpi_follows_the_cursor_monitor() {
        assert_eq!(
            pick_dpi(Some(144), 96),
            144.0,
            "光标在 150% 副屏：按那块屏排，不读主屏 DPI"
        );
        assert_eq!(pick_dpi(None, 120), 120.0, "问不到那块屏：退回系统 DPI");
        assert_eq!(pick_dpi(Some(0), 0), 96.0, "两个都不可用：按 96");
    }

    #[test]
    fn footer_slots_keep_the_reason_from_covering_the_hint() {
        let (left, right_x) = footer_slots(560, 16, true, 96.0);
        assert_eq!(left, 260);
        assert_eq!(right_x, 284);
        assert!(
            16 + left + 8 <= right_x,
            "左槽与右侧状态之间要留间隔，不能叠字"
        );
        assert_eq!(
            footer_slots(560, 16, false, 96.0),
            (528, 544),
            "没有右侧状态时正文用整宽"
        );
        // 150%：窗口 840 物理像素、pad 24；右侧槽也要按 390 物理像素（260 DIP）留，
        // 否则字号放大一档、固定 260 的槽会把同一句话多省略一截。
        let (left15, right15) = footer_slots(840, 24, true, 144.0);
        assert_eq!(right15, 840 - 24 - 390);
        assert_eq!(left15, 840 - 48 - 390 - 8);
    }

    #[test]
    fn missing_files_warning_stays_at_the_front() {
        // 窄弹窗里右端的省略号会吃掉行尾；失效标记必须排在最前面才看得见。
        let label = row_label(&label_row(ClipKind::File, 1));
        assert!(label.starts_with("［件·1 个失效］"), "实际是 {label}");
        assert_eq!(
            row_label(&label_row(ClipKind::File, 0)),
            "［件］1 个文件：a.txt"
        );
        assert_eq!(
            row_label(&label_row(ClipKind::Image, 0)),
            "［图］1 个文件：a.txt"
        );
        assert_eq!(row_label(&label_row(ClipKind::Text, 0)), "1 个文件：a.txt");
    }

    #[test]
    fn a_new_copy_does_not_move_the_popup_selection() {
        let _lock = focusflow_core::paths::test_app_dir_lock();
        let _dir = focusflow_core::paths::test_app_dir("clip_popup_keep_by_id");
        focusflow_core::clipboard::init_db().unwrap();
        let t = focusflow_core::clipboard::now_ms();
        for (i, text) in ["alpha", "beta", "gamma"].iter().enumerate() {
            focusflow_core::clipboard::ingest(text, "test.exe", t + i as i64).unwrap();
        }

        let rows = load_history("").unwrap();
        let sel = 1;
        let prev_id = rows[sel].id;
        let prev = Viewport { sel, scroll: 0 };

        // 新复制插到顶部：`reload_history` 里做的正是"重查 + 按 id 结算"这两步。
        focusflow_core::clipboard::ingest("delta", "test.exe", t + 9_000).unwrap();
        let mut fresh = load_history("").unwrap();
        inherit_missing(&rows, &mut fresh);
        let ids: Vec<i64> = fresh.iter().map(|r| r.id).collect();
        let vp = clip_list::settle(&ids, Some(prev_id), prev, true, 12, ReloadIntent::Keep);

        assert_eq!(
            fresh[vp.sel].id, prev_id,
            "列表顶部插进新条目后，弹窗的 Enter 必须还落在原来那条上"
        );
        assert_eq!(vp.scroll, 0);
    }

    #[test]
    fn missing_file_counts_survive_a_row_rebuild() {
        let mut old = vec![label_row(ClipKind::File, 2)];
        old[0].id = 7;
        let mut fresh = vec![label_row(ClipKind::File, 0)];
        fresh[0].id = 7;
        fresh[0].missing_files = None;
        inherit_missing(&old, &mut fresh);
        assert_eq!(
            fresh[0].missing_files,
            Some(2),
            "重查整份历史不该把可视文件的失效结果清掉（否则每次复制都要重新 stat）"
        );
    }

    /// 失活只有在"真的点走了"时才该关窗：菜单与确认框也是本窗的模态子窗。
    #[test]
    fn a_modal_of_our_own_is_not_clicking_away() {
        assert!(
            !should_hide_on_deactivate(false, false, false),
            "还没真正激活过时的失活不是点走（否则热键按下去只闪一下）"
        );
        assert!(
            should_hide_on_deactivate(true, false, false),
            "正常点走要把弹窗收起来"
        );
        assert!(
            !should_hide_on_deactivate(true, true, false),
            "右键菜单开着：菜单自己造成的失活不许关窗"
        );
        assert!(
            !should_hide_on_deactivate(true, false, true),
            "删除确认框开着：它造成的失活不许关窗"
        );
        assert!(!should_hide_on_deactivate(true, true, true));
    }

    #[test]
    fn the_history_footer_matches_the_configured_enter_action() {
        assert!(
            history_footer(true).contains("双击/Enter 粘贴"),
            "自动粘贴开着时 Enter 就是粘贴"
        );
        let off = history_footer(false);
        assert!(
            off.contains("双击/Enter 复制") && off.contains("自动粘贴已关"),
            "关掉自动粘贴后底栏还说粘贴：用户会以为复制失败: {off}"
        );
        assert!(!off.contains("双击/Enter 粘贴"));
    }
}
