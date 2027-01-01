use super::*;

/// 管理页底栏与弹窗标题同一条尺子：读失败时不许再念「0 条」。
#[test]
fn the_clipboard_footer_count_never_turns_a_failed_read_into_zero() {
    assert_eq!(footer_count(0, true), "读不出来");
    assert_eq!(footer_count(0, false), "0 条", "真没记录才念 0");
    assert_eq!(footer_count(37, false), "37 条");
}

/// 独立的点击区一律 ≥24 DIP；行内那几颗受行高限制，钉它们不越出行。
#[test]
fn standalone_controls_are_at_least_24_dip_tall() {
    for (name, r) in [
        ("视图页签", visible_tabs(true)[0].1),
        (
            "排行筛选胶囊",
            rank_pills(rect(0.0, 208.0, 900.0, 600.0))[0],
        ),
        ("周期药丸", period_pills()[0].1),
    ] {
        assert!(
            r.bottom - r.top >= 24.0,
            "{name} 只有 {} 高，鼠标点得手酸",
            r.bottom - r.top
        );
    }
    // 常量比较在编译期就能算出来，但这条腿要的是"别被改回去"。
    #[allow(clippy::assertions_on_constants)]
    {
        assert!(PV_TABLE_ROW_H >= 24.0, "插件表格行太矮");
    }
    let r = hotkey_btn_rect(rect(700.0, 260.0, 150.0, 26.0));
    assert!(
        r.bottom - r.top >= 24.0,
        "热键清空那颗只有 {} 高",
        r.bottom - r.top
    );
    // 行内按钮：高度只许占满那一行，不许压到邻行。
    let card = rect(0.0, 0.0, 900.0, 600.0);
    let g = table_geom(card);
    for (name, r) in [
        ("改名", rename_button(&g, g.list_top)),
        ("恢复", restore_button(&g, g.list_top)),
    ] {
        assert!(
            r.bottom - r.top >= 22.0,
            "{name} 太矮：{}",
            r.bottom - r.top
        );
        assert!(
            r.top >= g.list_top && r.bottom <= g.list_top + g.row_h,
            "{name} 越出了自己那一行"
        );
    }
}

/// 值列右锚：宽窗贴着卡片右边，窄窗先保住说明那一列。
#[test]
fn the_settings_value_column_follows_the_window_width() {
    let a = settings_geom(960.0, 860.0);
    let b = settings_geom(1200.0, 860.0);
    assert_eq!(a.value_x, 960.0 - 32.0 - a.value_w - 24.0);
    assert_eq!(b.value_x, 1200.0 - 32.0 - b.value_w - 24.0);
    assert!(
        a.value_x + a.value_w <= 960.0 - 32.0,
        "960 下值框越过卡片右边"
    );
    assert!(b.value_x + b.value_w <= 1200.0 - 32.0);
    let r = settings_row_rect(&a, 960.0, a.list_top);
    let vb = value_box(&a, a.list_top, a.value_w);
    assert!(settings_note_w(r, vb.left) >= 120.0, "说明那一列被挤没了");
    // 配置行（150 宽）与基础行/操作行（80 宽）的值控件右沿必须落在同一条线上。
    let btn = value_box(&a, a.list_top, 80.0);
    assert_eq!(
        vb.right, btn.right,
        "设置行与基础行的值控件右沿没对齐：{} vs {}",
        vb.right, btn.right
    );
}

/// 设置页分组标题只画不点：命中要跳过它，否则标题会亮起来。
#[test]
fn settings_row_hit_skips_group_headers() {
    let g = settings_geom(960.0, 860.0);
    let items = vec![SItem::Header("数据操作"), SItem::Action(0)];
    let x = g.body_left + 10.0;
    assert!(
        settings_row_at(&items, &g, 960.0, 0, x, g.list_top + g.row_h * 0.5).is_none(),
        "分组标题不该算控件"
    );
    assert_eq!(
        settings_row_at(&items, &g, 960.0, 0, x, g.list_top + g.row_h * 1.5),
        Some((1, 1)),
        "标题下面那一行要能命中，且屏上行号是 1"
    );
}

/// 滑块比例、最短长度与"装得下不画"。
#[test]
fn the_scrollbar_thumb_is_a_fraction_of_the_track() {
    let track = rect(100.0, 0.0, 6.0, 200.0);
    assert!(scrollbar_thumb(track, 5, 10, 0).is_none(), "装得下不该画");
    let top = scrollbar_thumb(track, 40, 10, 0).expect("该画");
    assert!((top.bottom - top.top - 50.0).abs() < 0.01);
    assert_eq!(top.top, 0.0, "偏移 0 时滑块贴顶");
    let bottom = scrollbar_thumb(track, 40, 10, 30).expect("该画");
    assert!((bottom.bottom - 200.0).abs() < 0.01, "滚到底时滑块贴底");
    let tiny = scrollbar_thumb(track, 1000, 10, 0).expect("该画");
    assert!((tiny.bottom - tiny.top - 16.0).abs() < 0.01, "最短 16");
}

/// 轨道本身比「最短 16 px」还矮时，下限不能大于上限：旧写法 `clamp(16.0, h)` 在
/// 0 < h < 16 时直接 `assert!(min <= max)` panic，release 下 panic=abort 会整个退出。
#[test]
fn a_track_shorter_than_the_minimum_thumb_never_panics() {
    for h in [0.5f32, 8.0, 15.9] {
        let track = rect(100.0, 40.0, 6.0, h);
        let thumb = scrollbar_thumb(track, 100, 5, 0)
            .unwrap_or_else(|| panic!("轨道高 {h}：仍有内容可滚，该给一颗滑块"));
        assert!(
            thumb.top >= track.top && thumb.bottom <= track.bottom + 0.001,
            "轨道高 {h}：滑块越出轨道 {thumb:?}"
        );
        assert!(
            (thumb.bottom - thumb.top - h).abs() < 0.001,
            "轨道装不下 16 px 时滑块就应当占满整条轨道"
        );
    }
    assert!(
        scrollbar_thumb(rect(0.0, 0.0, 6.0, 0.0), 100, 5, 0).is_none(),
        "零高轨道本来就不画"
    );
}

/// 拖滑块换算偏移：夹在 [0, 总数-一屏] 里，按下点的那一点手感不跳。
#[test]
fn dragging_the_thumb_maps_to_rows_and_stays_in_range() {
    let track = rect(0.0, 0.0, 6.0, 200.0);
    let d = ScrollDrag {
        lane: ScrollLane::Table,
        track,
        thumb_h: 20.0,
        grab: 10.0,
        total: 100,
        visible: 10,
    };
    assert_eq!(scroll_offset_for_y(&d, 10.0), 0, "按在滑块原处不该滚");
    assert_eq!(scroll_offset_for_y(&d, 190.0), 90, "拖到底 = 最大偏移");
    assert_eq!(scroll_offset_for_y(&d, -500.0), 0, "拖出上界要夹住");
    assert_eq!(scroll_offset_for_y(&d, 5000.0), 90, "拖出下界要夹住");
}

/// 清理确认：取消在左、命中判定与默认结局一致。
#[test]
fn the_cleanup_confirmation_defaults_to_cancel() {
    let (dialog, buttons) = cleanup_prompt_geometry(1200.0, 860.0);
    assert!(buttons[0].left < buttons[1].left, "取消要在左边");
    for b in buttons {
        assert!(
            b.left >= dialog.left && b.right <= dialog.right,
            "按钮跑出框"
        );
        assert!(b.bottom <= dialog.bottom, "按钮跑出框");
    }
    let mid = |r: D2D_RECT_F| ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
    let (cx, cy) = mid(buttons[0]);
    assert!(
        !cleanup_choice_at(dialog, buttons, cx, cy),
        "点取消不算执行"
    );
    let (cx, cy) = mid(buttons[1]);
    assert!(
        cleanup_choice_at(dialog, buttons, cx, cy),
        "点危险按钮才算执行"
    );
    assert!(
        !cleanup_choice_at(dialog, buttons, dialog.left + 8.0, dialog.top + 8.0),
        "框内空白什么都不做"
    );
    assert!(
        !cleanup_choice_at(dialog, buttons, 0.0, 0.0),
        "点遮罩 = 取消"
    );
}

/// 应用榜截断时把"只列了前 N 个"摆出来；别的屏不借这句。
#[test]
fn a_truncated_app_ranking_says_how_many_were_left_out() {
    let mut s = Snapshot {
        data_home: "C:\\data".to_string(),
        apps: vec![("a".to_string(), 10)],
        app_rows_total: 1,
        ..Default::default()
    };
    let foot = table_footer_text(&s, "应用时长", 1);
    assert!(!foot.contains("只列了前"), "没截断不该多一句: {foot}");
    s.app_rows_total = 250;
    let foot = table_footer_text(&s, "应用时长", 1);
    assert!(
        foot.contains("只列了前 1 个") && foot.contains("250"),
        "截断要同时念两个数: {foot}"
    );
    let keys = table_footer_text(&s, "按键统计", 0);
    assert!(!keys.contains("只列了前"), "键鼠那一屏不借这句: {keys}");
}

/// 插件视图里"亮着的格子"必须正好是"点得动的格子"。
#[test]
fn plugin_targets_are_the_parts_that_claim_clicks() {
    use focusflow_core::ui_model::{PluginView, Widget};
    let view = PluginView {
        title: "t".to_string(),
        widgets: vec![
            Widget::Button {
                id: "go".to_string(),
                text: "去".to_string(),
                disabled: false,
                modal: None,
                sel: false,
                group: String::new(),
            },
            Widget::Table {
                headers: vec!["a".to_string()],
                rows: vec![vec!["x".to_string()]],
                ids: vec!["7".to_string()],
                actions: vec![("edit_".to_string(), "编辑".to_string())],
                group: String::new(),
                onselect: String::new(),
            },
        ],
    };
    let clip = rect(0.0, 0.0, 800.0, 600.0);
    let ops = plugin_view_ops(&view, clip, 0.0, &HashMap::new());
    let targets = pv_targets_of(&ops);
    assert!(targets.iter().any(|t| !t.row), "按钮/行内按钮没进目标表");
    assert!(targets.iter().any(|t| t.row), "表格行没进目标表");
    for t in &targets {
        let cx = (t.rect.left + t.rect.right) / 2.0;
        let cy = (t.rect.top + t.rect.bottom) / 2.0;
        assert!(
            pv_claiming_op_in(&ops, clip, cx, cy).is_some(),
            "亮着的格子点下去没人认领: {t:?}"
        );
    }
    assert!(
        pv_target_on(&targets, clip, -50.0, 10.0).is_none(),
        "可见区之外不该亮"
    );
}

/// 键盘焦点：Tab 走整张表，上下键只在同组里绕。
#[test]
fn keyboard_focus_moves_inside_a_group_or_across_the_whole_page() {
    let groups = [0u8, 0, 1, 2, 2, 2];
    assert_eq!(kbd_next(&groups, None, 1, false), Some(0));
    assert_eq!(kbd_next(&groups, None, -1, false), Some(5));
    assert_eq!(
        kbd_next(&groups, None, 1, true),
        Some(3),
        "上下键从本页开始，不从周期药丸开始"
    );
    assert_eq!(
        kbd_next(&[0u8, 1], None, 1, true),
        None,
        "本页没有可停的格子时上下键什么都不做"
    );
    assert_eq!(
        kbd_next(&groups, Some(5), 1, false),
        Some(0),
        "Tab 绕回开头"
    );
    assert_eq!(kbd_next(&groups, Some(0), -1, false), Some(5));
    assert_eq!(kbd_next(&groups, Some(0), -1, true), Some(1), "本组绕回");
    assert_eq!(kbd_next(&groups, Some(3), 1, true), Some(4));
    assert_eq!(
        kbd_next(&groups, Some(5), 1, true),
        Some(3),
        "列表末行绕回本组首行"
    );
    assert_eq!(kbd_next(&groups, Some(2), 1, true), Some(2), "组里只有一格");
    assert_eq!(kbd_next(&[], None, 1, false), None);
}

/// 可滚动列表的焦点表必须含全部行，焦点越出视口时滚动位置要跟上 —— 否则上下键
/// 在末个可见行就绕回首行，第二屏起的行键盘永远够不到。
#[test]
fn keyboard_focus_table_covers_every_row_of_a_scrollable_list() {
    let rows = kbd_list_rows(40, 0);
    assert_eq!(rows.len(), 40, "第一屏之外的行也必须进焦点表");
    assert_eq!(rows[0], (0, 0));
    assert_eq!(rows[39], (39, 39), "第 40 行也要在表里");
    let rows = kbd_list_rows(40, 20);
    assert_eq!(rows.len(), 40);
    assert_eq!(rows[0], (0, -20), "滚出上方后屏上相对位置为负");
    assert_eq!(rows[19], (19, -1));
    assert_eq!(rows[20], (20, 0));
    assert_eq!(rows[39], (39, 19), "滚出下方的行仍在表里");

    // 从第一屏最后一行（下标 13）继续按 ↓：焦点走到 14、15 行，scroll 必须跟着下滚。
    let max_rows = 14usize;
    let mut scroll = 0usize;
    for idx in [13usize, 14, 15] {
        scroll = scroll_to_show(scroll, idx, max_rows);
    }
    assert_eq!(scroll, 2, "下标 15 的行应把视口滚到 2（可见 2..16）");
    // 已在视口内不动；往上走出视口则滚到该行居顶；往下走出视口做最小滚动。
    assert_eq!(scroll_to_show(2, 3, max_rows), 2);
    assert_eq!(scroll_to_show(2, 15, max_rows), 2);
    assert_eq!(scroll_to_show(2, 16, max_rows), 3);
    assert_eq!(scroll_to_show(10, 3, max_rows), 3);
    assert_eq!(scroll_to_show(5, 3, 0), 5, "一屏 0 行时不改 scroll");
}

/// 接线守卫：设备/应用榜与设置页的焦点表要列全部行（含滚出视口的），
/// 应用排行行可点开详情也必须进表；kbd_scroll_to 要走纯函数并覆盖应用页。
#[test]
fn keyboard_focus_table_lists_all_rows_for_apps_devices_and_settings() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("pub(crate) fn kbd_items(")
        .expect("kbd_items 不见了");
    let end = at
        + prod[at..]
            .find("\n    }\n")
            .expect("kbd_items 函数体没收尾")
        + 6;
    let body = &prod[at..end];
    assert!(
        body.contains("V_APPS | V_DEVICES"),
        "应用排行行可点开详情，也必须进键盘焦点表"
    );
    assert!(
        body.contains("kbd_list_rows(count, scroll)"),
        "设备/应用列表要把全部行进焦点表"
    );
    assert!(
        !body.contains("scroll..count.min(scroll + g.max_rows)"),
        "又回到只列可见行的写法"
    );
    assert!(
        !body.contains("if i < scroll || i >= scroll + g.max_rows"),
        "设置页又只列可见行了"
    );
    let at = prod
        .find("pub(crate) fn kbd_scroll_to(")
        .expect("kbd_scroll_to 不见了");
    let end = at
        + prod[at..]
            .find("\n    }\n")
            .expect("kbd_scroll_to 函数体没收尾")
        + 6;
    let body = &prod[at..end];
    assert!(
        body.contains("scroll_to_show("),
        "kbd_scroll_to 应走 scroll_to_show"
    );
    assert!(
        body.contains("V_DEVICES | V_APPS"),
        "应用排行页也要能随键盘滚动"
    );
}

/// 键盘与右键复制的接线：光有函数名不算，得真的挂在消息循环上。
#[test]
fn keyboard_and_copy_are_wired_to_the_message_loop() {
    // 画这一页已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    for needle in [
        "app.handle_nav_key(hwnd, w.0)",
        "app.focus_search(hwnd)",
        "copy_text_to_clipboard(hwnd, &text)",
        "draw_tooltip(p, w, h, *cell, text)",
    ] {
        assert!(prod.contains(needle), "缺 {needle}");
    }
}
