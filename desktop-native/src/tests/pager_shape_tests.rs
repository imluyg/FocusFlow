use super::*;
use focusflow_core::ui_model::{PluginView, Widget};

fn pager_ops(page: i64, pages: i64, prev: &str, next: &str) -> Vec<POp> {
    let view = PluginView {
        title: "shape".to_string(),
        widgets: vec![Widget::Pager {
            page,
            pages,
            total: 12,
            prev_id: prev.to_string(),
            next_id: next.to_string(),
        }],
    };
    plugin_view_ops(&view, rect(0.0, 0.0, 800.0, 600.0), 0.0, &HashMap::new())
}

fn pager_buttons(ops: &[POp]) -> Vec<(&str, bool, D2D_RECT_F)> {
    ops.iter()
        .filter_map(|op| match op {
            POp::Button {
                id, disabled, rect, ..
            } => Some((id.as_str(), *disabled, *rect)),
            _ => None,
        })
        .collect()
}

/// 分页条必须是「一句读数 + 两颗真按钮」：`prev` / `next` 是插件声明的动作 id，
/// 从前整条被折成一条惰性标签（协议里的两个 id 被直接丢掉），记账本于是翻不了页。
#[test]
fn the_pager_bar_turns_the_declared_ids_into_clickable_buttons() {
    let ops = pager_ops(2, 3, "pg_prev", "pg_next");
    assert_eq!(ops.len(), 3, "一条读数 + 两颗按钮，实得 {} 条", ops.len());
    match &ops[0] {
        POp::Label { text, .. } => {
            assert!(text.contains("2 / 3"), "页码要在这一行里：{text}");
            assert!(text.contains("12"), "总条数要在这一行里：{text}");
        }
        _ => panic!("分页条第一格该是读数（POp::Label），不是别的控件"),
    }
    let buttons = pager_buttons(&ops);
    let ids: Vec<&str> = buttons.iter().map(|(id, ..)| *id).collect();
    assert_eq!(ids, ["pg_prev", "pg_next"], "按钮要照插件声明的 id 发动作");
    assert!(
        buttons.iter().all(|(_, disabled, _)| !disabled),
        "第 2 / 3 页两头都能翻，不该有禁用"
    );
    // 读数与按钮同一行，按钮从左往右排在读数右边（不是各占一行）。
    let label_top = match &ops[0] {
        POp::Label { rect, .. } => rect.top,
        _ => unreachable!(),
    };
    assert!(
        buttons
            .iter()
            .all(|(_, _, r)| (r.top - label_top).abs() < 12.0),
        "按钮与读数不在同一行：{:?}",
        buttons.iter().map(|(_, _, r)| r.top).collect::<Vec<_>>()
    );
    assert!(
        buttons[0].2.left < buttons[1].2.left,
        "上一页该在下一页左边"
    );
}

/// 首页的「上一页」、末页的「下一页」画成禁用（点了不发动作）；
/// 插件没给那一侧 id 时干脆不画 —— 三档不许折成同一颗可点的按钮。
#[test]
fn the_pager_buttons_go_inert_at_the_bounds_and_absent_when_unnamed() {
    let first_ops = pager_ops(1, 3, "pg_prev", "pg_next");
    let first = pager_buttons(&first_ops);
    assert_eq!(first.len(), 2);
    assert!(first[0].1, "首页的「上一页」要禁用");
    assert!(!first[1].1, "首页的「下一页」该能点");

    let last_ops = pager_ops(3, 3, "pg_prev", "pg_next");
    let last = pager_buttons(&last_ops);
    assert!(!last[0].1, "末页的「上一页」该能点");
    assert!(last[1].1, "末页的「下一页」要禁用");

    let next_only_ops = pager_ops(2, 3, "", "pg_next");
    let only_next = pager_buttons(&next_only_ops);
    assert_eq!(only_next.len(), 1, "没给 prev 的那一侧不画按钮");
    assert_eq!(only_next[0].0, "pg_next");
}

/// `row` 是横排：子控件从左往右排在同一行；放不下时换到下一行（而不是压在一起）。
///
/// 这一条对应的是屏上那一片「每个按钮各占一行」——布局不再把 `row` 当纵向堆。
#[test]
fn a_row_puts_its_children_side_by_side_and_wraps_when_the_line_is_full() {
    let child = |text: &str, id: &str| Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: None,
        sel: false,
        group: String::new(),
    };
    let view = PluginView {
        title: "row".to_string(),
        widgets: vec![Widget::Row {
            children: vec![
                child("甲", "a"),
                child("乙", "b"),
                Widget::Select {
                    field: "f".to_string(),
                    label: "分类".to_string(),
                    value: "全部".to_string(),
                    options: vec![],
                    refresh: false,
                },
            ],
        }],
    };
    let wide = plugin_view_ops(&view, rect(0.0, 0.0, 1000.0, 600.0), 0.0, &HashMap::new());
    let tops: Vec<f32> = wide.iter().map(|op| op.bounds().top).collect();
    let lefts: Vec<f32> = wide.iter().map(|op| op.bounds().left).collect();
    assert_eq!(wide.len(), 3, "三个子控件都该排出来");
    assert!(
        tops.iter().all(|t| (t - tops[0]).abs() < 0.01),
        "同一行必须同一高度：{tops:?}"
    );
    assert!(
        lefts[0] < lefts[1] && lefts[1] < lefts[2],
        "从左往右排：{lefts:?}"
    );
    // 横排里的输入框/下拉用紧凑档（标签 70 + 值框 150），不占纵排那 406 px。
    let field_w = wide[2].bounds().right - wide[2].bounds().left;
    assert!(
        (field_w - PV_ROW_FIELD_W).abs() < 0.01,
        "下拉那一格宽度是 {field_w}，应是 {PV_ROW_FIELD_W}"
    );

    // 窄窗：第三格放不下就换行，前两格仍同一行。
    let narrow = plugin_view_ops(&view, rect(0.0, 0.0, 300.0, 600.0), 0.0, &HashMap::new());
    assert_eq!(narrow.len(), 3);
    let n_tops: Vec<f32> = narrow.iter().map(|op| op.bounds().top).collect();
    assert!(
        (n_tops[0] - n_tops[1]).abs() < 0.01 && n_tops[2] > n_tops[1] + 1.0,
        "窄窗里第三格该换行：{n_tops:?}"
    );
}

/// 内置那两张长表（Edge 近 30 天、番茄历史 20 条）都必须整张画得出来：上限比它们小
/// 的话，表里永远只有前几行，而标题说的天数/条数照旧 —— 这是一处会"看着没问题"的少数据，
/// 只有把页面源码里那个数读出来对一下才盯得住（P5 之前这一针读的是随包 Lua）。
#[test]
fn the_table_row_cap_covers_the_shipped_long_tables() {
    let edge = include_str!("../../../crates/core/src/panels/edge.rs").replace(
        "
", "
",
    );
    let edge_days: usize = edge
        .split("edge_history::get_edge_history_counts(")
        .nth(1)
        .unwrap_or_else(|| panic!("Edge 页那处近 30 天读数找不到了：这条判据失去锚点"))
        .split(')')
        .next()
        .and_then(|n| n.trim().parse().ok())
        .expect("Edge 页那处天数的字面量读不出来");
    let pomo = include_str!("../../../crates/core/src/panels/pomodoro.rs").replace(
        "
", "
",
    );
    let history: usize = pomo
        .lines()
        .find_map(|l| l.trim().strip_prefix("const HISTORY_LIMIT: i64 = "))
        .and_then(|v| v.trim_end_matches(';').parse().ok())
        .expect("番茄页的 HISTORY_LIMIT 找不到了：这条判据失去锚点");
    for (who, rows) in [("Edge 趋势", edge_days), ("番茄历史", history)] {
        assert!(
            PV_TABLE_MAX_ROWS >= rows,
            "表格最多画 {PV_TABLE_MAX_ROWS} 行，而{who}要画 {rows} 行：后面那些永远看不到"
        );
        // 行为腿：那一整张表真的排出来，且没有多出"被截断"那句。
        let view = PluginView {
            title: who.to_string(),
            widgets: vec![Widget::Table {
                headers: vec!["一".to_string()],
                rows: (0..rows).map(|i| vec![format!("{i}")]).collect(),
                ids: (0..rows).map(|i| format!("{i}")).collect(),
                actions: vec![],
                group: String::new(),
                onselect: String::new(),
            }],
        };
        let ops = plugin_view_ops(&view, rect(0.0, 0.0, 800.0, 600.0), 0.0, &HashMap::new());
        let Some(POp::Table {
            rows: drawn, ids, ..
        }) = ops.first()
        else {
            panic!("{who} 的表格没排出来");
        };
        assert_eq!(drawn.len(), rows, "{who} 那一整张表该都画出来");
        assert_eq!(ids.len(), drawn.len(), "{who} 的 ids 与行要一起截");
        assert_eq!(ops.len(), 1, "{who} 没超上限，不该多出截断说明");
    }
}

/// 表格行数上限不许小于随包记账本一页的条数：上限更小时每页后几条永远不会画出来，
/// 而分页条的 `total` 照旧把它们算进去 —— 翻到哪一页都看不全。
#[test]
fn the_table_row_cap_does_not_hide_a_page_of_the_ledger() {
    let src = include_str!("../../../crates/core/src/panels/accounting/mod.rs").replace(
        "
", "
",
    );
    let page_size = src
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("pub(crate) const PAGE_SIZE: i64 = ")
        })
        .and_then(|value| value.trim_end_matches(';').parse::<usize>().ok())
        .expect("记账页面里那行 `const PAGE_SIZE: i64 = N` 找不到了：这条判据失去锚点");
    assert!(
        PV_TABLE_MAX_ROWS >= page_size,
        "表格最多画 {PV_TABLE_MAX_ROWS} 行，而记账本每页 {page_size} 条：每页有 {} 条永远看不到",
        page_size.saturating_sub(PV_TABLE_MAX_ROWS)
    );
}

/// 命中按 `ops` 的顺序逐条问；表格那一支从前对任何没落在行/行内按钮上的点击都直接
/// `return`，于是**排在表格后面**的分页条（记账本就是这条顺序）永远收不到点击：
/// 屏上画着「下一页」，点下去连插件动作都不发。这里把那条顺序原样排出来，
/// 点分页条中心时必须由那一颗按钮认领，而不是被表格吞掉。
#[test]
fn a_pager_below_a_table_owns_its_clicks() {
    let view = PluginView {
        title: "分页".to_string(),
        widgets: vec![
            Widget::Table {
                headers: vec!["名".to_string()],
                rows: (0..10).map(|i| vec![format!("行{i}")]).collect(),
                ids: (0..10).map(|i| format!("id{i}")).collect(),
                actions: vec![],
                group: String::new(),
                onselect: String::new(),
            },
            Widget::Pager {
                page: 1,
                pages: 2,
                total: 10,
                prev_id: "page_prev".to_string(),
                next_id: "page_next".to_string(),
            },
        ],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 800.0, 600.0), 0.0, &HashMap::new());
    let next = ops
        .iter()
        .find_map(|op| match op {
            POp::Button { id, rect, .. } if id == "page_next" => Some(*rect),
            _ => None,
        })
        .expect("分页条的「下一页」没排出来：这条判据失去锚点");
    let (cx, cy) = (
        (next.left + next.right) / 2.0,
        (next.top + next.bottom) / 2.0,
    );
    match pv_claiming_op(&ops, cx, cy) {
        Some(POp::Button { id, .. }) => assert_eq!(
            id, "page_next",
            "分页条那一格被另一颗按钮认领了：点下去发的是别的动作"
        ),
        Some(_) => panic!("分页条的点击被非按钮控件认领了：表格吞了它（旧缺陷）"),
        None => panic!("分页条的点击没人认领：按钮画得出来却点不到"),
    }

    // 表格自己的行仍归表格：点击第一行时认领的必须是表格本身（选中/联动靠它）。
    let Some(POp::Table { rect: tr, .. }) = ops.first() else {
        panic!("夹具第一项该是表格");
    };
    let row = pv_table_row_rect(tr, 0);
    let claimed = pv_claiming_op(&ops, row.left + 4.0, row.top + 4.0)
        .unwrap_or_else(|| panic!("表格行上的点击没人认领"));
    assert!(
        std::ptr::eq(claimed, &ops[0]),
        "表格行上的点击被后面那一条认领了：顺序反了"
    );
    // 表头也在表格矩形里：归表格，不许穿透到下面。
    assert!(
        pv_op_claims_click(&ops[0], tr.left + 4.0, tr.top + 4.0),
        "表头那一带的点击没被表格认领（会穿透到下面的控件）"
    );
    // 表格矩形下沿之外（分页条那一带）不归表格。
    assert!(
        !pv_op_claims_click(&ops[0], cx, cy),
        "表格把分页条那一带的点击也认领了：分页条又会点不动"
    );
}

/// 没有 field 的下拉写不回插件，按只读展示：不认领点击（与空 field 的输入框同一条）。
#[test]
fn a_select_without_a_field_is_display_only() {
    let view = |field: &str| PluginView {
        title: "下拉".to_string(),
        widgets: vec![Widget::Select {
            field: field.to_string(),
            label: "分类".to_string(),
            value: "食品".to_string(),
            options: vec![("食品".to_string(), "食品".to_string())],
            refresh: false,
        }],
    };
    let ops = plugin_view_ops(
        &view(""),
        rect(0.0, 0.0, 800.0, 600.0),
        0.0,
        &HashMap::new(),
    );
    let Some(sel @ POp::Select { rect: r, .. }) = ops.first() else {
        panic!("下拉没排出来：这条判据失去锚点");
    };
    let vb = select_value_rect_w(*r, PV_FIELD_LABEL_W);
    let (cx, cy) = ((vb.left + vb.right) / 2.0, (vb.top + vb.bottom) / 2.0);
    assert!(
        !pv_op_claims_click(sel, cx, cy),
        "没有 field 的下拉不该认领点击：选完写不回插件"
    );

    let ops = plugin_view_ops(
        &view("f_cat"),
        rect(0.0, 0.0, 800.0, 600.0),
        0.0,
        &HashMap::new(),
    );
    assert!(
        pv_op_claims_click(&ops[0], cx, cy),
        "有 field 的下拉要照常能点"
    );
}

/// 滚到一半的表格仍在自己的原坐标上认领点击，而绘制已经把它裁出可见区：
/// 症状是"点标题那一条，选中了屏上看不见的一行"。
#[test]
fn a_control_scrolled_out_of_the_clip_does_not_claim_clicks() {
    let view = PluginView {
        title: "长表".to_string(),
        widgets: vec![Widget::Table {
            headers: vec!["名".to_string()],
            rows: (0..40).map(|i| vec![format!("行{i}")]).collect(),
            ids: (0..40).map(|i| format!("id{i}")).collect(),
            actions: vec![],
            group: String::new(),
            onselect: String::new(),
        }],
    };
    let card = rect(16.0, 208.0, 1200.0, 800.0);
    let area = rect(
        card.left,
        card.top + 40.0,
        card.right - card.left,
        card.bottom - card.top,
    );
    let ops = plugin_view_ops(&view, area, 42.0, &HashMap::new());
    let clip = plugin_content_clip(card);
    // 标题那一条：在卡片里，但在正文可见区外。
    let (hx, hy) = (card.left + 600.0, card.top + 20.0);
    assert!(!hit(clip, hx, hy), "前提：这一点该在正文可见区外");
    assert!(
        ops.iter().any(|op| pv_op_claims_click(op, hx, hy)),
        "夹具没造出「被裁掉了却还能认领」的形状，这条判据测不到东西"
    );
    assert!(
        pv_claiming_op_in(&ops, clip, hx, hy).is_none(),
        "看不见的控件认领了标题区的点击"
    );
    // 反面：可见区里那张表仍归它，别把整张表一起打死。
    assert!(
        pv_claiming_op_in(&ops, clip, card.left + 600.0, 400.0).is_some(),
        "可见区里的点击该有控件认领"
    );
}

/// 刷新把内容换短之后，旧的滚动偏移必须当场夹回来：不夹的话整段内容都在可见区
/// 上面，屏上只剩一张空卡片，要等用户滚一下滚轮才恢复。
#[test]
fn a_stale_scroll_offset_is_clamped_after_the_content_shrinks() {
    let card = rect(16.0, content_top(V_PLUGINS), 1200.0, 800.0);
    let area = plugin_scroll_area(1200.0, 800.0);
    let visible = plugin_scroll_visible(800.0);
    let long = PluginView {
        title: "长表".to_string(),
        widgets: vec![Widget::Table {
            headers: vec!["名".to_string()],
            rows: (0..40).map(|i| vec![format!("行{i}")]).collect(),
            ids: (0..40).map(|i| format!("id{i}")).collect(),
            actions: vec![],
            group: String::new(),
            onselect: String::new(),
        }],
    };
    let short = PluginView {
        title: "短了".to_string(),
        widgets: vec![Widget::Label("只有一行".to_string())],
    };
    let content_long = plugin_content_height(&long, area);
    let content_short = plugin_content_height(&short, area);
    assert!(content_long > visible, "夹具前提：长内容要能滚起来");
    let scrolled = clamp_plugin_scroll(200, content_long, visible);
    assert_eq!(scrolled, 200, "内容没变短时偏移要留着");
    let clamped = clamp_plugin_scroll(scrolled, content_short, visible);
    assert_eq!(clamped, 0, "内容变短之后旧偏移必须夹回可见范围");
    // 行为腿：旧偏移下短内容整段在可见区上方（空卡片），夹回来之后才重新出现。
    let clip = plugin_content_clip(card);
    let stale = plugin_view_ops(&short, area, scrolled as f32, &HashMap::new());
    assert!(
        stale
            .iter()
            .all(|op| !hit(clip, op.bounds().left + 4.0, op.bounds().top + 4.0)),
        "旧偏移下不该有内容留在可见区里（夹具要造出空卡片）"
    );
    let fixed = plugin_view_ops(&short, area, clamped as f32, &HashMap::new());
    assert!(
        fixed
            .iter()
            .any(|op| hit(clip, op.bounds().left + 4.0, op.bounds().top + 4.0)),
        "夹回来之后内容要重新出现在可见区里"
    );
}

/// 滚动文本区：高度按上限留、绘制也只能画这么多行。从前高度按 5 行算，绘制把
/// 全部行画出去，第 6 行起直接叠在下面的控件上；整段一起夹宽还会把换行后面
/// 的内容当成"同一行的尾巴"夹掉。
#[test]
fn a_long_text_area_is_capped_to_the_height_it_reserves() {
    let content = (1..=9)
        .map(|i| format!("第{i}行"))
        .collect::<Vec<_>>()
        .join("\n");
    let view = PluginView {
        title: "文本".to_string(),
        widgets: vec![Widget::TextArea(content.clone())],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 800.0, 600.0), 0.0, &HashMap::new());
    let Some(POp::Body { rect: r, text }) = ops.first() else {
        panic!("文本区没排出来：这条判据失去锚点");
    };
    let rows = capped_lines(&content, PV_TEXTAREA_MAX_LINES);
    assert_eq!(rows.len(), PV_TEXTAREA_MAX_LINES, "超上限要有提示行顶替");
    assert_eq!(rows.last().unwrap(), "…（还有 5 行没显示）");
    assert!(
        (r.bottom - r.top - PV_TEXTAREA_MAX_LINES as f32 * 18.0).abs() < 0.01,
        "留高与行数上限不是同一个常量：{}",
        r.bottom - r.top
    );
    let _ = text;
}

/// 行内 EDIT 没有自己的边框，铺满整格会把宿主画的主色描边连圆角一起盖掉
/// （浅色主题下白底压白底，那一格看着像"点一下就没了"）。EDIT 必须缩在值框里面，
/// 四个边各留出至少 1 px 让那圈边框留在外面。
#[test]
fn the_inline_edit_leaves_the_drawn_field_border_visible() {
    let view = PluginView {
        title: "字段".to_string(),
        widgets: vec![Widget::TextInput {
            field: "f_kw".to_string(),
            label: "关键词".to_string(),
            value: String::new(),
        }],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 800.0, 600.0), 0.0, &HashMap::new());
    let Some(POp::Field {
        rect: field_rect, ..
    }) = ops.first()
    else {
        panic!("夹具那个输入框没排出来");
    };
    let drawn = pv_field_value_rect_w(*field_rect, PV_FIELD_LABEL_W);
    let inset = PV_FIELD_EDIT_INSET;
    let edit = rect(
        drawn.left + inset,
        drawn.top + inset,
        (drawn.right - drawn.left) - inset * 2.0,
        (drawn.bottom - drawn.top) - inset * 2.0,
    );
    assert!(
        edit.left >= drawn.left + 1.0
            && edit.top >= drawn.top + 1.0
            && edit.right <= drawn.right - 1.0
            && edit.bottom <= drawn.bottom - 1.0,
        "EDIT 盖住了宿主画的边框：drawn={drawn:?} edit={edit:?}"
    );
    assert!(
        (edit.right - edit.left) > 100.0 && (edit.bottom - edit.top) > 10.0,
        "缩过头了，EDIT 里放不下字：{edit:?}"
    );
    // 点值框中心仍要能开编辑（缩边之后命中矩形没跟着搬走）。
    assert!(
        pv_op_claims_click(
            &ops[0],
            (drawn.left + drawn.right) / 2.0,
            (drawn.top + drawn.bottom) / 2.0
        ),
        "值框中心的点击没被输入框认领"
    );
}

/// 记账本筛选栏：横排里的字段用紧凑档，4 个下拉在 1021px 窗口里必须排成一行、
/// 值框与标签都落在自己那一格内（不再像旧版那样两个一行，把查询区撑到半屏高）。
#[test]
fn the_ledger_filter_fields_are_compact_and_four_fit_on_one_row() {
    let sel = |field: &str, label: &str| Widget::Select {
        field: field.to_string(),
        label: label.to_string(),
        value: "全部".to_string(),
        options: vec![("全部".to_string(), "全部".to_string())],
        refresh: true,
    };
    let view = PluginView {
        title: "筛选".to_string(),
        widgets: vec![Widget::Row {
            children: vec![
                sel("f_cat", "分类"),
                sel("f_sub", "子分类"),
                sel("f_type", "类型"),
                sel("f_sort", "排序"),
            ],
        }],
    };
    // 窗口宽 1021 → 卡片宽 989 → 正文可用宽 957（与 app_paint 里同一套扣边）。
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 989.0, 600.0), 0.0, &HashMap::new());
    assert_eq!(ops.len(), 4, "四个下拉都要排出来");
    let tops: Vec<f32> = ops.iter().map(|op| op.bounds().top).collect();
    assert!(
        tops.windows(2).all(|w| (w[0] - w[1]).abs() < 0.01),
        "四个下拉该排在同一行（紧凑档 220px/格）：{tops:?}"
    );
    for op in &ops {
        let POp::Select {
            rect: r, label_w, ..
        } = op
        else {
            panic!("夹具该只排下拉");
        };
        assert!((r.right - r.left - PV_ROW_FIELD_W).abs() < 0.01);
        let vb = select_value_rect_w(*r, *label_w);
        assert!(
            vb.left > r.left && vb.right <= r.right + 0.01,
            "值框越出了自己那一格"
        );
        let (cx, cy) = ((vb.left + vb.right) / 2.0, (vb.top + vb.bottom) / 2.0);
        assert!(pv_op_claims_click(op, cx, cy), "紧凑下拉的值框点不到");
    }
}
