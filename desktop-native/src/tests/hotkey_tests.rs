use super::*;

/// 一次按键只处理一次。Windows 的全局热键实现会先发 Pressed、松手后再发 Released；
/// 两条都当按下处理，就会"按一次触发两次"（弹窗开了又关、唤出窗开一下又藏）。
#[test]
fn a_hotkey_press_is_handled_once_not_twice() {
    assert!(hotkey_is_press(HotKeyState::Pressed));
    assert!(!hotkey_is_press(HotKeyState::Released));
}

/// 「备份完成」那一句话由两份独立的事实拼成，两半都要能被单独说出口。
///
/// 屏上以前只看 `failed`：拷贝前那批增量没等到（`missed_batch`）在界面上与"全都兜住"
/// 长得一模一样，而那份文件里其实少了最近几秒的按键。三条腿各钉一边：两份都干净＝原句
/// 一个字都不许多说、只少一批＝带上那半句、既有库没兜住又少一批＝两样都在（不许后者顶掉前者）。
#[test]
fn the_backup_line_says_both_what_missed_and_what_is_short() {
    let clean = backup_status_line(5, &[], &[], false);
    assert_eq!(
        clean, "备份完成：5 份",
        "两份都干净时一个字都不许多说：{clean}"
    );
    let short = backup_status_line(5, &[], &[], true);
    assert!(
        short.contains("5 份") && short.contains("最近几秒"),
        "少了最近一批要当场说出来：{short}"
    );
    let holes = backup_status_line(1, &["focusflow_2025.db".to_string()], &[], true);
    assert!(
        holes.contains("focusflow_2025.db") && holes.contains("最近几秒"),
        "两样毛病都要在屏上，不是后者盖掉前者：{holes}"
    );
    let partial = backup_status_line(1, &["device_stats".to_string()], &[], false);
    assert!(
        partial.contains("部分失败")
            && partial.contains("device_stats")
            && !partial.contains("最近几秒"),
        "没兜住的库要说，而这批没少就不许瞎说少了最近几秒：{partial}"
    );
    // 库全兜住了、只有目录条目列不出来：照样不许念「备份完成」
    let gapped = backup_status_line(
        3,
        &[],
        &["附属库发现：有 1 个条目列不出来".to_string()],
        false,
    );
    assert!(
        gapped.contains("部分失败") && gapped.contains("条目列不出来"),
        "目录没看全也是没兜住，必须在屏上点名：{gapped}"
    );
}

/// 配置写不进持久化队列那句"这次没落盘"必须带到状态行上。
///
/// 三条腿：①纯函数那一半钉**空串那一支也要**（写进去了就多一个字都不许说），
/// 只钉"出现过 `没写进` 三个字"的判据盯不到把 `Ok` 也念成出错的改法；
/// ②接线那一半钉落点数目；③**钉喂给它的是哪一次调用** —— 这一半是这一笔补上的：
/// `config::set` 恒回 `Ok(())`（它只改内存 + 叫醒去抖线程），把它的结局喂给
/// `config_write_note` 时那个 `Err` 分支是**死路**，屏上那句"这次没落盘"永远说不出口，
/// 而上一笔的判据照样绿。能落盘的只有当场走完 `save()` 的 `set_now`，
/// 所以形状要钉到那一个名字上（`arrange_data_move` 是另一条已经自己补了 save 的路，
/// 它的写法是 `cfg.set(...)` + 紧随的 `cfg.save()`，不在这三条判据的射程里，也不该在）。
#[test]
fn a_config_write_that_failed_is_said_out_loud() {
    assert_eq!(config_write_note("全局热键总开关", Ok(())), "");
    let said = config_write_note("全局热键总开关", Err("保存线程没了".to_string()));
    assert!(
        said.contains("全局热键总开关") && said.contains("保存线程没了"),
        "要说清是哪一样、为什么没落盘，实得: {said}"
    );
    assert!(
        said.contains("重启"),
        "还要说清这一句只到本次运行，否则用户以为改完了：{said}"
    );

    // O1.1：热键/托盘相关写点已拆到 `hotkey_tray.rs`，按次数的判据扫"不含 ui/"那份。
    let src = super::src_scan_util::prod_src_without_ui();
    let flat: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    for forbidden in [
        "let_=cfg.set(",
        "let_=focusflow_core::config::instance()",
        "::instance().set(",
    ] {
        assert_eq!(
            flat.matches(forbidden).count(),
            0,
            "又一处把写盘结局折掉了：{forbidden}"
        );
    }
    // 十三个用户手势的写点（总开关一颗 + 采集三条 + 开关行 + 值框提交 + 悬浮窗 + 看板页
    // + 主题 + 低内存渲染 + 热键那颗钮 + 按下录入 + 托盘「记录剪贴板」）各喂一次 `set_now`，
    // 加上定义那一行 = 十四处。
    assert_eq!(
        flat.matches("config_write_note(").count(),
        14,
        "落点数目变了，实得 {}",
        flat.matches("config_write_note(").count()
    );
    assert_eq!(
        flat.matches("set_now(").count(),
        14,
        "写点没都换成能问出结局的那一条调用（含内置页面排序的 gui.panel_order），实得 {}",
        flat.matches("set_now(").count()
    );
}

/// 接线腿：换视图那一支必须把热键录入态一起清掉。
///
/// 钉的是"与那一串状态清理同批"，不是"文件里出现过这句"——`capturing` 在 Esc、
/// 那颗 ✕、`start_edit_setting` 里也清，光数出现次数盯不到换页这一支。
/// 症状：录入提示画在设置页那一格里，换到别的页之后提示看不见、按键照旧被吞
/// （连 Esc 都不再收窗），用户只觉得"这个键怎么没反应了"。
#[test]
fn switching_view_clears_the_hotkey_capture_latch() {
    // O1.1：`switch_view` 搬到了 `app_input.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let flat: String = crate::src_scan_util::prod_src_without_ui()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    let needle = "self.view=i;self.scroll=0;self.sel=None;self.hover=None;\
             self.heat_hover=None;self.chart_hover=None;self.pv_select=None;\
             self.pv_modal=None;self.pv_hover=None;self.cleanup_confirm=false;\
             self.shot_cleanup=None;self.restore_confirm=None;self.cats_clear_armed=false;self.kbd_focus=None;self.tooltip_ready=false;self.tooltip_text=None;\
             self.capturing=None;"
        .replace(" ", "");
    assert_eq!(
        flat.matches(needle.as_str()).count(),
        1,
        "换视图那一支不再顺手清录入态（或被改写成两份）"
    );
}

/// 「他点过叉」与「这台机器没配过这一条」必须是两件事。
/// 混起来的症状很难看：全新安装里 `[hotkey]` 一行都没写，若按"值是空＝不注册"读，
/// 三条热键一条都不会挂上，而屏上连"未启用"都显示不出来（他没做过任何操作）。
#[test]
fn an_emptied_line_is_not_the_same_as_a_missing_one() {
    assert!(hotkey_off_of(true, ""), "有这一行且空 ⇒ 不注册");
    assert!(hotkey_off_of(true, "   "), "只有空白也算空");
    assert!(!hotkey_off_of(true, "ctrl+shift+f"), "有值 ⇒ 照值注册");
    assert!(
        !hotkey_off_of(false, ""),
        "文件里没这一行 ⇒ 用默认值，不是停用"
    );
}

/// 小钮只该挂在那几条绑定上：其它热键段的键（`enabled`）与别的段的行都不许有。
/// 挂错行的症状是"点了叉把某条不相干的配置清空了"。
#[test]
fn only_the_bindings_get_the_button() {
    assert_eq!(hotkey_slot("hotkey", "toggle_window"), Some(0));
    assert_eq!(hotkey_slot("hotkey", "snip"), Some(1));
    assert_eq!(hotkey_slot("hotkey", "snip_pin"), Some(2));
    assert_eq!(hotkey_slot("hotkey", "snip_annotate"), Some(3));
    assert_eq!(hotkey_slot("hotkey", "clipboard"), Some(4));
    assert_eq!(hotkey_slot("hotkey", "enabled"), None, "总开关不是绑定");
    assert_eq!(hotkey_slot("gui", "toggle_window"), None, "别的段不算");
}

/// 那颗钮必须还在值框**里面**：画与命中虽然共用一个函数，但函数本身写错
/// （比如跑到框外）时两处会一起错，只有几何断言能逮住。
#[test]
fn the_button_stays_inside_its_value_box() {
    let vb = rect(720.0, 100.0, 150.0, 26.0);
    let b = hotkey_btn_rect(vb);
    assert!(
        b.left >= vb.left && b.right <= vb.right,
        "小钮跑出值框了：{b:?}"
    );
    assert!(
        b.top >= vb.top && b.bottom <= vb.bottom,
        "小钮跑出值框了：{b:?}"
    );
    assert!(b.left - vb.left >= 60.0, "小钮不许压住框里那几个字");
}

/// 录入侧生成的每一种串，都必须能被注册侧那台解析器认回来。
/// `key_name` 那张表是手抄的，抄错一个名字的症状是"录进去一个注册不上的串"，
/// 而那只有在他按下那一键之后才看得见 ⇒ 拿全量枚举钉，不挑几个样本。
#[test]
fn every_generated_combo_parses_back() {
    let mut n = 0;
    let mut bad: Vec<String> = Vec::new();
    // 修饰位固定按 ctrl：要验的是**主键名字**抄得对不对，16 种修饰组合只会把同一处
    // 错报 16 遍。修饰那四个写法由 `combo_from_key` 那条次序断言看着。
    for vk in 0x08..=0xDEu32 {
        let Some(s) = combo_from_key(vk, true, false, false, false) else {
            continue;
        };
        n += 1;
        if parse_combo(&s).is_none() {
            bad.push(s);
        }
        // 加上 alt/shift/super 那一圈也要能解析（名字表里 ctrl 与它们拼出来的串不同形）。
        for mods in 1..16u8 {
            if let Some(t) = combo_from_key(
                vk,
                mods & 1 != 0,
                mods & 2 != 0,
                mods & 4 != 0,
                mods & 8 != 0,
            ) {
                if parse_combo(&t).is_none() {
                    bad.push(t);
                }
            }
        }
    }
    // 一次跑完把**所有**对不上的名字念出来：逐条 assert 只露出第一个，而手抄那张表与
    // 解析器名字表之间的差异是一批，不是一个。
    bad.sort();
    bad.dedup();
    assert!(bad.is_empty(), "这些生成的串解析不回来：{bad:?}");
    assert!(
        n > 60,
        "只枚举到 {n} 个可录主键，像是 key_name 那张表没被走到"
    );
}

/// 三种"不该录上"的形态：裸键（会把那个键在整个系统里吞掉）、只按修饰键（还在等）、
/// Esc（它是取消录入那个手势）。外加一条正向锚：顺序必须是 ctrl+alt+shift+win+主键。
#[test]
fn capture_refuses_bare_keys_modifiers_and_esc() {
    assert!(
        combo_from_key(0x41, false, false, false, false).is_none(),
        "裸 A 不许当全局热键"
    );
    assert!(
        combo_from_key(0x11, true, false, false, false).is_none(),
        "只按 Ctrl 不算一击（哪怕同时按下了 Ctrl 自己）"
    );
    assert!(
        combo_from_key(0x1B, true, true, true, true).is_none(),
        "Esc 永远不当主键"
    );
    assert_eq!(
        combo_from_key(0x70, true, true, true, false).as_deref(),
        Some("ctrl+alt+shift+f1"),
        "次序漂了屏上、文件里、日志里就要多出一把对不齐的账"
    );
    assert_eq!(capture_refusal(0x11), Some("只按修饰键不算一个组合"));
    assert_eq!(capture_refusal(0x1B), None, "Esc 是取消，不是拒绝");
}

/// 那一格跟着**注册结果**走：哪一条真在占全局键，显示就该是"开"。
/// 以前它只数了唤出与截图两条 —— 只有标注那条注册上时屏上写"关"，而那颗键确实在被占用。
#[test]
fn the_row_follows_what_actually_registered() {
    let one = parse_combo("ctrl+f1");
    assert!(one.is_some(), "夹具那串组合要能解析");
    assert!(
        !hotkeys_on_after_boot([&None, &None, &None, &None, &None]),
        "一条都没注册上就该显示关"
    );
    assert!(
        hotkeys_on_after_boot([&None, &None, &None, &one, &None]),
        "只有进标注那条注册上也得显示开：这一格以前漏算了进标注那条"
    );
    assert!(hotkeys_on_after_boot([&one, &None, &None, &None, &None]));
    assert!(hotkeys_on_after_boot([&None, &one, &None, &None, &None]));
    assert!(hotkeys_on_after_boot([&None, &None, &one, &None, &None]));
    assert!(hotkeys_on_after_boot([&None, &None, &None, &None, &one]));
}

/// 总开关显示的「开/关」与点击后的目标必须同源：逐条清空（或开机全被占用）后
/// 实际注册为 0、屏上是「关」，此时点击要按「关→开」去尝试重注册并写 enabled=true，
/// 不能翻一个陈旧内部 bool 把配置反向写成关闭。
#[test]
fn the_master_switch_toggle_follows_the_registered_state_it_displays() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let paint_at = src
        .find("hotkey_on: hotkeys_registered([")
        .expect("设置页总开关不再由实际注册句柄推导");
    let _ = paint_at;
    let at = src
        .find("pub(crate) fn toggle_hotkey(&mut self, hwnd: HWND)")
        .expect("toggle_hotkey 不见了");
    let body = &src[at..at + src[at..].find("\n    }").expect("toggle_hotkey 没收尾")];
    assert!(
        body.contains("let shown_on = hotkeys_registered([")
            && body.contains("self.hotkeys_on = !shown_on;"),
        "总开关点击仍从内部旧 bool 翻转，而不是从屏上显示的注册结果取反"
    );
    assert!(
        !body.contains("self.hotkeys_on = !self.hotkeys_on;"),
        "不得再拿陈旧的 hotkeys_on 直接取反"
    );
    assert!(
        body.contains("if self.hotkeys_on { \"true\" } else { \"false\" }"),
        "写盘的 enabled 要跟点击后的目标一致"
    );
}

/// 总开关决定开机挂哪几条：关掉 ⇒ 一条都不占全局键；打开 ⇒ 五条，而且顺序就是
/// `make_hotkeys` 里落进 toggle / snip / pin / annotate / clipboard 五个字段的顺序
/// （下标对应，错一位的症状是"按截图键把主窗口唤出来了"）。
#[test]
fn the_switch_decides_which_combos_boot() {
    assert!(
        combo_keys(false, true).is_empty(),
        "开关关掉就该一条都不注册"
    );
    assert_eq!(
        combo_keys(true, true),
        &COMBO_KEYS[..],
        "开机清单与顺序：0=唤出、1=松手即存、2=并贴图、3=进标注、4=剪贴板"
    );
    assert_eq!(
        combo_keys(true, false),
        &COMBO_KEYS[..4],
        "剪贴板记录关掉时第 5 条不占用全局键"
    );
}

/// 总开关的默认值必须是"开"。这条以前写的是 `false`，而那时启动侧没人读它，
/// 所以谁都没察觉；现在它被读了，默认值就直接决定新装的人按不按得出热键。
#[test]
fn the_hotkey_switch_defaults_to_on() {
    let defaults = focusflow_core::config::default_config();
    let enabled = defaults
        .get("hotkey")
        .and_then(|h| h.get("enabled"))
        .map(|s| s.as_str());
    assert_eq!(
        enabled,
        Some("true"),
        "[hotkey] enabled 的默认值不是开 ⇒ 随包配置里没有这一行的人一装好就没有热键"
    );
}

/// 接线腿：开机与运行中重注册两条路必须共用 `combo_keys` 那一枚清单，不许再在调用处
/// 把键名写成字面量——抄漏一条的症状是"开关明明关掉了，还剩一条键在占全局"。
#[test]
fn both_hotkey_paths_share_one_combo_list() {
    let src = super::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let call = ["combo_keys", "("].concat();
    assert_eq!(
        prod.matches(call.as_str()).count(),
        3,
        "一处定义 + 开机与重注册两处调用，数量变了说明接线动过"
    );
    // 调用形态这一半查的是"每一处注册调用都从清单里取 key"：写字面量的形状＝某一条
    // 不受总开关管，而编译器与上面的数量判据都不会响（第一版按"整个生产段里
    // `snip_annotate` 只许出现一次"来查，量到 4 次——设置页那几行也在按名字读配置，
    // 那条判据根本不是它要防的东西，改成逐行看调用）。
    let reg = ["register_combo", "("].concat();
    let mut calls = 0;
    for line in prod.lines() {
        let t = line.trim_start();
        if !t.contains(reg.as_str()) {
            continue;
        }
        // O1.1：`register_combo` 的定义已拆到 `hotkey_tray.rs`，可见性前缀也要认。
        if t.starts_with("fn ") || t.starts_with("pub(crate) fn ") || t.starts_with("pub fn ") {
            continue; // 定义那一行不算调用
        }
        calls += 1;
        assert!(
            t.contains("key") && !t.contains('"'),
            "注册调用必须递进清单里的那枚 key，不许写死名字：{t}"
        );
    }
    assert_eq!(
        calls, 2,
        "开机与运行中重注册各一处调用，数量变了说明接线动过"
    );
}

/// 设置页里显示的就是核心默认值，注册时解析的也是它：默认值解析不了 = 一开机就分叉。
#[test]
fn the_core_defaults_parse_into_hotkeys() {
    let defaults = focusflow_core::config::default_config();
    let hotkey = defaults.get("hotkey").expect("核心默认里有 [hotkey] 段");
    for key in ["toggle_window", "snip", "snip_pin", "snip_annotate"] {
        let raw = hotkey
            .get(key)
            .unwrap_or_else(|| panic!("[hotkey] 默认缺 {key}"));
        assert!(
            parse_combo(raw).is_some(),
            "默认组合 {key} = {raw:?} 解析不了，设置页显示的值和注册的键会分叉"
        );
    }
}

/// 判重按解析结果比，不按字符串：换个写法（control / ctrl、多加空格）也是同一条键。
#[test]
fn the_same_combo_is_detected_across_spellings() {
    assert_eq!(
        parse_combo("ctrl+shift+f"),
        parse_combo("control + shift + f"),
        "ctrl 与 control 应当算同一个修饰键"
    );
    let why = combo_check(
        "control+shift+f",
        &[
            ("唤出窗口热键", "ctrl+shift+f"),
            ("标注截图热键", "shift+f2"),
        ],
    )
    .expect("换写法躲不掉判重");
    assert!(why.contains("占用"), "要说清被谁占用：{why}");
    assert!(why.contains("唤出窗口热键"), "要点名另一条的中文名：{why}");
}

#[test]
fn two_different_combos_are_accepted() {
    assert_eq!(
        combo_check(
            "shift+f2",
            &[
                ("唤出窗口热键", "ctrl+shift+f"),
                ("区域截图热键", "shift+f1")
            ]
        ),
        None
    );
    assert_eq!(
        combo_check(
            "ctrl+alt+9",
            &[
                ("唤出窗口热键", "ctrl+shift+f"),
                ("区域截图热键", "shift+f1")
            ]
        ),
        None
    );
    // 三个修饰键也算一个合法组合，别把它当坏值拒了。
    assert!(parse_combo("ctrl+shift+alt+f").is_some());
}

/// 裸键能解析成 HotKey，但注册上去会在整个系统里吞掉那个键，必须当坏值拒掉。
#[test]
fn a_bare_key_is_refused_and_explained() {
    assert_eq!(parse_combo("f1"), None, "裸键 f1 不该当成可用的全局热键");
    for bad in [
        "",
        "   ",
        "f1",
        "ctrl+shift",
        "ctrl++f",
        "shift+f1+f2",
        "乱码",
    ] {
        let why = combo_check(bad, &[("区域截图热键", "shift+f1")])
            .unwrap_or_else(|| panic!("{bad:?} 应该被拒"));
        assert!(
            why.contains("修饰键"),
            "{bad:?} 的说明要给能照写的格式：{why}"
        );
    }
}
