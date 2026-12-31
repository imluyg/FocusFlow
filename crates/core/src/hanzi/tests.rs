//! 汉字统计模块的纯逻辑与存储/页面用例（不依赖真实 UIA/按键钩子）。

use super::diff::diff_text;
use super::gate::{typed_han_in_change, KeySignals, ParagraphTracker, TYPING_FRESH_MS};
use super::han::{count_han, is_han};
use super::input::{
    classify_press, modifiers_from_down, note_press, snapshot, PressEffect, MOD_ALT, MOD_CTRL,
    MOD_SHIFT, MOD_WIN, PASTE_GUARD_MS,
};
use rdev::Key;

// ---------- 1. 汉字判定与计数 ----------

#[test]
fn counts_only_han_script_characters() {
    assert_eq!(count_han("你好，world 123！こんにちはカナ"), 2);
    assert_eq!(count_han("，。！？；：“”‘’（）【】《》、…—·"), 0);
    assert_eq!(count_han("ABCabc012３４５"), 0);
    assert_eq!(count_han(""), 0);
    // 扩展 A、汉字迭代记号 々（Unicode Script=Han）、表意数字零 〇
    assert_eq!(count_han("㐀々〇"), 3);
}

#[test]
fn counts_astral_han_as_one_code_point_each() {
    let rare = "\u{20000}\u{2A6DF}\u{2B740}\u{30000}\u{33479}";
    assert_eq!(rare.encode_utf16().count(), 10, "夹具本身应是 5 个代理对");
    assert_eq!(count_han(rare), 5);
    assert_eq!(count_han(&format!("前{rare}后")), 7);
}

#[test]
fn han_boundaries_follow_unicode_scripts() {
    for c in [
        '\u{2E80}',
        '\u{2F00}',
        '\u{3005}',
        '\u{3007}',
        '\u{3400}',
        '\u{4DBF}',
        '\u{4E00}',
        '\u{9FFF}',
        '\u{F900}',
        '\u{FA6D}',
        '\u{FA70}',
        '\u{16FF0}',
        '\u{20000}',
        '\u{2A6DF}',
        '\u{2EBF0}',
        '\u{30000}',
        '\u{33479}',
    ] {
        assert!(is_han(c), "应算汉字：U+{:X}", c as u32);
    }
    for c in [
        '\u{2E9A}',
        '\u{4DC0}',
        '\u{3042}',
        '\u{30AB}',
        '\u{AC00}',
        '\u{2F7FF}',
        '\u{3347A}',
        '\u{1F004}',
        '\u{FFFD}',
    ] {
        assert!(!is_han(c), "不应算汉字：U+{:X}", c as u32);
    }
}

// ---------- 2. 文本差分 ----------

#[test]
fn diff_extracts_plain_append_and_insertion() {
    let d = diff_text("今天", "今天真好");
    assert_eq!(d.inserted, "真好");
    assert_eq!(d.removed, "");
    assert_eq!(d.kept_chars, 2);
    assert_eq!(d.removed_chars, 0);
    assert_eq!(d.kept_ratio(), 1.0);

    let d = diff_text("今天真好", "今天天气真好");
    assert_eq!(d.inserted, "天气");
    assert_eq!(d.removed, "");
    assert_eq!(d.kept_chars, 4);
    assert_eq!(d.removed_chars, 0);
}

#[test]
fn diff_handles_preedit_replacement_and_deletion() {
    let d = diff_text("ni'ha'o", "泥蛤哦");
    assert_eq!(d.inserted, "泥蛤哦");
    assert_eq!(d.removed, "ni'ha'o");
    assert_eq!(d.removed_chars, 7);
    assert_eq!(d.kept_chars, 0);

    let d = diff_text("abcdef", "abXYef");
    assert_eq!(d.inserted, "XY");
    assert_eq!(d.removed, "cd");

    let d = diff_text("今天真好", "今天");
    assert_eq!(d.inserted, "");
    assert_eq!(d.removed, "真好");
    assert_eq!(d.kept_chars, 2);
    assert_eq!(d.removed_chars, 2);

    let d = diff_text("同", "同");
    assert_eq!(d.inserted, "");
    assert_eq!(d.removed, "");
    assert_eq!(d.kept_chars, 1);
}

#[test]
fn diff_never_slices_inside_a_han_character() {
    let d = diff_text("a\u{20000}b", "a\u{20000}c");
    assert_eq!(d.inserted, "c");
    assert_eq!(d.removed, "b");
    assert_eq!(d.kept_chars, 2);
    assert_eq!(d.inserted, "c");

    let d = diff_text("你", "你好");
    assert_eq!(d.inserted, "好");
    assert_eq!(d.removed, "");
    assert_eq!(d.removed_chars, 0);
}

// ---------- 3. 键入/粘贴/语音判定 ----------

fn fresh_signals() -> KeySignals {
    KeySignals {
        now_ms: 10_000,
        last_typing_key_ms: Some(9_900),
        last_typing_was_backspace: false,
        last_non_typing_key_ms: None,
        typing_gen: 6,
        baseline_gen: 5,
        paste_until_ms: 0,
        paste_guard_gen: 0,
        pointer_guard_gen: 0,
        last_clipboard_change_ms: None,
    }
}

#[test]
fn typed_change_counts_only_inserted_han_with_fresh_key_activity() {
    let sig = fresh_signals();
    // 双拼/拼音 preedit 被整段替换成上屏汉字：同段、键刚按、无粘贴 → 计 3。
    assert_eq!(
        typed_han_in_change("ni'ha'o", "泥蛤哦", Some(true), &sig),
        Some(3)
    );
    // 汉字与英文数字混合：只数汉字。
    assert_eq!(
        typed_han_in_change("", "你好abc123世界", Some(true), &sig),
        Some(4)
    );
    // 标点、空格、字母不是汉字。
    assert_eq!(
        typed_han_in_change("", "hello, world!", Some(true), &sig),
        None
    );
    assert_eq!(
        typed_han_in_change("你好", "你好。", Some(true), &sig),
        None
    );
    // 只删不加：不计。
    assert_eq!(typed_han_in_change("你好", "你", Some(true), &sig), None);
}

#[test]
fn paste_and_voice_do_not_pass_the_gate() {
    let base = fresh_signals();

    // 粘贴手势发生在代号 6：粘贴前那次键入的证据不能用，无论窗口内还是窗口后到达。
    let mut guarded = KeySignals {
        paste_until_ms: base.now_ms + 1,
        paste_guard_gen: base.typing_gen,
        ..base
    };
    assert_eq!(
        typed_han_in_change("", "粘贴来的汉字", Some(true), &guarded),
        None
    );
    guarded.paste_until_ms = base.now_ms - 1;
    assert_eq!(
        typed_han_in_change("", "粘贴来的汉字", Some(true), &guarded),
        None
    );
    // 粘贴后马上重新用键盘打字：新键入键（代号 7）超过手势门闩，即使宣称的守卫
    // 时间窗口还没走完，也计这一笔新输入。
    let retyped = KeySignals {
        last_typing_key_ms: Some(base.now_ms),
        typing_gen: 7,
        ..guarded
    };
    assert_eq!(
        typed_han_in_change("", "粘贴来的汉字", Some(true), &retyped),
        Some(6)
    );

    // 剪贴板在上次普通按键之后刚变过：没有新键入键就不能把随之出现的字算上。
    let mut clip = base;
    clip.last_clipboard_change_ms = Some(9_900);
    assert_eq!(
        typed_han_in_change("", "剪贴板历史里的字", Some(true), &clip),
        None
    );
    // 复制之后又按了新的普通键入键：正常打字照计，不被整秒剪贴板窗口误伤。
    let after_copy_then_type = KeySignals {
        now_ms: 10_000,
        last_typing_key_ms: Some(9_950),
        typing_gen: 7,
        last_clipboard_change_ms: Some(9_900),
        ..base
    };
    assert_eq!(
        typed_han_in_change("", "复制后新打的字", Some(true), &after_copy_then_type),
        Some(7)
    );
}

#[test]
fn pointer_and_late_paste_barriers_need_a_new_typing_key() {
    let base = fresh_signals();

    // 已打完字后鼠标点候选词/右键粘贴：键盘代号没有增长，门闩挡住。
    let clicked = KeySignals {
        pointer_guard_gen: base.typing_gen,
        ..base
    };
    assert_eq!(
        typed_han_in_change("", "点选的候选词", Some(true), &clicked),
        None
    );
    // 鼠标之后重新用键盘输入：新键入键超过门闩，正常计数。
    let typed_after_click = KeySignals {
        now_ms: 10_050,
        last_typing_key_ms: Some(10_020),
        typing_gen: 7,
        pointer_guard_gen: 6,
        ..base
    };
    assert_eq!(
        typed_han_in_change("", "鼠标后打的字", Some(true), &typed_after_click),
        Some(6)
    );

    // 粘贴手势超过 600 ms 后粘贴内容才到（慢应用 / 剪贴板历史）：代号门闩仍挡住；
    // 只有之后新的普通键入键才放行。
    let late_paste = KeySignals {
        now_ms: 10_800,
        last_typing_key_ms: Some(9_950),
        paste_until_ms: 0,
        paste_guard_gen: 6,
        ..base
    };
    assert_eq!(
        typed_han_in_change("", "慢粘贴的汉字", Some(true), &late_paste),
        None
    );
    let next_typing = KeySignals {
        typing_gen: 7,
        last_typing_key_ms: Some(10_790),
        ..late_paste
    };
    assert_eq!(
        typed_han_in_change("", "慢粘贴之后的字", Some(true), &next_typing),
        Some(7)
    );
}

#[test]
fn voice_has_no_new_typing_generation_even_if_last_key_is_fresh() {
    // 刚提交过一屏（基线已推到 6）；随后语音输入长句，普通键入代号还是 6。
    let sig = KeySignals {
        now_ms: 10_000,
        last_typing_key_ms: Some(9_990),
        last_typing_was_backspace: false,
        last_non_typing_key_ms: None,
        typing_gen: 6,
        baseline_gen: 6,
        paste_until_ms: 0,
        paste_guard_gen: 0,
        pointer_guard_gen: 0,
        last_clipboard_change_ms: None,
    };
    assert_eq!(
        typed_han_in_change(
            "已提交的文字",
            "已提交的文字这是语音输入的一整句话",
            Some(true),
            &sig
        ),
        None
    );
    // 即使把基线放回旧值，计时超过新鲜窗口也不认。
    let stale = KeySignals {
        now_ms: 10_000,
        last_typing_key_ms: Some(10_000 - TYPING_FRESH_MS - 1),
        last_typing_was_backspace: false,
        last_non_typing_key_ms: None,
        typing_gen: 9,
        baseline_gen: 5,
        paste_until_ms: 0,
        paste_guard_gen: 0,
        pointer_guard_gen: 0,
        last_clipboard_change_ms: None,
    };
    assert_eq!(
        typed_han_in_change("", "语音输入", Some(true), &stale),
        None
    );
    // 恰好卡在窗口边界仍认（避免把正常延迟的提交误杀）。
    let edge = KeySignals {
        last_typing_key_ms: Some(10_000 - TYPING_FRESH_MS),
        ..stale
    };
    assert_eq!(
        typed_han_in_change("", "语音输入", Some(true), &edge),
        Some(4)
    );
    // 没有过普通键入键同样不认。
    let none = KeySignals {
        last_typing_key_ms: None,
        typing_gen: 9,
        baseline_gen: 5,
        ..stale
    };
    assert_eq!(typed_han_in_change("", "语音输入", Some(true), &none), None);
}

#[test]
fn paragraph_switch_never_counts_pre_existing_text() {
    let sig = fresh_signals();
    let old = "这是另一个段落里的旧文字，和现在要打的内容完全无关。";
    let new = "新段落里预先存在的一整句汉字内容";
    assert_eq!(typed_han_in_change(old, new, Some(false), &sig), None);
    // 端点比较不可用时的启发式回落也要拒绝（旧段落含汉字且几乎没被保留）。
    assert_eq!(typed_han_in_change(old, new, None, &sig), None);
}

#[test]
fn fallback_heuristic_accepts_real_edits_in_same_paragraph() {
    let sig = fresh_signals();
    // 长段落句尾插入：保留比例高 → 接受。
    let old = "很长的一段已经存在的文字，用来确认在同一段落里追加汉字不会被当成换了段落。";
    let new = format!("{old}新增");
    assert_eq!(typed_han_in_change(old, &new, None, &sig), Some(2));
    // 整段只有 preedit（短、非汉字）被替换成上屏汉字 → 接受。
    assert_eq!(
        typed_han_in_change("ni'ha'o", "泥蛤哦", None, &sig),
        Some(3)
    );
    // 空段落里第一次写 → 接受。
    assert_eq!(typed_han_in_change("", "开场白", None, &sig), Some(3));
    // 整段旧汉字被选中后换成新汉字：旧汉字没保留 → 保守不计（宁可少计也不误计）。
    assert_eq!(typed_han_in_change("旧句子", "全新内容", None, &sig), None);
}

#[test]
fn virtualized_paragraph_slice_swap_is_not_counted_and_resyncs() {
    // 真实观测到的 Obsidian 超长单行：UIA 一次只暴露视口附近的一段（约 1.1 万字），
    // 滚动/重绘换窗口后旧 range 自动变成新窗口，CompareEndpoints 仍说「同段」。
    // 旧文字被大面积换掉、又远超局部重打上限 → 必须拒绝，并把基线推进到新窗口。
    let mut t = ParagraphTracker::new();
    let old = "旧窗口里已经存在的很长一段文字".repeat(20);
    let new = "另一个窗口里本来就有的字".repeat(10);
    assert!(old.chars().count() > super::gate::MAX_LOCAL_REPLACED_CHARS);
    assert!(
        typed_han_in_change(&old, &new, Some(true), &fresh_signals()).is_none(),
        "整段旧字被换成另一个窗口的内容，即使端点说同段也不能算新打的字"
    );
    assert!(t
        .observe(Some(&old), Some(true), &sig(1_000, 5, Some(950)))
        .is_none());
    // 换窗口这一拍恰好有刚按下的普通键（真实场景：用户边打字边触发重绘/滚动）。
    assert!(t
        .observe(Some(&new), Some(true), &sig(1_100, 6, Some(1_050)))
        .is_none());
    // 新窗口已立为基线：随后真正追加的两个汉字照常计入，不会把旧窗口补算一次。
    let typed = sig(1_200, 7, Some(1_150));
    assert_eq!(
        t.observe(Some(&format!("{new}新增")), Some(true), &typed),
        Some(2)
    );
}

#[test]
fn bulk_slice_extension_is_rejected_while_local_edits_still_count() {
    let sig = fresh_signals();
    let old = "旧窗口已有内容".repeat(40);
    // 老窗口原样保留为前缀、后面一次多出 520 个已存在的汉字（超过单拍上限）。
    let tail = "预存后文".repeat(130);
    let new = format!("{old}{tail}");
    assert!(tail.chars().count() > super::gate::MAX_TYPED_HAN_PER_CHANGE);
    assert_eq!(typed_han_in_change(&old, &new, Some(true), &sig), None);

    // 选中一小段旧文字改成新内容仍是键盘输入，照常只数新增的汉字。
    let short_old = "这是一小段会被选中的旧文字".repeat(3);
    assert!(short_old.chars().count() <= super::gate::MAX_LOCAL_REPLACED_CHARS);
    assert_eq!(
        typed_han_in_change(&short_old, "全新内容", Some(true), &sig),
        Some(4)
    );
}

// ---------- 4. 逐拍状态机 ----------

fn sig(now_ms: u64, typing_gen: u64, last_typing_key_ms: Option<u64>) -> KeySignals {
    KeySignals {
        now_ms,
        last_typing_key_ms,
        last_typing_was_backspace: false,
        last_non_typing_key_ms: None,
        typing_gen,
        baseline_gen: 0,
        paste_until_ms: 0,
        paste_guard_gen: 0,
        pointer_guard_gen: 0,
        last_clipboard_change_ms: None,
    }
}

#[test]
fn tracker_counts_commit_once_and_never_duplicates_on_unchanged_polls() {
    let mut t = ParagraphTracker::new();
    assert_eq!(t.observe(Some(""), Some(true), &sig(1_000, 0, None)), None);
    assert!(t.is_tracking());

    // 五码 preedit 出现（尚无汉字）：不算，但文本变了要推进基线。
    let preedit = sig(2_000, 5, Some(1_950));
    assert_eq!(t.observe(Some("ni'ha'o"), Some(true), &preedit), None);
    assert_eq!(t.prev_text(), Some("ni'ha'o"));

    // 空格提交：文字变成 3 个汉字，普通键入代号 +1。
    let commit = sig(2_200, 6, Some(2_150));
    assert_eq!(t.observe(Some("泥蛤哦"), Some(true), &commit), Some(3));
    // 同一段文字再观察多少拍都不重复计。
    assert_eq!(
        t.observe(Some("泥蛤哦"), Some(true), &sig(2_300, 6, Some(2_150))),
        None
    );
    assert_eq!(
        t.observe(Some("泥蛤哦"), Some(true), &sig(2_400, 6, Some(2_150))),
        None
    );
}

#[test]
fn tracker_counts_multi_han_in_one_poll_without_intermediate_preedit_snapshot() {
    let mut t = ParagraphTracker::new();
    assert_eq!(t.observe(Some(""), Some(true), &sig(1_000, 0, None)), None);
    // 两拍之间连打带选词，UIA 第一次吐出就是整段汉字：仍按新增汉字数计入。
    assert_eq!(
        t.observe(
            Some("今天天气真好"),
            Some(true),
            &sig(3_000, 12, Some(2_950))
        ),
        Some(6)
    );
}

#[test]
fn tracker_keeps_baseline_across_unchanged_polls_for_late_uia_text() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    // 用户按下新键（代号 6），但 UIA 这一拍还没吐出文字。
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_500, 6, Some(1_480))),
        None
    );
    // 下一拍文字才到：即使没有更多按键，也认这次「上屏」是刚才那个键打出来的。
    assert_eq!(
        t.observe(Some("你好吗"), Some(true), &sig(1_700, 6, Some(1_480))),
        Some(1)
    );
}

#[test]
fn key_pressed_during_a_slow_uia_read_is_left_for_the_next_poll() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    // 1. UIA 开始读之前代号是 6（用户刚打完「吗」并上屏）；
    // 2. UIA 调用返回之前用户又按了一键，代号到 7，但文字还没吐出来；
    // 3. 这一拍读到的是代号 6 对应的「你好吗」。
    // 基线只能推进到读取前的 6，不能把代号 7 那一键也消费掉。
    let read_finished = sig(1_300, 7, Some(1_280));
    assert_eq!(
        t.observe_at(Some("你好吗"), Some(true), &read_finished, 6),
        Some(1)
    );
    // 代号 7 的那次上屏随后到达：即使不再有新键，也能凭它 > 基线 6 计入。
    assert_eq!(
        t.observe_at(Some("你好吗啊"), Some(true), &sig(1_500, 7, Some(1_280)), 7),
        Some(1)
    );
    // 同一段文本继续轮询不重复计入。
    assert_eq!(
        t.observe_at(Some("你好吗啊"), Some(true), &sig(1_600, 7, Some(1_280)), 7),
        None
    );
}

/// 输入法提交时可能先撤掉 preedit、下一拍才吐出汉字。清空 preedit 那一拍没有插入字，
/// 不能把已经按下的提交键（空格等）记进基线，否则下一拍的汉字会因没有新键而漏计。
#[test]
fn preedit_clearing_does_not_consume_the_commit_key() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("ni"), Some(true), &sig(1_000, 1, Some(980))),
        None
    );
    assert_eq!(
        t.observe_at(Some(""), Some(true), &sig(1_100, 2, Some(1_080)), 2),
        None,
        "撤掉 preedit 这一拍本身没有汉字可计"
    );
    assert_eq!(
        t.observe_at(Some("你"), Some(true), &sig(1_200, 2, Some(1_080)), 2),
        Some(1),
        "提交键不能被 preedit 清空那一拍提前消费掉"
    );

    // 控件里已有文字、preedit 跟在后面时也一样：只撤掉后缀 preedit，下一拍追加汉字。
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("今天ni"), Some(true), &sig(1_000, 3, Some(980))),
        None
    );
    assert_eq!(
        t.observe_at(Some("今天"), Some(true), &sig(1_100, 4, Some(1_080)), 4),
        None
    );
    assert_eq!(
        t.observe_at(Some("今天你"), Some(true), &sig(1_200, 4, Some(1_080)), 4),
        Some(1),
        "只有 preedit 被清掉，已有文字不算变化"
    );
}

/// 删除汉字不是 preedit 清空：退格键要照旧消费掉，否则随后同代号的语音插入会
/// 拿这个旧键当键盘输入的凭据。
#[test]
fn han_deletion_still_consumes_the_key_so_voice_is_not_counted() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    assert_eq!(
        t.observe(Some("你"), Some(true), &sig(1_300, 6, Some(1_280))),
        None
    );
    assert_eq!(
        t.observe(Some("你吗"), Some(true), &sig(1_400, 6, Some(1_280))),
        None,
        "删除汉字后没有新按键，语音插入不能被算成键盘输入"
    );
}

/// 退格删掉普通非汉字文本（不是输入法 preedit 交接）：退格键必须照旧消费掉。
/// 旧实现只按「删的是非汉字、够短」就豁免基线推进，随后 1.5 秒内没有新按键的
/// 语音/粘贴插入会拿这次退格当键盘输入的凭据而被误计。
#[test]
fn deleting_plain_text_with_backspace_then_voice_is_not_counted() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("hello"), Some(true), &sig(1_000, 1, Some(990))),
        None
    );
    let mut backspace = sig(1_010, 2, Some(1_005));
    backspace.last_typing_was_backspace = true;
    assert_eq!(
        t.observe_at(Some(""), Some(true), &backspace, 2),
        None,
        "退格删空普通文本这一拍本身没有汉字可计"
    );
    let voice = sig(1_100, 2, Some(1_005));
    assert_eq!(
        t.observe_at(Some("你好"), Some(true), &voice, 2),
        None,
        "退格之后的语音插入不许被算成键盘输入"
    );

    // 反向腿：同形状的提交键（不是退格）仍保留 preedit 交接豁免。
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("ni"), Some(true), &sig(1_000, 1, Some(990))),
        None
    );
    let commit = sig(1_100, 2, Some(1_080));
    assert_eq!(t.observe_at(Some(""), Some(true), &commit, 2), None);
    assert_eq!(
        t.observe_at(Some("你"), Some(true), &sig(1_200, 2, Some(1_080)), 2),
        Some(1),
        "提交键产生的汉字晚一拍到达仍要计入"
    );
}

/// Delete / Ctrl+X 这类非键入的删除键删掉短的非汉字文本：文本形状与输入法撤掉
/// preedit 一模一样，但它们不是提交键，不能留下未消费的旧基线。只认退格那个布尔
/// 标志时，随后 1.5 秒内没有新按键的语音/粘贴插入会拿上一次普通键入当凭据被误计。
#[test]
fn deleting_plain_text_with_delete_or_cut_then_voice_is_not_counted() {
    for (case, editing_ms) in [("Delete", 1_050u64), ("Ctrl+X 剪切", 1_060)] {
        let mut t = ParagraphTracker::new();
        // 常见的「键入代号领先基线」：UIA 读开始时的水位是 1，读到的文本里已经含
        // 最后一键（代号 2 是在读取期间落下的）。
        let captured = sig(1_000, 2, Some(990));
        assert_eq!(
            t.observe_at(Some("hello"), Some(true), &captured, 1),
            None,
            "{case}: 先建立带落后基线的段落"
        );
        let mut deleting = sig(editing_ms, 2, Some(990));
        deleting.last_non_typing_key_ms = Some(editing_ms - 10);
        assert_eq!(
            t.observe_at(Some("hell"), Some(true), &deleting, 2),
            None,
            "{case}: 删除本身没有汉字可计"
        );
        let voice = sig(editing_ms + 100, 2, Some(990));
        assert_eq!(
            t.observe_at(Some("hell你好"), Some(true), &voice, 2),
            None,
            "{case}: 删除键不是提交键，旧键入不能给随后的语音插入当凭据"
        );
    }
}

/// 反向腿：非键入键（方向键等）发生在提交键**之前**时，清 preedit 的豁免照旧有效，
/// 不能因为这一节里按过别的键就把输入法的正常交接误杀。
#[test]
fn preedit_clear_still_keeps_the_commit_key_when_an_older_non_typing_key_exists() {
    let mut t = ParagraphTracker::new();
    let mut before = sig(1_000, 1, Some(980));
    before.last_non_typing_key_ms = Some(900);
    assert_eq!(t.observe_at(Some("ni"), Some(true), &before, 1), None);
    let mut commit = sig(1_100, 2, Some(1_080));
    commit.last_non_typing_key_ms = Some(900);
    assert_eq!(t.observe_at(Some(""), Some(true), &commit, 2), None);
    let han = sig(1_200, 2, Some(1_080));
    assert_eq!(
        t.observe_at(Some("你"), Some(true), &han, 2),
        Some(1),
        "提交键晚一拍吐出的汉字仍要计入"
    );
}

#[test]
fn tracker_ignores_voice_insert_after_commit_and_counts_after_new_typing() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    let commit = sig(2_000, 6, Some(1_980));
    assert_eq!(t.observe(Some("你好世界"), Some(true), &commit), Some(2));

    // 语音输入一大段：没有新的普通键入键（代号仍是 6，基线已被提交推进到 6）。
    let voice = sig(2_600, 6, Some(1_980));
    assert_eq!(
        t.observe(Some("你好世界这是语音输入的一整句话"), Some(true), &voice),
        None
    );
    // 之后用户重新敲键盘（代号 10 进入基线之后）才恢复计数。
    let new_typing = sig(3_000, 10, Some(2_950));
    assert_eq!(
        t.observe(
            Some("你好世界这是语音输入的一整句话又打了两个字"),
            Some(true),
            &new_typing
        ),
        Some(6)
    );
}

#[test]
fn tracker_deletion_is_not_counted_but_retyping_is() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    // 退格删掉一个字：不计，但基线推进。
    assert_eq!(
        t.observe(Some("你"), Some(true), &sig(1_300, 6, Some(1_280))),
        None
    );
    // 重新打回来：上屏口径下再次计入。
    assert_eq!(
        t.observe(Some("你好"), Some(true), &sig(2_000, 9, Some(1_980))),
        Some(1)
    );
}

#[test]
fn tracker_resets_on_paragraph_switch_and_uia_loss() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("第一段"), Some(true), &sig(1_000, 0, None)),
        None
    );
    // 光标跳到另一段已有文字：端点明确说换段，不把那段旧字算进来。
    let jumped = sig(2_000, 1, Some(1_980));
    assert_eq!(
        t.observe(Some("另一段已有汉字"), Some(false), &jumped),
        None
    );
    // 新段落已立基线；随后真正输入的 1 个汉字计入。
    let typed = sig(3_000, 3, Some(2_980));
    assert_eq!(
        t.observe(Some("另一段已有汉字新"), Some(true), &typed),
        Some(1)
    );

    // UIA 这一拍拿不到文本（读失败/无焦点/密码框）：丢基线，回来后第一拍只立基线。
    assert_eq!(t.observe(None, None, &sig(4_000, 4, None)), None);
    assert!(!t.is_tracking());
    let back = sig(5_000, 9, Some(4_980));
    assert_eq!(t.observe(Some("回来后的第一段"), Some(true), &back), None);
    assert_eq!(
        t.observe(
            Some("回来后的第一段又加字"),
            Some(true),
            &sig(5_400, 11, Some(5_380))
        ),
        Some(3)
    );
}

#[test]
fn tracker_reset_needs_keys_after_resume_time() {
    let mut t = ParagraphTracker::new();
    assert_eq!(
        t.observe(Some("暂停前"), Some(true), &sig(1_000, 5, Some(950))),
        None
    );
    // 暂停期间用户按了键（代号到 10），但恢复时 tracker.reset 把基线立到 10。
    t.reset(&sig(3_000, 10, Some(2_980)));
    // 恢复后同代号到达的文字（命令：不认——它可能是暂停期间打出来的）。
    assert_eq!(
        t.observe(
            Some("暂停前恢复后"),
            Some(true),
            &sig(3_200, 10, Some(2_980))
        ),
        None
    );
    // 新按键（代号 11）之后的上屏才认。
    assert_eq!(
        t.observe(
            Some("暂停前恢复后新字"),
            Some(true),
            &sig(3_500, 11, Some(3_480))
        ),
        Some(2)
    );
}

// ---------- 5. 全局按键信号纯判定 ----------

#[test]
fn typing_keys_cover_shuangpin_full_pinyin_and_candidate_keys() {
    for key in [
        Key::KeyN,
        Key::KeyI,
        Key::KeyH,
        Key::KeyA,
        Key::KeyZ,
        Key::Num1,
        Key::Num9,
        Key::Space,
        Key::Return,
        Key::Backspace,
        Key::SemiColon,
        Key::Comma,
        Key::Quote,
        Key::LeftBracket,
        Key::Minus,
        Key::Slash,
        Key::Kp0,
        Key::Kp9,
        Key::KpReturn,
    ] {
        assert_eq!(
            classify_press(&key, 0, 1_000),
            PressEffect::Typing,
            "{key:?}"
        );
        // Shift 只切换大写/上档符号，仍是往编辑框里打字。
        assert_eq!(
            classify_press(&key, MOD_SHIFT, 1_000),
            PressEffect::Typing,
            "{key:?} with Shift"
        );
    }
}

#[test]
fn navigation_and_function_keys_are_not_typing_keys() {
    for key in [
        Key::LeftArrow,
        Key::RightArrow,
        Key::UpArrow,
        Key::DownArrow,
        Key::Tab,
        Key::Delete,
        Key::Escape,
        Key::F1,
        Key::F12,
        Key::CapsLock,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Insert,
        Key::Unknown(7),
    ] {
        assert_eq!(classify_press(&key, 0, 1_000), PressEffect::None, "{key:?}");
    }
}

/// 接线：非键入键按下要把「最近一次非键入键」的时间戳记进信号；修饰键本身不算。
#[test]
fn non_typing_key_presses_are_recorded_for_the_preedit_guard() {
    let before = snapshot(1_000);
    note_press(&Key::Delete);
    let after_delete = snapshot(1_001);
    assert!(
        after_delete.last_non_typing_key_ms.is_some(),
        "Delete 必须在信号里留痕，否则 preedit 清空豁免分不出删除键"
    );
    let after_modifier = {
        let stamp = after_delete.last_non_typing_key_ms;
        note_press(&Key::ControlLeft);
        (stamp, snapshot(1_002).last_non_typing_key_ms)
    };
    assert_eq!(
        after_modifier.0, after_modifier.1,
        "修饰键自己的分支不许改写删除键的时间戳"
    );
    assert_eq!(
        after_delete.typing_gen, before.typing_gen,
        "Delete 不是普通键入键，不能推进键入代号"
    );
}

#[test]
fn modifiers_and_shortcuts_never_count_as_typing() {
    assert_eq!(
        classify_press(&Key::ControlLeft, 0, 1),
        PressEffect::Modifier(MOD_CTRL)
    );
    assert_eq!(
        classify_press(&Key::ControlRight, 0, 1),
        PressEffect::Modifier(MOD_CTRL)
    );
    assert_eq!(
        classify_press(&Key::ShiftLeft, 0, 1),
        PressEffect::Modifier(MOD_SHIFT)
    );
    assert_eq!(
        classify_press(&Key::ShiftRight, 0, 1),
        PressEffect::Modifier(MOD_SHIFT)
    );
    assert_eq!(
        classify_press(&Key::Alt, 0, 1),
        PressEffect::Modifier(MOD_ALT)
    );
    assert_eq!(
        classify_press(&Key::AltGr, 0, 1),
        PressEffect::Modifier(MOD_ALT)
    );
    assert_eq!(
        classify_press(&Key::MetaLeft, 0, 1),
        PressEffect::Modifier(MOD_WIN)
    );
    assert_eq!(
        classify_press(&Key::MetaRight, 0, 1),
        PressEffect::Modifier(MOD_WIN)
    );
    // rdev 漏登记的右 Win（VK 0x5C）也要当修饰键，否则 Win+H 语音热键会被当成普通打字。
    assert_eq!(
        classify_press(&Key::Unknown(92), 0, 1),
        PressEffect::Modifier(MOD_WIN)
    );

    for mods in [
        MOD_CTRL,
        MOD_ALT,
        MOD_WIN,
        MOD_CTRL | MOD_SHIFT,
        MOD_CTRL | MOD_ALT,
    ] {
        assert_eq!(
            classify_press(&Key::KeyN, mods, 1_000),
            PressEffect::None,
            "mods={mods}"
        );
        assert_eq!(
            classify_press(&Key::Space, mods, 1_000),
            PressEffect::None,
            "mods={mods}"
        );
    }
    // Win+H 语音、Win+Space 切输入法都是带 Win 的组合键，不是普通键入。
    assert_eq!(
        classify_press(&Key::KeyH, MOD_WIN, 1_000),
        PressEffect::None
    );
    assert_eq!(
        classify_press(&Key::Space, MOD_WIN, 1_000),
        PressEffect::None
    );
    // Ctrl+C / Ctrl+X / Ctrl+Z 等快捷键不当成普通键入。
    assert_eq!(
        classify_press(&Key::KeyC, MOD_CTRL, 1_000),
        PressEffect::None
    );
    assert_eq!(
        classify_press(&Key::KeyX, MOD_CTRL, 1_000),
        PressEffect::None
    );
    assert_eq!(
        classify_press(&Key::KeyZ, MOD_CTRL, 1_000),
        PressEffect::None
    );
}

#[test]
fn paste_gestures_open_guard_but_plain_v_and_insert_do_not() {
    let at = 1_000;
    let guard = PressEffect::PasteGuard {
        until_ms: at + PASTE_GUARD_MS,
    };
    assert_eq!(classify_press(&Key::KeyV, MOD_CTRL, at), guard);
    assert_eq!(classify_press(&Key::KeyV, MOD_CTRL | MOD_SHIFT, at), guard);
    assert_eq!(classify_press(&Key::Insert, MOD_SHIFT, at), guard);
    // AltGr = Ctrl+Alt 不会和 V 组成粘贴：不当粘贴手势，也不算普通键入。
    assert_eq!(
        classify_press(&Key::KeyV, MOD_CTRL | MOD_ALT, at),
        PressEffect::None
    );
    // Win+V 是剪贴板历史面板，本身不插入文本；剪贴板序号/后续无普通键入键兜底。
    assert_eq!(classify_press(&Key::KeyV, MOD_WIN, at), PressEffect::None);
    // 普通 v 与未按 Shift 的 Insert 不是粘贴。
    assert_eq!(classify_press(&Key::KeyV, 0, at), PressEffect::Typing);
    assert_eq!(classify_press(&Key::Insert, 0, at), PressEffect::None);
    assert_eq!(
        classify_press(&Key::Insert, MOD_CTRL, at),
        PressEffect::None
    );
}

#[test]
fn modifier_bits_come_from_live_state_without_latching() {
    // 实时键态的四路映射各归各位、组合按位或。
    assert_eq!(modifiers_from_down(false, false, false, false), 0);
    assert_eq!(modifiers_from_down(true, false, false, false), MOD_CTRL);
    assert_eq!(modifiers_from_down(false, true, false, false), MOD_SHIFT);
    assert_eq!(modifiers_from_down(false, false, true, false), MOD_ALT);
    assert_eq!(modifiers_from_down(false, false, false, true), MOD_WIN);
    assert_eq!(
        modifiers_from_down(true, true, false, false),
        MOD_CTRL | MOD_SHIFT
    );
    // 锁屏/UAC/钩子重启漏掉 Ctrl 的抬起之后，系统实时键态回到「没按修饰键」：
    // V 必须重新是普通字母 v，而不是被永久粘住的 Ctrl+V 粘贴手势。
    let after_unlock = modifiers_from_down(false, false, false, false);
    assert_eq!(
        classify_press(&Key::KeyV, after_unlock, 1_000),
        PressEffect::Typing
    );
    // 实时键态说 Ctrl 按着时，Ctrl+V 仍然开粘贴守卫（防止粘贴被计成键入）。
    let ctrl_down = modifiers_from_down(true, false, false, false);
    assert_eq!(
        classify_press(&Key::KeyV, ctrl_down, 1_000),
        PressEffect::PasteGuard { until_ms: 1_600 }
    );
    // Ctrl+Shift+V 与真实 Ctrl+Alt（AltGr）同口径：前者是粘贴，后者不是普通键入。
    assert_eq!(
        classify_press(
            &Key::KeyV,
            modifiers_from_down(true, true, false, false),
            1_000
        ),
        PressEffect::PasteGuard { until_ms: 1_600 }
    );
    assert_eq!(
        classify_press(
            &Key::KeyA,
            modifiers_from_down(true, false, true, false),
            1_000
        ),
        PressEffect::None
    );
}

// ---------- 6. 存储与查询 ----------

#[test]
fn store_records_counts_and_aggregates_by_period_hour_and_app() {
    use super::store::{
        db_path, ensure_schema, query_period, query_totals, record_count, DB_FILE_NAME,
    };

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_store");
    let path = db_path();
    assert!(path.ends_with(DB_FILE_NAME));
    // 库不存在时读取返回 None，且绝不为了读去建文件。
    assert_eq!(query_period(&path, None, "2026-12-19", 10).unwrap(), None);
    assert_eq!(query_totals(&path, None, "2026-12-19").unwrap(), None);
    assert!(!path.exists());

    ensure_schema(&path).unwrap();
    ensure_schema(&path).unwrap(); // 幂等

    record_count(&path, "2026-12-19", 9, "chrome.exe", 5).unwrap();
    record_count(&path, "2026-12-19", 9, "chrome.exe", 2).unwrap(); // 累加 → 7
    record_count(&path, "2026-12-19", 21, "WINWORD.EXE", 3).unwrap();
    record_count(&path, "2026-12-18", 8, "chrome.exe", 10).unwrap();
    record_count(&path, "2026-12-01", 8, "obsidian.exe", 4).unwrap();
    record_count(&path, "2026-12-19", 9, "chrome.exe", 0).unwrap(); // 0 不写

    // 表结构只有这四列：没有原文/按键序列/窗口标题。
    {
        use rusqlite::Connection;
        let conn = Connection::open(&path).unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(hanzi_counts)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(cols, vec!["day", "hour", "app", "count"]);
    }

    let all = query_period(&path, None, "2026-12-19", 10)
        .unwrap()
        .unwrap();
    assert_eq!(all.total, 24);
    assert_eq!(all.active_days, 3);
    assert_eq!(
        all.daily,
        vec![
            ("2026-12-01".to_string(), 4),
            ("2026-12-18".to_string(), 10),
            ("2026-12-19".to_string(), 10),
        ]
    );
    assert_eq!(
        all.by_app,
        vec![
            ("chrome.exe".to_string(), 17),
            ("obsidian.exe".to_string(), 4),
            ("WINWORD.EXE".to_string(), 3),
        ]
    );
    assert_eq!(all.by_hour[8], 14);
    assert_eq!(all.by_hour[9], 7);
    assert_eq!(all.by_hour[21], 3);
    assert_eq!(all.by_hour.iter().sum::<u64>(), 24);

    let week = query_period(&path, Some("2026-12-13"), "2026-12-19", 10)
        .unwrap()
        .unwrap();
    assert_eq!(week.total, 20);
    assert_eq!(week.active_days, 2);
    assert_eq!(
        week.by_app,
        vec![
            ("chrome.exe".to_string(), 17),
            ("WINWORD.EXE".to_string(), 3)
        ]
    );
    assert_eq!(week.by_hour[8], 10);
    assert_eq!(week.by_hour[9], 7);

    // 应用排行限额生效，按字数降序。
    let top2 = query_period(&path, None, "2026-12-19", 2).unwrap().unwrap();
    assert_eq!(top2.by_app.len(), 2);
    assert_eq!(top2.by_app[0].0, "chrome.exe");

    assert_eq!(
        query_totals(&path, None, "2026-12-19").unwrap(),
        Some((24, 3))
    );
    assert_eq!(
        query_totals(&path, Some("2026-12-19"), "2026-12-19").unwrap(),
        Some((10, 1))
    );
    assert_eq!(
        query_totals(&path, Some("2026-11-01"), "2026-11-30").unwrap(),
        Some((0, 0))
    );

    crate::db::connection::clear_aux_cache();
}

// ---------- 7. 内置页 ----------

use crate::panels::hanzi::HanziPanel;
use crate::panels::Panel;
use crate::ui_model::{HeatCell, HeatGrid, PluginView, StatCard, Widget};
use chrono::{Datelike, Duration, Local, NaiveDate};

fn kv(view: &PluginView, key: &str) -> Option<String> {
    view.widgets.iter().find_map(|w| match w {
        Widget::KeyValue(k, v) if k == key => Some(v.clone()),
        _ => None,
    })
}

fn charts(view: &PluginView) -> Vec<(Vec<String>, Vec<i64>)> {
    view.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Chart { labels, points, .. } => Some((labels.clone(), points.clone())),
            _ => None,
        })
        .collect()
}

fn tables(view: &PluginView) -> Vec<(Vec<String>, Vec<Vec<String>>)> {
    view.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .collect()
}

fn headings(view: &PluginView) -> Vec<String> {
    view.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Heading(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn select_value(view: &PluginView) -> Option<String> {
    view.widgets.iter().find_map(|w| match w {
        Widget::Select { field, value, .. } if field == "period" => Some(value.clone()),
        _ => None,
    })
}

fn select_options(view: &PluginView) -> Vec<(String, String)> {
    view.widgets
        .iter()
        .find_map(|w| match w {
            Widget::Select { field, options, .. } if field == "period" => Some(options.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn cards(view: &PluginView) -> Vec<StatCard> {
    view.widgets
        .iter()
        .find_map(|w| match w {
            Widget::StatCards { cards } => Some(cards.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn card(view: &PluginView, label: &str) -> StatCard {
    cards(view)
        .into_iter()
        .find(|c| c.label == label)
        .unwrap_or_else(|| panic!("缺少汇总卡 {label}"))
}

fn assert_card(view: &PluginView, label: &str, value: &str, unit: &str, sub: &str) {
    let c = card(view, label);
    assert_eq!(c.value, value, "{label} 主读数");
    assert_eq!(c.unit, unit, "{label} 单位");
    assert_eq!(c.sub, sub, "{label} 副说明");
}

fn heat(view: &PluginView) -> HeatGrid {
    view.widgets
        .iter()
        .find_map(|w| match w {
            Widget::Heatmap(g) => Some(g.clone()),
            _ => None,
        })
        .expect("页面缺少日历热力图")
}

/// 热力图第一列（周一）的日期：本周一往前推 52 周，与面板同一口径。
fn heat_start(today: NaiveDate) -> NaiveDate {
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    monday - Duration::days(52 * 7)
}

fn heat_cell(grid: &HeatGrid, today: NaiveDate, day: NaiveDate) -> Option<&HeatCell> {
    let offset = (day - heat_start(today)).num_days();
    if offset < 0 {
        return None;
    }
    let col = (offset / 7) as usize;
    let row = (offset % 7) as usize;
    grid.columns
        .get(col)
        .and_then(|w| w.get(row))
        .and_then(|c| c.as_ref())
}

const WD_CN: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

#[test]
fn panel_shows_overview_cards_heatmap_and_period_details() {
    use super::store::{db_path, ensure_schema, record_count};

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_panel");
    let path = db_path();
    ensure_schema(&path).unwrap();
    let today = Local::now().date_naive();
    let d0 = today.format("%Y-%m-%d").to_string();
    let d1 = (today - Duration::days(1)).format("%Y-%m-%d").to_string();
    let d10 = (today - Duration::days(10)).format("%Y-%m-%d").to_string();
    record_count(&path, &d0, 10, "chrome.exe", 120).unwrap();
    record_count(&path, &d0, 11, "obsidian.exe", 80).unwrap();
    record_count(&path, &d1, 9, "chrome.exe", 300).unwrap();
    record_count(&path, &d10, 8, "wechat.exe", 50).unwrap();

    let mut panel = HanziPanel::with_db_path(path.clone());
    assert_eq!(panel.id(), "hanzi");
    assert_eq!(panel.title(), "汉字统计");
    assert_eq!(panel.refresh_ms(), 1000);

    // ---- 今日（默认周期）：总览卡 + 热力图 + 今日时段 + 今日应用排行 ----
    let v = panel.view();
    assert_eq!(v.title, "汉字统计");
    assert_eq!(select_value(&v).as_deref(), Some("today"));
    let options = select_options(&v);
    assert_eq!(
        options,
        vec![
            ("today".to_string(), "今日".to_string()),
            ("last7".to_string(), "近 7 天".to_string()),
            ("last30".to_string(), "近 30 天".to_string()),
            ("all".to_string(), "全部".to_string()),
        ],
        "周期的值是稳定 ASCII 键，标签必须是中文（原生端按标签画值框）"
    );
    for (key, label) in &options {
        assert_ne!(key, label, "选项标签不能是英文键本身");
    }

    let card_list = cards(&v);
    let labels: Vec<&str> = card_list.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["今日输入", "累计输入", "日均输入", "连续输入", "最高单日"]
    );
    // 今日 200；累计 550 / 3 天 = 183（整数除）；昨天 300 是最高单日；今日与昨天连续 2 天，10 天前断档。
    assert_card(&v, "今日输入", "200", "字", "高于日均 17 字");
    assert_card(&v, "累计输入", "550", "字", &format!("3 天 · 自 {d10}"));
    assert_card(&v, "日均输入", "183", "字/天", "按 3 个有记录日");
    assert_card(&v, "连续输入", "2", "天", "历史最长 2 天");
    assert_card(&v, "最高单日", "300", "字", &d1);

    // 热力图：53 列 × 7 行；今天之后的格子留空；强度按最高单日 300 四等分。
    let g = heat(&v);
    assert_eq!(g.columns.len(), 53);
    assert_eq!(g.note, "近 12 个月，颜色越深输入越多");
    assert_eq!(g.summary, "近 12 个月 550 字 · 3 天有记录");
    let today_row = today.weekday().num_days_from_monday() as usize;
    for row in 0..7 {
        assert!(
            g.columns[51][row].is_some(),
            "上周每一格（含周末）都已是过去，应该画出来"
        );
    }
    for row in today_row + 1..7 {
        assert!(
            g.columns[52][row].is_none(),
            "本周里今天之后的第 {row} 行不该画"
        );
    }
    let cell0 = heat_cell(&g, today, today).expect("今天的格子");
    assert_eq!(cell0.level, 3, "200 / 300 → ceil(2.67) = 3 档");
    assert_eq!(
        cell0.tip,
        format!(
            "{} {} · 200 字",
            d0,
            WD_CN[today.weekday().num_days_from_monday() as usize]
        )
    );
    let cell1 = heat_cell(&g, today, today - Duration::days(1)).unwrap();
    assert_eq!(cell1.level, 4, "最高的那一天是第 4 档");
    let yesterday_row = (today_row + 6) % 7;
    assert_eq!(cell1.tip, format!("{d1} {} · 300 字", WD_CN[yesterday_row]));
    let cell10 = heat_cell(&g, today, today - Duration::days(10)).unwrap();
    assert_eq!(cell10.level, 1, "50 / 300 → ceil(0.67) = 1 档");
    assert!(cell10.tip.ends_with(" · 50 字"));
    let blank = heat_cell(&g, today, today - Duration::days(2)).unwrap();
    assert_eq!(blank.level, 0, "没记录的那天是 0 档");
    assert!(blank.tip.ends_with(" · 无记录"), "tip={}", blank.tip);
    assert!(heat_cell(&g, today, today + Duration::days(1)).is_none());
    // 月份刻度：从展示窗口第一天所在的月份开始，到本月结束；列区间单调向前。
    assert!(!g.months.is_empty());
    assert_eq!(g.months[0].first_col, 0);
    assert_eq!(
        g.months[0].label,
        format!("{}月", heat_start(today).month())
    );
    assert_eq!(
        g.months.last().unwrap().label,
        format!("{}月", today.month())
    );
    for pair in g.months.windows(2) {
        assert!(
            pair[0].last_col < pair[1].first_col,
            "月份列区间不能重叠: {:?} / {:?}",
            pair[0],
            pair[1]
        );
    }
    for m in &g.months {
        assert!(m.first_col <= m.last_col, "{m:?}");
        assert!(m.label.ends_with('月'), "{m:?}");
    }

    // 周期明细仍在：今日 200 字 / 1 天 / 日均 200；时段图 24 根；今日应用排行两行。
    assert_eq!(kv(&v, "今日字数").as_deref(), Some("200 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("1 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("200 字/天"));
    assert_eq!(kv(&v, "今日"), None, "旧的平面键值总览已被五张卡替换");
    assert_eq!(kv(&v, "历史累计"), None);
    let cs = charts(&v);
    assert_eq!(cs.len(), 1);
    assert_eq!(cs[0].0.len(), 24);
    assert_eq!(cs[0].1.len(), 24);
    assert_eq!(cs[0].1[10], 120);
    assert_eq!(cs[0].1[11], 80);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 200);
    assert!(headings(&v).contains(&"今日各小时字数（0–23 时）".to_string()));
    let ts = tables(&v);
    assert_eq!(ts.len(), 1);
    assert_eq!(ts[0].0, vec!["应用", "字数", "占比"]);
    assert_eq!(
        ts[0].1,
        vec![
            vec![
                "chrome.exe".to_string(),
                "120".to_string(),
                "60.0%".to_string()
            ],
            vec![
                "obsidian.exe".to_string(),
                "80".to_string(),
                "40.0%".to_string()
            ],
        ]
    );
    let base_cards = cards(&v);
    let base_heat = g.clone();

    // ---- 近 7 天：总览不跟着周期变；周期明细换成 7 天口径 ----
    panel.set_field("period", "last7");
    let v = panel.view();
    assert_eq!(select_value(&v).as_deref(), Some("last7"));
    assert_eq!(
        cards(&v),
        base_cards,
        "今日/累计/日均/连续/最高单日是全局总览"
    );
    assert_eq!(
        heat(&v),
        base_heat,
        "热力图固定看近 12 个月，不随周期药丸变"
    );
    assert_eq!(kv(&v, "近 7 天字数").as_deref(), Some("500 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("2 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("250 字/天"));
    let hs = headings(&v);
    assert!(hs.contains(&"近 7 天每日字数".to_string()));
    assert!(hs.contains(&"时段分布（0–23 时）".to_string()));
    let cs = charts(&v);
    assert_eq!(cs.len(), 2);
    assert_eq!(cs[0].0.len(), 7);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 500);
    let today_label = today.format("%m-%d").to_string();
    assert_eq!(
        cs[0].0.last().map(String::as_str),
        Some(today_label.as_str())
    );
    assert_eq!(cs[1].0.len(), 24);
    assert_eq!(cs[1].1.iter().sum::<i64>(), 500);
    let ts = tables(&v);
    assert_eq!(ts[0].1[0][0], "chrome.exe");
    assert_eq!(ts[0].1[0][1], "420");
    assert_eq!(ts[0].1[0][2], "84.0%");
    assert_eq!(ts[0].1[1][1], "80");
    assert_eq!(ts[0].1[1][2], "16.0%");

    // ---- 近 30 天：三天全含 → 550 字；逐日图 30 点 ----
    panel.set_field("period", "last30");
    let v = panel.view();
    assert_eq!(select_value(&v).as_deref(), Some("last30"));
    assert_eq!(cards(&v), base_cards);
    assert_eq!(heat(&v), base_heat);
    assert_eq!(kv(&v, "近 30 天字数").as_deref(), Some("550 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("3 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("183 字/天"));
    let cs = charts(&v);
    assert_eq!(cs.len(), 2);
    assert_eq!(cs[0].0.len(), 30);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 550);
    assert_eq!(cs[1].1.iter().sum::<i64>(), 550);

    // ---- 全部：不再画「全部逐月字数」；只留全部时段分布 + 全部应用排行 ----
    panel.set_field("period", "all");
    let v = panel.view();
    assert_eq!(select_value(&v).as_deref(), Some("all"));
    assert_eq!(cards(&v), base_cards);
    assert_eq!(heat(&v), base_heat);
    assert_eq!(kv(&v, "全部字数").as_deref(), Some("550 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("3 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("183 字/天"));
    let hs = headings(&v);
    assert!(
        hs.iter().all(|h| !h.contains("逐月")),
        "逐月字数图已退役: {hs:?}"
    );
    assert!(hs.contains(&"全部时段分布（0–23 时，累计）".to_string()));
    let cs = charts(&v);
    assert_eq!(cs.len(), 1, "全部只剩 24 小时分布这一张图: {cs:?}");
    assert_eq!(cs[0].0.len(), 24);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 550);
    let ts = tables(&v);
    let apps: Vec<&str> = ts[0].1.iter().map(|r| r[0].as_str()).collect();
    assert_eq!(apps, vec!["chrome.exe", "obsidian.exe", "wechat.exe"]);
    assert_eq!(ts[0].1[0][1], "420");
    assert_eq!(ts[0].1[0][2], "76.4%");

    // 页面可见文字里不出现任何被统计的原文/窗口内容（本页只拼数字与应用名）。
    let rendered_debug = format!("{:?}", v.widgets);
    assert!(!rendered_debug.contains("旧句子"));

    // 未知取值不改变当前周期；其它字段与本页无关。
    panel.set_field("period", "bogus");
    assert_eq!(select_value(&panel.view()).as_deref(), Some("all"));
    panel.set_field("something_else", "last7");
    assert_eq!(select_value(&panel.view()).as_deref(), Some("all"));

    crate::db::connection::clear_aux_cache();
}

#[test]
fn panel_without_database_does_not_create_file_or_fake_zero() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_panel_empty");
    let path = super::store::db_path();
    assert!(!path.exists());
    let mut panel = HanziPanel::with_db_path(path.clone());
    let v = panel.view();
    assert!(v.widgets.len() >= 6);
    assert!(!path.exists(), "只读页面不得为了出图创建空库");

    // 没库也出五张卡与一张全 0 档的热力图，但主读数写「—」与原因，不能拿 0 字冒充。
    let cs = cards(&v);
    assert_eq!(cs.len(), 5);
    for c in &cs {
        assert!(!c.sub.is_empty(), "{} 少了副说明", c.label);
        assert_eq!(c.value, "—", "{} 不该在有采集/有历史之前显示 0", c.label);
        assert!(c.unit.is_empty(), "{} 占位不该带单位", c.label);
        assert!(
            c.sub.contains("采集"),
            "{} 副说明要说清为什么没有数: {}",
            c.label,
            c.sub
        );
    }
    let g = heat(&v);
    assert_eq!(g.columns.len(), 53);
    assert_eq!(g.summary, "近 12 个月 0 字 · 0 天有记录");
    assert!(
        g.columns.iter().flatten().flatten().all(|c| c.level == 0),
        "没有记录时每一格都该是 0 档（未来日期是 None，不画）"
    );

    // 旧的诚实占位仍在周期明细里：今日未启动写「暂无」，不是 0 字。
    let today = kv(&v, "今日字数").unwrap_or_default();
    assert!(
        today.contains("暂无") || today.contains('—'),
        "today={today}"
    );
    assert!(!today.starts_with('0'), "today={today}");
    assert!(tables(&v).is_empty(), "没有数据时不出误导性的排行表");
    assert!(charts(&v).is_empty(), "没有数据时不出空图");
}

#[test]
fn panel_skips_malformed_dates_instead_of_slicing_inside_utf8() {
    use super::store::{db_path, ensure_schema, record_count};

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_panel_bad_day");
    let path = db_path();
    ensure_schema(&path).unwrap();
    // 库只由采集侧写时不会长这样；这里模拟手改/损坏行（7 字节处正好落在汉字中间）。
    record_count(&path, "2025-1汉字", 8, "chrome.exe", 5).unwrap();
    let mut panel = HanziPanel::with_db_path(path);
    panel.set_field("period", "all");
    let v = panel.view();
    // 总数照旧算进周期与累计（这是库里真实存着的计数），但日期相关的读数不能被乱码带偏。
    assert_eq!(kv(&v, "全部字数").as_deref(), Some("5 字"));
    assert_card(&v, "累计输入", "5", "字", "记录日期无法识别");
    assert_card(&v, "最高单日", "—", "", "记录日期无法识别");
    // 采集没在跑，不能把「没有有效日期」写成「连续 0 天」；已入库的正数照常显示。
    assert_card(&v, "连续输入", "—", "", "采集未启动，暂无记录");
    let g = heat(&v);
    assert_eq!(g.columns.len(), 53);
    assert_eq!(g.summary, "近 12 个月 0 字 · 0 天有记录");
    let debug = format!("{:?}", g);
    assert!(!debug.contains("汉字"), "坏日期不该进热力图读数: {debug}");
    assert!(
        debug.contains(" · 无记录"),
        "坏日期那条 5 字不能算到任何一天头上"
    );
    let cs = charts(&v);
    assert_eq!(cs.len(), 1);
    assert_eq!(cs[0].0.len(), 24, "全部只画 24 小时分布，不出逐月图");
    assert_eq!(cs[0].1.iter().sum::<i64>(), 5);
    crate::db::connection::clear_aux_cache();
}

#[test]
fn panel_streak_falls_back_to_yesterday_and_reports_longest() {
    use super::store::{db_path, ensure_schema, record_count};

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_panel_streak");
    let path = db_path();
    ensure_schema(&path).unwrap();
    let today = Local::now().date_naive();
    // 今天还没记：昨天、前天连着 → 当前连续 2；5/6/7 天前另有一段 3 天 → 历史最长 3。
    for days_ago in [1i64, 2, 5, 6, 7] {
        let d = (today - Duration::days(days_ago))
            .format("%Y-%m-%d")
            .to_string();
        record_count(&path, &d, 9, "chrome.exe", 100).unwrap();
    }
    let mut panel = HanziPanel::with_db_path(path);
    let v = panel.view();
    assert_card(&v, "连续输入", "2", "天", "历史最长 3 天");
    // 测试进程里采集未启动：有历史也不把今天没记录写成实测的「0 字」。
    assert_card(&v, "今日输入", "—", "", "采集未启动，暂无记录");
    assert_card(
        &v,
        "累计输入",
        "500",
        "字",
        &format!(
            "5 天 · 自 {}",
            (today - Duration::days(7)).format("%Y-%m-%d")
        ),
    );
    assert_card(&v, "日均输入", "100", "字/天", "按 5 个有记录日");
    crate::db::connection::clear_aux_cache();
}

#[test]
fn heat_levels_split_the_busiest_day_into_four_quartiles() {
    use crate::panels::hanzi::heat_level;
    assert_eq!(heat_level(0, 1000), 0, "没记录是 0 档");
    assert_eq!(heat_level(0, 0), 0, "没有任何记录时全是 0 档");
    assert_eq!(heat_level(1, 1000), 1, "有字就至少亮 1 档");
    assert_eq!(heat_level(250, 1000), 1, "正好四分之一仍是 1 档");
    assert_eq!(heat_level(251, 1000), 2);
    assert_eq!(heat_level(500, 1000), 2, "一半是 2 档");
    assert_eq!(heat_level(501, 1000), 3);
    assert_eq!(heat_level(750, 1000), 3, "四分之三是 3 档");
    assert_eq!(heat_level(751, 1000), 4);
    assert_eq!(heat_level(1000, 1000), 4, "最高单日是最深一档");
    assert_eq!(heat_level(u64::MAX, u64::MAX), 4, "用 u128 算，不溢出");
}

#[test]
fn streaks_count_calendar_days_and_allow_today_to_be_empty_so_far() {
    use crate::panels::hanzi::streaks;
    let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
    assert_eq!(streaks(d("2026-12-19"), &[]), (0, 0));
    // 今天还没记（一天没过完）不算断：从昨天往前数 16/17/18 连着 → 当前 3。
    let days = vec![
        (d("2026-12-16"), 5),
        (d("2026-12-17"), 6),
        (d("2026-12-18"), 7),
    ];
    assert_eq!(streaks(d("2026-12-19"), &days), (3, 3));
    // 今天与昨天都没记 → 当前 0，但历史最长仍是那一段 3 天。
    let days = vec![
        (d("2026-12-10"), 5),
        (d("2026-12-11"), 6),
        (d("2026-12-12"), 7),
        (d("2026-12-17"), 8),
    ];
    assert_eq!(streaks(d("2026-12-19"), &days), (0, 3));
    // 跨年按日历日连续，不按 365 天一块切。
    let days = vec![
        (d("2026-12-30"), 1),
        (d("2026-12-31"), 2),
        (d("2027-01-01"), 3),
    ];
    assert_eq!(streaks(d("2027-01-01"), &days), (3, 3));
}

/// 库文件存在但 `hanzi_counts` 表还没建出来（空壳库/零字节备份/建表中途失败/手工 DROP）：
/// 读接口应把它当作「还没有统计」而不是读库失败；写入要先补表再记账，
/// 不能因为采集线程复用的旧连接一直报 no such table 而从此采不到。
#[test]
fn store_without_table_reads_as_empty_and_recovers_on_write() {
    use super::store::{db_path, has_rows_before, query_period, query_totals, record_count};

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_store_no_table");
    let path = db_path();
    std::fs::create_dir_all(path.parent().unwrap()).expect("建 data 目录");
    {
        let conn = rusqlite::Connection::open(&path).expect("建一个能打开的空壳库");
        conn.execute("CREATE TABLE unrelated(x INTEGER)", [])
            .expect("先放一张别的表，文件存在但不含 hanzi_counts");
    }
    assert!(path.is_file(), "前提：库文件确实存在");

    assert_eq!(
        query_totals(&path, None, "2026-12-19").unwrap(),
        None,
        "缺表不是读库失败，应与库尚未生成一样视为暂无统计"
    );
    assert_eq!(
        query_period(&path, None, "2026-12-19", 10).unwrap(),
        None,
        "周期统计同理"
    );
    assert!(!has_rows_before(&path, "2026-12-01").unwrap());

    // 写入是第一次落数据：要自己补回表并成功记下。
    record_count(&path, "2026-12-19", 9, "chrome.exe", 3).unwrap();
    assert_eq!(
        query_totals(&path, None, "2026-12-19").unwrap(),
        Some((3, 1))
    );

    // 复用连接期间表被另一个连接删掉（被手工清过/被空壳库替换）。
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DROP TABLE hanzi_counts", []).unwrap();
    }
    assert_eq!(
        query_totals(&path, None, "2026-12-19").unwrap(),
        None,
        "表被删后读取仍按暂无统计处理"
    );
    record_count(&path, "2026-12-20", 10, "wechat.exe", 4).unwrap();
    assert_eq!(
        query_totals(&path, Some("2026-12-20"), "2026-12-20").unwrap(),
        Some((4, 1)),
        "旧连接上缺表也要补表重试，采集才能恢复"
    );
    crate::db::connection::clear_aux_cache();
}

#[test]
fn store_clear_before_and_clear_all_respect_the_boundary_and_keep_the_file() {
    use super::store::{
        clear_all, clear_before, db_path, ensure_schema, has_rows_before, query_period,
        record_count,
    };

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_store_clear");
    let path = db_path();

    // 库不存在：都是 0/false，而且绝不为清理/探测建出一个空库。
    assert!(!has_rows_before(&path, "2026-12-01").unwrap());
    assert_eq!(clear_before(&path, "2026-12-01").unwrap(), 0);
    assert_eq!(clear_all(&path).unwrap(), 0);
    assert!(!path.exists(), "清理接口不得创建库文件");

    ensure_schema(&path).unwrap();
    record_count(&path, "2026-11-30", 8, "chrome.exe", 5).unwrap();
    record_count(&path, "2026-12-01", 8, "chrome.exe", 7).unwrap(); // 边界日
    record_count(&path, "2026-12-19", 9, "chrome.exe", 9).unwrap();
    record_count(&path, "2026-12-19", 10, "obsidian.exe", 3).unwrap();

    assert!(has_rows_before(&path, "2026-12-01").unwrap());
    assert!(
        !has_rows_before(&path, "2026-11-30").unwrap(),
        "等于边界的行不算过期"
    );

    // 只删严格早于边界那一天的行。
    assert_eq!(clear_before(&path, "2026-12-01").unwrap(), 1);
    let left = query_period(&path, None, "2026-12-19", 10)
        .unwrap()
        .unwrap();
    assert_eq!(left.total, 19);
    assert_eq!(
        left.daily,
        vec![
            ("2026-12-01".to_string(), 7),
            ("2026-12-19".to_string(), 12)
        ]
    );

    // 清理之后同一路径继续记（采集线程手里的连接不会因清理失效）。
    record_count(&path, "2026-12-19", 11, "chrome.exe", 1).unwrap();
    assert_eq!(
        query_period(&path, None, "2026-12-19", 10)
            .unwrap()
            .unwrap()
            .total,
        20
    );
    assert_eq!(
        clear_before(&path, "2026-12-01").unwrap(),
        0,
        "重复清理是 0 行"
    );

    // clear_all 清空全部行但保留库文件，之后还能接着写。
    assert_eq!(
        clear_all(&path).unwrap(),
        4,
        "12-01、12-19 三行、以及清理后新写的 1 行"
    );
    assert_eq!(clear_all(&path).unwrap(), 0);
    assert!(path.exists(), "只清行、不删库文件");
    assert_eq!(
        query_period(&path, None, "2026-12-19", 10)
            .unwrap()
            .unwrap()
            .total,
        0
    );
    record_count(&path, "2026-12-19", 12, "chrome.exe", 2).unwrap();
    assert_eq!(clear_all(&path).unwrap(), 1);

    // 文件在、表被手工删过：探测说没有，清理补回表后返回 0，而不是报 no such table。
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DROP TABLE hanzi_counts", []).unwrap();
    }
    assert!(!has_rows_before(&path, "2026-12-19").unwrap());
    assert_eq!(clear_before(&path, "2026-12-19").unwrap(), 0);
    record_count(&path, "2026-12-19", 12, "chrome.exe", 2).unwrap();
    crate::db::connection::clear_aux_cache();
}

/// 路径状态查询失败（权限/IO/非法路径）不等于「库尚未生成」：读接口必须报错，
/// 清理/探测不得返回 0 行或 false 让界面/报告把失败当「没数据/已清空」。
#[test]
fn store_metadata_failures_are_not_read_as_missing_or_zero() {
    use super::store::{clear_all, clear_before, has_rows_before, query_period, query_totals};
    // 嵌 NUL 的路径在 metadata 上是 InvalidInput（不是 NotFound），作为不可读路径夹具。
    let broken = std::path::Path::new("bad\0name/focusflow_hanzi.db");
    assert!(
        has_rows_before(broken, "2026-12-01").is_err(),
        "探测失败不能回 false（清理会以为没东西可清）"
    );
    assert!(
        clear_before(broken, "2026-12-01").is_err(),
        "清理失败不能回 0 行"
    );
    assert!(clear_all(broken).is_err(), "清空失败不能回 0 行");
    assert!(
        query_totals(broken, None, "2026-12-19").is_err(),
        "今日/累计读取失败不能折成「库尚未生成」"
    );
    assert!(
        query_period(broken, None, "2026-12-19", 10).is_err(),
        "周期读取失败不能折成空统计"
    );

    let msg = query_period(broken, None, "2026-12-19", 10)
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("文件状态读不出来"),
        "错误要说清卡在查库文件状态这一步: {msg}"
    );

    // 真不存在仍保持安静返回「没建过」的口径（不能把首启读成错误）。
    let lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("hanzi_store_absent");
    let absent = dir.path().join("data/focusflow_hanzi.db");
    assert!(query_totals(&absent, None, "2026-12-19").unwrap().is_none());
    assert!(query_period(&absent, None, "2026-12-19", 10)
        .unwrap()
        .is_none());
    assert!(!has_rows_before(&absent, "2026-12-01").unwrap());
    assert_eq!(clear_before(&absent, "2026-12-01").unwrap(), 0);
    assert_eq!(clear_all(&absent).unwrap(), 0);
    assert!(!absent.exists(), "确认不存在时不得顺手建库");
    drop(lock);
}

/// 库路径被一个目录（或其它非普通文件）占着，不是「库还没生成」：
/// 读接口必须报错而不是回「暂无统计」，清理/探测不得回 0 行/false 让 `--reset`、
/// 清理与面板把「读不动」说成「没有数据」，更不能删除/覆盖占着这个名字的目录。
#[test]
fn store_path_occupied_by_a_directory_is_not_read_as_missing_or_zero() {
    use super::store::{
        clear_all, clear_before, db_path, has_rows_before, query_period, query_totals, record_count,
    };

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_store_dir_occupied");
    let path = db_path();
    std::fs::create_dir_all(&path).expect("把库路径占成一个目录");

    for (what, result) in [
        (
            "query_totals",
            query_totals(&path, None, "2026-12-19").map(|_| ()),
        ),
        (
            "query_period",
            query_period(&path, None, "2026-12-19", 10).map(|_| ()),
        ),
        (
            "has_rows_before",
            has_rows_before(&path, "2026-12-01").map(|_| ()),
        ),
        (
            "clear_before",
            clear_before(&path, "2026-12-01").map(|_| ()),
        ),
        ("clear_all", clear_all(&path).map(|_| ())),
    ] {
        let err = result.expect_err(&format!(
            "{what} 把「占着库路径的不是数据库文件」当成了「还没有统计」"
        ));
        assert!(
            err.to_string().contains("不是一个普通文件"),
            "{what} 的错误要说清卡在路径形状这一步: {err}"
        );
    }

    // 写入同样不能成功；关键是占名的目录原样保留。
    assert!(record_count(&path, "2026-12-19", 9, "chrome.exe", 1).is_err());
    assert!(path.is_dir(), "探测/清理不得删掉或替换占着库名的目录");
    crate::db::connection::clear_aux_cache();
}

#[test]
fn capture_health_keeps_zero_honest_and_names_each_skip_reason() {
    use crate::hanzi::{CaptureHealth, CaptureSkip, CaptureStatus};
    use crate::panels::hanzi::{capture_hint, capture_observed, count_text, health_line};

    let now = 100_000u64;
    let active = CaptureStatus::Active;
    let never = CaptureHealth {
        last_heartbeat_ms: Some(now - 100),
        ..CaptureHealth::default()
    };
    // 线程活着、心跳新鲜，但从没读到过文本：不许把 0 当真实读数。
    assert!(!capture_observed(&active, &never, now));
    let line = health_line(&active, &never, now).expect("运行中必须有健康说明");
    assert!(line.contains("尚未成功读取"), "line={line}");
    assert!(capture_hint(&active, &never, now).contains("尚未成功读取"));

    // 成功读到过一段（哪怕没计数）以后，0 才是真实读数。
    let read_ok = CaptureHealth {
        last_read_ok_ms: Some(now - 3_000),
        last_heartbeat_ms: Some(now - 50),
        ..CaptureHealth::default()
    };
    assert!(capture_observed(&active, &read_ok, now));
    let line = health_line(&active, &read_ok, now).unwrap();
    assert!(
        line.contains("3 秒前") && line.contains("还没有计到过汉字"),
        "line={line}"
    );

    let counted = CaptureHealth {
        last_counted_ms: Some(now - 1_000),
        last_read_ok_ms: Some(now - 2_000),
        ..read_ok
    };
    let line = health_line(&active, &counted, now).unwrap();
    assert!(line.contains("最近一次成功读取：2 秒前"), "line={line}");
    assert!(line.contains("最近一次计数：1 秒前"), "line={line}");

    // 每种跳过原因都要说得出是哪一种，且都有对应的卡片原因。
    let cases = [
        (CaptureSkip::ExcludedApp, "排除名单", "排除名单"),
        (CaptureSkip::PasswordField, "密码框", "密码框"),
        (
            CaptureSkip::UnsupportedControl,
            "不支持 UI Automation",
            "不支持文本读取",
        ),
        (CaptureSkip::ParagraphTooLong, "32768", "超过读取上限"),
        (CaptureSkip::UiaError, "UIA 调用出错", "读取焦点文本失败"),
    ];
    for (skip, in_line, in_hint) in cases {
        let h = CaptureHealth {
            last_skip: Some(skip),
            ..counted
        };
        let line = health_line(&active, &h, now).unwrap();
        let hint = capture_hint(&active, &h, now);
        assert!(line.contains(in_line), "skip={skip:?} line={line}");
        assert!(hint.contains(in_hint), "skip={skip:?} hint={hint}");
        // 当前这一拍被跳过（排除名单/密码框/不支持的控件/过长/UIA 出错）时，
        // 即使以前读到过文本，也不能把「今天 0」当作此刻实测的读数。
        assert!(
            !capture_observed(&active, &h, now),
            "skip={skip:?} 时不得宣称正在实测 0"
        );
        // 周期明细的空值也带同一个原因，不写成「0 字」或笼统的「尚未读到」。
        let empty = count_text(0, false, &hint);
        assert!(
            empty.starts_with("暂无（") && empty.contains(in_hint),
            "skip={skip:?} empty={empty}"
        );
        assert_eq!(count_text(0, true, &hint), "0 字");
    }
    assert_eq!(count_text(1234, false, "采集已暂停，暂无记录"), "1,234 字");

    // 线程心跳超时：即使以前读到过、以前计过数，也不再声称当前读数是实时的。
    let stuck = CaptureHealth {
        last_read_ok_ms: Some(now - 5_000),
        last_counted_ms: Some(now - 4_000),
        last_heartbeat_ms: Some(now - 2_500),
        last_skip: None,
        ..CaptureHealth::default()
    };
    assert!(!capture_observed(&active, &stuck, now));
    let line = health_line(&active, &stuck, now).unwrap();
    assert!(
        line.contains("没有响应") && line.contains("2 秒"),
        "line={line}"
    );
    assert!(capture_hint(&active, &stuck, now).contains("没有响应"));
    // 非运行状态不再追加健康说明，也不把 0 当真实读数。
    for st in [
        CaptureStatus::Paused,
        CaptureStatus::NotStarted,
        CaptureStatus::Unavailable("x".to_string()),
    ] {
        assert!(health_line(&st, &counted, now).is_none(), "status={st:?}");
        assert!(!capture_observed(&st, &counted, now), "status={st:?}");
    }

    // 没有读成功也没有历史时，五张卡全部写「—」+ 同一个原因，没有 0 字/0 天。
    use crate::hanzi::store::PeriodStats;
    let today = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
    let hint = capture_hint(&active, &never, now);
    let cards =
        crate::panels::hanzi::overview_cards(today, 0, &PeriodStats::default(), false, &hint);
    assert_eq!(cards.len(), 5);
    for c in &cards {
        assert_eq!(c.value, "—", "{} 不该显示 0", c.label);
        assert_eq!(c.unit, "", "{} 占位不该带单位", c.label);
        assert_eq!(c.sub, hint, "{} 要写出原因", c.label);
    }

    // 实测可信后同样的空库才显示真实 0。
    let cards = crate::panels::hanzi::overview_cards(today, 0, &PeriodStats::default(), true, "");
    assert_eq!(cards[0].value, "0");
    assert_eq!(cards[1].value, "0");
    assert_eq!(cards[2].value, "0");
    assert_eq!(cards[4].value, "0");
    for c in &cards {
        assert_ne!(c.value, "—", "{} 已可信，不该再占位", c.label);
    }

    // 有历史但此刻没在实测：已入库的正数照常显示，今天为 0 时不能写成「今天还没有记录」。
    let yesterday = today - Duration::days(1);
    let d1 = yesterday.format("%Y-%m-%d").to_string();
    let history = PeriodStats {
        total: 550,
        active_days: 2,
        daily: vec![(d1.clone(), 550)],
        by_app: Vec::new(),
        by_hour: [0; 24],
    };
    let hint = "采集已暂停，暂无记录";
    let cards = crate::panels::hanzi::overview_cards(today, 0, &history, false, hint);
    let by_label = |label: &str| cards.iter().find(|c| c.label == label).unwrap();
    assert_eq!(by_label("今日输入").value, "—");
    assert_eq!(by_label("今日输入").sub, hint);
    assert_eq!(by_label("累计输入").value, "550");
    assert_eq!(by_label("日均输入").value, "275");
    assert_eq!(by_label("连续输入").value, "1");
    assert_eq!(by_label("最高单日").value, "550");
    // 同一份历史，采集此刻确实在实测：今天 0 才是实测读数。
    let cards = crate::panels::hanzi::overview_cards(today, 0, &history, true, "");
    let today_card = cards.iter().find(|c| c.label == "今日输入").unwrap();
    assert_eq!(today_card.value, "0");
    assert_eq!(today_card.unit, "字");
    assert_eq!(today_card.sub, "今天还没有记录");
    // 历史里已有今天的正数，即使此刻暂停也照常显示，不因没在实测而抹成「—」。
    let with_today = PeriodStats {
        total: 650,
        active_days: 2,
        daily: vec![(d1, 550), (today.format("%Y-%m-%d").to_string(), 100)],
        by_app: Vec::new(),
        by_hour: [0; 24],
    };
    let cards = crate::panels::hanzi::overview_cards(today, 100, &with_today, false, hint);
    assert_eq!(cards[0].value, "100");
    // 只有更早的记录、今天与昨天都没记，且此刻没在实测：当前连续为 0 也不冒充实测。
    let old_only = PeriodStats {
        total: 10,
        active_days: 1,
        daily: vec![(
            (today - Duration::days(5)).format("%Y-%m-%d").to_string(),
            10,
        )],
        by_app: Vec::new(),
        by_hour: [0; 24],
    };
    let cards = crate::panels::hanzi::overview_cards(today, 0, &old_only, false, hint);
    assert_eq!(cards[3].value, "—");
    assert_eq!(cards[3].sub, hint);

    // 启用可选输入法统计增补时：不支持 UIA 的控件不再宣称「不会计数」，
    // 明确说明只接收输入法已聚合的汉字数，并单独报告最近一次增补计数；0 仍不算实测。
    let sup = CaptureHealth {
        last_skip: Some(CaptureSkip::UnsupportedControl),
        last_ime_counted_ms: Some(now - 2_000),
        ime_supplement: true,
        ..counted
    };
    let sup_hint = capture_hint(&active, &sup, now);
    assert!(sup_hint.contains("输入法统计增补"), "{sup_hint}");
    assert!(!sup_hint.contains("不会计数"), "{sup_hint}");
    let sup_line = health_line(&active, &sup, now).unwrap();
    assert!(
        sup_line.contains("水杉") && sup_line.contains("最近一次增补计数：2 秒前"),
        "{sup_line}"
    );
    assert!(!capture_observed(&active, &sup, now));
}

#[test]
fn metasequoia_cjk_stats_are_read_only_incremental_and_roll_over_safely() {
    use super::ime::MetasequoiaCjk;

    fn fixture(path: &std::path::Path, day_key: i64, cjk: i64) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS stats_daily(day_key INTEGER PRIMARY KEY, cjk INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO stats_daily(day_key, cjk) VALUES (?1, ?2) ON CONFLICT(day_key) DO UPDATE SET cjk = excluded.cjk",
            rusqlite::params![day_key, cjk],
        )
        .unwrap();
    }

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir();
    let path = dir.join(format!(
        "ff_hanzi_ime_stats_{}_{}.db",
        std::process::id(),
        unique
    ));
    let missing = dir.join(format!(
        "ff_hanzi_ime_missing_{}_{}.db",
        std::process::id(),
        unique
    ));

    fixture(&path, 20261220, 12);
    let mut ime = MetasequoiaCjk::new(path.clone());
    assert_eq!(
        ime.poll_at(20261220),
        0,
        "第一次只立基线，不把已有累计算新增"
    );
    fixture(&path, 20261220, 15);
    assert_eq!(ime.poll_at(20261220), 3, "同一日累计增加即真实增量");
    fixture(&path, 20261220, 14);
    assert_eq!(ime.poll_at(20261220), 0, "累计回退不产生负数，只重建基线");
    fixture(&path, 20261220, 20);
    assert_eq!(ime.poll_at(20261220), 6, "回退后的新增长从新基线算");
    fixture(&path, 20261221, 4);
    assert_eq!(
        ime.poll_at(20261221),
        4,
        "跨日新行从 0 起算，首拍前已提交的也属于新一天"
    );
    fixture(&path, 20261221, 7);
    assert_eq!(ime.poll_at(20261221), 3);
    fixture(&path, 20261220, 25);
    assert_eq!(
        ime.poll_at(20261220),
        0,
        "时钟/时区回退到旧日期：旧日行里是已计过的累计，只重建基线，不能整行再计一次"
    );
    fixture(&path, 20261220, 27);
    assert_eq!(
        ime.poll_at(20261220),
        2,
        "回退之后同一旧日的新增长从回退那一拍的基线起算"
    );
    fixture(&path, 20261221, 7);
    assert_eq!(
        ime.poll_at(20261221),
        0,
        "时钟恢复回已经计过的次日：不能把该日已计入的 7 个字整笔再算一次"
    );
    fixture(&path, 20261221, 10);
    assert_eq!(
        ime.poll_at(20261221),
        3,
        "恢复回该日后停在同一日的新增长仍按恢复后的基线计"
    );

    // 增补归属闸：只在连续两拍同一不支持应用、且该拍有正增量时才采用。
    use super::ime::should_credit_ime_delta;
    assert!(should_credit_ime_delta(Some("Weixin.exe"), "Weixin.exe", 2));
    assert!(
        !should_credit_ime_delta(None, "Weixin.exe", 2),
        "切入后的首拍不采用"
    );
    assert!(
        !should_credit_ime_delta(Some("Weixin.exe"), "mCloud.exe", 2),
        "换了应用不采用"
    );
    assert!(
        !should_credit_ime_delta(Some("Weixin.exe"), "Weixin.exe", 0),
        "无增量当然不记"
    );

    // 空闲拍攒下的增量：读拍之前只累加、不丢；暂停才清空。
    use super::ime::ImePending;
    let mut pending = ImePending::default();
    pending.add(0);
    pending.add(2);
    pending.add(3);
    assert_eq!(pending.take(), 5, "空闲拍攒下的增量不能在下一读拍前丢");
    assert_eq!(pending.take(), 0, "取走一次就清空");
    pending.add(u64::MAX);
    pending.add(5);
    assert_eq!(pending.take(), u64::MAX, "饱和累加不绕回");
    pending.add(7);
    pending.clear();
    assert_eq!(pending.take(), 0, "暂停要丢掉暂停期间的增量");

    // 库不存在：只读打开失败返回 0，绝不创建文件。
    let mut absent = MetasequoiaCjk::new(missing.clone());
    assert_eq!(absent.poll_at(20261220), 0);
    assert!(!missing.exists(), "增补不得创建/改写水杉统计库");

    let _ = std::fs::remove_file(&path);
}

/// PID 复用：旧应用退出后新应用拿到同一 PID，焦点元素已换但 `pid == last_pid`。
/// 进程名快照未过 30 秒时不能沿用旧名字，否则新应用输入的字会记到旧应用名下。
#[test]
fn focus_element_change_forces_process_name_refresh_even_with_same_pid() {
    use super::capture::should_force_process_refresh;
    assert!(
        should_force_process_refresh(false, false),
        "换了焦点元素（哪怕 PID 恰好相同）必须刷新进程名快照"
    );
    assert!(should_force_process_refresh(true, true), "换进程当然要刷新");
    assert!(
        !should_force_process_refresh(false, true),
        "同一焦点元素且 PID 未变仍走节流缓存，不每拍枚举进程"
    );

    let src = include_str!("capture.rs").replace("\r\n", "\n");
    let at = src
        .find("let force = should_force_process_refresh(pid != last_pid, same_element);")
        .expect("capture 主循环没有把焦点变化接进刷新裁决");
    let tail = &src[at..];
    assert!(
        tail.contains("process_name(pid, force)"),
        "算出了 force 却没交给 process_name"
    );
}

/// 空闲拍（`!read_due`）没有读焦点：不能把上一次 NoPattern 的归属状态清掉，也不能在
/// 这里把本拍轮询到的水杉增量用掉——否则「普通键入超过 3 秒后鼠标点候选上屏」的
/// 那批字会永久漏计。取增量必须发生在这之后的读拍里。
#[test]
fn idle_ticks_keep_the_ime_delta_and_attribution_until_a_read_tick() {
    let src = include_str!("capture.rs").replace("\r\n", "\n");
    let idle_at = src
        .find("if !read_due {")
        .expect("capture 主循环里的空闲拍分支不见了");
    let idle_end = src[idle_at..]
        .find("continue;")
        .map(|n| idle_at + n)
        .expect("空闲拍分支没有收尾");
    let idle_branch = &src[idle_at..idle_end];
    assert!(
        !idle_branch.contains("ime_unreadable_app = None"),
        "空闲拍不能清掉水杉增量的归属状态: {idle_branch}"
    );
    assert!(
        !idle_branch.contains("ime_delta"),
        "空闲拍不能把轮询到的增量在这里用掉: {idle_branch}"
    );
    let before = &src[..idle_at];
    assert!(
        before.contains("ime_pending.add("),
        "轮询到的增量必须先存进 ime_pending"
    );
    assert!(
        src[idle_end..].contains("let ime_delta = ime_pending.take();"),
        "读拍要从 ime_pending 一次取走积下的增量"
    );
    assert!(
        src.contains("ime_pending.clear();"),
        "暂停分支要清掉暂停期间的增量"
    );
    // 读拍取走的那一份要真的交到 NoPattern 分支的归属闸上。
    let credit = &src[src
        .find("should_credit_ime_delta(")
        .expect("NoPattern 分支的归属闸不见了")..];
    assert!(
        credit.contains("ime_delta,"),
        "取走的增量要交给 should_credit_ime_delta"
    );
}

/// 开机不足 10 秒时 `Instant::now() - Duration` 会下溢 panic（release 是 panic=abort，
/// 开机自启会直接崩进程）。采集线程的首拍「该读」必须用 Option 表达，不能伪造过去的时刻。
/// 同族告诫见 listener/mod.rs、app_stats.rs 与 db/queries/years.rs。
#[test]
fn capture_main_never_fabricates_a_past_instant_at_startup() {
    let src = include_str!("capture.rs").replace("\r\n", "\n");
    let code: Vec<&str> = src
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .collect();
    assert!(
        !code
            .iter()
            .any(|l| l.contains("Instant::now() -") || l.contains("Instant::now()-")),
        "capture.rs 不允许从 Instant::now() 减去 Duration：开机时间不足时会下溢 panic"
    );
    assert!(
        src.contains("let mut last_read_at: Option<Instant> = None;"),
        "首拍读取状态要用 None，而不是 Instant::now() - 10s"
    );
}

/// 暂停/恢复与写库故障交叉时的状态：恢复后不能一直停在 Paused（界面说已暂停、
/// 线程其实已经恢复采集），也不能把尚未恢复的写库故障盖成 Active。
#[cfg(windows)]
#[test]
fn resuming_after_a_write_fault_restores_the_real_status() {
    use crate::hanzi::CaptureStatus;
    assert_eq!(
        super::capture::status_after_resume(None),
        CaptureStatus::Active,
        "没故障时恢复要回到 Active"
    );
    assert_eq!(
        super::capture::status_after_resume(Some("写入汉字统计库失败：磁盘满")),
        CaptureStatus::Unavailable("写入汉字统计库失败：磁盘满".to_string()),
        "写库故障未恢复时要保留 Unavailable 与原因"
    );
    let src = include_str!("capture.rs").replace("\r\n", "\n");
    assert!(
        src.contains("if std::mem::take(&mut status_paused) {")
            && src.contains("set_capture_status(status_after_resume(write_fault.as_deref()));"),
        "非暂停分支必须检测到刚离开暂停并还原真实状态，不能继续挂着 Paused"
    );
}

// ---------- 空闲等待：输入叫醒与超时兜底（Windows 事件原语） ----------

#[cfg(windows)]
#[test]
fn a_wake_signal_returns_from_idle_wait_before_the_timeout() {
    use super::capture::{new_wake_event, wait_on_event};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::SetEvent;

    let event = new_wake_event().expect("创建叫醒事件");
    let raw = event.0 as isize;
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        // HANDLE 不要求跨线程 Send：测试只把它的原值搬过去，在另一条线程上 signal。
        unsafe { SetEvent(HANDLE(raw as *mut core::ffi::c_void)).expect("SetEvent") };
    });
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    wait_on_event(Duration::from_secs(3), &stop, Some(event));
    let waited = start.elapsed();
    signaler.join().expect("signal 线程正常结束");
    let _ = unsafe { CloseHandle(event) };
    assert!(
        waited < Duration::from_millis(1_000),
        "事件到了就该醒，不能睡满 3 秒超时：实际等了 {waited:?}"
    );
}

#[cfg(windows)]
#[test]
fn an_unsignaled_idle_wait_still_times_out() {
    use super::capture::{new_wake_event, wait_on_event};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::CloseHandle;

    let event = new_wake_event().expect("创建叫醒事件");
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    wait_on_event(Duration::from_millis(120), &stop, Some(event));
    let waited = start.elapsed();
    let _ = unsafe { CloseHandle(event) };
    assert!(
        waited >= Duration::from_millis(80),
        "没有 signal 时不能提前返回：实际等了 {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(2),
        "没有 signal 时也必须在超时后返回：实际等了 {waited:?}"
    );
}
