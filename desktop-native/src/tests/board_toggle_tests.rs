use super::*;

/// 默认关：新装（或配置里没写这一行）时第一屏是键鼠排行。
#[test]
fn the_shipped_default_hides_the_board() {
    let defaults = focusflow_core::config::default_config();
    assert_eq!(
        defaults
            .get("gui")
            .and_then(|s| s.get("show_board"))
            .map(String::as_str),
        Some("false"),
        "新装默认应当关掉看板页"
    );
}

/// 关掉看板是整格消失、后面的往前挪，而不是留一个隐形空位。
#[test]
fn hiding_the_board_drops_one_tab_and_shifts_the_rest_left() {
    let shown = visible_tabs(true);
    assert_eq!(shown.len(), 9);
    assert_eq!(shown[0].0, V_BOARD);
    assert_eq!(shown[0].1.left, 16.0);
    assert_eq!(shown[1].0, V_KEYS);
    assert_eq!(shown[1].1.left, 100.0);

    let hidden = visible_tabs(false);
    assert_eq!(hidden.len(), 8);
    assert_eq!(hidden[0].0, V_KEYS);
    assert_eq!(hidden[0].1.left, 16.0);
    assert_eq!(hidden[7].0, V_SETTINGS);
    assert_eq!(hidden[7].1.left, 16.0 + 7.0 * 84.0);
    assert_eq!(hidden[3].0, V_ANALYTICS);
    assert_eq!(hidden[4].0, V_HANZI, "汉字统计紧跟分析页，是一级页签");
    assert!(
        hidden.iter().all(|(view, _)| *view != V_BOARD),
        "看板关了还留在页签表里"
    );
    for (_, r) in shown.iter().chain(hidden.iter()) {
        assert_eq!(r.top, TAB_ROW_TOP);
        assert_eq!(r.bottom, TAB_ROW_TOP + 26.0);
    }
}

/// 左右键只在可见页签里走，回绕也不能把隐藏的看板带回来。
#[test]
fn arrow_keys_walk_only_the_visible_tabs() {
    assert_eq!(nav_step(V_BOARD, 1, true), V_KEYS);
    assert_eq!(nav_step(V_KEYS, -1, true), V_BOARD);
    assert_eq!(nav_step(V_BOARD, -1, true), V_SETTINGS);
    assert_eq!(nav_step(V_SETTINGS, 1, true), V_BOARD);

    assert_eq!(nav_step(V_KEYS, 1, false), V_APPS);
    assert_eq!(nav_step(V_KEYS, -1, false), V_SETTINGS);
    assert_eq!(nav_step(V_SETTINGS, 1, false), V_KEYS);
    for at in visible_tabs(false) {
        for dir in [-1, 1] {
            assert_ne!(
                nav_step(at.0, dir, false),
                V_BOARD,
                "看板已隐藏，左右键却还能切到它"
            );
        }
    }
}

/// 开关那一行要真的在「常规」屏上，搜索「看板」也找得到。
#[test]
fn the_board_row_lives_under_regular_and_is_searchable() {
    assert!(BASIC_ROWS.contains(&Basic::Board), "看板页没排进设置页");
    assert_eq!(basic_cat(Basic::Board), 0, "看板页应归在常规");
    assert!(basic_label(Basic::Board).contains("看板"));
    let empty = Snapshot::default();
    assert!(
        settings_items(&empty, "", 0)
            .iter()
            .any(|i| matches!(i, SItem::Basic(Basic::Board))),
        "常规分类里没有看板页那一行"
    );
    assert!(
        settings_items(&empty, "看板", 4)
            .iter()
            .any(|i| matches!(i, SItem::Basic(Basic::Board))),
        "设置搜索「看板」找不到这一行"
    );
}

/// 画图、悬停、键盘焦点、点击四处必须读同一份坐标。
#[test]
fn all_four_tab_readers_use_the_same_geometry() {
    // O1.1：页签读者分散在 `main.rs` 与 `screen.rs`（draw_screen），扫「不含 ui」夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    for needle in [
        "for (view, r) in visible_tabs(self.board_on)",
        "for (_, r) in visible_tabs(self.board_on)",
        "for (view, tab) in visible_tabs(self.board_on)",
        "for (view, r) in visible_tabs(vs.board_on)",
    ] {
        assert!(prod.contains(needle), "页签读者没读同一份坐标：{needle}");
    }
    assert!(!prod.contains("fn view_tabs()"), "又长出一套私有页签坐标");
}

/// 开关看板会改变页签数量 ⇒ 键盘格下标整体挪位；开关那一支必须撤掉旧焦点。
#[test]
fn toggling_the_board_drops_a_stale_keyboard_focus_index() {
    // O1.1：看板开关搬到了 `app_actions.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod.find("fn toggle_board").expect("看板开关找不到了");
    let rest = &prod[start..];
    let end = rest
        .find("\n    }\n")
        .map(|i| i + "\n    }\n".len())
        .unwrap_or(rest.len());
    let body = &rest[..end];
    assert!(
        body.contains("self.kbd_focus = None;"),
        "页签数量变了，键盘焦点下标会指向相邻那一行"
    );
}
