//! 全局按键信号：给汉字采集判断「这次文本变化是不是键盘敲出来的」。
//!
//! 这里**只记录时刻与代号**（最近一次普通键入键、普通键入计数、粘贴/鼠标手势门闩），
//! 不保存任何键名序列、不保存文字内容。真正的键鼠统计仍在 `listener`/`device_stats`，
//! 本模块是旁路信号，计不计入活跃次数完全不受影响。
//!
//! 由 `InputListener::process_event` 在 rdev 回调最前面喂原始 press/release（早于
//! `ignore_modifiers` 等过滤）—— 粘贴手势需要看见 Ctrl/Shift/Win 这些修饰键。
//! 修饰键是否按着**以系统实时键态为准**（`GetAsyncKeyState`），不自己累计 press/release：
//! 锁屏/UAC 安全桌面/监听钩子重启期间收不到抬起时，自己记的 Ctrl/Alt/Win 会永久粘住，
//! 之后每一次普通键入都会被误当成快捷键，汉字统计静默归零；实时键态没有这份跨会话状态。
//!
//! 判定规则是纯函数 [`classify_press`]（可单测），原子量只负责存结果。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use rdev::Key;

use crate::hanzi::gate::KeySignals;

/// 按住 Ctrl 时的 V、或按住 Shift 时的 Insert，视为粘贴手势；
/// 此后 0.6 秒保持活跃轮询，且在手势之后下一次普通键入之前到达的上屏文本都不计。
pub const PASTE_GUARD_MS: u64 = 600;

pub(crate) const MOD_CTRL: u8 = 1 << 0;
pub(crate) const MOD_SHIFT: u8 = 1 << 1;
pub(crate) const MOD_ALT: u8 = 1 << 2;
pub(crate) const MOD_WIN: u8 = 1 << 3;

static EPOCH: OnceLock<Instant> = OnceLock::new();
/// `typing_gen`：普通键入键按下次数的累计代号。
static TYPING_GEN: AtomicU64 = AtomicU64::new(0);
/// 最近一次普通键入键按下的毫秒数；0 表示「还没有过」——真实时刻存 `now.max(1)`。
static LAST_TYPING_MS: AtomicU64 = AtomicU64::new(0);
/// 最近一次普通键入键是不是退格：gate 的清 preedit 豁免只对提交键成立，
/// 退格删普通文本之后不能留着旧基线给随后的语音/粘贴当凭据。
static LAST_TYPING_WAS_BACKSPACE: AtomicBool = AtomicBool::new(false);
/// 最近一次「非普通键入键」（Delete、剪切、撤销、方向键…）按下的毫秒数；0 = 还没有过。
///
/// 清 preedit 豁免只能给提交键产生的文本变化：Delete / Ctrl+X / Ctrl+Backspace 这类
/// 删除键不算普通键入键（不推进 `typing_gen`），却同样能把短的非汉字文本删掉，
/// 形状与「输入法撤掉 preedit」一模一样。只认退格那个布尔标志时，它们会把旧基线
/// 留下来，随后 1.5 秒内没有新按键的语音/粘贴插汉字就能拿上一次普通键入当凭据。
static LAST_NON_TYPING_MS: AtomicU64 = AtomicU64::new(0);
/// 粘贴手势守卫截止时刻（毫秒）；0 = 没有守卫。
static PASTE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
/// 粘贴手势发生时的普通键入代号（慢粘贴在时间窗口之后到达也不能计）。
static PASTE_GUARD_GEN: AtomicU64 = AtomicU64::new(0);
/// 最近一次鼠标按键时的普通键入代号（鼠标右键粘贴/拖放/点候选词的门闩）。
static POINTER_GUARD_GEN: AtomicU64 = AtomicU64::new(0);

fn epoch() -> &'static Instant {
    EPOCH.get_or_init(Instant::now)
}

/// 把四类修饰键的实时按下状态折成位标记（纯映射，便于单测）。
pub(super) fn modifiers_from_down(ctrl: bool, shift: bool, alt: bool, win: bool) -> u8 {
    let mut mods = 0u8;
    if ctrl {
        mods |= MOD_CTRL;
    }
    if shift {
        mods |= MOD_SHIFT;
    }
    if alt {
        mods |= MOD_ALT;
    }
    if win {
        mods |= MOD_WIN;
    }
    mods
}

/// 此刻系统里实际按着的修饰键。
///
/// 用 `GetAsyncKeyState` 而不是依赖 rdev 的 key-up：钩子收不到抬起（Win+L 锁屏、UAC
/// 安全桌面、钩子自动重启的 5 秒空档）时，事件累计型状态会把修饰键永远按住。
/// `GetAsyncKeyState` 的高位表示当前是否按下，与消息队列/焦点窗口无关。
/// 非 Windows 没有汉字采集线程，也不发真实键入，返回 0 供纯逻辑测试使用。
#[cfg(windows)]
fn live_modifiers() -> u8 {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
    modifiers_from_down(
        down(0x11),               // VK_CONTROL
        down(0x10),               // VK_SHIFT
        down(0x12),               // VK_MENU（Alt / AltGr）
        down(0x5B) || down(0x5C), // VK_LWIN / VK_RWIN
    )
}

#[cfg(not(windows))]
fn live_modifiers() -> u8 {
    0
}

/// 进程内单调时钟（毫秒），与采集线程的 `KeySignals.now_ms` 同一个起点。
pub fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64
}

/// 一个原始按键事件对信号状态的影响（`classify_press` 的纯结果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PressEffect {
    /// 是修饰键本身：调用方把对应位放进修饰键集合。
    Modifier(u8),
    /// 粘贴手势：把守卫截止时刻推到 `until_ms`。
    PasteGuard { until_ms: u64 },
    /// 普通键入键：推进普通键入代号与时刻。
    Typing,
    /// 其它键（方向键、F 键、带 Ctrl/Alt/Win 的快捷键等）：不改变信号。
    None,
}

/// rdev 对右 Win（VK 0x5C）落到 `Unknown(92)`；`listener` 里有同样的补登。
fn modifier_bit(key: &Key) -> Option<u8> {
    match key {
        Key::ControlLeft | Key::ControlRight => Some(MOD_CTRL),
        Key::ShiftLeft | Key::ShiftRight => Some(MOD_SHIFT),
        Key::Alt | Key::AltGr => Some(MOD_ALT),
        Key::MetaLeft | Key::MetaRight | Key::Unknown(92) => Some(MOD_WIN),
        _ => None,
    }
}

/// 这个键在无 Ctrl/Alt/Win 时按下去，算不算「普通键入键」。
///
/// 双拼/全拼/五笔的字母键、数字选词键、空格/回车提交键、退格（删 preedit）、标点键与
/// 数字键盘都算；方向键、Tab、Delete、Esc、F 键、鼠标键不算。Shift 允许按着（大写/符号），
/// 所以符号键只看归一化后的 ASCII 可见字符 + 空格/回车/退格/数字键盘。
fn is_typing_key(key: &Key) -> bool {
    if matches!(key, Key::Unknown(_)) {
        return false;
    }
    let name = crate::listener::normalize_key(key);
    let name = name.as_ref();
    if name == "空格" || name == "回车" || name == "退格" {
        return true;
    }
    if name.starts_with("数字键盘") {
        return true;
    }
    let bytes = name.as_bytes();
    bytes.len() == 1 && bytes[0].is_ascii_alphanumeric()
        || (bytes.len() == 1 && bytes[0].is_ascii_punctuation())
}

/// 纯判定：给定键、按下前已按住的修饰键位、当前毫秒，会有什么效果。
pub(crate) fn classify_press(key: &Key, mods_before: u8, now_ms: u64) -> PressEffect {
    if let Some(bit) = modifier_bit(key) {
        return PressEffect::Modifier(bit);
    }
    // Ctrl+V / Ctrl+Shift+V：Ctrl 按着时的 V（不要求 Alt 不在；AltGr 是 Ctrl+Alt，
    // 但它不会和 V 组成粘贴）。Shift+Insert 同样。修饰键按下本身不动信号，
    // 所以这里只看到 V/Insert 的按下沿。
    if matches!(key, Key::KeyV) && mods_before & MOD_CTRL != 0 && mods_before & MOD_ALT == 0 {
        return PressEffect::PasteGuard {
            until_ms: now_ms.saturating_add(PASTE_GUARD_MS),
        };
    }
    if matches!(key, Key::Insert) && mods_before & MOD_SHIFT != 0 && mods_before & MOD_CTRL == 0 {
        return PressEffect::PasteGuard {
            until_ms: now_ms.saturating_add(PASTE_GUARD_MS),
        };
    }
    // 带 Ctrl/Alt/Win 的组合键是快捷键，不是往编辑框里打字的普通按键。
    if mods_before & (MOD_CTRL | MOD_ALT | MOD_WIN) != 0 {
        return PressEffect::None;
    }
    if is_typing_key(key) {
        PressEffect::Typing
    } else {
        PressEffect::None
    }
}

/// rdev 回调：一个键按下（原始事件，早于统计侧的任何过滤）。
pub(crate) fn note_press(key: &Key) {
    let now = now_ms();
    // 每次按键现查系统键态：不保留跨事件、跨锁屏的修饰键记忆。
    let mods = live_modifiers();
    match classify_press(key, mods, now) {
        // 修饰键本身不记状态（上面现查）；只让下面非修饰键走各自分支。
        PressEffect::Modifier(_) => {}
        PressEffect::PasteGuard { until_ms } => {
            PASTE_GUARD_GEN.fetch_max(TYPING_GEN.load(Ordering::SeqCst), Ordering::SeqCst);
            PASTE_UNTIL_MS.fetch_max(until_ms, Ordering::Relaxed);
            // 让采集线程立刻进入粘贴守卫的活跃窗口，而不是等空闲超时。
            super::wake();
        }
        PressEffect::Typing => {
            TYPING_GEN.fetch_add(1, Ordering::SeqCst);
            LAST_TYPING_MS.store(now.max(1), Ordering::SeqCst);
            LAST_TYPING_WAS_BACKSPACE.store(
                crate::listener::normalize_key(key).as_ref() == "退格",
                Ordering::SeqCst,
            );
            // 空闲时采集线程睡在事件上：这一下把它叫醒，下一拍（可早于 60ms）读到最新文本。
            super::wake();
        }
        PressEffect::None => {
            // 修饰键与粘贴手势各有自己的分支；走到这里的都是「不推进键入代号、
            // 但可能改动文本或光标」的键（Delete / 剪切 / 撤销 / 方向键…）。
            // 记下它的时刻，让 preedit 清空豁免能分辨「刚才是提交键还是删除键」。
            LAST_NON_TYPING_MS.store(now.max(1), Ordering::SeqCst);
        }
    }
}

/// 读当前按键信号，与采集线程自己的 `now_ms` 拼成一份 [`KeySignals`]。
pub(crate) fn snapshot(now: u64) -> KeySignals {
    let last = LAST_TYPING_MS.load(Ordering::SeqCst);
    KeySignals {
        now_ms: now,
        last_typing_key_ms: (last != 0).then_some(last),
        last_typing_was_backspace: LAST_TYPING_WAS_BACKSPACE.load(Ordering::SeqCst),
        last_non_typing_key_ms: {
            let non = LAST_NON_TYPING_MS.load(Ordering::SeqCst);
            (non != 0).then_some(non)
        },
        typing_gen: TYPING_GEN.load(Ordering::SeqCst),
        baseline_gen: 0,
        paste_until_ms: PASTE_UNTIL_MS.load(Ordering::Relaxed),
        paste_guard_gen: PASTE_GUARD_GEN.load(Ordering::SeqCst),
        pointer_guard_gen: POINTER_GUARD_GEN.load(Ordering::SeqCst),
        last_clipboard_change_ms: None,
    }
}

/// rdev 回调：任意鼠标键按下。
///
/// 不保存鼠标位置、按键序列或屏幕内容，只把「此刻的键入代号」记成一道门闩：
/// 右键菜单粘贴、拖放与用鼠标点候选词都发生在按键之后，没有新的普通键入键就不能
/// 把随之出现的汉字算成打出来的；鼠标操作之后重新用键盘打字，新的键入键会让代号
/// 超过门闩，照常计数。
pub fn note_pointer_press() {
    POINTER_GUARD_GEN.fetch_max(TYPING_GEN.load(Ordering::SeqCst), Ordering::SeqCst);
}
