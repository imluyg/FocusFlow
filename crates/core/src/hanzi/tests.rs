//! 汉字统计模块的纯逻辑与存储/页面用例（不依赖真实 UIA/按键钩子）。

use super::diff::diff_text;
use super::gate::{typed_han_in_change, KeySignals, ParagraphTracker, TYPING_FRESH_MS};
use super::han::{count_han, is_han};
use super::input::{
    classify_press, PressEffect, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN, PASTE_GUARD_MS,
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

// ---------- 4. 逐拍状态机 ----------

fn sig(now_ms: u64, typing_gen: u64, last_typing_key_ms: Option<u64>) -> KeySignals {
    KeySignals {
        now_ms,
        last_typing_key_ms,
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
use crate::ui_model::{PluginView, Widget};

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

fn select_value(view: &PluginView) -> Option<String> {
    view.widgets.iter().find_map(|w| match w {
        Widget::Select { field, value, .. } if field == "period" => Some(value.clone()),
        _ => None,
    })
}

#[test]
fn panel_shows_period_summary_charts_and_app_ranking() {
    use super::store::{db_path, ensure_schema, record_count};
    use chrono::{Duration, Local};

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

    // 今日：200 字，时段图 24 个点，应用排行两张行。
    let v = panel.view();
    assert_eq!(v.title, "汉字统计");
    assert_eq!(select_value(&v).as_deref(), Some("today"));
    assert_eq!(kv(&v, "今日字数").as_deref(), Some("200 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("1 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("200 字/天"));
    assert_eq!(kv(&v, "今日").as_deref(), Some("200 字"));
    assert_eq!(kv(&v, "历史累计").as_deref(), Some("550 字"));
    let cs = charts(&v);
    assert_eq!(cs.len(), 1);
    assert_eq!(cs[0].0.len(), 24);
    assert_eq!(cs[0].1.len(), 24);
    assert_eq!(cs[0].1[10], 120);
    assert_eq!(cs[0].1[11], 80);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 200);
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

    // 近 7 天：200 + 300 = 500（10 天前的 50 不算），逐日图 7 点 + 时段图 24 点。
    panel.set_field("period", "last7");
    let v = panel.view();
    assert_eq!(select_value(&v).as_deref(), Some("last7"));
    assert_eq!(kv(&v, "近 7 天字数").as_deref(), Some("500 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("2 天"));
    assert_eq!(kv(&v, "有记录日均").as_deref(), Some("250 字/天"));
    assert_eq!(kv(&v, "今日").as_deref(), Some("200 字"));
    assert_eq!(kv(&v, "历史累计").as_deref(), Some("550 字"));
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
    let ts = tables(&v);
    assert_eq!(ts[0].1[0][0], "chrome.exe");
    assert_eq!(ts[0].1[0][1], "420");
    assert_eq!(ts[0].1[0][2], "84.0%");
    assert_eq!(ts[0].1[1][1], "80");
    assert_eq!(ts[0].1[1][2], "16.0%");

    // 近 30 天：三天全含 → 550 字；逐日图 30 点。
    panel.set_field("period", "last30");
    let v = panel.view();
    assert_eq!(kv(&v, "近 30 天字数").as_deref(), Some("550 字"));
    assert_eq!(kv(&v, "有记录天数").as_deref(), Some("3 天"));
    let cs = charts(&v);
    assert_eq!(cs.len(), 2);
    assert_eq!(cs[0].0.len(), 30);
    assert_eq!(cs[0].1.iter().sum::<i64>(), 550);

    // 全部：数据到本月，逐月图；应用排行里出现 wechat.exe（10 天前那条）。
    panel.set_field("period", "all");
    let v = panel.view();
    assert_eq!(kv(&v, "全部字数").as_deref(), Some("550 字"));
    assert_eq!(kv(&v, "历史累计").as_deref(), Some("550 字"));
    let cs = charts(&v);
    assert_eq!(cs.len(), 1, "全部只画逐月趋势，不把整年混进 24 小时图");
    assert_eq!(cs[0].1.iter().sum::<i64>(), 550);
    assert!(!cs[0].0.is_empty());
    let ts = tables(&v);
    let apps: Vec<&str> = ts[0].1.iter().map(|r| r[0].as_str()).collect();
    assert!(apps.contains(&"wechat.exe"), "{apps:?}");

    // 页面可见文字里不出现任何被统计的原文/窗口内容（本页只拼数字与应用名）。
    let rendered_debug = format!("{:?}", v.widgets);
    assert!(!rendered_debug.contains("旧句子"));

    // 未知取值不改变当前周期。
    panel.set_field("period", "bogus");
    assert_eq!(select_value(&panel.view()).as_deref(), Some("all"));
    // 其它字段与本页无关，忽略。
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
    assert!(v.widgets.len() >= 4);
    assert!(!path.exists(), "只读页面不得为了出图创建空库");
    // 测试进程里采集线程从未启动：为 0 的今日/历史累计要写「采集未启动」，不能写 0 字冒充。
    let today = kv(&v, "今日").unwrap_or_default();
    assert!(
        today.contains("暂无") || today.contains('—'),
        "today={today}"
    );
    assert!(!today.starts_with('0'), "today={today}");
    let all = kv(&v, "历史累计").unwrap_or_default();
    assert!(!all.starts_with('0'), "all={all}");
    // 没有数据时不出误导性的排行表。
    assert!(tables(&v).is_empty());
}

#[test]
fn panel_skips_malformed_dates_instead_of_slicing_inside_utf8() {
    use super::store::{db_path, ensure_schema, record_count};

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("hanzi_panel_bad_day");
    let path = db_path();
    ensure_schema(&path).unwrap();
    // 库只由采集侧写时不会长这样；这里模拟手改/损坏行（7 字节处正好落在汉字中间，
    // 且日期排序落在今天之前，会真的进月度图的分支）。
    record_count(&path, "2025-1汉字", 8, "chrome.exe", 5).unwrap();
    let mut panel = HanziPanel::with_db_path(path);
    panel.set_field("period", "all");
    let v = panel.view();
    assert_eq!(kv(&v, "全部字数").as_deref(), Some("5 字"));
    let cs = charts(&v);
    assert_eq!(cs.len(), 1);
    assert!(cs[0].0.is_empty(), "坏日期不该变成月份标签: {:?}", cs[0].0);
    assert!(cs[0].1.is_empty());
    crate::db::connection::clear_aux_cache();
}
