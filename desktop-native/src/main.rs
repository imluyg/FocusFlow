// 产品形态是 GUI：不要控制台窗口。
#![windows_subsystem = "windows"]
#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

//! FocusFlow 原生主界面 —— 原型（P0 平台 + P1a 合成渲染 + P1b 表格交互）
//! 不引入任何 UI 框架：窗口用 `CreateWindowExW`、界面 D3D11/D2D、文字 DirectWrite。
//! 托盘用 `tray-icon`、热键用 `global-hotkey`；行内改名用**原生 EDIT 子窗口**。
//!
//! 滚动容器、六个视图、截图覆盖层与贴图都已做完；剩下的缺口清单在
//! `docs/handoff-native-migration.md`。
mod app_actions;
mod app_boot;
mod app_click;
mod app_clipboard;
mod app_edit;
mod app_input;
mod app_misc;
mod app_paint;
mod app_plugins;
mod board;
mod clip_list;
mod clipboard_page;
mod clipboard_popup;
mod collect;
mod data;
mod date_picker;
mod detail_layer;
mod edit_host;
mod floating;
mod floating_render;
mod floating_wire;
mod heat;
mod hotkey_tray;
mod layout;
mod pin;
mod plugin_view;
mod report;
mod screen;
mod settings_page;
mod snip;
mod ui;
mod window_chrome;

use app_boot::*;
use app_paint::*;
use date_picker::*;
use detail_layer::*;
use edit_host::*;
use floating_wire::*;
use heat::*;
use hotkey_tray::*;
use layout::*;
use pin::*;
use plugin_view::*;
use report::*;
use screen::*;
use settings_page::*;
use window_chrome::*;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ui::dialogs::*;
use ui::render::*;
use ui::theme::*;
use ui::views::analytics::*;
use ui::views::board::*;
use ui::views::clipboard::*;
use ui::views::detail::*;
use ui::views::placeholder::*;
use ui::views::plugins::*;
use ui::views::settings::*;
use ui::views::table::*;
use ui::widgets::*;
use ui::wndproc::{pin_proc, wndproc};

use focusflow_core::db::queries;
use focusflow_core::plugins::manager::PluginManager;
use focusflow_core::window_state::MainWindowState;
// 导出的三条规则各只有一份：CSV 字段转义（core 那份带 Excel 公式注入的前缀防护）、HTML
// 转义、紧凑时长（悬浮窗那一列的形状）。原生侧以前各抄了一份，其中 CSV 那份**漏了**
// 公式防护，而屏上「导出 CSV」那颗按钮走的就是漏掉的那一份。
use crate::floating_render::fmt_duration as duration_text;
use focusflow_core::format::{csv_field, html_escape};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::core::*;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, EndPaint,
    FillRect, FrameRect, GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, InvalidateRect,
    LineTo, MonitorFromWindow, MoveToEx, Rectangle, ScreenToClient, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, StretchDIBits, TextOutW, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    NULL_BRUSH, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
// WM_MOUSELEAVE 在 UI::Controls 下（不在 WindowsAndMessaging）：写成裸名字会被当成
// 匹配任意值的绑定，把后面的滚轮/右键/Esc/关窗分支全变成不可达。
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, GetLastInputInfo, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent,
    LASTINPUTINFO, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, SHFileOperationW, SetWindowSubclass, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use data::Snapshot;

const CLASS_NAME: PCWSTR = w!("FocusFlowNativeD2D");
/// 行内编辑的宿主窗类名（顶层弹出窗，见 [`edit_host_proc`] 与 `App::ensure_edit`）。
const EDIT_HOST_CLASS: PCWSTR = w!("FocusFlowEditHost");
const WM_REFRESH: u32 = WM_APP + 1;
/// 自动化验收用：等价于托盘「显示主窗口。
const WM_ACCEPTANCE_SHOW: u32 = WM_APP + 2;
/// 行内编辑结束：`wparam` 1=提交、2=丢弃；`lparam` 只有截图那条读，带的是输入框自己的句柄。
const WM_EDIT_DONE: u32 = WM_APP + 3;
/// 数据操作（备。
const WM_OP_DONE: u32 = WM_APP + 4;
/// 让主线程去开截图遮罩（窗口必须建在有消息循环的线程上，否则收不到任何消息）。
const WM_SNIP_START: u32 = WM_APP + 6;
/// 悬浮窗上双击：把主窗口叫出来（不受验收开关约束，这是产品行为）。
const WM_SHOW_MAIN: u32 = WM_APP + 7;
/// 自动化验收用：切一次「暂停采集」。采集是全局钩子，脚本没法点托盘菜单，
/// 而设置页那一行要靠坐标点，够不到"暂停期间一个键都不记"这种断言。
const WM_ACCEPTANCE_PAUSE: u32 = WM_APP + 8;
/// 自动化验收用：走一遍「退出」（= 托盘菜单的退出），用来验"退出前 flush + 退出备份"。
const WM_ACCEPTANCE_QUIT: u32 = WM_APP + 9;
/// 测试钩子 `FOCUSFLOW_PLUGIN_SEL`：按记录 id 走一遍"点表格一行 + 按一颗 sel 按钮"。
const WM_SEL_TEST: u32 = WM_APP + 10;
/// 启动几秒后补一份上周周报（与设置页那颗「上周周报」同一条生成路）。
const WM_WEEKLY_REPORT: u32 = WM_APP + 11;
/// 验收钩子：开 N 张合成贴图（LPARAM = N）。
const WM_PIN_TEST: u32 = WM_APP + 12;
/// 验收钩子：关掉所有贴图（与设置页那一行同一条路）。
const WM_PIN_CLOSE_ALL: u32 = WM_APP + 13;
/// 截图出图的结果（成与败都说一句）：由 `snip` 填进 `SNIP_NOTE`，投这条让主窗口取走。
/// `pub(crate)` 是因为屏上探针要拿这条消息的 id 数一数量"话到底投递了没有"。
pub(crate) const WM_SNIP_NOTE: u32 = WM_APP + 14;
/// 搜索框那个原生 EDIT 的焦点变化：`WPARAM` 1=拿到焦点、0=交出去。
/// 父窗要靠它决定"这一帧该不该在框里写提示文案"——控件有焦点时那块矩形归控件画。
const WM_SEARCH_FOCUS: u32 = WM_APP + 15;
/// 剪贴板管理页的搜索框焦点回执（与设置页那个搜索框分开：两页各有一份 EDIT）。
const WM_CLIP_SEARCH_FOCUS: u32 = WM_APP + 16;
/// 宿主 EDIT 的文字变了（EN_CHANGE）。宿主不做别的，只把"哪个 EDIT"转给主窗；
/// 主窗再看它是不是剪贴板页的搜索框 —— 是就地筛，不是等 Enter。
const WM_EDIT_CHANGED: u32 = WM_APP + 17;
/// 第二个实例来唤窗：新进程只投这一条，已有进程自己调 `bring_to_front`。
///
/// 不能让新进程直接调那一个函数：它要读窗口的 `GWLP_USERDATA` 并解引用，
/// 那是**另一个进程**的堆指针，跨进程访问会把新进程直接打崩。
const WM_SECOND_INSTANCE: u32 = WM_APP + 18;
/// 两个 EDIT 各用哪一个子类 id。子类过程收到的第 5 个参数就是这个 id，
/// 第 6 个参数是 `SetWindowSubclass` 的 `dwRefData`（两处都传 0，**不能拿它分角色**——
/// 从前拿它比 2，于是搜索框的焦点永远递不回来，提示文案照旧压在控件上，2026-11-01 屏上量到）。
const RENAME_EDIT_SUBCLASS: usize = 1;
const SEARCH_EDIT_SUBCLASS: usize = 2;
const CLIP_SEARCH_EDIT_SUBCLASS: usize = 3;

/// 哪一条消息要把焦点变化递回父窗：设置页与剪贴板页的两个搜索框。
///
/// 抽成纯函数是因为这条缺陷的形状是"参数拿错"——`edit_proc` 里比错一位，屏上只是"提示没让位"，
/// 编译、lint、现有腿全都不会红。id 与消息的对应关系放在这里就能被用例钉住。
fn search_focus_signal(id: usize, msg: u32) -> Option<bool> {
    if id != SEARCH_EDIT_SUBCLASS && id != CLIP_SEARCH_EDIT_SUBCLASS {
        return None;
    }
    match msg {
        WM_SETFOCUS => Some(true),
        WM_KILLFOCUS => Some(false),
        _ => None,
    }
}

/// 剪贴板页搜索框里，哪些键该转给页面而不是留给文本框。
///
/// 单行 EDIT 对这些键没有文本语义：Tab 是页脚写着的「切模式」，↑↓ / PgUp / PgDn 是列表
/// 导航。Delete / Home / End 留在文本框里（删字与移光标）；Enter / Esc 另有
/// `WM_EDIT_DONE` 那条回执。设置页的搜索框不在此列：它后面没有列表。
fn clip_search_key_goes_to_page(id: usize, msg: u32, vk: usize) -> bool {
    id == CLIP_SEARCH_EDIT_SUBCLASS
        && msg == WM_KEYDOWN
        && matches!(vk, 0x09 | 0x21 | 0x22 | 0x26 | 0x28)
}
const TIMER_EVENTS: usize = 1;
/// EDIT 。
const EM_SETSEL: u32 = 0x00B1;
/// `EM_GETSEL`：取出选区（低 16 位是起点、高 16 位是终点）。
const EM_GETSEL: u32 = 0x00B0;
/// 统计周期。
const PERIODS: [(i64, &str); 6] = [
    (-1, "今日"),
    (7, "7天"),
    (15, "15天"),
    (30, "30天"),
    (365, "1年"),
    (0, "总计"),
];
/// windows-rs 没导。
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

static ACCEPTANCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 背板修复里那次 hide/show 会再发一轮 WM_SIZE：这个闩防止递归。
static BACKDROP_FIX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 主窗口这一趟的"最大化"意图：启动时从 `window_state.ini` 恢复，用户在屏上最大化/还原
/// 时跟着变。`WM_SIZE` 拿它判"是不是真的换了一档"，只在换档那一拍写一次存档。
static MAIN_MAXIMIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 静默启动那一趟：存档说"上次是最大化"，但窗口建出来是隐藏的 —— 真正最大化要等第一次
/// 唤出时补（`ShowWindow(SW_MAXIMIZE)` 会连显示一起做，不能在建窗那一下调）。
static MAIN_MAXIMIZE_ON_SHOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ===== 应用状态 =====

/// 插件页的一行。
#[derive(Clone, Debug)]
pub(crate) struct PluginRow {
    pub(crate) name: String,
    pub(crate) desc: String,
    pub(crate) version: String,
    pub(crate) author: String,
    /// 文件名（不含扩展名）：启用状态的持久化标识。
    pub(crate) stem: String,
    pub(crate) enabled: bool,
    pub(crate) loaded: bool,
    pub(crate) error: Option<String>,
    /// 出自内置那一处目录 = 画在「内置模块」那一栏。身份读的是 core 交回的
    /// `DiscoveredPlugin.source`（位置说了算，不看脚本自己写的常量）。
    pub(crate) builtin: bool,
    /// 常驻标签（内置由位置强制，用户装的认自己声明的 `PLUGIN_LIFECYCLE`）。
    pub(crate) resident: bool,
    /// 声明那一格的原料：`PLUGIN_API` / `PLUGIN_PERMISSIONS` / `PLUGIN_REFRESH_MS` /
    /// `PLUGIN_MIN_APP`，以及这一份 `state.json` 的占用与最近一次写不进去的原因。
    pub(crate) api: u32,
    pub(crate) permissions: usize,
    /// 声明的那几项权限的名字（要点授权的插件必须让用户**看得见要点什么**，
    /// 只报"权限 2 项"等于让人闭着眼睛点同意）。
    pub(crate) permission_names: Vec<String>,
    /// 授权那一头的结论，core 算好的那一份（页面不许自己再判一次）。
    pub(crate) grant_note: String,
    /// 需不需要用户点一颗「授权」：只有「没授权过」与「权限变了」这两档给按钮。
    pub(crate) needs_grant: bool,
    /// 这一格的面板被慢熔断降频了（方案 3.9 那一列「该插件较慢」）。
    ///
    /// 读的是 core 那份账本，页面不自己数耗时：两处各数一遍就会出现"页面上没标、
    /// 而它其实已经每秒只刷一次"这种说不清的落差。
    pub(crate) slow: bool,
    /// 这一格**为什么没活着**（`panel` 那一档在等面板、常驻额度排到了队尾）。
    pub(crate) note: Option<String>,
    pub(crate) refresh_ms: u64,
    pub(crate) min_app: String,
    pub(crate) store_bytes: Option<usize>,
    pub(crate) store_error: Option<String>,
    /// 这一格的耗时与历史那一句话（core 的台账算好的那一份）。
    ///
    /// `None` = 什么都没跑过，页面上**不画这一格**；画一句"还没有记录"进每一行，
    /// 就是把"没轮到它跑"与"跑过且没问题"折成同一句的那种噪声。
    pub(crate) health: Option<String>,
}

impl PluginRow {
    /// 第二格右边那一串「它自己声明了什么」。
    ///
    /// 只列**与缺省不同**的那些（`API 1`、`面板`、`0ms`、空权限都不出声），
    /// 于是随包那五个一字未改的脚本这一格是空的 —— 屏上不会多出五排没人看得懂的小字。
    /// 每一项都读 core 交回的那份清单，不是在这里再算一遍。
    pub(crate) fn declaration(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.resident {
            parts.push("常驻".to_string());
        }
        if self.api != 1 {
            parts.push(format!("API {}", self.api));
        }
        if self.permissions > 0 {
            parts.push(format!("权限 {} 项", self.permissions));
        }
        if self.refresh_ms > 0 {
            parts.push(format!("{}ms 自刷", self.refresh_ms));
        }
        if !self.min_app.is_empty() {
            parts.push(format!("需 {}", self.min_app));
        }
        if let Some(n) = self.store_bytes {
            if n > 0 {
                // 1 KB 以下就说字节，别显示"0 KB"（那是"没有"的读法）
                parts.push(if n < 1024 {
                    format!("占用 {n} B")
                } else {
                    format!("占用 {} KB", n.div_ceil(1024))
                });
            }
        }
        // 慢熔断那一档要说出来：作者看"为什么我的面板变慢了"，用户看"这一格被降频过"
        if self.slow {
            parts.push("该插件较慢".to_string());
        }
        // 台账那一句话排在最后：前面那几格说的是"这一项是什么配置"，而这一句说的是
        // "它跑起来怎么样、上一次为什么没跑成"。没可说的（`None`）就不画，不占位。
        if let Some(h) = &self.health {
            parts.push(h.clone());
        }
        parts.join(" · ")
    }

    /// 第二格那句话，外加"这是不是一句坏消息"（决定画danger还是muted）。
    ///
    /// 四种结局各有各的话，顺序不能反：加载失败 > 存储写不进去 > 启用了却没加载上 > 简介。
    /// `store_error` 这一句从前只在日志里，屏上一片安静 —— 用户以为插件存成功了，
    /// 重启才发现那一份没落盘（去抖那一头失败时唯一的通知就是这一格）。
    pub(crate) fn second_line(&self) -> (String, bool) {
        if let Some(e) = &self.error {
            (format!("加载失败：{}", one_line(e, 72)), true)
        } else if let Some(w) = &self.store_error {
            (format!("存储写不进去：{}", one_line(w, 72)), true)
        } else if self.needs_grant {
            // 授权这一格排在"已启用尚未加载"之前：那是用户下一步能做的事，
            // 而它必须带着**要点同意的到底是哪几项**（方案 3.7 那句"页面提示需要授权"，
            // 只说「需要授权」等于让人闭着眼睛点）。
            let names = if self.permission_names.is_empty() {
                self.grant_note.clone()
            } else {
                format!("{}：{}", self.grant_note, self.permission_names.join("、"))
            };
            (format!("{}（{names}）", self.desc), true)
        } else if let Some(n) = &self.note {
            // 「故意没加载」排在泛泛那句"已启用，尚未加载"**之前**：note 是更精确的那一句
            // （`panel` 那一档在等面板、常驻额度排到了队尾），两句同时出现等于页面上自相矛盾。
            (format!("{}（{n}）", self.desc), false)
        } else if self.enabled && !self.loaded {
            (format!("{}（已启用，尚未加载）", self.desc), false)
        } else {
            (self.desc.clone(), false)
        }
    }
}

/// 卸载确认框要记住的东西：`name` 给人看，`stem` 用来真删。
#[derive(Clone, Debug, PartialEq, Eq)]
struct UninstallPrompt {
    stem: String,
    name: String,
}

/// 插件页那一列从上到下的一格。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginSlot {
    /// 分栏表头（`扩展插件` 那一栏在没有条目时不画表头，见 [`plugin_slots`]）
    Header(&'static str),
    /// 第 N 行（下标指进 `&[PluginRow]`，命中与开关都按它算）
    Row(usize),
}

/// 把插件清单排成「内置模块 / 扩展插件」两栏的一列格子。
///
/// 为什么是一张**格子表**而不是画的时候各画两个循环：这一页有三个读者（画、鼠标命中、
/// 滚轮上限），三处都要知道"第 vis 格上有没有表头"。表头占一格行高，
/// 一屏能装的行数因此比原来少两格 —— 三处各算各的话，症状就是"点开关点到隔壁那一行"。
/// 分组只按 `builtin` 那一位切（= core 的 `source`），不看名字里有没有"内置"。
///
/// `pages` 只用来**藏行**：已经被原生页面顶掉的那一份 `.lua` 不再单独占行
/// （`PanelEntry::lua_stem` 认领）。内置页面自己画在表格上面那一段（`builtin_page_rect`），
/// 不进这张表 —— 它们不跟着这张表的滚动走。
pub(crate) fn plugin_slots(
    rows: &[PluginRow],
    pages: &[focusflow_core::panels::PanelEntry],
) -> Vec<PluginSlot> {
    let mut out: Vec<PluginSlot> = Vec::with_capacity(rows.len() + 2);
    let claimed: Vec<&'static str> = pages.iter().filter_map(|p| p.lua_stem).collect();
    for (group, title) in [(true, "内置模块"), (false, "扩展插件")] {
        let ids: Vec<usize> = (0..rows.len())
            .filter(|i| rows[*i].builtin == group)
            .filter(|i| !claimed.contains(&rows[*i].stem.as_str()))
            .collect();
        if ids.is_empty() {
            // 空栏不画表头：只有一栏有东西时，屏上不会出现一句孤零零的「扩展插件 (0)」
            continue;
        }
        out.push(PluginSlot::Header(title));
        for i in ids {
            out.push(PluginSlot::Row(i));
        }
    }
    out
}

/// 热重载这一轮换上来几格之后，这一拍还要做什么：`(要不要重扫这一页, 那句公告)`。
///
/// 两个症状各管一头，所以两头都得有断言：
/// - 不在这一页却每 2 秒全量重扫 ⇒ 白读两遍目录、再为每一格问一次存储占用；
/// - 就在这页却不重扫 ⇒ 屏上停在改之前那一行，而作者看到的症状恰恰是「我改了没生效」。
///
/// 公告那头管的是"有没有人看见"：换了名字就要留一行（这是唯一能事后对账的痕迹），
/// 而一次也没换过时不许留 —— 每拍写一行日志等于把日志刷成一秒十条的空话。
fn reload_followup(on_plugin_page: bool, changed: &[String]) -> (bool, Option<String>) {
    if changed.is_empty() {
        return (false, None);
    }
    let joined = changed.join("、");
    let note = if on_plugin_page {
        format!("插件热重载：{joined}（这一页跟着重扫了清单）")
    } else {
        format!("插件热重载：{joined}（不在这一页，清单留给下次进来重扫）")
    };
    // ASCII 尾巴是给验收脚本看的：这一句的主体是中文，脚本里嵌中文匹配会踩编码坑
    // （本仓那条「含 · 的整串在 shell 里比不中」的同族），数得上的部分留成纯 ASCII。
    (
        on_plugin_page,
        Some(format!("{note} hotreload={}", changed.len())),
    )
}

/// 行内编辑这一格是在改什么：设备改名、设置页的值，还是插件视图里的输入框。
#[derive(Clone, Debug)]
enum EditTarget {
    Device(String),
    Setting(usize),
    /// 插件视图里的 TextInput：(插件展示名, 字段名)
    PluginField(String, String),
    /// 剪贴板收藏改名。
    SnippetName(i64),
}

/// 插件视图里打开的一个下拉。
///
/// 选项在打开那一刻从视图里拍下来：视图每秒都会重算，菜单开着时锚点不能跟着跳；
/// 选中之后走 `set_field`，插件自己重算视图。
#[derive(Clone)]
struct PvSelect {
    /// 属于哪个插件（切走/换插件时据此丢弃）。
    plugin: String,
    field: String,
    value: String,
    options: Vec<(String, String)>,
    /// 值框的矩形（客户区 DIP）——菜单挂在它下面，放不下就翻到上面。
    anchor: D2D_RECT_F,
    /// 选项很多时滚到第几项。
    scroll: usize,
}

/// 指针此刻压在哪个"稳定控件"上（手型光标与悬停底色共用）。
///
/// 只覆盖画图与命中测试读同一份几何的那几组：周期药丸、视图页签、分析子页签、
/// 排行页药丸、设置导航与行、插件清单行、可点的表格行。行内更细的按钮
/// （改名/恢复/授权/详情）各有自己的矩形，不复刻到这里 —— 它们保持箭头，
/// 因为"手型指着一个点不动的区域"比"少一处手型"更伤。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ctl {
    WinBtn(u8),
    Period(u8),
    ViewTab(u8),
    /// 看板落地页：两列的「查看排行」入口与 Top 3 行。
    BoardLink(u8),
    BoardRow(u8, u8),
    ATab(u8),
    /// 分析页日历里的一格（值是该序列里的下标）：手型光标与点击共用同一份几何。
    ChartCell(u16),
    RankPill(u8),
    SetNav(u8),
    /// 设置页里的一行（分组标题不算控件）。
    SetRow(u16),
    /// 排行榜/应用/设备里可点的那一行 —— 只有设备屏有下游动作。
    TableRow(u16),
    /// 插件清单里的一行。
    PluginList(u16),
    /// 「内置页面」清单里的一格（已经原生的页面）。
    PluginPage(u16),
    /// 插件页里能点的格子（返回、安装、视图控件、详情页按钮）。
    Pv,
    /// 剪贴板管理页：三个模式页签、工具钮、行、搜索框。
    ClipTab(u8),
    ClipRow(u16),
    ClipBtn(u8),
    ClipSearch,
}

/// `App::settings_items_cache` 那一格：键是（搜索词, 分类, 快照那把 `Arc`）。
///
/// 键里放的是 `Arc` 本身而不是它的地址：缓存握着一份强引用，旧快照在换掉之前不会被释放，
/// 新快照就**不可能**落在同一个地址上 —— 拿裸指针当键会有 ABA（释放后重分配到原址），
/// 症状是改了设置项之后那一行还显示旧值。
type SettingsItemsCache = ((String, usize, Arc<Snapshot>), Vec<SItem>);

/// 应用行右键那一张小菜单（F-3）：锚点是那一行，选项固定四项。
///
/// 走的是与插件下拉同一套几何（`select_menu_geom`，画与命中读同一份），
/// 只是选项不来自插件、且多一项"取消归类"。开着时这一层是模态：点别处只关菜单。
pub(crate) struct CatMenu {
    pub app: String,
    pub anchor: D2D_RECT_F,
    pub hover: Option<usize>,
}

pub(crate) const CAT_MENU_ITEMS: [&str; 4] = ["专注", "中性", "分心", "取消归类"];

struct App {
    /// 应用行右键打开的归类菜单（F-3）；`Some` = 菜单开着，这一层是模态。
    cat_menu: Option<CatMenu>,
    /// "清空应用归类"已经点过一次、正在等第二次确认（防误点把全部归类抹掉）。
    cats_clear_armed: bool,
    d2d: ID2D1Factory,
    /// 只为持有生命周期：文本格式对象各自持有自己的引用，但工厂得活着。
    #[allow(dead_code)]
    dwrite: IDWriteFactory,
    target: Option<Target>,
    br: Option<Brushes>,
    /// 现有的 `br` 是按哪套主题、哪个玻璃档建的：`[gui] theme` 一改就要重建。
    br_pick: Option<(String, bool)>,
    /// 与 `br` 同一批算出来的那套令牌（深浅 + 两档）。
    ///
    /// `draw` 每帧都要一份 `&Theme`（清屏色、图表按强度叠色都读它），而 `tokens_for`
    /// 每次要现算两套 `Theme`。它与画刷同生共死 —— 画刷重建时一起换，平常直接读。
    tokens: Option<Tokens>,
    fmt: Formats,
    /// 当前这一轮读回来的快照。里面再套一层 `Arc` 是为了**画图那一头不用深拷贝**：
    /// `draw` 每帧都要一份 `&Snapshot`（鼠标每动一下就整窗重绘一次），而这一份里有
    /// rank/apps/devices/daily/settings 几百个 `String` —— 逐帧 clone 是一帧里最贵的
    /// 一笔。写侧（快照线程与 `refresh_now`）整体换掉内层 `Arc`，读侧只抬引用计数。
    snap: Arc<Mutex<Arc<Snapshot>>>,
    /// `settings_items` 的缓存：键 = (搜索词, 分类, 快照那把 `Arc` 的地址)。
    ///
    /// 见 [`App::settings_items_cached`]。用 `RefCell` 是因为读它的几个读者签名是 `&self`，
    /// 而 `draw` 里画布 `P` 已经不可变借用了 `self`。
    settings_items_cache: RefCell<Option<SettingsItemsCache>>,
    tray: Option<TrayIcon>,
    /// 必须持有，否则注册的热键会在 drop 时被撤销。
    #[allow(dead_code)]
    /// 全局热键管理器与当前注册的组合键（None = 没注册）。
    hotkeys: Option<GlobalHotKeyManager>,
    /// 总开关：开 = 按 `[hotkey]` 里两行注册，关 = 一条都不占用全局键。
    /// 它是运行时状态（设置页那一行显示的就是它），改组合也走它这道闸。
    hotkeys_on: bool,
    hotkey_hk: Option<HotKey>,
    /// 截图热键（`[hotkey] snip`）。与唤出窗口的那个分开记，才能按事件 id 分流。
    snip_hk: Option<HotKey>,
    /// 并贴图截图热键（`[hotkey] snip_pin`）：选区松手即钉到桌面，不进标注工具条。
    snip_pin_hk: Option<HotKey>,
    /// 标注截图热键（`[hotkey] snip_annotate`）：选区后进标注窗，而 `snip` 是松手即存。
    snip_annotate_hk: Option<HotKey>,
    /// 剪贴板历史弹窗热键（`[hotkey] clipboard`）。剪贴板功能关掉时不注册。
    clipboard_hk: Option<HotKey>,
    /// 剪贴板监听线程交件的收件口与句柄；None = 库打不开或线程没起来。
    clip_rx: Option<std::sync::mpsc::Receiver<focusflow_core::clipboard::Captured>>,
    /// 上一次投给插件的剪贴板事件（内容哈希 + 时刻）。
    ///
    /// 系统剪贴板服务/历史面板会把同一段文本重复发布成好几次变化，监听线程因此会
    /// 连续交来好几件同一内容的 `Captured`（库里靠 dedupe 只动一行）。插件事件要是照单
    /// 全投，一次复制会变成两三次回调 —— 实测一拍里同一个 marker 收到 3 次。
    /// 这里按内容哈希压一个 1 秒窗：同内容不重复投，过后再复制同一段仍然算新事件。
    /// 只存哈希，不存明文。
    clip_event_last: Option<(String, std::time::Instant)>,
    /// 入库前压掉重复发布用的「上一次交进 core 的内容键 + 时刻」。
    clip_ingest_last: Option<(String, std::time::Instant)>,
    /// 只为持有监听线程：`Drop` 时 `PostMessage(WM_CLOSE)` 并 join，进程退出前把隐藏窗口收掉。
    #[allow(dead_code)]
    clip_watcher: Option<focusflow_core::clipboard::Watcher>,
    /// 系统材质贴上了（Win11 Mica）。
    mica: bool,
    /// 现在真的走合成路径（透明/玻璃）。只有 `mica` 且合成成功才为 true。
    glass: bool,
    /// UI 线程这份键鼠空闲钟：空闲回收工作集用（快照线程自己有一份，互不影响）。
    idle: InputWatch,
    /// 上一次把工作集交回系统是什么时候：冷却窗见 `should_trim_working_set`。
    last_trim: Option<std::time::Instant>,
    /// 正在拖拽缩放：这期间页面底色临时变不透明（DWM 背板不跟尺寸，见 `draw`）。
    resizing: bool,
    /// 正在系统的移动/缩放循环里（进入/退出各一条消息）。
    in_size_move: bool,
    /// 进入那个循环时的客户区尺寸：退出时据此判断"这一趟到底改没改大小"。
    size_at_enter: (f32, f32),
    /// 上一次尺寸变化后是不是最大化（用来只在"最大化/还原"那一刻修背板）。
    was_maximized: bool,
    /// 只读库句柄：`init_readonly` 的副作用是全局年度缓存。
    _db: Arc<focusflow_core::db::Database>,
    /// 顶部视图下标：见 `V_*`（顺序就是页签从左到右）。
    view: usize,
    /// 看板落地页此刻是否显示（`[gui] show_board` 的运行时镜像，与 `hotkeys_on` 同口径）。
    board_on: bool,
    /// 活跃分析页内的子页签：0=趋势 1=小时 2=星期 3=热力。
    atab: usize,
    /// 键鼠榜那一屏的页内视图：0=排行 1=分组（旧 WebView 版的两颗 tab，同源同周期）。
    rank_tab: usize,
    /// 排行那一屏的筛选：0=全部 1=键盘 2=鼠标。
    rank_filter: usize,
    /// 列表滚动到第几行（0 = 顶部）。
    scroll: usize,
    /// 当前统计周期；后台刷新线程也要读，所以放在原子量里。
    period: Arc<AtomicI64>,
    /// 快照代数：`refresh_now` 每落一次新快照就 +1；后台载入的结果带来的是载入前的代数，
    /// 对不上就整份作废（同一周期内的新旧覆盖也能挡住）。
    snap_gen: Arc<AtomicU64>,
    /// 详情弹窗（None = 没开）。设备详情与应用详情共用这一个模态位（见 `DetailView`）。
    detail: Option<DetailView>,
    /// 热力页上光标下的键（`heat_keys()` 的下标）。
    heat_hover: Option<usize>,
    /// 分析页趋势/小时图上光标下的那一格（下标跟着子页签换序列）。
    chart_hover: Option<usize>,
    /// 设置页底部那条状态：上一次数据操作的结果 / "正在…"。
    status: Option<String>,
    /// 有后台操作在跑（按钮置灰，避免连点）。
    busy: bool,
    /// 设置页的搜索词（搜索框里的文字，过滤清单用）。
    search: String,
    /// 设置页左侧当前分类（0=常规…，见 [`SETTINGS_CATS`]）。
    settings_cat: usize,
    /// 设置页里那个常驻的搜索框（与行内编辑用的那个 EDIT 不是同一个）。
    search_edit: Option<HWND>,
    /// 搜索框那对「宿主 → EDIT」里的顶层宿主窗。
    search_edit_host: Option<HWND>,
    /// 那个搜索框此刻有没有焦点（由 `edit_proc` 在 WM_SETFOCUS / WM_KILLFOCUS 上递回来）。
    /// 提示文案只在它为 `false` 时由父窗画。
    search_focused: bool,
    /// 剪贴板管理页（第 8 页）的状态：模式、筛选、列表、多选。
    clip_page: clipboard_page::ClipPage,
    /// 剪贴板管理页自己的搜索框（与设置页那个分开：两页的过滤词生命周期不同）。
    clip_search_edit: Option<HWND>,
    clip_search_host: Option<HWND>,
    clip_search_focused: bool,
    /// 上一次看到的弹窗库改动代数。弹窗里存/删收藏、固定/删除/清空历史都不会产生
    /// `Captured`，管理页开着时靠这个代数发现该重查。
    clip_data_gen: u64,
    /// 后台操作把结果行塞这里，再投 `WM_OP_DONE` 让界面来取。
    ops: Arc<Mutex<Vec<String>>>,
    /// 插件管理器（Lua 不是 Send，只能待在 UI 线程）。
    pm: Option<PluginManager>,
    /// 插件列表（从 plugins/ 目录扫出来的）。
    plugin_rows: Vec<PluginRow>,
    /// 扫描插件目录失败的原因。
    plugin_err: Option<String>,
    /// 这一轮进程里有没有把启用的插件真正加载过（加载才会出错，插件页要给原因）。
    plugins_loaded: bool,
    /// 正在看哪个插件的视图（None = 插件清单）。
    ///
    /// 已经原生的内置页面在这里存的是**页面 id**（`edge_history` / `pomodoro`），
    /// 视图从 `panel_view` 取；其余仍是插件名，视图由 Lua 管理器交回。
    plugin_open: Option<String>,
    /// 已原生的内置页面。迁移期与 Lua 插件并存：点进去走这里，Lua 那一份只当清单里的元数据
    /// （清单照旧由 `plugin_rows` 从 plugins/ 目录扫出来，P5 删了 .lua 之后再换成内置清单）。
    panels: focusflow_core::panels::Registry,
    /// 内置页面的清单格（注册表建好就固定，画与命中都按它算）。
    panel_entries: Vec<focusflow_core::panels::PanelEntry>,
    /// 打开着的内置页面这一帧的视图（`None` = 当前打开的不是内置页面）。
    panel_view: Option<(String, focusflow_core::ui_model::PluginView)>,
    /// 内置页面上一帧出图的时刻（自刷节拍读页面自己声明的 `refresh_ms`）。
    panel_refreshed_at: std::time::Instant,
    /// 正在看哪一格的详情（None = 不在详情页）。
    ///
    /// 存的是 stem 而不是展示名：详情页要拿它去问台账，而展示名是插件自己写的常量，
    /// 两处对不上时（作者改名）会问到"另一格"的账上。与 `plugin_open` 互斥：
    /// 视图页画 VM 交回的控件，详情页画台账，同一时刻只该有一个。
    plugin_detail_open: Option<String>,
    /// 详情页顶上「来源」那一句（打开详情时读一次安装记录；None = 不在详情页）。
    ///
    /// 存在这里而不是画的时候读盘：那一页每 100ms 被重画一次，读盘要在打开那一下。
    plugin_detail_source: Option<String>,
    /// 这一格是不是通过安装进来的包（有安装记录才有包文件可卸）。
    plugin_detail_installed: bool,
    /// 卸载确认框（None = 没开）。
    plugin_uninstall: Option<UninstallPrompt>,
    /// 「清理 30 天前」的二次确认（不可撤销那一档的唯一入口）。
    cleanup_confirm: bool,
    /// 「清理 90 天前截图…」的预演结果；`Some` = 确认框开着。
    ///
    /// 与 `cleanup_confirm` 分开是因为这一问要带读数（当前几张 / 将删几张），而那一问
    /// 的文案是固定的。存在这里而不是画的时候现扫：确认框每帧都会重画，扫目录不该每帧跑
    /// 一次；而且「预演说了几张」与「真删几张」必须是同一份清单。
    shot_cleanup: Option<app_actions::ShotCleanupPlan>,
    /// 「从备份恢复…」的预演结果；`Some` = 确认框开着。确认之后只写 `restore.pending`
    /// 标记（真正的替换在下次启动早期做 —— 那时写线程还没起来，库没人开）。
    restore_confirm: Option<app_actions::RestorePlan>,
    /// 上一拍开着的那一页（用来认出"关掉/换页"这一个转变）。
    ///
    /// 为什么不在三处关闭动作里各写一遍卸载：那三处迟早会漂移（本仓为"同一个手势的多个出口
    /// 各写一份清理"改过好几次），而漏掉一处的代价是一份 VM 与一格常驻额度永远不回来。
    plugin_panel_was: Option<String>,
    /// 插件视图的纵向滚动（像素）。
    pv_scroll: i32,
    /// 插件视图里打开的下拉（None = 没开）。
    pv_select: Option<PvSelect>,
    /// 本地打开的 `modal_form` id（插件自己 `open=true` 的弹窗不走这里）。
    pv_modal: Option<String>,
    /// 插件表格的选中行：键是分组名（不分组用空串），值是记录 id，按点击顺序。
    /// `sel` 按钮拼的动作 id 与行高亮都读这一份；开/关视图时清掉（旧版前端口径：
    /// 关掉面板就不留选中），切换分组互不影响。
    plugin_sel: HashMap<String, Vec<String>>,
    /// 插件视图里"能点的格子"（悬停与手型共用）。几何与选中集无关，缓存键只要
    /// 视图名 + 尺寸 + 滚动位置 —— 选中只影响画出来的底色。
    pv_targets: Vec<PvTarget>,
    pv_targets_key: Option<(String, u32, u32, i32)>,
    /// 指针此刻压在插件视图的哪一格（行 / 控件）。
    pv_hover: Option<PvTarget>,
    /// 正在拖的滚动条滑块（None = 没在拖）。
    scroll_drag: Option<ScrollDrag>,
    /// 键盘焦点：当前页"可停住"那一列里的下标（None = 没有焦点）。
    kbd_focus: Option<usize>,
    /// 指针位置（DIP）与同一个悬停目标已经停了多久：tooltip 要等一会儿再出来。
    ptr: (f32, f32),
    hover_since: std::time::Instant,
    tooltip_ready: bool,
    /// 这一帧指针压着的、被截断的那一格全文（右键复制读它）。
    tooltip_text: Option<String>,
    hover: Option<usize>,
    /// 指针下的控件（药丸/页签/导航）：只影响底色与光标形状，不参与点击判定。
    ctl: Option<Ctl>,
    sel: Option<usize>,
    /// 行内编辑用的原生 EDIT：它挂在**顶层弹出宿主窗**下面，不是主窗的子窗口。
    /// 主窗走 DirectComposition 合成，挂在它下面的子窗口会被那层合成内容盖住
    /// （实测连原生按钮都只透出一点、EDIT 完全看不见：字打进去了屏上却一个字没有）。
    edit: Option<HWND>,
    /// EDIT 的顶层宿主窗（画主题底与描边，位置用屏幕坐标）。
    edit_host: Option<HWND>,
    /// 日期选择器（顶层弹出窗，懒创建）。
    date_pick: Option<HWND>,
    edit_target: Option<EditTarget>,
    edit_row: Option<usize>,
    /// 按下录入：正在录哪一条热键（`settings` 数组下标）。开着的时候主窗口必须握着焦点，
    /// 否则下一键会跑到别的应用那里去，而屏上还写着"请按下组合"。
    capturing: Option<usize>,
    ui_font: HFONT,
    edit_bg: HBRUSH,
    /// 行内 EDIT 宿主窗那圈描边（主色调）。
    edit_border: HBRUSH,
    /// EDIT 的文字色与底色（`WM_CTLCOLOREDIT` 用）。跟着主题走，与 `edit_bg` 同一份。
    edit_fg: COLORREF,
    edit_bg_color: COLORREF,
    /// 托盘里的「暂停采集」勾选项：状态变化时要把勾一起改掉。
    pause_item: Option<CheckMenuItem>,
    /// 托盘里"记录剪贴板"那一项的勾选态（与 `[clipboard] enabled` 同源）。
    clipboard_item: Option<CheckMenuItem>,
    /// 上一次画出来的「次/分」：100ms 心跳里对一次，变了才重画。
    last_cpm: i64,
    /// 上一次真的发给托盘的提示语。`WM_REFRESH` 每拍都算一句，文本没变就不发 ——
    /// `NIM_MODIFY` 是一次跨进程窗口消息，常驻态每拍发一次纯属空转。
    tray_tip: Option<String>,
}

/// 启动时主窗口那一格状态行说的话：六句候选里只留最要紧的一句（`None` = 一切正常，留空）。
///
/// 顺序就是优先级，写在这里是为了能用例盯着 —— 原先这串 `or_else` 直接长在建窗代码里，
/// 一次证据都没有。排法的道理：
/// 搬迁没成（数据可能一分为二，最贵的后果）> 配置整份没读出来（本次跑的全是默认值，
/// 连热键都是关的）> 数据目录回落（真历史在原地没人用，界面看着就是"数字全没了"）>
/// 双计提醒 > 刚搬完告知搬到哪 > 某条热键没注册上。
/// 后两条原先就在，前三条里新增的那两句此前**只有日志一行**，屏上零信号。
#[allow(clippy::too_many_arguments)] // 六句候选就是六路信号，打包成结构体只会让调用点多抄一遍
fn boot_notice(
    restore_note: Option<String>,
    move_failure: Option<String>,
    config_corrupt: Option<String>,
    data_home_fallback: Option<String>,
    legacy_double_count: Option<String>,
    moved_ok: Option<String>,
    hotkey_warning: Option<String>,
    file_log_failure: Option<String>,
) -> Option<String> {
    // 排在这条链上的是"这一刻屏上只能念一句"的先后：数据类的成败第一，热键其次，
    // **文件日志层没建成放最后** —— 它不改变程序行为（照常记录、照常退出），改变的是
    // "去哪里查原因"：`logs/` 是本仓每个故障的默认下一步，空目录会让人以为什么都没发生。
    // 所以它该说，但不该挤掉更要紧的那句。
    // 恢复备份排第一：它是唯一一个**已经改动了用户数据**的启动动作，成败都得先说。
    restore_note
        .or(move_failure)
        .or(config_corrupt)
        .or(data_home_fallback)
        .or(legacy_double_count)
        .or(moved_ok)
        .or(hotkey_warning)
        .or(file_log_failure)
}

/// 收进托盘：藏窗口，**并且**放掉渲染目标。
///
/// 为什么这一步要跟着隐藏走（2026-10-31 分臂现量）：面板被画过一次之后再收进托盘，
/// 静置 60 秒仍是 `WS 49.8 / 私有 57.7 / 57 线程`，与"正显示着"那一读数一字不差；
/// 而"面板从未画过"那一臂是 `39.8 / 41.5 / 21~23`。也就是说两张整窗 BGRA 背板、
/// 二十来支 D2D 画刷和三十几条图形栈线程会全天陪着进程，只因为用户开过一次面板 ——
/// 常驻私有提交因此多 **16.2 MB**，正是"开过一次就回不到起点"在原生版里剩下的那一份。
///
/// 显示那一边不用补什么：`ensure_target` 本来就按 `target.is_none()` 重建（与
/// `WM_DPICHANGED` 走同一条路），代价是唤回面板时重建一次渲染目标，那一下的毫秒数
/// 由屏证与读数说话，不在这里猜。
fn hide_to_tray(app: &mut App, hwnd: HWND) {
    // 弹窗没有 owner，主窗藏到托盘时它不会自己跟着藏，必须显式收掉。
    clipboard_popup::hide();
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    app.drop_target();
    // 剪贴板管理页那 500 条正文与缩略图跟着收起（现量见 `ClipPage::unload`：开过一次
    // 这一页再收起，隐藏态私有提交多 8.8 MB）。下次真的要看这一页会先重查。
    let had_clip_page = app.clip_page.unload();
    if had_clip_page {
        // 光清 Vec 收不回全部：那一页是走附属库复用连接查的，500 条正文还在 SQLite 的页缓存里
        // （本机约 4 MB）。清一次附属库连接池，下次进页重开 —— 2.4 ms 量级，换回这几 MB。
        // 没开过这一页的人不走这一步：别因为收托盘把插件连接也断一遍。
        focusflow_core::db::connection::clear_aux_cache();
    }
}

/// 开机之后「全局热键」那一格显示开还是关：跟着**真正注册上的组合**走，不跟着配置键走。
///
/// 两个理由：① 配置说开而三条一条都没注册上（全被别的程序占了），屏上写"开"就是假话；
/// ② 这一格以前只看了唤出与截图两条，**漏了标注那条** —— 只注册上标注键时它显示"关"，
/// 而那颗键确实在占用全局快捷键。清单与 `COMBO_KEYS` 同一枚，不再手写第二遍。
fn hotkeys_on_after_boot(registered: [&Option<HotKey>; 5]) -> bool {
    registered.iter().any(|hk| hk.is_some())
}

/// 谁在看这些数：面板（可见且没最小化）、只有卡片，或者没人。
///
/// 托盘 tooltip 上那句"今日 N 次"不算读者——它只在鼠标悬停那一刻被读到，由
/// `TrayIconEvent::Enter` 现问采集侧那个原子计数，不需要轮询养着。
///
/// 为什么把"有人看"再分成两档：现量（`crates/core/tests/perf_probe.rs` 的 `pill_arms`）
/// 说卡片只要两个数，而它们里外都不查库或只查一问 —— 「活跃」当场问
/// `collect::today_total()`、「速度」问 `collect::cpm()`，只有「时长」需要
/// `get_app_stats(Some(1))`（0.4 ms／2 条）。而 `data::load()` 那一拍是为面板画的：
/// 两份排行、三份时间切面、设备榜、应用榜、打卡条、32 行设置清单
/// （今日档 6.3 ms／10 条、总计档 49.5 ms／17 条，唯一一份数字写在下面
/// `LONG_PERIOD_TICKS` 那一段，这里不抄第二份）。用户的常驻态恰好就是"只有卡片"，
/// 所以旧的那两档形状让整批面板查询全天在跑。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Readers {
    None,
    Card,
    Panel,
}

fn watching(main_visible: bool, main_iconic: bool, pill_visible: bool) -> Readers {
    if main_visible && !main_iconic {
        Readers::Panel
    } else if pill_visible {
        Readers::Card
    } else {
        Readers::None
    }
}

/// 没人看时用来等"有人回来"的那一小片：250ms 是"点开窗口到第一帧新数"的最坏等待，
/// 空转时的代价只是一次 `IsWindowVisible`。
const IDLE_WAKE_MS: u64 = 250;

/// 现问一次"谁在看"。判据在 `watching`（那条有单元测试），这里只取三个读数。
fn watching_now(hwnd: HWND) -> Readers {
    unsafe {
        watching(
            IsWindowVisible(hwnd).as_bool(),
            IsIconic(hwnd).as_bool(),
            floating::is_visible(),
        )
    }
}

/// 催一拍的那一位：谁改了"该看的东西"（把窗口唤到眼前、按一下键）就把它按下去，
/// 正在睡的快照线程因此提前醒一次，而不是把整段节拍熬完。
///
/// 为什么只留一位而不是当场查库：按的人在监听线程上，而一拍是 10 条语句／7.6ms
/// （数出自 `crates/core/tests/perf_probe.rs`）——每键都查会把 1 拍/秒抬成打字高峰的
/// 10 拍/秒（约 650ms/秒 CPU）。查这件事留在快照线程，催的人只负责把位按下去。
static SNAP_POKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 睡这一拍时多久看一眼"有没有人催"：50ms 是唤窗到第一帧新数的最坏等待。
/// 没人催的时候这些片一次都不会真醒，空转代价仍只是每 250ms 一次 `IsWindowVisible`。
const POKE_SLICE_MS: u64 = 50;

/// 空闲档（≥ 这个秒数，且确实比用户配的最快档更慢）每片睡多久。
///
/// 那几档一拍本来就要等十几秒，50ms 醒一次纯属空转（一年 48 小时单核里的一份）；
/// 改成 250ms 之后「按键催醒」的最坏延迟仍是 250ms，而 `wait_for_refresh` 每一片都查
/// 催位、也每一片重算「这一拍到了没有」，所以回来的第一眼仍是新数。
const IDLE_SLICE_MS: u64 = 250;

/// 从哪一档开始按空闲片长睡（15 秒档起；2/5/10 秒档仍按 50ms，唤窗那一下不能变慢）。
const IDLE_SLICE_FROM_SECS: u64 = 15;

/// 这一片睡多久：活跃档 50ms；真的退避到 ≥15 秒的空闲档 250ms。
///
/// 纯函数（有单测）：`tier > active_secs` 才说明是「退避出来的档」，用户自己把最快档
/// 配成 30 秒时仍按 50ms 睡 —— 那一档他本来就在看，别让催醒多等。
fn wait_slice_ms(tier_secs: u64, active_secs: u64) -> u64 {
    if tier_secs > active_secs && tier_secs >= IDLE_SLICE_FROM_SECS {
        IDLE_SLICE_MS
    } else {
        POKE_SLICE_MS
    }
}

/// 被催醒之后离上一次真拍至少要隔这么多毫秒才许再拍一次（节流）。
/// 10 键/秒因此合成 4 拍/秒，而不是每键一拍。
const POKE_MIN_GAP_MS: u64 = 250;

pub(crate) fn poke_snapshot() {
    SNAP_POKE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 还要补睡多少毫秒才许再拍一次：0 = 立刻拍。
fn poke_backlog_ms(since_query_ms: u64, min_gap_ms: u64) -> u64 {
    min_gap_ms.saturating_sub(since_query_ms)
}

/// 睡这么多毫秒，期间只要有人催过就立刻醒并把那位清掉。回话是"有没有被催"。
fn sleep_or_poke(ms: u64) -> bool {
    let mut left = ms;
    while left > 0 {
        let slice = POKE_SLICE_MS.min(left);
        std::thread::sleep(Duration::from_millis(slice));
        left -= slice;
        if SNAP_POKE.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
    }
    false
}

/// 短档基准那一拍睡多少**秒**，取 `[gui] active_refresh_interval`（设置页那一行的说法是
/// "改完立即生效"，所以每一拍重新读一次，不在启动时读死）。空闲退避见 `idle_tier_secs`，
/// 长短档倍率见 `snapshot_tick_ms`。
///
/// 笔误不许把界面打死：0、负数、超过 600 秒（有人写 999999）一律退回默认 2 秒。
/// 放任大数的症状是"数字再也不动"，比按默认值刷新更糟，而且看起来像程序坏了而不是配置坏了。
fn snapshot_sleep_secs(raw: i64) -> u64 {
    if (1..=600).contains(&raw) {
        raw as u64
    } else {
        DEFAULT_SNAPSHOT_SECS
    }
}

/// 空闲阶梯（秒）：键鼠停下来之后，快照间隔按这个顺序逐级放慢。
///
/// 每一档要**待满自己的时长**才进下一档：配 2 秒时，空闲 2 秒 → 5 秒档、再 5 秒 → 10 秒档，
/// 到 30 秒档大约需要 2+5+10+15＝32 秒。配置的最快档会顶掉阶梯里 ≤ 它的那几档
/// （配 10 ⇒ 10 / 15 / 30）。
const IDLE_STEPS_SECS: [u64; 5] = [2, 5, 10, 15, 30];

/// 退避出来的节拍最多放到 30 秒（用户写的最快档比 30 秒还慢时按配置走，不拿上限催快）。
const IDLE_MAX_MS: u64 = 30_000;

/// 距上次键鼠输入 `idle_ms` 毫秒时该用哪一档。
///
/// 分档依据是**时间**而不是"这是第几拍"：查询本身有时快有时慢，按拍数升级会漂；
/// 按时间算是纯函数，边界能单测。输入一来 `idle_ms` 归零，下一拍就回最快档。
fn idle_tier_secs(active: u64, idle_ms: u64) -> u64 {
    let active = active.max(1);
    let mut tier = active;
    // 当前这一档要待满的累计空闲秒数：到点才进下一档。
    let mut until = active;
    for step in IDLE_STEPS_SECS {
        if step <= tier {
            continue;
        }
        if idle_ms < until.saturating_mul(1000) {
            break;
        }
        tier = step;
        until = until.saturating_add(step);
    }
    tier
}

/// 快照线程这一拍实际睡多少**毫秒**：空闲档 × 长短档倍率，退避出来的档封顶 30 秒。
///
/// 为什么要分档：一拍 `load()` 的查询面由"选了哪个周期"决定 —— 今日那一档只数今天，
/// 总计那一档要跨全部年度库。一个数顾不住两头：给总计 1 秒是为一格不会自己变的数常驻
/// 5% CPU；给今日 3 秒又成了"直接看的那个反而最慢"。
/// 两档各值多少毫秒、多少条语句，写在下面 `LONG_PERIOD_TICKS` 那一处（别在这里抄第二份）。
///
/// ⚠ 这一带以前引用的是「今日 7.1ms、总计 50.8ms」，那两个数出自探针里那份**已经漂开的**
/// 复刻清单（它还在调 `get_weekday_stats`、缺 `get_app_stats(Some(1))`）。本轮把复刻清单
/// 钉回 `data::load()`（`tick_replica_matches_the_production_load_body` 守着）之后，在同
/// 一份夹具上重量的是今日 8.0ms／总计 49.8ms（本轮四刀动手之前的数）—— 与旧账差一成上下，
/// 说明漂的是"哪几臂"而不是"一共多少"，**分档结论不变**；引用它的措辞换成量得准的那一份。
///
/// 周期按 `PERIODS` 的取值口径算（`-1` 今日 / `7` / `15` / `30` / `365` 一年 / `0` 总计），
/// 不是界面上那六颗胶囊的顺序。
fn snapshot_tick_ms(active_secs: u64, period: i64, idle_ms: u64, backoff: bool) -> u64 {
    let tier = if backoff {
        idle_tier_secs(active_secs, idle_ms)
    } else {
        active_secs.max(1)
    };
    let long = period == 0 || period >= 365;
    let mult = if long { LONG_PERIOD_TICKS } else { 1 };
    let ms = tier.saturating_mul(mult).saturating_mul(1000);
    // 上限只管"退避出来的档"，而且不许把节拍压到比用户配置的活跃档还快：
    // 最快档 15 秒 + 总计 ×3 已经是 45 秒，退避到 30 秒档反而会把总计刷新"催快"。
    let active_ms = active_secs.saturating_mul(mult).saturating_mul(1000);
    if backoff && tier > active_secs {
        ms.min(IDLE_MAX_MS.max(active_ms))
    } else {
        ms
    }
}

/// 长档相对短档的倍率。**这两个数在本仓只写这一处**（`snapshot_tick_ms` 讲为什么分档，
/// `watching` 与 core 的 `[gui]` 默认表都指向这里，不再各自抄一份数字）。
///
/// 量法：`cargo test -p focusflow-core --test perf_probe -- --ignored --nocapture`，
/// 夹具是"他机器量级"那两份年度库（各 365 天、150 键/天、5 设备 × 40 键/天），
/// 复刻体 `tick_arms` 与生产 `data::load()` 的查询臂清单由一条源文本判据钉成同一份，
/// 条数由挂在 `open_ro` 上的 `connection::stmt_meter` 现量（不是手算）。
///
/// 读数（2026-10-29，本轮四刀之后）：今日 6.5ms／10 条语句，总计 48.8ms／17 条语句。
/// ⇒ 今日按 2 秒基准占 0.33% CPU；总计按 6 秒占 0.81%，而按 1 秒要 4.9%。
/// 空闲退避到 30 秒档之后两者都降到查询本身以下。
const LONG_PERIOD_TICKS: u64 = 3;

/// 原生端短档基准的兜底值（`[gui] active_refresh_interval` 写错时用这个）。
const DEFAULT_SNAPSHOT_SECS: u64 = 2;

/// 键鼠空闲钟：`GetLastInputInfo` 只交"最后一次输入的 tick"，这里把它翻成单调时钟上的时刻。
///
/// 只比较 tick 变没变（不拿它做减法）⇒ 32 位 tick 约 49.7 天回绕一次，不需要特殊处理。
/// 键鼠都算：系统级最后一次输入，不区分落在哪个窗口。
struct InputWatch {
    tick: u32,
    at: std::time::Instant,
}

impl InputWatch {
    fn new() -> Self {
        Self {
            tick: last_input_tick().unwrap_or(0),
            at: std::time::Instant::now(),
        }
    }

    /// 记一次观察：tick 变了 ⇒ 刚刚有键鼠输入，空闲归零。
    ///
    /// 时钟由调用方交进来（不在这里读 `Instant::now`）：复位腿能脱离真实输入单测，
    /// 而"阶梯只会往上爬、永远回不到最快档"正是这一整块最坏的病状。
    fn observe(&mut self, tick: u32, now: std::time::Instant) -> u64 {
        if tick != self.tick {
            self.tick = tick;
            self.at = now;
        }
        now.saturating_duration_since(self.at).as_millis() as u64
    }

    /// 距最后一次键鼠输入多少毫秒。问不出来按 0 算：多刷新一拍只多花几毫秒，
    /// 卡在 30 秒档才是用户看得见的"数字不动"。
    fn idle_ms(&mut self) -> u64 {
        let Some(tick) = last_input_tick() else {
            return 0;
        };
        self.observe(tick, std::time::Instant::now())
    }
}

fn last_input_tick() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then_some(info.dwTime)
}

/// 该不该把工作集交回系统：面板收着（或最小化）、键鼠空够久、且离上一次回收过了冷却窗。
///
/// 纯函数：`hidden` 由调用方问窗口，`idle_ms` 由 `InputWatch` 给，时间从参数进 ——
/// "刚回收完又回收一次"这种病能在单测里复现，不靠真等五分钟。
fn should_trim_working_set(
    hidden: bool,
    idle_ms: u64,
    after_secs: u64,
    since_last: Option<std::time::Duration>,
) -> bool {
    if !hidden || after_secs == 0 {
        return false;
    }
    if idle_ms < after_secs.saturating_mul(1000) {
        return false;
    }
    // 冷却：至少再等一个同样的窗口（且不少于 10 分钟）。空转时工作集已经交回去了，
    // 这一条防的是"某个后台线程碰了几页、下一次定时器又把整份再交一遍"的空转。
    let cooldown = after_secs.saturating_mul(2).max(600);
    since_last.is_none_or(|d| d >= std::time::Duration::from_secs(cooldown))
}

/// 等到"这一拍该刷新了"：期间每 `POKE_SLICE_MS` 看一眼键鼠输入与催位。
///
/// 返回 `true` = 被催醒（调用方仍按 `POKE_MIN_GAP_MS` 节流）。
/// 间隔每一片都重算：用户一回来就回最快档，而且"距上次查询已经超过新间隔"时当场拍一次 ——
/// 回来第一眼必须是新数，不能把旧的长档睡完。
fn wait_for_refresh(
    last_query: std::time::Instant,
    active_secs: u64,
    period: i64,
    backoff: bool,
    input: &mut InputWatch,
    logged_tier: &mut u64,
) -> bool {
    loop {
        // 退避关着时不问系统（那一格用不上），省掉每 50ms 一次的空调用。
        let idle_ms = if backoff { input.idle_ms() } else { 0 };
        let tier = if backoff {
            idle_tier_secs(active_secs, idle_ms)
        } else {
            active_secs
        };
        if tier != *logged_tier {
            // 只在"进最长档 / 从最长档回来"各说一句：中间档每跨一次都写，墙上就会是
            // "2→5→2→5"这种来回刷屏（人偶尔动一下鼠标就能一天几千行）。中间档的行为
            // 由 `the_idle_ladder_walks_up_to_thirty_seconds` 钉着，不靠这行日志。
            // 后半截是给夹具看的 ASCII 标签：中文在 BOM-less 的 .ps1 里会被按 ANSI 读花。
            let top = *IDLE_STEPS_SECS.last().unwrap_or(&tier);
            if tier > *logged_tier && tier > active_secs && tier == top {
                tracing::info!(
                    "快照刷新空闲退避到 {tier} 秒 snapshot_tier tier={tier}s idle_ms={idle_ms} backoff={}",
                    if backoff { "on" } else { "off" }
                );
            } else if *logged_tier == top && tier == active_secs {
                tracing::info!(
                    "快照刷新恢复到最快档 {tier} 秒 snapshot_tier tier={tier}s idle_ms={idle_ms} backoff={}",
                    if backoff { "on" } else { "off" }
                );
            }
            *logged_tier = tier;
        }
        let want = snapshot_tick_ms(active_secs, period, idle_ms, backoff);
        if last_query.elapsed().as_millis() as u64 >= want {
            return false;
        }
        if SNAP_POKE.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(wait_slice_ms(tier, active_secs)));
    }
}

/// 托盘那颗图能不能只靠 exe 自己的资源表。
///
/// 现场起因：他把新 exe 单独拷进安装目录（没带 `assets\`），于是资源管理器里是蓝底白 F、
/// 托盘里却是代码画的那颗圆点 —— 同一颗图就在镜像里，只是那条链没接。
#[cfg(test)]
#[path = "tests/icon_resource_tests.rs"]
mod icon_resource_tests;

/// 纵轴刻度与点高是不是同一把尺子。这四条是从旧前端那条真浏览器镜像腿（`chart-axis-harness`）
/// 搬进仓内的：那条腿断言的是**已删前端的副本**，产品改坏了它不会红；这几条抓得到产品。
/// 逐条对得上那条镜像腿自己的判据名：整数刻度、步长相等、顶格不小于最大值、
/// 顶格不整格整格地空让、最高点按刻度反推等于真实最大值、刻度贴在自己的网格线上。
#[cfg(test)]
#[path = "tests/chart_axis_mirror_tests.rs"]
mod chart_axis_mirror_tests;

#[cfg(test)]
#[path = "tests/cleanup_readout_tests.rs"]
mod cleanup_readout_tests;

/// 「这一轮没读全」在屏上怎么说：每一栏只认领自己那个域名。
#[cfg(test)]
#[path = "tests/gap_note_tests.rs"]
mod gap_note_tests;

/// 三张图上那枚悬停读数的命中判据：画图与命中测试必须算同一份几何。
///
/// 两条腿都在 —— 命中的下标，与**没命中**（区外、柱与柱之间那段空档）。只断"命中"的话，
/// "整屏什么时候都算命中"那种写法照样能蒙过去。
#[cfg(test)]
#[path = "tests/chart_hover_tests.rs"]
mod chart_hover_tests;

/// 活跃日历那张图：一年每天一格的几何、命中与强度分档。
///
/// 与 `chart_hover_tests` 同一个理由：画与命中必须共用一份几何 —— 只断"能命中"的话，
/// "整块网格随便取整"照样能蒙过去，所以反向腿（缝里、空格里、序列外）也在。
#[cfg(test)]
#[path = "tests/calendar_tests.rs"]
mod calendar_tests;

/// 活跃节奏那张图：7×24 网格的几何、命中、峰值/占比读数与接线。
///
/// 与 calendar_tests 同一个理由：画与命中必须共用一份几何，所以反向腿（格缝、
/// 网格外）也在；摘要那几句钉住「并列取先出现的那一格」这种必须确定的选择。
#[cfg(test)]
#[path = "tests/rhythm_tests.rs"]
mod rhythm_tests;

/// 单日详情：日历格子点开的那一页（几何、标题/摘要、点击与悬停同一份几何）。
#[cfg(test)]
#[path = "tests/day_detail_tests.rs"]
mod day_detail_tests;

#[cfg(test)]
#[path = "tests/snapshot_rate_tests.rs"]
mod snapshot_rate_tests;

#[cfg(test)]
#[path = "tests/settings_type_tests.rs"]
mod settings_type_tests;

/// 「清理 90 天前截图…」的状态行（A2 / F-2）：失败必须逐条点名，成功才许说可撤销。
#[cfg(test)]
#[path = "tests/shot_cleanup_tests.rs"]
mod shot_cleanup_tests;

#[cfg(test)]
#[path = "tests/hotkey_tests.rs"]
mod hotkey_tests;

#[cfg(test)]
#[path = "tests/boot_notice_tests.rs"]
mod boot_notice_tests;

#[cfg(test)]
#[path = "tests/window_say_tests.rs"]
mod window_say_tests;

#[cfg(test)]
#[path = "tests/weekly_report_tests.rs"]
mod weekly_report_tests;

#[cfg(test)]
#[path = "tests/data_move_tests.rs"]
mod data_move_tests;

#[cfg(test)]
#[path = "tests/plugin_sel_tests.rs"]
mod plugin_sel_tests;

/// 写「用户挑的路径」那两条路（导出 CSV/HTML/JSON、生成周报）必须走原子替换。
/// 回归场景正是 `atomic_write` 头上那段说的：目标上已经躺着上一周的报告，直接写会先把
/// 旧的截断，中途失败就只剩半截文件而旧的也没了 —— 重写成原生时这两处掉回了直接写。
#[cfg(test)]
#[path = "tests/user_file_write_tests.rs"]
mod user_file_write_tests;

#[cfg(test)]
#[path = "tests/pin_tests.rs"]
mod pin_tests;

#[cfg(test)]
#[path = "tests/pager_shape_tests.rs"]
mod pager_shape_tests;

/// 日期选择器的纯逻辑：网格起点、月份步进、当前值解析。
#[cfg(test)]
#[path = "tests/date_pick_tests.rs"]
mod date_pick_tests;

/// 热键状态行那条读数。截图的几条键就在这几条里，"按了没反应"时用户要先知道是哪一条没了。
#[cfg(test)]
#[path = "tests/hotkey_line_tests.rs"]
mod hotkey_line_tests;

/// 设置页上的几个"区域截图"入口。旧 Webview 版只有两颗，现在三颗：
/// 进标注 / 松手即存 / 松手即贴图。这几条用例判的是"行在不在屏上、各开哪一档"。
#[cfg(test)]
#[path = "tests/snip_entry_tests.rs"]
mod snip_entry_tests;

/// 托盘上每一条菜单项都得有人接。加了一项却忘了在 `ev.id` 那个 `match` 里写臂，症状恰好是
/// 这条功能登记过的唯一故障形态："点下去什么反应都没有"——屏上没痕迹、日志也不出声。
/// 刚加"截图（松手即存）"这一项时最容易犯的就是这个，所以留一条扫源码的守卫。
#[cfg(test)]
#[path = "tests/tray_menu_tests.rs"]
mod tray_menu_tests;

#[cfg(test)]
#[path = "tests/always_on_top_tests.rs"]
mod always_on_top_tests;

#[cfg(test)]
#[path = "tests/hide_to_tray_tests.rs"]
mod hide_to_tray_tests;

#[cfg(test)]
#[path = "tests/startup_tests.rs"]
mod startup_tests;

#[cfg(test)]
#[path = "tests/table_layout_tests.rs"]
mod table_layout_tests;

#[cfg(test)]
#[path = "tests/share_base_tests.rs"]
mod share_base_tests;

#[cfg(test)]
#[path = "tests/exit_flush_tests.rs"]
mod exit_flush_tests;

#[cfg(test)]
#[path = "tests/export_ruler_tests.rs"]
mod export_ruler_tests;

#[cfg(test)]
#[path = "tests/weekday_label_tests.rs"]
mod weekday_label_tests;

#[cfg(test)]
#[path = "tests/clip_tests.rs"]
mod clip_tests;

#[cfg(test)]
#[path = "tests/theme_drift_tests.rs"]
mod theme_drift_tests;

#[cfg(test)]
#[path = "tests/text_tier_tests.rs"]
mod text_tier_tests;

#[cfg(test)]
#[path = "tests/contrast_tests.rs"]
mod contrast_tests;

#[cfg(test)]
#[path = "tests/window_chrome_tests.rs"]
mod window_chrome_tests;

#[cfg(test)]
#[path = "tests/underline_tests.rs"]
mod underline_tests;

#[cfg(test)]
#[path = "tests/open_dir_tests.rs"]
mod open_dir_tests;

#[cfg(test)]
#[path = "tests/snapshot_poke_tests.rs"]
mod snapshot_poke_tests;

#[cfg(test)]
#[path = "tests/main_window_state_tests.rs"]
mod main_window_state_tests;

#[cfg(test)]
#[path = "tests/log_rotation_tests.rs"]
mod log_rotation_tests;

#[cfg(test)]
#[path = "tests/plugin_page_tests.rs"]
mod plugin_page_tests;

/// 弹窗正文的行数计划与留高必须同源：绘制那一侧不许再自己数一遍行、画到底。
#[cfg(test)]
#[path = "tests/modal_content_tests.rs"]
mod modal_content_tests;

/// 视图没了的时候必须把 `plugin_open` 收掉：那一拍屏上画的是**清单**，而点击仍按
/// "视图开着"处理就会被吞 —— 点哪里都没反应，看起来像程序卡死（只剩 Esc 能出来）。
/// 两个入口都要收：点击时发现、重扫插件目录时发现。
#[cfg(test)]
#[path = "tests/plugin_view_lifecycle_tests.rs"]
mod plugin_view_lifecycle_tests;

/// 屏上「采集开着吗」必须读**在计**那一位（`listening`），不是「运行时起来过」
/// （`started`）：停用之后后者仍是 true，读错它会让设置页、托盘与悬浮窗把「停用」
/// 念成「已启用 / 已暂停」，而点一下暂停开关还能让计数偷偷恢复。
#[cfg(test)]
#[path = "tests/collector_state_tests.rs"]
mod collector_state_tests;

/// 排行表的行带：亮的区域与点得到的区域必须是同一个。
#[cfg(test)]
#[path = "tests/table_band_tests.rs"]
mod table_band_tests;

/// 插件视图标题：长标题不许画到卡片外面（这块 UI 不按矩形裁切）。
#[cfg(test)]
#[path = "tests/plugin_view_title_tests.rs"]
mod plugin_view_title_tests;

#[cfg(test)]
#[path = "tests/cat_menu_tests.rs"]
mod cat_menu_tests;
#[cfg(test)]
#[path = "tests/focus_layout_tests.rs"]
mod focus_layout_tests;
/// 空下拉：一块空白小卡在屏上与「点坏了」分不开，要写一句话。
#[cfg(test)]
#[path = "tests/select_menu_tests.rs"]
mod select_menu_tests;

/// 页签表、坐标表、分发与落地页接线：这几处各写一遍就是"画在 A、命中在 B"。
#[cfg(test)]
#[path = "tests/view_wiring_tests.rs"]
mod view_wiring_tests;

/// 页签重排后的顶栏几何：页签固定在一处，统计卡只在排行与活跃分析页出现。
#[cfg(test)]
#[path = "tests/chrome_layout_tests.rs"]
mod chrome_layout_tests;

/// 设置页的分类、分组标题与归类：屏上的分组和左侧那句必须是同一个真相。
#[cfg(test)]
#[path = "tests/settings_layout_tests.rs"]
mod settings_layout_tests;

/// 这一轮体验改动的算术与文案：点击区、值列、滚动条、确认框、截断提示、插件格子。
#[cfg(test)]
#[path = "tests/ux_polish_tests.rs"]
mod ux_polish_tests;

#[cfg(test)]
#[path = "tests/instance_and_tray_tests.rs"]
mod instance_and_tray_tests;

#[cfg(test)]
#[path = "tests/min_size_layout_tests.rs"]
mod min_size_layout_tests;

/// 看板开关：页签几何、左右键回绕与设置页那一行的接线。
#[cfg(test)]
#[path = "tests/board_toggle_tests.rs"]
mod board_toggle_tests;

#[cfg(test)]
#[path = "tests/src_scan_util.rs"]
mod src_scan_util;

#[cfg(test)]
#[path = "tests/detail_layout_tests.rs"]
mod detail_layout_tests;

/// 应用详情弹窗：与设备详情共用模态位，但有自己的几何、自己的时长写法与接线。
#[cfg(test)]
#[path = "tests/app_detail_tests.rs"]
mod app_detail_tests;

#[cfg(test)]
#[path = "tests/single_instance_tests.rs"]
mod single_instance_tests;
