//! 「这次文本变化算不算键盘打出来的汉字」纯判定。
//!
//! 采集侧交给这里的只有三样东西：
//!   1. 同一编辑控件相邻两次的段落文本（旧、新）；
//!   2. 这段控件位置是否与上一拍相同（`same_paragraph`，由 UIA 端点比较得出，可缺省）；
//!   3. 来自全局键鼠监听的按键信号（[`KeySignals`]，只含计数与时刻，不含内容）。
//!
//! 规则（与 README 的口径一致）：
//!   * **只数汉字**：`diff.inserted` 里的 Han 字符数；标点/字母/数字不算。
//!   * **语音/粘贴不算**：一次插入必须同时满足
//!       - 自上一次文本变化以来，有新的「普通键入键」按下（`typing_gen > baseline_gen`）；
//!       - 最近一次普通键入键在 [`TYPING_FRESH_MS`] 之内；
//!       - 不在粘贴手势的守卫窗口内（Ctrl+V / Shift+Insert）；
//!       - 这一拍剪贴板序号没变（覆盖 Win+V 剪贴板历史、带快捷键的粘贴）。
//!
//!     语音输入不会产生普通键入键；Ctrl+V/Shift+Insert/右键粘贴要么进了守卫窗口、要么
//!     没有新的普通键入键。
//!   * **只认同一段落的合理编辑**：段落从「拼音 preedit」被替换成「上屏汉字」是正常的
//!     （甚至整段都是 preedit 时旧文本被整段替换）；但光标切到另一个已有段落时不能把
//!     那段旧文字当成新打的字。UIA 端点比较可用时以它为准；拿不到时退回文本覆盖比例启发式。
//!   * **不信任虚拟化控件的半截段落**：Chromium/Electron 编辑器对超长单行可能只把视口
//!     附近一段（约一万字）暴露成「整段」，滚动或重绘时切到另一段；旧 range 还会自动
//!     跟着变形，使端点比较仍说同段。整段旧字被大面积换掉、或单拍凭空多出几百字，
//!     都按不可信读数处理（不计，但基线推进到新文本）。

use crate::hanzi::diff::{diff_text, TextDiff};
use crate::hanzi::han::count_han;

/// 最近一次普通键入键距现在多久以内，才承认这次文本变化是键盘输入带来的。
///
/// 取 1.5 秒：双拼/全拼一次上屏通常紧跟着空格/数字/标点（几十毫秒）；把候选看完再按
/// 选词键也在这个量级内。语音从按下热键到文字出现通常远超这个窗口，且热键本身带
/// Win/Ctrl（不算普通键入键）。
pub const TYPING_FRESH_MS: u64 = 1_500;

/// preedit 的最大长度（字符）：回落启发式里，只有被替换掉的旧文本不含汉字且不超过
/// 这个长度，才把它当成输入法 preedit / 被替换的拉丁文本。
pub const MAX_PREEDIT_CHARS: usize = 96;

/// 同段内「整段旧字被替换」时，最多承认旧文字有这么多字符（用户选中后重打）。
/// 旧文字比这更长、又大部分没保留，更可能是虚拟化控件换了可访问性窗口，而不是重打。
pub const MAX_LOCAL_REPLACED_CHARS: usize = 256;

/// 单次文本变化最多承认这么多个新增汉字。真实键盘/输入法一次上屏最多一句；
/// 虚拟化切片滑动或整批插入会一拍多出成千上万个已存在的汉字。
pub const MAX_TYPED_HAN_PER_CHANGE: usize = 512;

/// 采集线程从全局按键信号里取的一份快照（全是标量，不含键名/文本）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeySignals {
    /// 单调时钟毫秒（进程内 `Instant` 起点）。
    pub now_ms: u64,
    /// 最近一次普通键入键按下的时刻；从未有则为 `None`。
    pub last_typing_key_ms: Option<u64>,
    /// 最近一次普通键入键是不是退格（删 preedit / 删文字）。
    ///
    /// `preedit 清空` 的豁免只对「提交键」成立：退格删掉普通非汉字文本那一拍同样
    /// 逐字符合「只删不加、非汉字、≤96 字」，但它不是输入法 preedit 交接；若也留下
    /// 旧基线，随后 1.5 秒内没有新按键的语音/粘贴插汉字就会拿这次退格当键盘输入的凭据。
    pub last_typing_was_backspace: bool,
    /// 最近一次「非普通键入键」（Delete、剪切、撤销、方向键…）按下的时刻；从未有则 None。
    ///
    /// 与 `last_typing_key_ms` 比先后：清 preedit 的豁免只给「最后一次按的是提交键」
    /// 那种变化。最后一次按的是 Delete / 剪切时，删掉一段短的非汉字文本与输入法撤掉
    /// preedit 在文本上长得一模一样，但前者不是提交，留下的旧基线会让随后的语音/
    /// 粘贴插入误用那次旧键入当凭据。
    pub last_non_typing_key_ms: Option<u64>,
    /// 普通键入键按下次数的累计代号（每个按下的键 +1，含自动重复）。
    pub typing_gen: u64,
    /// 上一次观察到文本变化时的 `typing_gen`。
    pub baseline_gen: u64,
    /// 粘贴手势后保持活跃轮询的截止时刻（采集节奏用；能否计数由 `paste_guard_gen` 决定）。
    pub paste_until_ms: u64,
    /// 粘贴手势发生时的普通键入代号。守卫窗口之后才落地的粘贴（慢应用、剪贴板历史）
    /// 若没有新的普通键入键，仍然不计。
    pub paste_guard_gen: u64,
    /// 最近一次鼠标按键发生时的普通键入代号。右键菜单/拖放粘贴、点候选词都在按键
    /// 之后发生，不会让代号增长；只有之后再按普通键入键，才允许计数。
    pub pointer_guard_gen: u64,
    /// 最近一次剪贴板序号变化的时刻。只有在该时刻之后又按过普通键入键，文本变化
    /// 才可能算键盘输入；复制后马上正常打字不会被整段误伤。
    pub last_clipboard_change_ms: Option<u64>,
}

impl KeySignals {
    /// 是否满足「这次文本变化来自键盘输入」的按键侧条件。
    pub fn is_typed(&self) -> bool {
        if self.typing_gen <= self.baseline_gen {
            return false;
        }
        let Some(last) = self.last_typing_key_ms else {
            return false;
        };
        if self.now_ms < last || self.now_ms - last > TYPING_FRESH_MS {
            return false;
        }
        if self.typing_gen <= self.paste_guard_gen || self.typing_gen <= self.pointer_guard_gen {
            return false;
        }
        if self
            .last_clipboard_change_ms
            .is_some_and(|changed| last <= changed)
        {
            return false;
        }
        true
    }

    /// 以 `baseline_gen` 为分界，判断当前是否仍算打字刚发生。
    pub fn with_baseline(mut self, baseline_gen: u64) -> Self {
        self.baseline_gen = baseline_gen;
        self
    }

    /// 最近一次按下的非修饰键是不是普通键入键（提交键）—— 也就是最后一次普通键入
    /// 之后没有按过 Delete / 剪切 / 撤销这类非键入键。
    fn last_key_was_typing(&self) -> bool {
        match (self.last_typing_key_ms, self.last_non_typing_key_ms) {
            // 同一毫秒内先键入后删除时按「不是提交键」处理：宁可少一次豁免，
            // 也不把删除键当成交互凭据。
            (Some(typed), Some(non_typed)) => typed > non_typed,
            (Some(_), None) => true,
            _ => false,
        }
    }
}

/// 一次文本变化最终计入的汉字数；`None` = 不计入（但不是错误）。
///
/// 参数 `same_paragraph`：
///   * `Some(true)`：UIA 端点确认仍是同一段；还要求旧文字基本保留，或旧文字不超过
///     [`MAX_LOCAL_REPLACED_CHARS`] 的局部重打，才做按键侧判定后计数；
///   * `Some(false)`：已换段（光标跳走、回车换段等）→ 不计；
///   * `None`：端点比较不可用 → 用文本前后缀的覆盖比例做保守启发式。
///
/// 另外单次新增汉字超过 [`MAX_TYPED_HAN_PER_CHANGE`] 一律不计（防虚拟化切片滑动/批量插入）。
pub fn typed_han_in_change(
    old: &str,
    new: &str,
    same_paragraph: Option<bool>,
    signals: &KeySignals,
) -> Option<usize> {
    if old == new {
        return None;
    }
    let diff = diff_text(old, new);
    if diff.inserted.is_empty() {
        return None;
    }
    let inserted_han = count_han(diff.inserted);
    if inserted_han == 0 {
        return None;
    }
    if inserted_han > MAX_TYPED_HAN_PER_CHANGE {
        return None;
    }
    if !signals.is_typed() {
        return None;
    }
    // 端点说「同段」不再是无条件通行证：超长单行的虚拟化控件每次只暴露窗口内的一段，
    // 滚动/重绘换窗口时旧 range 会跟着更新，CompareEndpoints 仍返回起点相同；只有旧文字
    // 基本保留（正常追加/局部编辑），或只是选中一小段重打，才可能是真的键盘输入。
    let preserved = fallback_plausible_same_paragraph(old, &diff);
    let local_replace =
        same_paragraph == Some(true) && diff.removed_chars <= MAX_LOCAL_REPLACED_CHARS;
    let plausible = match same_paragraph {
        Some(false) => false,
        Some(true) => preserved || local_replace,
        None => preserved,
    };
    if plausible {
        Some(inserted_han)
    } else {
        None
    }
}

/// UIA 端点比较不可用时的保守回落：
///   * 旧文本为空（新段落里第一次写）→ 接受；
///   * 旧文本一半以上字符被保留（普通插入/句尾追加）→ 接受；
///   * 被替换掉的旧字符全是非汉字且很短（输入法 preedit、被选中的拉丁文本）→ 接受；
///   * 其余（像是换了段落）→ 拒绝。
fn fallback_plausible_same_paragraph(old: &str, diff: &TextDiff<'_>) -> bool {
    if old.is_empty() {
        return true;
    }
    if diff.kept_chars * 2 >= diff.kept_chars + diff.removed_chars {
        return true;
    }
    count_han(diff.removed) == 0 && diff.removed_chars <= MAX_PREEDIT_CHARS
}

/// 同一段落文本流水的逐拍判定器（纯状态机，不碰 UIA/时钟/IO，便于单测）。
///
/// 调用方每一拍把「当前段落文本或 None（不适用）」和按键信号送进来；返回这一拍
/// 应该计入的汉字数。`baseline_gen` 的推进规则是这里的核心：
///   * 只在**真的看到文本变化**（或重置/换段/首次建立基线）时，才把基线推进到这次
///     文本快照采样时的键入代号；
///   * 文本没变的轮次绝不推进基线 —— 否则「先按键、UIA 下一拍才吐出文字」的那次
///     上屏会因 `typing_gen == baseline_gen` 被误判成非键盘输入。
///   * 例外：一段短的、非汉字的 preedit 被清空（例如 `ni` → `""`）时也不推进。
///     输入法提交时常先撤掉 preedit、下一拍才把汉字写进控件；这一拍没有插入任何字，
///     若把已经按下的提交键记进基线，下一拍到达的汉字就会因没有新键而被漏计。
#[derive(Debug, Default, Clone)]
pub struct ParagraphTracker {
    prev_text: Option<String>,
    baseline_gen: u64,
    tracking: bool,
}

impl ParagraphTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 丢掉上一段文本与基线（切控件、暂停、恢复、UIA 报错时调用）。
    pub fn reset(&mut self, signals: &KeySignals) {
        self.prev_text = None;
        self.baseline_gen = signals.typing_gen;
        self.tracking = false;
    }

    /// 现在有没有一段正在跟踪的文本。
    pub fn is_tracking(&self) -> bool {
        self.tracking
    }

    /// 上一次观察到的段落文本（诊断/测试用）。
    pub fn prev_text(&self) -> Option<&str> {
        self.prev_text.as_deref()
    }

    /// 观察当前拍。`seeing_text = None` 表示这一拍拿不到可用文本。
    pub fn observe(
        &mut self,
        seeing_text: Option<&str>,
        same_paragraph: Option<bool>,
        signals: &KeySignals,
    ) -> Option<usize> {
        self.observe_at(seeing_text, same_paragraph, signals, signals.typing_gen)
    }

    /// 同 [`Self::observe`]，但 `sampled_gen` 是**开始读这段文本之前**采到的普通键入
    /// 代号。真正看到文本变化时基线推进到它，而不是读到文本之后的代号：UIA 调用期间
    /// 新按下的键留给下一拍，不能因为一次慢读被当成已经消费过。
    pub fn observe_at(
        &mut self,
        seeing_text: Option<&str>,
        same_paragraph: Option<bool>,
        signals: &KeySignals,
        sampled_gen: u64,
    ) -> Option<usize> {
        let Some(new_text) = seeing_text else {
            self.reset(signals);
            return None;
        };
        if !self.tracking {
            self.prev_text = Some(new_text.to_owned());
            self.baseline_gen = sampled_gen;
            self.tracking = true;
            return None;
        }
        // 端点比较明确说换段了（或控件刚被重置）→ 以新段落重建基线，不计数。
        if same_paragraph == Some(false) {
            self.prev_text = Some(new_text.to_owned());
            self.baseline_gen = sampled_gen;
            return None;
        }
        let old_text = self.prev_text.as_deref().unwrap_or("");
        if old_text == new_text {
            // 文本没动：不推进基线（见类型注释）。
            return None;
        }
        let counted = typed_han_in_change(
            old_text,
            new_text,
            same_paragraph,
            &signals.with_baseline(self.baseline_gen),
        );
        // 清 preedit 不算一次「这批键已经兑现成文字」的文本变化：提交键产生的汉字
        // 可能晚一拍才到。只对这一种形态留下未消费的键；删除汉字等其它变化照旧推进
        // 基线，否则之后到来的语音/粘贴插入会拿旧键当自己的凭据。
        // 「提交键」不只是「不是退格」：Delete / Ctrl+X / Ctrl+Backspace 这些非键入键
        // 删掉短的非汉字文本，与输入法撤 preedit 的文本形状完全一样，也必须消费基线。
        let preedit_cleared = counted.is_none()
            && {
                let diff = diff_text(old_text, new_text);
                diff.inserted.is_empty()
                    && !diff.removed.is_empty()
                    && count_han(diff.removed) == 0
                    && diff.removed_chars <= MAX_PREEDIT_CHARS
            }
            && !signals.last_typing_was_backspace
            && signals.last_key_was_typing();
        self.prev_text = Some(new_text.to_owned());
        if !preedit_cleared {
            self.baseline_gen = sampled_gen;
        }
        counted
    }
}
