use super::*;

#[test]
fn stats_cards_only_show_on_ranking_and_analytics_pages() {
    for v in [V_BOARD, V_HANZI, V_CLIPBOARD, V_PLUGINS, V_SETTINGS] {
        assert!(!cards_shown(v), "第 {v} 页不该画统计卡");
        assert_eq!(content_top(v), CONTENT_TOP_BARE);
    }
    for v in [V_KEYS, V_APPS, V_DEVICES, V_ANALYTICS] {
        assert!(cards_shown(v), "第 {v} 页应当画统计卡");
        assert_eq!(content_top(v), CONTENT_TOP_RANK);
    }
}

#[test]
fn the_tab_row_is_fixed_and_the_cards_fit_above_content() {
    for (_, r) in visible_tabs(true) {
        assert_eq!(r.top, TAB_ROW_TOP);
        assert_eq!(r.bottom, TAB_ROW_TOP + 26.0);
    }
    assert!(
        period_pills()[0].1.bottom < TAB_ROW_TOP,
        "周期药丸压在页签上"
    );
    assert_eq!(STATS_CARD_TOP + STATS_CARD_H, CONTENT_TOP_RANK - 10.0);
    for v in [V_BOARD, V_KEYS, V_APPS, V_DEVICES, V_ANALYTICS] {
        assert!(period_pills_visible(v), "第 {v} 页该有周期药丸");
    }
    for v in [V_HANZI, V_CLIPBOARD, V_PLUGINS, V_SETTINGS] {
        assert!(!period_pills_visible(v), "第 {v} 页没有周期数据");
    }
}

/// 键盘焦点表只收画得出来的药丸：没有周期数据的页不许留 6 个空白焦点格。
#[test]
fn keyboard_focus_skips_period_pills_that_are_not_drawn() {
    for v in [V_HANZI, V_CLIPBOARD, V_PLUGINS, V_SETTINGS] {
        assert!(
            nav_period_pills(v).is_empty(),
            "第 {v} 页不画周期药丸，焦点表里却还有 {} 格",
            nav_period_pills(v).len()
        );
    }
    for v in [V_BOARD, V_KEYS, V_APPS, V_DEVICES, V_ANALYTICS] {
        assert_eq!(
            nav_period_pills(v).len(),
            period_pills().len(),
            "第 {v} 页画了周期药丸，键盘也要停得过去"
        );
    }
}

#[test]
fn the_bare_pages_reclaim_the_stats_card_band() {
    let g = settings_geom(960.0, 480.0);
    assert_eq!(g.list_top, 172.0);
    assert!(g.max_rows >= 5, "480 高只看得到 {} 行", g.max_rows);
    let lay = clipboard_page::layout_for(960.0, 480.0);
    assert!(lay.rows >= 5, "剪贴板 480 高只剩 {} 行", lay.rows);
}

#[test]
fn the_board_top_cards_carry_the_landing_page_rows() {
    let l = board::layout(960.0, 480.0);
    assert_eq!(l.cards.len(), 2);
    assert_eq!(l.links.len(), 2);
    assert_eq!(l.rows[0].len(), board::TOP_N);
    assert!(l.cards[1].top <= 480.0 - 16.0);
}

/// 排行表内部那个 0/1/2 页签必须由 `view` 减掉起始下标得到。
/// 以前写的是 `view.min(2)`：设备页拿到「应用页」的下标去索引设备表，行数一多就 panic。
#[test]
fn the_table_tab_is_derived_from_the_view_index() {
    let prod = crate::src_scan_util::prod_src();
    assert!(prod.contains("let tab = vs.view.saturating_sub(V_KEYS);"));
    assert!(
        !prod.contains("let tab = vs.view.min(2);"),
        "排行页内部下标又在按旧顺序猜了"
    );
}
