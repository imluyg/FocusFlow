use super::*;

/// 接线腿：按 Esc 关面板必须调用与「返回」那颗钮同一份清理，不许自己手抄一半。
///
/// 三条腿各钉一件事 —— ①这一支确实过 `reset_plugin_view_state`（按调用形态比，
/// 不是数函数名出现几次）；②生产段里那种"手抄三个字段"的写法不许再出现，因为它正是
/// 漏掉 `plugin_sel` 的形状；③两份清理不能只有一份存在（返回那颗钮那一支也得在）。
#[test]
fn esc_and_the_back_button_share_one_plugin_view_cleanup() {
    let flat: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    // 三个关页面入口（返回 + Esc + 视图取不出来）都收敛到 `close_panel_view`：定义 1 处 + 调用 3 处。
    // 再留一行验收日志（`<id> reason=back|esc|missing_view`），真窗口验收脚本读它。
    assert_eq!(
        flat.matches("close_panel_view(").count(),
        4,
        "关页面的入口数目变了：返回 + Esc + 视图取不出来时点击，三处都该走同一份清理"
    );
    // 5 = 开内置页、进一级汉字统计页各一处 + 离开汉字统计页一处
    // + `close_panel_view` 的两支（有页可关；以及本来就没开页、仍要清陈旧视图状态）。
    assert_eq!(
        flat.matches("reset_plugin_view_state()").count(),
        5,
        "清理要么被手抄成几份、要么少了一处：实得 {}",
        flat.matches("reset_plugin_view_state()").count()
    );
    // 谁再手写 `plugin_open = None` 就是绕开了那份清理（「只置空、不清状态」就是这一族的原病）。
    assert_eq!(
        flat.matches("plugin_open=None;").count(),
        0,
        "有入口绕开了 `close_panel_view`，自己把 plugin_open 置空了"
    );
    assert_eq!(
        flat.matches("app.pv_scroll=0;app.pv_select=None;app.pv_modal=None;")
            .count(),
        0,
        "按 Esc 那一支又回到手抄三个字段：这样会留下 plugin_sel 里的陈旧 id"
    );
}

/// 内置页改字段/自动刷新之后，按 (页名, 宽, 高, 滚动位) 复用的 pv_targets 必须失效：
/// 同一尺寸同一滚动位下旧行/旧分页矩形不能继续命中（点击按新视图算、悬停按旧缓存）。
#[test]
fn refreshing_a_builtin_page_invalidates_pointer_targets() {
    let prod = crate::src_scan_util::prod_src();
    let body_of = |name: &str| -> String {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let rest = &prod[at..];
        let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
        body.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let refresh = body_of("pub(crate) fn refresh_panel_view(");
    assert!(
        refresh.contains("self.invalidate_pv_targets()"),
        "refresh_panel_view 换掉 panel_view 前没作废命中缓存：字段回写/自动刷新后旧矩形继续命中"
    );
    let set_field = body_of("pub(crate) fn set_plugin_field(");
    assert!(
        set_field.contains("refresh_panel_view()") || set_field.contains("invalidate_pv_targets()"),
        "set_plugin_field 没走刷新/失效：下拉筛完，悬停与手型还停在旧行/旧分页按钮"
    );
    let clear = body_of("pub(crate) fn invalidate_pv_targets(");
    for field in [
        "self.pv_targets_key = None",
        "self.pv_targets.clear()",
        "self.pv_hot.clear()",
        "self.pv_hover = None",
        "self.tooltip_text = None",
    ] {
        assert!(
            clear.contains(field),
            "invalidate_pv_targets 漏清 {field}：缓存仍会命中旧控件"
        );
    }
}

fn map(pairs: &[(&str, &[&str])]) -> HashMap<String, Vec<String>> {
    pairs
        .iter()
        .map(|(g, ids)| {
            (
                g.to_string(),
                ids.iter().map(|s| s.to_string()).collect::<Vec<String>>(),
            )
        })
        .collect()
}

/// `POp::Table` 上那句"与 `rows` 平行的记录 id"是契约，而点击命中按 `ids.len()` 排行
/// 矩形 ⇒ 视图只画前 `PV_TABLE_MAX_ROWS` 行、ids 却整份交回时，**画不出来的行仍有点击区**：
/// 表格下面那片空白、以及排在它后面的那颗按钮，会被读成"选了第 N 行"——写回一个用户
/// 从没看见的 id（`onselect` 还会让插件按它刷新），同时把那次点击吞掉，按钮不再响应。
#[test]
fn a_table_with_more_rows_than_drawn_has_no_invisible_hit_rows() {
    // 夹具必须**超过**上限，否则这条只剩"ids 与 rows 一样长"，截断那一半没人守。
    let over = PV_TABLE_MAX_ROWS + 3;
    let view = focusflow_core::ui_model::PluginView {
        title: "夹具".to_string(),
        widgets: vec![focusflow_core::ui_model::Widget::Table {
            headers: vec!["名".to_string()],
            rows: (0..over).map(|i| vec![format!("行{i}")]).collect(),
            ids: (0..over).map(|i| format!("id{i}")).collect(),
            actions: vec![],
            group: "g".to_string(),
            onselect: "picked".to_string(),
        }],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table {
        rect: r, rows, ids, ..
    }) = ops.first()
    else {
        panic!("夹具那张表没走到 POp::Table，实得 {} 项", ops.len());
    };
    assert_eq!(
        rows.len(),
        PV_TABLE_MAX_ROWS,
        "超过上限的行该被截掉（夹具本来就超过上限）"
    );
    assert_eq!(
        ids.len(),
        rows.len(),
        "ids 与画出来的行分家：多出来那些行没有像素，却有点击区"
    );
    // 截断不许悄悄发生：表下面要有一句说明总行数与画出来的行数。
    let Some(POp::Label { text, .. }) = ops.get(1) else {
        panic!("表被截断了却没有那一句说明（实得 {} 项）", ops.len());
    };
    assert!(
        text.contains(&over.to_string()) && text.contains(&PV_TABLE_MAX_ROWS.to_string()),
        "说明里要同时有总行数 {over} 与画出来的 {PV_TABLE_MAX_ROWS}：{text}"
    );
    assert_eq!(ops.len(), 2, "截断时只多这一句，不该多出别的控件");
    for i in 0..ids.len() {
        let row = pv_table_row_rect(r, i);
        assert!(
            row.bottom <= r.bottom + 0.001,
            "第 {i} 行的命中矩形掉到表格外面：{} > {}",
            row.bottom,
            r.bottom
        );
    }
}

/// 表格的 `ids` 必须跟着实际画出的行截齐；但展示型表格（ids 为空）的行不能被裁掉。
/// 缺 id 的行既不能成为屏幕外点击目标，也不能生成只带动作前缀的按钮。
#[test]
fn table_rows_and_ids_are_aligned_without_hiding_display_rows() {
    let make = |row_count: usize, ids: Vec<String>, actions: Vec<(String, String)>| {
        focusflow_core::ui_model::PluginView {
            title: "夹具".to_string(),
            widgets: vec![focusflow_core::ui_model::Widget::Table {
                headers: vec!["名".to_string()],
                rows: (0..row_count).map(|i| vec![format!("行{i}")]).collect(),
                ids,
                actions,
                group: String::new(),
                onselect: String::new(),
            }],
        }
    };
    let del = || vec![("del:".to_string(), "删除".to_string())];

    // ids 多于 rows：多出来的 id 不能变成看不见的点击行或 `del:` 空目标按钮。
    let view = make(
        1,
        vec!["r0".into(), "ghost1".into(), "ghost2".into()],
        del(),
    );
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table {
        rect: r,
        rows,
        ids,
        buttons,
        ..
    }) = ops.first()
    else {
        panic!("夹具那张表没走到 POp::Table")
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(ids, &vec!["r0".to_string()], "多出的 id 必须截掉");
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0].1, "del:r0");
    assert!(pv_table_row_rect(r, ids.len() - 1).bottom <= r.bottom + 0.001);

    // 展示型表格：rows 有内容、ids 为空 —— 行必须全部画出来，只是不可选。
    let view = make(3, Vec::new(), Vec::new());
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table { rows, ids, .. }) = ops.first() else {
        panic!("展示表没走到 POp::Table")
    };
    assert_eq!(rows.len(), 3, "不能按 ids 长度把展示行裁掉");
    assert!(ids.is_empty());

    // rows 多于 ids 且有行内操作：没有 id 的行不该出现可按的 `del:` 按钮。
    let view = make(3, vec!["r0".into()], del());
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table { rows, buttons, .. }) = ops.first() else {
        panic!("夹具那张表没走到 POp::Table")
    };
    assert_eq!(rows.len(), 3);
    assert_eq!(buttons.len(), 1, "只有有 id 的那一行才生成按钮");
    assert_eq!(buttons[0].1, "del:r0");
}

/// 行内操作按钮的列宽要跟着表格宽走。插件给几个长标签时，从前自然宽没有上限：
/// 数据列被挤到 40 px 一格、按钮本身还会从卡片左边伸出去。现在整列最多占 55%，
/// 数据列至少留 45%，每颗按钮都落在表格矩形内。
#[test]
fn long_row_action_labels_cannot_eat_the_data_columns() {
    let long = "这是一个非常长的操作名称".to_string();
    let view = focusflow_core::ui_model::PluginView {
        title: "夹具".to_string(),
        widgets: vec![focusflow_core::ui_model::Widget::Table {
            headers: vec!["名".to_string(), "值".to_string()],
            rows: vec![vec!["a".to_string(), "1".to_string()]],
            ids: vec!["r0".to_string()],
            actions: vec![
                ("run:".to_string(), long.clone()),
                ("del:".to_string(), long.clone()),
                ("more:".to_string(), long.clone()),
            ],
            group: String::new(),
            onselect: String::new(),
        }],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table {
        rect: r,
        buttons,
        column_w,
        ..
    }) = ops.first()
    else {
        panic!("夹具那张表没走到 POp::Table，实得 {} 项", ops.len());
    };
    assert_eq!(buttons.len(), 3);
    let table_w = r.right - r.left;
    assert!(
        *column_w >= table_w * 0.44,
        "数据列被按钮列挤掉了：{column_w} / {table_w}"
    );
    for (br, _, _) in buttons {
        assert!(
            br.left >= r.left - 0.001 && br.right <= r.right + 0.001,
            "行内按钮伸到表格外面：{br:?}（表 {r:?}）"
        );
    }
    // 短标签不受影响：自然宽一个像素都不变。
    assert_eq!(
        pv_row_action_layout(&["跑".to_string(), "编辑".to_string()], 600.0).widths,
        vec![44.0, 44.0]
    );
}

/// 55% 的上限不能只在少数几颗操作时成立：19 颗起旧实现的 `.max(20.0)` 就把按钮列
/// 撑过 55%，35 颗时甚至超过整个表宽（按钮和操作表头跑到表格左边、数据列宽变负）。
/// 这里按不同表宽与操作数钉住：数据列至少留 45%、每颗按钮都在表格矩形内。
#[test]
fn many_row_actions_keep_the_data_columns_and_stay_inside_the_table() {
    for table_w in [300.0f32, 600.0, 900.0, 1200.0] {
        for n in [1usize, 3, 19, 35, 82, 200] {
            let actions: Vec<(String, String)> = (0..n)
                .map(|i| (format!("a{i}_"), "长操作名称".to_string()))
                .collect();
            let view = focusflow_core::ui_model::PluginView {
                title: "夹具".to_string(),
                widgets: vec![focusflow_core::ui_model::Widget::Table {
                    headers: vec!["名".to_string(), "值".to_string()],
                    rows: vec![vec!["a".to_string(), "1".to_string()]],
                    ids: vec!["r0".to_string()],
                    actions,
                    group: String::new(),
                    onselect: String::new(),
                }],
            };
            let ops = plugin_view_ops(&view, rect(0.0, 0.0, table_w, 600.0), 0.0, &HashMap::new());
            let Some(POp::Table {
                rect: r,
                buttons,
                column_w,
                ..
            }) = ops.first()
            else {
                panic!("表宽 {table_w}、操作数 {n}：夹具那张表没走到 POp::Table")
            };
            let tw = r.right - r.left;
            assert!(
                *column_w >= tw * 0.45 - 0.01,
                "表宽 {table_w}、操作数 {n}：操作列吃掉了数据列，column_w={column_w} / {tw}"
            );
            assert!(
                *column_w <= tw + 0.01,
                "表宽 {table_w}、操作数 {n}：数据列宽变负/超出表格，column_w={column_w} / {tw}"
            );
            assert_eq!(
                buttons.len(),
                n,
                "表宽 {table_w}、操作数 {n}：动作一颗都不许悄悄少"
            );
            for (br, _, _) in buttons {
                assert!(
                    br.left >= r.left - 0.01 && br.right <= r.right + 0.01,
                    "表宽 {table_w}、操作数 {n}：行内按钮越出表格 {br:?}（表 {r:?}）"
                );
            }
        }
    }
}

/// 表格声明了 `actions` 却没有任何可点的行 id（展示型表 / ids 全空）时，
/// 右侧不许再预留操作列：那里既没有按钮也没有列标题，数据列却被白白压窄。
/// 旧 WebView 宿主只在 `ids.length && actions.length` 时追加操作列，原生端同一口径。
#[test]
fn row_actions_without_any_row_id_do_not_reserve_an_action_column() {
    let make = |ids: Vec<String>| focusflow_core::ui_model::PluginView {
        title: "夹具".to_string(),
        widgets: vec![focusflow_core::ui_model::Widget::Table {
            headers: vec!["名".to_string(), "值".to_string()],
            rows: vec![vec!["行".to_string(), "1".to_string()]],
            ids,
            actions: vec![("del_".to_string(), "这是一个非常长的操作名称".to_string())],
            group: String::new(),
            onselect: String::new(),
        }],
    };
    for ids in [Vec::new(), vec![String::new()]] {
        let view = make(ids);
        let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
        let Some(POp::Table {
            rect: r,
            buttons,
            column_w,
            ..
        }) = ops.first()
        else {
            panic!("夹具那张表没走到 POp::Table，实得 {} 项", ops.len());
        };
        assert!(buttons.is_empty(), "没有行 id 就不该产出按钮：{buttons:?}");
        assert!(
            (*column_w - (r.right - r.left)).abs() < 0.001,
            "没有操作按钮时数据列仍被压窄：column_w={column_w} / table_w={}",
            r.right - r.left
        );
    }
}

/// 有行内按钮时，宿主必须在按钮列正上方补一颗「操作」表头；数据表头只按数据列均分。
/// 旧 WebView 宿主就是 `actions` 非空时自己追加 `<th>操作</th>`，原生重写漏了这一步，
/// 定时任务面板才被迫把「操作」写进 headers —— 结果它跟着数据列均分，悬在按钮左边的空列上。
#[test]
fn the_action_header_sits_over_the_row_action_buttons() {
    use crate::plugin_view::{pv_action_header_rect, pv_data_col_w, PV_ACTION_HEADER};
    let view = focusflow_core::ui_model::PluginView {
        title: "夹具".to_string(),
        widgets: vec![focusflow_core::ui_model::Widget::Table {
            headers: ["ID", "名称", "调度", "上次执行", "状态"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            rows: vec![vec![
                "7".to_string(),
                "备份".to_string(),
                "每日 09:00".to_string(),
                "从未".to_string(),
                "启用".to_string(),
            ]],
            ids: vec!["7".to_string()],
            actions: vec![
                ("toggle_".to_string(), "启用/禁用".to_string()),
                ("edit_".to_string(), "编辑".to_string()),
                ("del_".to_string(), "删除".to_string()),
            ],
            group: String::new(),
            onselect: String::new(),
        }],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 600.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Table {
        rect: r,
        headers,
        rows,
        buttons,
        column_w,
        ..
    }) = ops.first()
    else {
        panic!("夹具那张表没走到 POp::Table，实得 {} 项", ops.len());
    };
    assert_eq!(
        headers.len(),
        rows[0].len(),
        "每个数据表头对应一个数据格；操作列不占 headers"
    );
    assert_eq!(buttons.len(), 3);
    // 数据列全部落在 column_w 以内（不压到右侧按钮栏）。
    let cw = pv_data_col_w(*column_w, headers.len());
    let last_data_right = r.left + 6.0 + headers.len() as f32 * cw - 12.0;
    assert!(
        last_data_right <= r.left + *column_w + 0.001,
        "数据列越进了操作按钮栏：{last_data_right} > {}",
        r.left + *column_w
    );
    // 操作列表头必须罩住整列按钮：左边界对齐最左那颗按钮，右边界对齐表格右内边。
    let ah = pv_action_header_rect(*r, *column_w, !buttons.is_empty())
        .expect("有行内按钮时必须有操作列表头");
    assert_eq!(PV_ACTION_HEADER, "操作");
    let min_left = buttons
        .iter()
        .map(|(b, _, _)| b.left)
        .fold(f32::INFINITY, f32::min);
    let max_right = buttons
        .iter()
        .map(|(b, _, _)| b.right)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        ah.left <= min_left + 0.001 && ah.right >= max_right - 0.001,
        "操作列表头没罩住按钮列：{ah:?} vs {min_left}..{max_right}"
    );
    // 没有行内按钮的表不该凭空多出操作列表头。
    assert!(pv_action_header_rect(*r, *column_w, false).is_none());
}

/// 不分组 = 多选（点第二行留两行、再点第一行取消一行），分组 = 单选（只留最后点的）。
/// 不分组 = 多选（点第二行留两行、再点第一行取消一行），分组 = 单选（只留最后点的）。
#[test]
fn ungrouped_toggles_and_grouped_replaces() {
    assert_eq!(apply_row_select("", &[], "1"), ["1"].to_vec());
    let two = apply_row_select("", &["1".to_string()], "2");
    assert_eq!(
        two,
        ["1", "2"].to_vec(),
        "多选按点击顺序留着，拼 id 要用这个顺序"
    );
    assert_eq!(
        apply_row_select("", &two, "1"),
        ["2"].to_vec(),
        "再点已选中的行是取消"
    );
    assert_eq!(
        apply_row_select("mcat", &["a".to_string(), "b".to_string()], "c"),
        ["c"].to_vec(),
        "分组表格是单选"
    );
}

/// 分类管理里选父分类会联动刷新子分类表：旧子分类选中 id 必须一起清掉，
/// 否则「修改/删除子分类」按钮会拿用户已经看不见的旧 id 发动作。
#[test]
fn selecting_a_parent_row_drops_dependent_table_selections() {
    let mut sel = HashMap::new();
    let click = crate::app_plugins::apply_plugin_row_click;
    click(&mut sel, "mcat", "A", "m_cat");
    click(&mut sel, "msub", "a1", "");
    assert_eq!(sel.get("msub"), Some(&vec!["a1".to_string()]));
    click(&mut sel, "mcat", "B", "m_cat");
    assert_eq!(sel.get("mcat"), Some(&vec!["B".to_string()]));
    assert!(
        !sel.contains_key("msub"),
        "父分类切换后，子分类旧选中必须清掉：{sel:?}"
    );
    // 没有 onselect 的普通点选（选子分类）不能把父分类选中清掉。
    click(&mut sel, "msub", "b1", "");
    assert_eq!(sel.get("mcat"), Some(&vec!["B".to_string()]));
    assert_eq!(sel.get("msub"), Some(&vec!["b1".to_string()]));
}

/// 选中集只属于自己那一组：另一组的 id 不该混进拼出来的动作 id。
#[test]
fn each_group_reads_only_its_own_selection() {
    let sel = map(&[("mcat", &["食品饮料"]), ("msub", &["零食"])]);
    assert_eq!(
        sel_action_id("m_edit_cat_sel", "mcat", &sel).unwrap(),
        "m_edit_cat_sel食品饮料"
    );
    assert_eq!(
        sel_action_id("m_del_sub_sel", "msub", &sel).unwrap(),
        "m_del_sub_sel零食"
    );
    // 不分组那一格（旧版前端的 __main）现在是空的 ⇒ 不许发按钮
    let err = sel_action_id("del_", "", &sel).unwrap_err();
    assert!(err.contains("点选一行"), "要说清下一步做什么：{err}");
}

/// 多选拼逗号（插件按 `gmatch("([^,]+)")` 拆）；只吃一条的按钮选多了要拦下来，
/// 不能把 "1,2" 发给 `tonumber` —— 那是"点了没反应"的老症状。
#[test]
fn multi_ids_join_with_commas_and_single_only_buttons_are_blocked() {
    let sel = map(&[("", &["42", "43"])]);
    assert_eq!(sel_action_id("del_", "", &sel).unwrap(), "del_42,43");
    assert_eq!(sel_action_id("days_", "", &sel).unwrap(), "days_42,43");
    let why = sel_action_id("edit_", "", &sel).unwrap_err();
    assert!(why.contains("只改一条"), "{why}");
    let one = map(&[("", &["42"])]);
    assert_eq!(sel_action_id("edit_", "", &one).unwrap(), "edit_42");
}
