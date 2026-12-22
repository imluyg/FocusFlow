//! 设备维度统计（Raw Input 侧信道）。
//!
//! 职责边界：本线程只回答「这次输入来自哪个设备」并按设备归属计数。
//! 主统计（键名、排行、活跃时长）仍由 rdev 低级钩子负责，两条链路并行：
//! - rdev 低级钩子：全设备统一、含 SendInput 合成输入，但拿不到设备身份
//! - Raw Input（本模块）：携带设备句柄、只收真实硬件输入（合成输入不产生 WM_INPUT）
//!
//! 由此，设备计数是**独立口径**（键盘按下 + 鼠标按键按下 + 滚轮事件，
//! 不做长按去重/修饰键过滤），数字不追求与键鼠统计相等。
//!
//! 暂停（托盘/设置的「暂停记录」）对两条链路的口径必须一致：本模块**不持有**暂停位，
//! 而是与 `InputListener` 共享同一份 `listener::PauseFlag`（见 `record_device_event`）。
//! 各存一份会出"今日计数冻住、设备排行还在涨"的假象，正是这条闸最初缺失的形态。
//!
//! 性能约定（重要，不要退化成轮询）：
//! - 完全事件驱动：无输入时线程在 GetMessageW 阻塞，零消耗
//! - 设备登记（取设备路径 + 查注册表 FriendlyName）在**每个设备的首个事件**执行一次，
//!   结果缓存在线程本地 `HandleCache`，命中只把时刻刷成"刚见过"；久没见面
//!   （`DEVICE_CACHE_GRACE_SECS`）的条目作废，那个句柄的下一次事件重新解析一次 ——
//!   句柄数值会被回收复用，不清就是账本单调涨 + 新设备顶着旧设备名记数（见 `HandleCache`）
//! - 鼠标移动等非计数事件走快速出口（读标志位后立即返回）

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use crate::db::DbWriter;
use crate::listener::{is_paused_now, PauseFlag};

/// 去掉设备路径的 `\\?\` 前缀，得到用作主键的实例路径。
pub(crate) fn strip_device_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// 设备路径 → 注册表 `Enum` 实例路径。
///
/// Raw Input 给的是 `HID#VID_24AE&PID_1464&MI_00#7&1f126e19&0&0000#{378de44c-...}`：
/// - `#` 是路径分隔符（注册表里是 `\`）
/// - 末尾 `#{GUID}` 是设备接口类 GUID，不属于 Enum 树，必须去掉
pub(crate) fn registry_instance_path(device_path: &str) -> String {
    let stripped = strip_device_prefix(device_path);
    let without_iface = match stripped.rfind("#{") {
        Some(idx) => &stripped[..idx],
        None => stripped,
    };
    without_iface.replace('#', "\\")
}

/// 常见通用设备名中文化（注册表 DeviceDesc 的英文兜底串；未命中原样返回）。
pub(crate) fn localize_generic_name(name: &str) -> String {
    match name {
        "HID-compliant mouse" => "HID 鼠标".to_string(),
        "HID-compliant keyboard" => "HID 键盘".to_string(),
        "HID Keyboard Device" => "HID 键盘".to_string(),
        "Standard PS/2 Keyboard" => "PS/2 键盘".to_string(),
        "Microsoft PS/2 Mouse" => "PS/2 鼠标".to_string(),
        "USB Input Device" => "USB 输入设备".to_string(),
        _ => name.to_string(),
    }
}

/// 无 VID/PID 设备（触控板、PS/2、ACPI 键盘等）的短标识：
/// 取实例路径中 `#` 分隔的第 2 段（设备 ID 段），如 `MSFT0001&Col01`。
pub(crate) fn short_device_tag(path: &str) -> String {
    let stripped = strip_device_prefix(path);
    let seg = stripped.split('#').nth(1).unwrap_or(stripped);
    let tag: String = seg.chars().take(24).collect();
    if tag.is_empty() {
        stripped.chars().take(24).collect()
    } else {
        tag
    }
}

/// 组设备显示名：`设备名 · VID/PID`，无注册表名时回退 `HID 设备 · VID/PID`。
///
/// 三类设备的显示串（与真机实测形态对应）：
/// - USB/2.4G：`HID 鼠标 · 24AE/1464`
/// - 蓝牙：`HID 鼠标 · 07D7/EFFF`
/// - 无 VID/PID（触控板 / PS/2 / ACPI）：`HID 鼠标 · MSFT0001&Col01`（短标识兜底，
///   避免多台无名设备并排时显示成同一串）
pub(crate) fn display_name(path: &str, friendly: Option<&str>) -> String {
    let vid_pid = crate::db::queries::parse_vid_pid(path);
    let suffix = match vid_pid {
        Some((vid, pid)) => format!("{vid}/{pid}"),
        None => short_device_tag(path),
    };
    match friendly {
        Some(f) => format!("{} · {suffix}", localize_generic_name(f)),
        None => format!("HID 设备 · {suffix}"),
    }
}

/// Raw Input 事件分类（自持常量镜像 Win32 定义，保证跨平台可测）。
pub(crate) mod classify {
    const RI_KEY_BREAK: u16 = 0x0001;
    const RI_MOUSE_LEFT_BUTTON_DOWN: u16 = 0x0001;
    const RI_MOUSE_RIGHT_BUTTON_DOWN: u16 = 0x0004;
    const RI_MOUSE_MIDDLE_BUTTON_DOWN: u16 = 0x0010;
    const RI_MOUSE_WHEEL: u16 = 0x0400;

    /// 键盘事件是否计数：按下计（RI_KEY_MAKE），释放（RI_KEY_BREAK）不计。
    pub fn keyboard_counts(flags: u16) -> bool {
        flags & RI_KEY_BREAK == 0
    }

    /// 鼠标事件是否计数：任意按键按下（左/右/中）或滚轮滚动计，移动不计。
    pub fn mouse_counts(flags: u16) -> bool {
        flags
            & (RI_MOUSE_LEFT_BUTTON_DOWN
                | RI_MOUSE_RIGHT_BUTTON_DOWN
                | RI_MOUSE_MIDDLE_BUTTON_DOWN
                | RI_MOUSE_WHEEL)
            != 0
    }

    /// 未识别键的归类名（键名明细里避免长尾一次性条目）。
    pub const OTHER_KEY: &str = "其他按键";

    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &str = "0123456789";
    const NUMPAD: [&str; 10] = [
        "数字键盘0",
        "数字键盘1",
        "数字键盘2",
        "数字键盘3",
        "数字键盘4",
        "数字键盘5",
        "数字键盘6",
        "数字键盘7",
        "数字键盘8",
        "数字键盘9",
    ];
    const FKEYS: [&str; 24] = [
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14",
        "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
    ];

    /// Windows 虚拟键码 → 显示名（`RAWKEYBOARD.VKey`）。
    ///
    /// 命名与主统计（`listener`）同风格：字母/数字/符号原样，功能键用中文
    /// （空格/回车/左Shift…），小键盘加「数字键盘」前缀。未覆盖的返回 `None`。
    pub fn vkey_name(vk: u16) -> Option<&'static str> {
        Some(match vk {
            0x08 => "退格",
            0x09 => "Tab",
            0x0D => "回车",
            0x10 | 0xA0 => "左Shift",
            0xA1 => "右Shift",
            0x11 | 0xA2 => "左Ctrl",
            0xA3 => "右Ctrl",
            0x12 | 0xA4 => "左Alt",
            0xA5 => "右Alt",
            0x13 => "Pause",
            0x14 => "大写锁定",
            0x1B => "Esc",
            0x20 => "空格",
            0x21 => "PageUp",
            0x22 => "PageDown",
            0x23 => "End",
            0x24 => "Home",
            0x25 => "左方向键",
            0x26 => "上方向键",
            0x27 => "右方向键",
            0x28 => "下方向键",
            0x2C => "PrintScreen",
            0x2D => "Insert",
            0x2E => "Delete",
            0x30..=0x39 => &DIGITS[(vk - 0x30) as usize..(vk - 0x30) as usize + 1],
            0x41..=0x5A => &LETTERS[(vk - 0x41) as usize..(vk - 0x41) as usize + 1],
            0x5B => "左Win",
            0x5C => "右Win",
            0x5D => "菜单键",
            0x60..=0x69 => NUMPAD[(vk - 0x60) as usize],
            0x6A => "数字键盘*",
            0x6B => "数字键盘+",
            0x6D => "数字键盘-",
            0x6E => "数字键盘.",
            0x6F => "数字键盘/",
            0x70..=0x87 => FKEYS[(vk - 0x70) as usize],
            0x90 => "数字锁定",
            0x91 => "滚动锁定",
            0xBA => ";",
            0xBB => "=",
            0xBC => ",",
            0xBD => "-",
            0xBE => ".",
            0xBF => "/",
            0xC0 => "`",
            0xDB => "[",
            0xDC => "\\",
            0xDD => "]",
            0xDE => "'",
            _ => return None,
        })
    }

    /// 鼠标动作名：按键优先于滚轮；滚轮方向由 `usButtonData` 的符号决定（正=向上）。
    /// 命名与主统计一致（鼠标左键 / 滚轮上滑 …）。不计数的事件返回 `None`。
    pub fn mouse_action_name(flags: u16, data: i16) -> Option<&'static str> {
        if flags & RI_MOUSE_LEFT_BUTTON_DOWN != 0 {
            return Some("鼠标左键");
        }
        if flags & RI_MOUSE_RIGHT_BUTTON_DOWN != 0 {
            return Some("鼠标右键");
        }
        if flags & RI_MOUSE_MIDDLE_BUTTON_DOWN != 0 {
            return Some("鼠标中键");
        }
        if flags & RI_MOUSE_WHEEL != 0 {
            return Some(if data >= 0 {
                "滚轮上滑"
            } else {
                "滚轮下滑"
            });
        }
        None
    }
}

/// 设备统计线程回给启动路径的那一句实话。
///
/// 为什么要有它：`start_device_stats` 原先是 `spawn` 一成功就报
/// `CheckResult::ok("已启动（Raw Input 侧信道）")`，而线程本体 `win::run` 里有四条
/// API 早退（`GetModuleHandleW` / `RegisterClassW` / `CreateWindowExW` /
/// `RegisterRawInputDevices`）—— 那四条**全部**只 `tracing::error!` 然后 `return`。
/// 于是启动自检与线程的真实状态脱节：报告写着"已启动"，界面上设备排行整块空、
/// 一条设备计数都不涨，唯一的线索在 `logs/` 里。本仓对这一族"结论与现场脱节"
/// 已经修过好几处（定时备份线程、写线程、`--backup` 的结论），这是剩下的一角。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ThreadReport {
    Ready,
    Failed(String),
    /// 这一平台没有设备统计（非 Windows 没有 Raw Input 侧信道）。
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

/// 启动那头等握手时看到的三种结局。"没等到"与"等到了坏消息"分开，
/// 是因为两句要说的话不一样，而把前者写成"已启动"就是这条缺陷的原始形状。
#[derive(Debug, PartialEq)]
pub(crate) enum StartupSignal {
    Confirmed,
    Refused(String),
    Unanswered,
    Unsupported,
}

/// 握手 → 启动自检那一条。**纯函数**：`startup.rs` 模块头告诫过别把结论放进进程级
/// 静态（测试里几十个用例各 init 一次 `Database`，静态会互相污染），所以这里只吃信号。
fn startup_check(step: &str, signal: StartupSignal) -> crate::startup::CheckResult {
    match signal {
        StartupSignal::Confirmed => {
            crate::startup::CheckResult::ok(step, "已启动（Raw Input 侧信道）")
        }
        StartupSignal::Refused(why) => {
            crate::startup::CheckResult::fail(step, format!("线程起来了但没注册成功：{why}"))
        }
        StartupSignal::Unanswered => {
            crate::startup::CheckResult::fail(step, "没等到设备统计线程的回报（超时或线程已退出）")
        }
        // 非 Windows 没有 Raw Input：这是「这一平台不适用」，不是线程失败。
        StartupSignal::Unsupported => {
            crate::startup::CheckResult::ok(step, "非 Windows 平台不支持设备统计（无操作）")
        }
    }
}

/// 等一次握手：超时与发送端被丢弃都算 `Unanswered`。
fn wait_for_report(
    rx: &std::sync::mpsc::Receiver<ThreadReport>,
    wait: std::time::Duration,
) -> StartupSignal {
    match rx.recv_timeout(wait) {
        Ok(ThreadReport::Ready) => StartupSignal::Confirmed,
        Ok(ThreadReport::Failed(why)) => StartupSignal::Refused(why),
        Ok(ThreadReport::Unsupported) => StartupSignal::Unsupported,
        Err(_) => StartupSignal::Unanswered,
    }
}

/// 启动设备统计线程（`[device_stats] enabled=false` 可关停；非 Windows 无操作）。
///
/// `paused` 必须与 `InputListener` 持有的是同一份（见 `listener::PauseFlag`）：
/// 设备侧信道只有 `Arc<DbWriter>`，拿不到监听器，暂停状态只能靠这份共享标志传进来。
///
/// 返回自检结论（B15）：spawn 失败不让启动失败（设备排行悄悄消失比程序起不来轻），
/// 但不再吞进 `.ok()` —— 结论交启动报告显性化。
pub fn start_device_stats(writer: Arc<DbWriter>, paused: PauseFlag) -> crate::startup::CheckResult {
    let step = "设备统计线程";
    let config = crate::config::instance();
    if !config.get_bool("device_stats", "enabled", true) {
        tracing::info!("设备统计未启用（[device_stats] enabled=false）");
        return crate::startup::CheckResult::ok(step, "未启用（[device_stats] enabled=false）");
    }
    let (tx, rx) = std::sync::mpsc::channel::<ThreadReport>();
    match std::thread::Builder::new()
        .name("device-stats".into())
        .spawn(move || {
            #[cfg(windows)]
            win::run(writer, paused, tx);
            #[cfg(not(windows))]
            {
                let _ = (writer, paused);
                tracing::info!("非 Windows 平台不支持设备统计");
                // 回报 Unsupported 而不是丢掉 tx：丢掉发送端会让等待方收到断开，
                // 被判成 Unanswered（失败）—— 每次启动自检都误报一条「设备统计线程」失败。
                let _ = tx.send(ThreadReport::Unsupported);
            }
        }) {
        Ok(_handle) => {
            // 等一句实话，不等一个"看起来起来了"。正常是几毫秒（线程一注册完 Raw Input
            // 就回 Ready），给到 300ms 是为了不在句柄压力/杀软首扫那种时刻误报。
            let signal = wait_for_report(&rx, std::time::Duration::from_millis(300));
            let result = startup_check(step, signal);
            if !result.ok {
                tracing::error!("设备统计未确认启动: {}", result.detail);
            }
            result
        }
        Err(e) => {
            tracing::error!("启动设备统计线程失败: {e}");
            crate::startup::CheckResult::fail(step, format!("{e}"))
        }
    }
}

/// 解析不出实例路径的设备句柄，隔多久再试一次。
const REG_RETRY_GAP_SECS: u64 = 60;

/// 这一句判决只吃"距离上次失败多少秒"，所以能被用例钉住（拿 `Instant` 进来就不确定）。
///
/// 为什么要有节流：`Sink::on_input` 跑在 Raw Input 的消息循环线程上，而
/// `register_device` 一次要两趟 `GetRawInputDeviceInfoW` 加一趟开注册表键。
/// 以前解析失败时**什么都不记**，于是那个句柄的每一个键鼠事件都重跑一遍这套查询 ——
/// 与本模块头"只在每个设备的首个事件执行一次"的承诺正好相反；而且这台设备就此
/// 不出现在排行里、日志里一个字都没有。现在按句柄记账：首次出声并记时间，
/// `REG_RETRY_GAP_SECS` 之内不再重试（注册表/即插即用可能只是忙一下，到点再给一次机会）。
#[cfg_attr(not(windows), allow(dead_code))] // 非 Windows 下调用方（mod win）不存在
fn reg_retry_allowed(seconds_since_last_failure: Option<u64>) -> bool {
    match seconds_since_last_failure {
        None => true,
        Some(s) => s >= REG_RETRY_GAP_SECS,
    }
}

/// 一条句柄登记过了这么久没再见面就作废（见 `HandleCache`）。
const DEVICE_CACHE_GRACE_SECS: u64 = 600;

/// 同一个设备在**这个进程**里是不是第一次登记成功（决定那行日志是 `info` 还是 `debug`）。
///
/// 宽限期是为了防句柄复用认错设备，于是同一台设备离开十分钟再回来就会重新登记一次 ——
/// 一天十来条 `INFO 登记新设备` 全是同一批名字。日志里需要的是「这台机器有哪些设备」
/// 一次就够，所以按 **device_key**（不是句柄：句柄会被系统回收再发）记账：
/// 第一次 `info`，之后到点重登记一律 `debug`。
fn is_first_announcement(announced: &mut HashSet<String>, device_key: &str) -> bool {
    announced.insert(device_key.to_string())
}

/// 一条登记是否已过宽限期。`now` 早于 `seen`（同一进程内不会，但用例给的是手搓的时刻）
/// 时按 0 秒算，不许下溢 panic。
fn cache_entry_expired(seen: Instant, now: Instant, grace_secs: u64) -> bool {
    now.saturating_duration_since(seen).as_secs() >= grace_secs
}

/// 按 (句柄数值, 事件类型) 记账、**带宽限期**的缓存。
///
/// 为什么要宽限期：句柄数值是系统发的，拔掉设备就回收、之后可能再发给另一台。
/// 原先两张表只插不删，长跑（托盘挂着几天）的形态是两条：
/// - 账本单调涨：每次拔插/睡眠唤醒都新领一批数值，旧条目再也没有事件来认领；
/// - 旧数值被**同类型**设备复用时，缓存把新设备记在旧设备名下 —— 不重解析路径就发现不了，
///   而重解析正是这层缓存要省掉的开销。久没见面的条目丢掉，下一次事件自然重新登记一次，
///   两条一起收：错认的窗口从"整个进程寿命"缩到 `DEVICE_CACHE_GRACE_SECS`，
///   正在用的设备每个事件都刷新时刻，不会被误伤。
///
/// 清理只在缓存没命中的那一支跑（每个新句柄一次），不在每事件的热路径上。
#[cfg_attr(not(windows), allow(dead_code))] // 非 Windows 下调用方（mod win）不存在
struct HandleCache<V> {
    grace_secs: u64,
    items: HashMap<(isize, &'static str), (V, Instant)>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<V: Clone> HandleCache<V> {
    fn new(grace_secs: u64) -> Self {
        Self {
            grace_secs,
            items: HashMap::new(),
        }
    }

    /// 命中就把时刻刷成 `now` 并返回值；没登记过、或已过宽限期（顺手删掉）返回 `None`。
    fn see(&mut self, key: (isize, &'static str), now: Instant) -> Option<V> {
        let grace = self.grace_secs;
        let expired = match self.items.get(&key) {
            Some((_, seen)) => cache_entry_expired(*seen, now, grace),
            None => false,
        };
        if expired {
            self.items.remove(&key);
            return None;
        }
        let (value, seen) = self.items.get_mut(&key)?;
        *seen = now;
        Some(value.clone())
    }

    /// 记下一次登记，并把所有已过宽限期的条目一起丢掉。
    fn record(&mut self, key: (isize, &'static str), value: V, now: Instant) {
        let grace = self.grace_secs;
        self.items
            .retain(|_, (_, seen)| !cache_entry_expired(*seen, now, grace));
        self.items.insert(key, (value, now));
    }

    /// 距离上一次记下这个键多少秒；没有记录（含已被丢掉的）返回 `None`。
    fn age_secs(&self, key: (isize, &'static str), now: Instant) -> Option<u64> {
        self.items
            .get(&key)
            .map(|(_, seen)| now.saturating_duration_since(*seen).as_secs())
    }
}

/// 记一次设备输入（次数 + 键名明细），返回是否真的记了。
///
/// 暂停闸就在这里、且只在这里判一次：读的是与 rdev 主链路 `record_event` **同一份**
/// `PauseFlag`，所以「今日计数冻住、设备排行还在涨」这个形态从结构上不可能再出现。
/// 位置也与主链路对齐（分类/登记都做完、即将写库时），暂停只是不落库。
///
/// 写成自由函数而不是埋在 `Sink::on_input` 里：Raw Input 回调在本机没法注入
/// （没人按键），把决定抽出来才能直接用例钉住这条闸。
#[cfg_attr(not(windows), allow(dead_code))] // 非 Windows 下调用方（mod win）不存在
pub(crate) fn record_device_event(
    writer: &DbWriter,
    paused: &PauseFlag,
    device_key: &str,
    name: &str,
    kind: &'static str,
    key_name: Option<&str>,
    ts: i64,
) -> bool {
    if is_paused_now(paused) {
        return false;
    }
    writer.record_device(device_key, name, kind, ts);
    // 键名明细：未识别的键归入「其他按键」，避免明细表被长尾撑爆
    writer.record_device_key(device_key, key_name.unwrap_or(classify::OTHER_KEY), ts);
    true
}

/// Windows 实现：消息窗口 + Raw Input 注册 + 消息循环。
#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::Arc;

    use windows::core::w;
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    // Raw Input API 位于 UI::Input 顶层（windows 0.61），不在 KeyboardAndMouse 子模块
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, RegisterRawInputDevices, HRAWINPUT, RAWINPUT,
        RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDI_DEVICENAME, RID_INPUT,
        RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        TranslateMessage, HWND_MESSAGE, MSG, WM_INPUT, WNDCLASSW,
    };

    use super::classify;
    use super::{display_name, record_device_event, strip_device_prefix, HandleCache, PauseFlag};
    use crate::db::DbWriter;

    /// WndProc 与消息循环同线程，状态走线程本地。
    struct Sink {
        writer: Arc<DbWriter>,
        /// 与 rdev 主链路共享的暂停位（同一份 `Arc`，见 `listener::PauseFlag`）
        paused: PauseFlag,
        /// (hDevice 指针值, 事件类型) -> (device_key, 显示名)：设备首个事件登记一次，
        /// 此后每个事件只刷新时刻；久没见面（`DEVICE_CACHE_GRACE_SECS`）的条目作废，
        /// 该句柄的下一次事件重新解析一次路径。
        /// 拔插后系统会分配新句柄，新句柄重新登记一次（路径相同 → device_key 不变，计数连续）。
        ///
        /// key 必须带上事件类型：句柄数值会被回收复用 —— Windows 关闭移除设备的句柄后，
        /// 同一数值可能发给另一台设备。只按数值缓存时，鼠标句柄的旧值被键盘复用就会把
        /// 键盘事件整段记到那只鼠标名下。按 (数值, 类型) 缓存零成本挡掉这类跨类型串号；
        /// 同类型复用只能靠宽限期挡（识别它要先解析路径，而那正是这层缓存省掉的开销）。
        devices: HandleCache<(String, String)>,
        /// 路径解析不出来的句柄：值没用，只记"上次试过的时刻"给节流读（见 `reg_retry_allowed`）。
        /// 不记就变成"每个事件重跑一遍注册表查询"，记成永久失败又不给恢复的机会，
        /// 所以这张表同样带宽限期 —— 设备真的不在了就不要再替它记账。
        failed_probe: HandleCache<()>,
        /// 这个进程里已经用 `info` 播报过的设备（见 [`super::is_first_announcement`]）。
        announced: HashSet<String>,
    }

    thread_local! {
        static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
    }

    /// 一条早退：既留下日志，也把原因递回启动路径那头的回音通道。
    fn refuse(report: &std::sync::mpsc::Sender<super::ThreadReport>, why: &str) {
        tracing::error!("设备统计：{why}");
        let _ = report.send(super::ThreadReport::Failed(why.to_string()));
    }

    /// 消息循环主入口（在专用线程上运行）。
    ///
    /// `report` 是把"到底起没起来"送回启动路径的那根线：下面四条 API 早退原先只留
    /// 一行日志，而 `start_device_stats` 已经在报"已启动"了 —— 现在这头由它等这份回音。
    /// `send` 失败只可能是启动那头不再等（超时或丢弃），不影响线程照常走下去。
    pub fn run(
        writer: Arc<DbWriter>,
        paused: PauseFlag,
        report: std::sync::mpsc::Sender<super::ThreadReport>,
    ) {
        unsafe {
            let Ok(hinstance) = GetModuleHandleW(None) else {
                refuse(&report, "GetModuleHandleW 失败");
                return;
            };
            let class_name = w!("FocusFlowDeviceStats");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                refuse(&report, "窗口类注册失败");
                return;
            }
            // 消息专用窗口（HWND_MESSAGE 父窗口）：不可见、不进枚举、只收消息
            let hwnd = match CreateWindowExW(
                Default::default(),
                class_name,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance.into()),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    refuse(&report, &format!("创建消息窗口失败: {e}"));
                    return;
                }
            };
            // 注册鼠标(usage 2) + 键盘(usage 6)（Generic Desktop 页）；
            // RIDEV_INPUTSINK：无焦点时也接收输入（后台统计的前提）
            let rid = [
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x02,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                },
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x06,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                },
            ];
            if let Err(e) =
                RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            {
                refuse(&report, &format!("Raw Input 注册失败: {e}"));
                return;
            }
            // 到这一步才算真的"起来了"：上面四条早退 any 一条，启动报告拿到的都是
            // 坏消息而不是"已启动"这句空话。
            let _ = report.send(super::ThreadReport::Ready);

            SINK.with(|s| {
                *s.borrow_mut() = Some(Sink {
                    writer,
                    paused,
                    devices: HandleCache::new(super::DEVICE_CACHE_GRACE_SECS),
                    failed_probe: HandleCache::new(super::DEVICE_CACHE_GRACE_SECS),
                    announced: HashSet::new(),
                })
            });
            tracing::info!("设备统计已启动（Raw Input，鼠标+键盘）");

            let mut msg = MSG::default();
            loop {
                // GetMessageW 返回 BOOL：0 = WM_QUIT（退出），-1 = 致命错误
                let r = GetMessageW(&mut msg, None, 0, 0).0;
                if r == 0 || r == -1 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            tracing::info!("设备统计线程已退出");
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_INPUT {
            SINK.with(|s| {
                if let Some(sink) = s.borrow_mut().as_mut() {
                    sink.on_input(lparam);
                }
            });
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    impl Sink {
        fn on_input(&mut self, lparam: LPARAM) {
            // `mut` 不是可有可无的：`GetRawInputData` 是**输出**参数，它要往这块内存里写。
            // 原来写成 `let raw` + `&raw as *const _ as *mut c_void`，等于把共享引用转成
            // 可变指针再写进去 —— 那是 UB（编译器有权假设共享引用背后不变），
            // 下面 `&raw.header` / `raw.data.*` 读的又是刚被写过的字节。
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            let hr = HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let copied = unsafe {
                GetRawInputData(
                    hr,
                    RID_INPUT,
                    Some(&mut raw as *mut RAWINPUT as *mut core::ffi::c_void),
                    &mut size,
                    std::mem::size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if copied == 0 || copied == u32::MAX {
                return;
            }
            let header = &raw.header;
            // hDevice 为 0：无法归属设备（极少见的无源输入），跳过不计数
            if header.hDevice.is_invalid() {
                return;
            }
            // 事件分类（不计数事件走快速出口：读标志位后立即返回）
            let (counts, kind, key_name) =
                match windows::Win32::UI::Input::RID_DEVICE_INFO_TYPE(header.dwType) {
                    RIM_TYPEMOUSE => {
                        let mouse = unsafe { raw.data.mouse.Anonymous.Anonymous };
                        (
                            classify::mouse_counts(mouse.usButtonFlags),
                            "mouse",
                            // 滚轮方向看 usButtonData 的符号（正=向上），与主统计口径一致
                            classify::mouse_action_name(
                                mouse.usButtonFlags,
                                mouse.usButtonData as i16,
                            ),
                        )
                    }
                    RIM_TYPEKEYBOARD => {
                        let kb = unsafe { raw.data.keyboard };
                        let flags = kb.Flags as u16;
                        (
                            classify::keyboard_counts(flags),
                            "keyboard",
                            // VKey 为 255（无有效键码）时不记明细，只累加次数
                            classify::vkey_name(kb.VKey),
                        )
                    }
                    _ => return,
                };
            if !counts {
                return;
            }
            // 设备登记：首个事件查一次（路径 + 注册表名），此后只把时刻刷成"刚见过"；
            // 久没见面的句柄作废，它下一次事件重新解析一次（见 `HandleCache` 为什么要宽限期）
            let cache_key = (header.hDevice.0 as isize, kind);
            let now = std::time::Instant::now();
            let entry = match self.devices.see(cache_key, now) {
                Some(e) => e,
                None => {
                    // 无法解析路径：宁可不计也不张冠李戴。但不能每来一个事件就把
                    // 两趟 Win32 查询加一次开注册表键再跑一遍 —— 这里跑在
                    // Raw Input 的消息循环线程上，而模块头承诺的是"首个事件查一次"。
                    // 节流必须挡在 `register_device` **之前**：它才是那两趟查询本身，
                    // 只挡住日志/记账的写法等于每次事件照样重跑一遍。
                    let since = self.failed_probe.age_secs(cache_key, now);
                    if !super::reg_retry_allowed(since) {
                        return;
                    }
                    match register_device(header.hDevice) {
                        Some(e) => {
                            if super::is_first_announcement(&mut self.announced, &e.0) {
                                tracing::info!("设备统计：登记新设备 {}", e.0);
                            } else {
                                // 同一台设备离开宽限期又回来：计数接着记，日志降一档。
                                tracing::debug!("设备统计：重新登记设备 {}", e.0);
                            }
                            self.devices.record(cache_key, e.clone(), now);
                            e
                        }
                        None => {
                            // 这次失败要留档：预算之内不再重试，到点再给一次机会；
                            // 并且**出声一次** —— 这台设备不会出现在排行里，
                            // 一声不响就没人知道它为什么不见。
                            self.failed_probe.record(cache_key, (), now);
                            tracing::warn!(
                                "设备统计：设备句柄 {:#x}（{}）的实例路径解析不出来，本次不计；\
                                 每 {} 秒再试一次（拔插进行中或注册表正被占用时就是这个形态）",
                                cache_key.0,
                                cache_key.1,
                                super::REG_RETRY_GAP_SECS
                            );
                            return;
                        }
                    }
                }
            };
            let ts = match crate::listener::now_ts_secs() {
                Some(ts) => ts,
                // 时钟在历元之前：补 0 会把这条设备计数写进 focusflow_1970.db
                // 并永久留在「总计」里，见 `listener::unix_ts_secs` 的注释
                None => return,
            };
            // 落库（含暂停闸）统一走 record_device_event，与主链路同一份真相
            record_device_event(
                &self.writer,
                &self.paused,
                &entry.0,
                &entry.1,
                kind,
                key_name,
                ts,
            );
        }
    }

    /// 登记设备：实例路径（主键）+ 显示名。失败返回 None。
    fn register_device(handle: HANDLE) -> Option<(String, String)> {
        let path = device_path(handle)?;
        // 归组键 = 硬件身份段（B14-2）：原来是完整实例路径，换 USB 口就变 ——
        // 同一台设备新起一行、计数从零开始、别名不跟。现在取 `#` 分段后的
        // 型号+接口段，换口不换键；完整路径仍用于注册表名与 VID/PID 显示名。
        let device_key = crate::device_alias::hardware_identity_key(strip_device_prefix(&path));
        let friendly = registry_device_name(&path);
        let name = display_name(&path, friendly.as_deref());
        Some((device_key, name))
    }

    /// 取设备实例路径（如 `\\?\HID#VID_046D&PID_C52B&MI_00#8&...&0000`）。
    pub(super) fn device_path(handle: HANDLE) -> Option<String> {
        unsafe {
            let mut size: u32 = 0;
            // 第一次调用只取所需长度（pdata = None）
            let _ = GetRawInputDeviceInfoW(Some(handle), RIDI_DEVICENAME, None, &mut size);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u16; size as usize];
            let copied = GetRawInputDeviceInfoW(
                Some(handle),
                RIDI_DEVICENAME,
                Some(buf.as_mut_ptr().cast()),
                &mut size,
            );
            if copied == 0 || copied == u32::MAX {
                return None;
            }
            let len = buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(copied as usize)
                .min(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    /// 设备可读名（`HKLM\SYSTEM\CurrentControlSet\Enum\<实例>` 下）。
    ///
    /// 真机实测（2026-09-20）：HID 子设备的 `FriendlyName` **恒为空**，
    /// 名字在 `DeviceDesc` 里且是 INF 资源串形式
    /// （`@msmouse.inf,%hid.mousedevice%;HID-compliant mouse`）——
    /// 取最后一个 `;` 之后那段才是可读名。两条都失败才返回 None。
    pub(super) fn registry_device_name(device_path: &str) -> Option<String> {
        let hk = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        let key = hk
            .open_subkey(format!(
                r"SYSTEM\CurrentControlSet\Enum\{}",
                super::registry_instance_path(device_path)
            ))
            .ok()?;
        if let Ok(name) = key.get_value::<String, _>("FriendlyName") {
            let t = name.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
        let desc: String = key.get_value("DeviceDesc").ok()?;
        let t = desc.rsplit(';').next().unwrap_or("").trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    }
}

#[cfg(test)]
mod tests;
