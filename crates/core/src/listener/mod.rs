//! 键鼠监听模块。
//!
//! 镜像 Python 版 `listener.py`：
//! - rdev 全局键盘/鼠标监听（键盘 + 鼠标点击/滚轮统一计数）
//! - 修饰键/功能键过滤
//! - 长按自动重复过滤（`_pressed` 集合 + stale 时长）
//! - 滚轮连续滚动合并（从上次计数起 `scroll_burst_window` 秒内同方向只放行**一批**，默认 0.25s；
//!   一批计多少由那条消息里的格数定（rdev 交付的 delta 已整除成格，上限 16 格只为挡异常驱动）：
//!   Windows/驱动会把快速滚动合并进一条消息，物理滚 3 格就计 3 次，不是一条消息计 1 次）
//! - Ctrl+字母控制字符还原为物理键（v1.2.1 行为）
//! - 暂停/恢复，事件回调（番茄钟 / 护眼提醒用）
//!
//! 暂停位是 `PauseFlag`（`Arc<AtomicBool>`）：本模块的 rdev 主链路与设备侧信道
//! （`device_stats`，Raw Input）共用同一份，两侧都在落库前过同一道闸。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rdev::{listen, Button, Event, EventType, Key};

use crate::config::FocusFlowConfig;
use crate::db::Database;

/// 暂停位：整条采集链路的**一份**真相，`Arc` 共享给所有采集侧。
///
/// 为什么必须是共享的 `Arc<AtomicBool>` 而不是各处各存一个布尔（或各持一份拷贝）：
/// 暂停是"别再采集了"的全局指令，而设备侧信道（`device_stats`，Raw Input）的线程
/// 结构上只持有 `Arc<DbWriter>`、拿不到 `InputListener`。各存一份的结果就是本轮修的
/// 那个 bug：托盘/设置点暂停后继续敲键盘，「今日计数」冻住了而「设备排行」还在涨，
/// 看起来正是"暂停失效"。所以标志位在组合根（原生端：`desktop-native/src/collect.rs` 起
/// 采集时 `new_pause_flag()` 那一次）建一次，
/// 同时喂给 `InputListener::new` 与 `Database::init`（后者转交设备线程）。
pub type PauseFlag = Arc<AtomicBool>;

/// 新建暂停位（初值 = 未暂停）。由组合根创建后分发给各采集侧。
pub fn new_pause_flag() -> PauseFlag {
    Arc::new(AtomicBool::new(false))
}

/// 暂停闸的唯一读点：主链路与设备侧信道都必须经由它判定，两边才不会走岔。
///
/// Relaxed 足够：这个标志只守卫"记不记"这一个布尔决定，不发布任何需要
/// happens-before 的数据。（暂停瞬间已越过闸门的并发事件最多多记一次，
/// 与原 `Mutex<bool>` 实现的窗口期同形。）
pub(crate) fn is_paused_now(flag: &PauseFlag) -> bool {
    flag.load(Ordering::Relaxed)
}

/// rdev 的 Windows 码表漏登记、而本程序四处已经认了名字的虚拟键码，补回成它应有的 `Key`。
///
/// 取证（rdev 0.5.3 `src/windows/keycodes.rs` 的码表，现场读过）：里面只有
/// `MetaLeft, 91` 一条 —— 92(VK_RWIN)/93(VK_APPS) 都没有臂，`key_from_code` 对它们落到
/// `_ => Key::Unknown(code)`。而本仓在三个地方已经把「右Win」当一等公民登记：
/// 本文件的名字表（`Key::MetaRight => "右Win"`）、`format::classify_key` 的修饰键分组、
/// 热力板「右Win」那一格（原生端在 `desktop-native/src/main.rs` 的键位表里）；设备侧信道
/// `device_stats.rs` 更是直接按 0x5C 计数。
/// 结果就是同一个物理键两处各说各的：设备详情里它在涨，而主链路的排行/分组/热力板那一格
/// 永远是空的 —— 更糟的是它连"未知键"都进不去（下面 `Key::Unknown(_) → return` 按口径丢弃）。
///
/// 只补**已经登记过名字**的那一个码；其余 Unknown 仍按原口径丢弃（多媒体键、输入法合成
/// 事件、厂商 OEM 键没有稳定名字，端给用户只会是 `Unknown(N)`）。菜单键(93) 主链路从没
/// 认过名字，补它等于新增功能而不是修分叉，所以留在这里不动。
fn rescue_rdev_gap_key(key: &Key) -> &Key {
    match key {
        Key::Unknown(92) => &Key::MetaRight,
        _ => key,
    }
}

/// 修饰键集合（用于过滤）
fn is_modifier(key: &Key) -> bool {
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::Alt
            | Key::AltGr
            | Key::MetaLeft
            | Key::MetaRight
    )
}

/// 功能键集合（F1-F12）
fn is_function_key(key: &Key) -> bool {
    matches!(
        key,
        Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8
            | Key::F9
            | Key::F10
            | Key::F11
            | Key::F12
    )
}

/// 特殊键映射表（rdev Key -> 中文显示名），对应 Python 版 `_SPECIAL_KEY_MAP`。
fn key_display_name(key: &Key) -> &'static str {
    match key {
        Key::Space => "空格",
        Key::Return => "回车",
        Key::Backspace => "退格",
        Key::Tab => "Tab",
        Key::ShiftLeft => "左Shift",
        Key::ShiftRight => "右Shift",
        Key::ControlLeft => "左Ctrl",
        Key::ControlRight => "右Ctrl",
        Key::Alt => "左Alt",
        Key::AltGr => "AltGr",
        Key::MetaLeft => "左Win",
        Key::MetaRight => "右Win",
        Key::CapsLock => "CapsLock",
        Key::Escape => "Esc",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::Insert => "Insert",
        Key::NumLock => "NumLock",
        Key::ScrollLock => "ScrollLock",
        Key::PrintScreen => "PrintScreen",
        Key::Pause => "Pause",
        Key::UpArrow => "↑",
        Key::DownArrow => "↓",
        Key::LeftArrow => "←",
        Key::RightArrow => "→",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        // Unknown 键：无静态名，调用方用 Debug 格式
        Key::Unknown(_) => "Unknown",
        _ => "Unknown",
    }
}

/// 处理热路径：按键名（静态键名零分配，未知键才分配 Owned）。
pub fn normalize_key(key: &Key) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    if let Some(n) = letter_name(key) {
        return Cow::Borrowed(n);
    }
    if let Some(n) = digit_name(key) {
        return Cow::Borrowed(n);
    }
    if let Some(n) = symbol_name(key) {
        return Cow::Borrowed(n);
    }
    if let Some(n) = kp_name(key) {
        return Cow::Borrowed(n);
    }
    let name = key_display_name(key);
    if name == "Unknown" {
        Cow::Owned(format!("{:?}", key))
    } else {
        Cow::Borrowed(name)
    }
}

/// 长按去重锚点用的身份串。
///
/// 显示名相同的两个**物理键**不能共用同一格锚点：`IntlBackslash`（ISO 键盘左 Shift
/// 旁那一颗，rdev 码 226）与 `BackSlash`（码 220）都念 `\`，于是按住主 `\` 时敲
/// ISO 那颗会被当成「长按重复」丢掉，抬手还会把主 `\` 的锚点删掉 —— 之后自动重复的
/// 那一串又从头计一遍。显示名保持合并（榜上本来就该是一行），只把去重身份分开。
fn press_anchor(key: &Key) -> std::borrow::Cow<'static, str> {
    match key {
        Key::IntlBackslash => std::borrow::Cow::Borrowed("IntlBackslash"),
        _ => normalize_key(key),
    }
}

/// 字母键映射：rdev `KeyA`..`KeyZ` -> "A".."Z"（零分配）
fn letter_name(key: &Key) -> Option<&'static str> {
    use Key::*;
    Some(match key {
        KeyA => "A",
        KeyB => "B",
        KeyC => "C",
        KeyD => "D",
        KeyE => "E",
        KeyF => "F",
        KeyG => "G",
        KeyH => "H",
        KeyI => "I",
        KeyJ => "J",
        KeyK => "K",
        KeyL => "L",
        KeyM => "M",
        KeyN => "N",
        KeyO => "O",
        KeyP => "P",
        KeyQ => "Q",
        KeyR => "R",
        KeyS => "S",
        KeyT => "T",
        KeyU => "U",
        KeyV => "V",
        KeyW => "W",
        KeyX => "X",
        KeyY => "Y",
        KeyZ => "Z",
        _ => return None,
    })
}

/// 数字键映射：`Num0`..`Num9` -> "0".."9"（零分配）
fn digit_name(key: &Key) -> Option<&'static str> {
    use Key::*;
    Some(match key {
        Num0 => "0",
        Num1 => "1",
        Num2 => "2",
        Num3 => "3",
        Num4 => "4",
        Num5 => "5",
        Num6 => "6",
        Num7 => "7",
        Num8 => "8",
        Num9 => "9",
        _ => return None,
    })
}

/// 其他符号键映射（零分配）
fn symbol_name(key: &Key) -> Option<&'static str> {
    use Key::*;
    Some(match key {
        BackQuote => "`",
        Minus => "-",
        Equal => "=",
        LeftBracket => "[",
        RightBracket => "]",
        SemiColon => ";",
        Quote => "'",
        BackSlash => "\\",
        IntlBackslash => "\\",
        Comma => ",",
        Dot => ".",
        Slash => "/",
        _ => return None,
    })
}

/// 小键盘键映射（零分配）
fn kp_name(key: &Key) -> Option<&'static str> {
    use Key::*;
    Some(match key {
        Kp0 => "数字键盘0",
        Kp1 => "数字键盘1",
        Kp2 => "数字键盘2",
        Kp3 => "数字键盘3",
        Kp4 => "数字键盘4",
        Kp5 => "数字键盘5",
        Kp6 => "数字键盘6",
        Kp7 => "数字键盘7",
        Kp8 => "数字键盘8",
        Kp9 => "数字键盘9",
        KpReturn => "数字键盘回车",
        KpMinus => "数字键盘-",
        KpPlus => "数字键盘+",
        KpMultiply => "数字键盘*",
        KpDivide => "数字键盘/",
        // 小键盘小数点（VK_DECIMAL，rdev 码 110）。原先念 "Delete"：它与主 Delete
        // 撞名 ⇒ 排行榜把按小数点的人记成按下 Delete，而两条链在设备明细里叫的是
        // 「数字键盘.」（`device_stats::classify::vkey_name(0x6E)`）。名字对齐那一边。
        KpDelete => "数字键盘.",
        _ => return None,
    })
}

/// 鼠标按键名映射（对应 `_MOUSE_BUTTON_MAP`）。
pub fn normalize_mouse_button(button: &Button) -> String {
    match button {
        Button::Left => "鼠标左键".to_string(),
        Button::Right => "鼠标右键".to_string(),
        Button::Middle => "鼠标中键".to_string(),
        Button::Unknown(code) => format!("鼠标{}", code),
    }
}

/// 滚轮方向：dy>0 向上，dy<0 向下
fn scroll_direction(dy: i64) -> &'static str {
    if dy > 0 {
        "上"
    } else {
        "下"
    }
}

/// 输入事件回调类型（番茄钟 / 护眼提醒等）。
type KeyCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// 监听器用到的配置快照（原子量）。
///
/// 热路径（每个键鼠事件）原本要锁全局配置 4-6 次，与设置写入/落盘竞争；
/// 快照为原子量后热路径零锁，配置变更时调用 `refresh_config` 刷新。
#[derive(Default)]
struct ListenerCfg {
    mouse_enabled: std::sync::atomic::AtomicBool,
    ignore_key_repeat: std::sync::atomic::AtomicBool,
    ignore_modifiers: std::sync::atomic::AtomicBool,
    ignore_functions: std::sync::atomic::AtomicBool,
    /// f64 按 bits 存（key_repeat_stale_seconds）
    key_repeat_stale: std::sync::atomic::AtomicU64,
    /// f64 按 bits 存（scroll_burst_window）
    scroll_burst_window: std::sync::atomic::AtomicU64,
}

/// `[listener]` 里"秒"这一类浮点配置的收敛。
///
/// 两个值最终都喂给 `Duration::from_secs_f64`，而那个函数对**非有限值**与超大值是
/// panic —— `get_float` 走 `parse::<f64>()`，`inf` / `nan` / `1e300` 都解析得过来。
/// 换算点在**每次按键**的热路径上（`is_new_press` 的长按判定、滚轮突发窗口），
/// release 是 `panic = "abort"` 且没有控制台：症状就是"正打字呢程序没了"，
/// 开机自启时变成"启动即崩"。
///
/// 夹在配置入口而不是各个 getter：新增一个读点也不会漏，且 getter 里的
/// `+ 1.0`（测试用）不会再把它推回溢出区。上限一天 —— 这两个都是"间隔"语义，
/// 长过一天等于永不触发，与写错同义；非有限值退回调用方给的默认值。
fn cfg_seconds(v: f64, fallback: f64, floor: f64) -> f64 {
    if v.is_finite() {
        v.clamp(floor, 86_400.0)
    } else {
        fallback
    }
}

impl ListenerCfg {
    fn reload(&self, config: &FocusFlowConfig) {
        use std::sync::atomic::Ordering::Relaxed;
        self.mouse_enabled
            .store(config.get_bool("listener", "mouse_enabled", true), Relaxed);
        self.ignore_key_repeat.store(
            config.get_bool("listener", "ignore_key_repeat", true),
            Relaxed,
        );
        self.ignore_modifiers.store(
            config.get_bool("listener", "ignore_modifier_keys", false),
            Relaxed,
        );
        self.ignore_functions.store(
            config.get_bool("listener", "ignore_function_keys", false),
            Relaxed,
        );
        self.key_repeat_stale.store(
            cfg_seconds(
                config.get_float("listener", "key_repeat_stale_seconds", 15.0),
                15.0,
                0.1,
            )
            .to_bits(),
            Relaxed,
        );
        self.scroll_burst_window.store(
            cfg_seconds(
                config.get_float("listener", "scroll_burst_window", 0.25),
                0.25,
                0.01,
            )
            .to_bits(),
            Relaxed,
        );
    }

    fn stale_secs(&self) -> f64 {
        f64::from_bits(
            self.key_repeat_stale
                .load(std::sync::atomic::Ordering::Relaxed),
        )
        .max(0.1)
    }

    fn burst_window(&self) -> f64 {
        f64::from_bits(
            self.scroll_burst_window
                .load(std::sync::atomic::Ordering::Relaxed),
        )
        .max(0.01)
    }
}

/// 输入监听器。
pub struct InputListener {
    config: &'static FocusFlowConfig,
    /// 热路径配置快照（见 ListenerCfg）
    cfg: ListenerCfg,
    /// 按下状态的按键集合：{按键名: 按下时刻}
    pressed: Mutex<HashMap<String, Instant>>,
    /// 滚轮合并状态：最近一次滚轮时刻（`None` = 尚无/已被重置，必然算新一轮）
    scroll: Mutex<(Option<Instant>, &'static str)>,
    /// 暂停状态（与设备侧信道共享同一份，见 [`PauseFlag`]）
    paused: PauseFlag,
    /// 事件回调（番茄钟 / 护眼提醒）
    key_callbacks: Mutex<Vec<KeyCallback>>,
    /// 要监听线程活着吗（`start()` 置真、`stop()` 置假）
    alive: Arc<Mutex<bool>>,
    /// `stop()` 在自动重启退避期间也要能唤醒等待，否则关再开时旧线程会带着新的暂停位退出。
    wake: Arc<(Mutex<bool>, std::sync::Condvar)>,
    /// rdev 钩子**此刻已经挂上**吗。与 `alive` 分开：`stop()` 只把 `alive` 置假，
    /// 线程可能还挂在 rdev 的消息循环里；这时再 `start()` 就是第二个钩子。
    /// 自动重启退避期间为假，好让「关再开」重起线程而不是只解除暂停。
    running: Arc<std::sync::atomic::AtomicBool>,
    /// 监听线程真的退出去了吗（含退避中为 false）。`alive`/`running` 都答不了这一问：
    /// `stop()` 置假 `alive` 时线程可能仍挂在 rdev 消息循环里，退避期间 `running`
    /// 又是假 —— 只按 `alive` spawn 就会挂上第二个钩子，每次输入被记两遍。
    thread_exited: Arc<std::sync::atomic::AtomicBool>,
}

/// 退出时把 `thread_exited` 置真；正常返回与 panic 都要走（panic 时 release 是 abort，
/// 但测试/调试构建里线程仍会 unwind）。
struct ListenerExitGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for ListenerExitGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// `start()` 这一下该做什么。`WakeExisting` 分支只唤醒旧线程、绝不 spawn：
/// 旧线程可能正挂在钩子上，也可能在 5 秒退避里，再起一条就是双钩子双计数。
#[derive(Debug, PartialEq, Eq)]
enum StartAction {
    AlreadyAlive,
    WakeExisting,
    Spawn,
}

fn start_action(alive: bool, thread_exited: bool) -> StartAction {
    if alive {
        StartAction::AlreadyAlive
    } else if !thread_exited {
        StartAction::WakeExisting
    } else {
        StartAction::Spawn
    }
}

impl InputListener {
    /// 建监听器。`paused` 是共享暂停位：调用方（组合根）必须把**同一个** flag
    /// 也交给 `Database::init`，否则设备侧信道看不到暂停状态。
    pub fn new(config: &'static FocusFlowConfig, paused: PauseFlag) -> Arc<Self> {
        let listener = Self {
            config,
            cfg: ListenerCfg::default(),
            pressed: Mutex::new(HashMap::new()),
            // None 表示「还没有滚过」，等价于上一次的合并窗口早已过期。
            // 不能写成 `Instant::now() - Duration::from_secs(10)`：开机不足 10 秒时
            // Instant 减法下溢 panic，而 release 的 panic=abort 会让开机自启变成启动即崩
            // （app_stats.rs / queries.rs 里对同一个坑留过告诫）。
            scroll: Mutex::new((None, "上")),
            paused,
            key_callbacks: Mutex::new(Vec::new()),
            alive: Arc::new(Mutex::new(false)),
            wake: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            // 还没有线程：允许第一次 start() 直接 spawn。
            thread_exited: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        };
        listener.cfg.reload(config);
        Arc::new(listener)
    }

    /// 配置变更后刷新热路径快照（listener section 的键）。
    pub fn refresh_config(&self) {
        self.cfg.reload(self.config);
    }

    /// 「现在真正生效的那几个开关」—— 从热路径读的那份快照里取，不再现读配置。
    ///
    /// 这三个原子才是每次按键与滚轮真正查的东西（`is_new_press` 的长按判定、
    /// 滚轮突发窗口、修饰键与功能键的过滤），而 `config` 是"内存/盘上写着什么"。
    /// 两者在 `refresh_config()` 之前**可以不一致** —— 那句启动日志原先现读 `config`，
    /// 于是它可能报出一组热路径根本没在用的值。这台机器上 `logs/` 是唯一的诊断渠道，
    /// 一条与现场不符的日志比没有日志更坏（同"校验不许说出没做过的检查"那条口径）。
    fn effective_switches(cfg: &ListenerCfg) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        format!(
            "键鼠监听已启动 (ignore_modifiers={}, ignore_functions={}, mouse_enabled={})",
            cfg.ignore_modifiers.load(Relaxed),
            cfg.ignore_functions.load(Relaxed),
            cfg.mouse_enabled.load(Relaxed),
        )
    }

    /// 注册输入回调（每个有效键鼠事件触发一次）。
    pub fn add_key_callback(&self, cb: Arc<dyn Fn(&str) + Send + Sync>) {
        self.key_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cb);
    }

    pub fn is_paused(&self) -> bool {
        is_paused_now(&self.paused)
    }

    pub fn set_paused(&self, paused: bool) {
        // swap 而不是 load + store：一次原子操作就完成"确实变了才做副作用"的判断，
        // 托盘与设置页同时切换时不会各触发一次清按下的副作用（等价于原来整段持锁）。
        if self.paused.swap(paused, Ordering::SeqCst) == paused {
            return;
        }
        if paused {
            // 汉字上屏旁路信号也用的修饰键状态：暂停时清掉，恢复后不会带着假按住的 Ctrl/Shift。
            crate::hanzi::input::clear_modifiers();
        }
        // 汉字采集线程空闲时睡在事件上：暂停/恢复都要立刻叫醒它，状态与基线才能及时更新。
        crate::hanzi::wake();
        // 两个沿都要清锚点，不能只在「进入暂停」那一侧清。
        //
        // 去重锚点是在 `is_new_press` / `is_new_scroll_burst` 里被消费的，而那两处都调在
        // `record_event` 的暂停闸**之前** —— 于是暂停期间滚的那一下、按的那一键照样把锚点
        // 吃掉了，只是没落库。不清的话恢复后的第一件事被当成"重复/还在窗口内"丢掉：
        // 每个方向、每个键每次暂停-恢复少计恰好 1 次（键盘多数还能被 KeyRelease 自愈，
        // 丢的就是"释放没收到"那一次；滚轮没有自愈）。
        self.pressed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let mut s = self.scroll.lock().unwrap_or_else(|e| e.into_inner());
        *s = (None, "上");
        tracing::info!("监听已 {}", if paused { "暂停" } else { "恢复" });
    }

    pub fn toggle_pause(&self) -> bool {
        let new_state = !self.is_paused();
        self.set_paused(new_state);
        new_state
    }

    /// 长按自动重复过滤：按键已在按下集合中（且未超 stale 时长）视为重复，不计数。
    fn is_new_press(&self, key_name: &str) -> bool {
        let stale = self.cfg.stale_secs();
        let now = Instant::now();
        let mut pressed = self.pressed.lock().unwrap_or_else(|e| e.into_inner());
        // 安全阀：集合过大时清理超时残留
        if pressed.len() > 256 {
            pressed.retain(|_, t| now.duration_since(*t) <= Duration::from_secs_f64(stale));
        }
        match pressed.get(key_name) {
            None => {
                pressed.insert(key_name.to_string(), now);
                true
            }
            Some(last) if now.duration_since(*last) > Duration::from_secs_f64(stale) => {
                pressed.insert(key_name.to_string(), now);
                true
            }
            Some(_) => false,
        }
    }

    /// 滚轮连续滚动合并的**闸**：从**上一次计数**起，整个窗口内同方向只放行一次。
    ///
    /// 这道闸只判"放不放行"，放行那一批计几格由调用方按那条消息里的格数定
    /// （见 `process_event` 的滚轮分支）—— 别把这里读成"一个窗口只计 1 次"。
    ///
    /// 时间戳只在真的计数时刷新（`_at` 版是为了能把"每次间隔都短于窗口、总时长却远超
    /// 窗口"这个形状写成确定性用例）。原来是无条件 `*scroll = (Some(now), direction)`，
    /// 于是窗口变成跟随式的：截止点跟着每一格滚轮往后跑，连续滚动一整段只计 1 次，
    /// 必须**停手超过一个窗口**才可能有第二次 —— 与"窗口内只计 1 次"的措辞并不是一回事。
    fn is_new_scroll_burst_at(&self, direction: &'static str, now: Instant) -> bool {
        let window = Duration::from_secs_f64(self.cfg.burst_window());
        let mut scroll = self.scroll.lock().unwrap_or_else(|e| e.into_inner());
        let is_new = match scroll.0 {
            // 尚无记录（首次，或暂停后刚重置）：一定是新一轮
            None => true,
            Some(t) => now.duration_since(t) > window || scroll.1 != direction,
        };
        if is_new {
            *scroll = (Some(now), direction);
        }
        is_new
    }

    fn is_new_scroll_burst(&self, direction: &'static str) -> bool {
        self.is_new_scroll_burst_at(direction, Instant::now())
    }

    /// 处理单个键鼠事件：记录到数据库 + 触发回调。
    fn record_event(&self, db: &Database, key_name: &str) {
        // 暂停闸（与 device_stats 的设备侧信道读的是同一份 PauseFlag）：
        // 两侧都在"要落库的那一刻"判定，所以暂停后今日计数与设备排行一起停住。
        if self.is_paused() {
            return;
        }
        let ts = match now_ts_secs() {
            Some(ts) => ts,
            None => {
                warn_bad_clock_once();
                return;
            }
        };
        tracing::debug!("record_event: {key_name} ts={ts}");
        db.record_key(key_name, ts);
        // 通知回调（番茄钟）：先 clone 出回调列表再放锁执行，
        // 避免持锁调用外部代码（回调可能耗时或重入）
        let callbacks: Vec<_> = self
            .key_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for cb in callbacks.iter() {
            cb(key_name);
        }
    }

    /// 处理一个事件（供监听线程调用）。
    fn process_event(&self, db: &Database, event: &Event) {
        use std::sync::atomic::Ordering::Relaxed;
        // 汉字上屏旁路：先喂原始按下/抬起（早于下文任何过滤）。只记时刻、代号与
        // 粘贴手势的时刻，不存键名序列，也不改变活跃次数/设备计数的既有口径。
        match &event.event_type {
            EventType::KeyPress(raw_key) => crate::hanzi::input::note_press(raw_key),
            EventType::KeyRelease(raw_key) => crate::hanzi::input::note_release(raw_key),
            EventType::ButtonPress(_) => crate::hanzi::input::note_pointer_press(),
            _ => {}
        }
        // 配置读取走原子快照：热路径零锁（每个事件原本要锁全局配置 4-6 次）
        let mouse_enabled = self.cfg.mouse_enabled.load(Relaxed);
        let ignore_key_repeat = self.cfg.ignore_key_repeat.load(Relaxed);
        let ignore_modifiers = self.cfg.ignore_modifiers.load(Relaxed);
        let ignore_functions = self.cfg.ignore_functions.load(Relaxed);

        match &event.event_type {
            EventType::KeyPress(raw_key) => {
                // rdev 码表漏登记的键先补回本来的身份（见 `rescue_rdev_gap_key`）：
                // 补在两道过滤**之前**，"忽略修饰键"这类开关才会对左右 Win 一视同仁。
                let key = rescue_rdev_gap_key(raw_key);
                // 过滤修饰键/功能键
                if ignore_modifiers && is_modifier(key) {
                    return;
                }
                if ignore_functions && is_function_key(key) {
                    return;
                }
                // 未知键不计数：rdev 映射表之外的虚拟键码（多媒体音量键、
                // 输入法合成事件、厂商 OEM 键等），无统计意义且会以
                // Unknown(N) 形式污染排行与数据库
                if matches!(key, Key::Unknown(_)) {
                    return;
                }
                let name = normalize_key(key);
                // 长按自动重复过滤（锚点用 `press_anchor`：显示名相同的两个物理键
                // 不能互相顶掉锚点，见那个函数的注释）
                if ignore_key_repeat && !self.is_new_press(&press_anchor(key)) {
                    return;
                }
                self.record_event(db, &name);
            }
            EventType::KeyRelease(raw_key) => {
                // 抬起这一侧必须做同一件补登：按下记的是「右Win」而抬起按 Unknown 丢掉，
                // `pressed` 集合就永远留着那一项，之后每次长按重复过滤都会把它当成
                // 没抬起来的新键 —— 只在按下那侧补登会把这个键从"不计数"变成"只计一次"。
                let key = rescue_rdev_gap_key(raw_key);
                // 未知键从未进入 pressed 集合，直接跳过（同时避免 normalize_key 的格式化分配）
                if matches!(key, Key::Unknown(_)) {
                    return;
                }
                let name = press_anchor(key);
                self.pressed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(name.as_ref());
            }
            EventType::ButtonPress(button) => {
                if !mouse_enabled {
                    return;
                }
                // 鼠标侧键（rdev 上报为 Unknown(1/2)）与键盘未知键同样不计数
                if matches!(button, Button::Unknown(_)) {
                    return;
                }
                let name = normalize_mouse_button(button);
                self.record_event(db, &name);
            }
            EventType::ButtonRelease(_) => {}
            EventType::Wheel { delta_y, .. } => {
                if !mouse_enabled {
                    return;
                }
                if *delta_y == 0 {
                    // 亚格滚动（高分辨率/平滑滚轮，rdev 整除后只剩 0）：幅度信息
                    // 在 rdev 的 `delta / WHEEL_DELTA` 里已被销毁，事件只剩"动过"
                    // 而不知道动了多少 —— 记 1 会把一次平滑滚动刷成几百次，只能丢。
                    // 真要按格计亚格滚动，得绕开 rdev 直接读 Raw Input（设备侧
                    // 信道那套），那是另一个口径的工程。
                    return;
                }
                let direction = scroll_direction(*delta_y);
                // 连续滚动合并（窗口限速锚在上一次计数，见 is_new_scroll_burst_at）
                if !self.is_new_scroll_burst(direction) {
                    return;
                }
                // rdev 交付的 delta_y 已经是**格数**（原始 delta 被它整除过）。
                // 一条消息携带 N 格 = 物理上滚了 N 格（Windows/驱动的输入合并），
                // 按 N 计而不是 1；合并窗口照旧只判这一次 —— 窗口内被合并掉的
                // 事件属于同一段甩动，与「每满一个窗口最多计一批」的口径一致。
                // 上限只为挡异常驱动刷爆计数（消息里物理上限约 ±273 格）。
                const MAX_WHEEL_NOTCHES_PER_EVENT: i64 = 16;
                let notches = (*delta_y).abs().clamp(1, MAX_WHEEL_NOTCHES_PER_EVENT);
                let name = format!("滚轮{}滑", direction);
                for _ in 0..notches {
                    self.record_event(db, &name);
                }
            }
            EventType::MouseMove { .. } => {}
        }
    }

    /// 启动监听（在后台线程运行）。
    ///
    /// spawn 失败往上传（`Err` → `AppState::init` → 启动失败）：这是键鼠统计的
    /// 主链路，没了这个线程整个程序就是"看着在跑、什么都不记"。原来失败被
    /// `.map_err(日志).ok()` 吞掉，还带着两处连带的小错：`alive` 在 spawn
    /// **之前**就置 true（失败后运行状态看着像在跑）、失败也照打
    /// 「键鼠监听已启动」。一起修掉。
    pub fn start(self: &Arc<Self>, db: Arc<Database>) -> anyhow::Result<()> {
        let mut alive = self.alive.lock().unwrap_or_else(|e| e.into_inner());
        match start_action(*alive, self.thread_exited.load(Ordering::SeqCst)) {
            StartAction::AlreadyAlive => return Ok(()),
            StartAction::WakeExisting => {
                // 旧线程还活着（可能正挂在钩子上，也可能在 5 秒退避里）：只把它
                // 叫醒，绝不再 spawn 一条。rdev 钩子没有 Unhook 的口子，双线程
                // 就是双钩子 —— 每个物理按键/鼠标事件被记两遍。
                *alive = true;
                let (lock, cv) = &*self.wake;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = false;
                cv.notify_one();
                return Ok(());
            }
            StartAction::Spawn => {}
        }
        let this = Arc::clone(self);
        let running = Arc::clone(&self.running);
        let wake = Arc::clone(&self.wake);
        let exited = Arc::clone(&self.thread_exited);
        // 先标记“线程存在”再 spawn；spawn 失败必须翻回去，否则以后再也起不来。
        self.thread_exited.store(false, Ordering::SeqCst);
        // 持锁跨 spawn：spawn 只是建线程不阻塞，锁到置位为止，
        // 防两个并发 start 都过了检查、双起线程。
        // 新线程首件事也是锁 alive —— 它会短暂等在这里，等我们置位后放行。
        thread::Builder::new()
            .name("input-listener".into())
            .spawn(move || {
                let _exit = ListenerExitGuard(exited);
                loop {
                    if !*this.alive.lock().unwrap_or_else(|e| e.into_inner()) {
                        break;
                    }
                    let (wake_lock, wake_cv) = &*wake;
                    let mut wake = wake_lock.lock().unwrap_or_else(|e| e.into_inner());
                    while *wake && *this.alive.lock().unwrap_or_else(|e| e.into_inner()) {
                        wake = wake_cv.wait(wake).unwrap_or_else(|e| e.into_inner());
                    }
                    if !*this.alive.lock().unwrap_or_else(|e| e.into_inner()) {
                        break;
                    }
                    *wake = false;
                    drop(wake);
                    let this2 = Arc::clone(&this);
                    let db2 = Arc::clone(&db);
                    running.store(true, std::sync::atomic::Ordering::SeqCst);
                    let result = listen(move |event: Event| {
                        this2.process_event(&db2, &event);
                    });
                    running.store(false, std::sync::atomic::Ordering::SeqCst);
                    if !*this.alive.lock().unwrap_or_else(|e| e.into_inner()) {
                        break;
                    }
                    match result {
                        Ok(()) => tracing::warn!("键鼠监听意外结束，5 秒后自动重启"),
                        Err(e) => tracing::error!("键鼠监听失败，5 秒后自动重启: {e:?}"),
                    }
                    let wake = wake_lock.lock().unwrap_or_else(|e| e.into_inner());
                    if !*wake && *this.alive.lock().unwrap_or_else(|e| e.into_inner()) {
                        let _ = wake_cv.wait_timeout(wake, Duration::from_secs(5));
                    }
                }
                running.store(false, std::sync::atomic::Ordering::SeqCst);
            })
            .map_err(|e| {
                self.thread_exited.store(true, Ordering::SeqCst);
                tracing::error!("启动输入监听线程失败: {e}");
                anyhow::anyhow!("启动输入监听线程失败: {e}")
            })?;
        *alive = true;
        let (lock, cv) = &*self.wake;
        let mut wake = lock.lock().unwrap_or_else(|e| e.into_inner());
        *wake = false;
        cv.notify_one();
        drop(wake);
        drop(alive);
        tracing::info!("{}", Self::effective_switches(&self.cfg));
        Ok(())
    }

    /// 停止监听，并唤醒自动重启的退避等待。
    pub fn stop(&self) {
        *self.alive.lock().unwrap_or_else(|e| e.into_inner()) = false;
        let (lock, cv) = &*self.wake;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_one();
        tracing::info!("键鼠监听已停止");
    }

    /// rdev 钩子是否已经挂上。`stop()` 之后旧线程可能仍在消息循环里，不能重起；
    /// 自动重启退避期间为假，此时「关再开」可以唤醒旧线程重新挂钩。
    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `SystemTime` → Unix 秒；时钟落在历元之前时返回 `None`。
///
/// 两处采集点原来都写 `duration_since(UNIX_EPOCH).unwrap_or(0)`：CMOS 电池没了、
/// 或系统时间被设到 1970 之前时，补出来的 0 会被分桶成"1970-01-01"，于是按键永久
/// 落进 `focusflow_1970.db` —— 而「总计」不按年截断，这些计数会一直留在总数里，
/// 那个空壳还要每年被备份/VACUUM/聚合各挨一遍。
/// 一条没有时间的事件本来就没法归属到任何一天，宁可不记。
pub(crate) fn unix_ts_secs(at: std::time::SystemTime) -> Option<i64> {
    match at.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => Some(d.as_secs() as i64),
        Err(_) => None,
    }
}

/// 此刻的 Unix 秒；时钟异常时 `None`（见 [`unix_ts_secs`]）。
pub(crate) fn now_ts_secs() -> Option<i64> {
    unix_ts_secs(std::time::SystemTime::now())
}

/// 时钟异常只说一次：这是每个按键都会走的路径，逐条 warn 会把日志刷爆。
fn warn_bad_clock_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::error!(
            "系统时间落在 1970 之前，本次运行的键鼠事件不再记录（否则会把计数写进一个\
             永不合并的 1970 年库）；把系统时间修正后重启 FocusFlow 即可恢复"
        );
    });
}

#[cfg(test)]
mod tests;
