use super::*;

fn modal<'a>(
    content: &'a str,
    fields: &'a [focusflow_core::ui_model::FormField],
    buttons: &'a [(String, String)],
) -> ModalRef<'a> {
    ModalRef {
        id: "m",
        title: "统计结果",
        submit: "s",
        submit_text: "",
        cancel: "",
        content,
        open: true,
        fields,
        buttons,
        widgets: &[],
    }
}

/// 正文行数上限按**窗口装得下多少行**算，不是一个写死的 8：
/// 月度汇总分类一多就是十几行，8 行上限会把后半截藏掉（只显示前 8 类）。
/// 窗口矮到装不下时才截断，且最后一行明说还有几行没显示。
#[test]
fn a_long_modal_body_is_capped_to_what_the_window_holds() {
    let content = (1..=20)
        .map(|i| format!("第{i}行"))
        .collect::<Vec<_>>()
        .join("\n");
    let m = modal(&content, &[], &[]);

    // 高窗口：20 行整段看得见，行数与内容区高度同一份。
    let tall = modal_geom(&m, 1200.0, 900.0);
    let tall_cap = modal_content_cap(&m, 900.0);
    assert!(tall_cap > 8, "高窗口还卡在 8 行：cap={tall_cap}");
    let rows = capped_lines(m.content, tall_cap);
    assert_eq!(rows.len(), 20, "900 高的窗口该装得下 20 行");
    let cr = tall.content.expect("有正文就该留出内容区");
    assert!(
        (cr.bottom - cr.top - rows.len() as f32 * MODAL_LINE_H).abs() < 0.01,
        "内容区高度要装得下这几行：{}",
        cr.bottom - cr.top
    );
    assert!(
        cr.bottom <= tall.dialog.bottom - 48.0,
        "正文压到了底部按钮那一排"
    );

    // 矮窗口：装不下才截，最后一行换成"还有几行"。
    let short_h = 300.0;
    let cap = modal_content_cap(&m, short_h);
    assert!(cap < 20, "夹具前提：矮窗口装不下 20 行（cap={cap}）");
    let g = modal_geom(&m, 1200.0, short_h);
    let rows = capped_lines(m.content, cap);
    assert_eq!(rows.len(), cap, "画出来的行数要等于留高的行数");
    assert_eq!(rows[0], "第1行");
    assert!(
        rows.last().unwrap().starts_with("…（还有 "),
        "{:?}",
        rows.last()
    );
    let cr = g.content.expect("有正文就该留出内容区");
    assert!(
        cr.bottom <= g.dialog.bottom - 48.0,
        "正文压到了底部按钮那一排"
    );
}

/// 短正文原样画，不许为了"统一"把最后一行换成提示。
#[test]
fn a_short_modal_body_is_drawn_verbatim() {
    let m = modal("第一行\n第二行", &[], &[]);
    let rows = capped_lines(m.content, modal_content_cap(&m, 900.0));
    assert_eq!(rows, vec!["第一行".to_string(), "第二行".to_string()]);
    let g = modal_geom(&m, 1200.0, 900.0);
    let cr = g.content.expect("两行正文也该留出内容区");
    assert!((cr.bottom - cr.top - 2.0 * MODAL_LINE_H).abs() < 0.01);
}

/// 自定义按钮多了/长了不许伸到「取消 / 确定」底下：命中先问那两颗，压住的按钮
/// 画得出来却永远点不到（按下去等于取消了这次提交）。
#[test]
fn custom_buttons_never_run_under_the_action_row() {
    let buttons: Vec<(String, String)> = (0..6)
        .map(|i| (format!("b{i}"), format!("一个很长的自定义动作 {i}")))
        .collect();
    // 带取消的那一档最紧：取消与确定两颗的真实命中区都在右边。
    let m = ModalRef {
        cancel: "cancel_all",
        ..modal("", &[], &buttons)
    };
    let g = modal_geom(&m, 900.0, 500.0);
    assert_eq!(g.buttons.len(), 6);
    for (br, _) in &g.buttons {
        assert!(
            br.right <= g.cancel.left - 7.9,
            "自定义按钮伸进了取消/确定那一带：{br:?} vs cancel {:?}",
            g.cancel
        );
        assert!(
            br.right - br.left >= 27.9,
            "按钮被压得连一颗字都放不下：{br:?}"
        );
    }
}

/// 弹窗里嵌的控件（分类管理）要有自己的可滚区域，且不许压到底部「取消/完成」那一行。
#[test]
fn a_modal_with_embedded_widgets_gets_a_body_above_the_action_row() {
    let widgets = vec![focusflow_core::ui_model::Widget::Table {
        headers: vec!["分类".to_string(), "类型".to_string()],
        rows: (0..30)
            .map(|i| vec![format!("分类{i}"), "支出".to_string()])
            .collect(),
        ids: (0..30).map(|i| format!("分类{i}")).collect(),
        actions: vec![],
        group: "mcat".to_string(),
        onselect: "m_cat".to_string(),
    }];
    let m = ModalRef {
        id: "manage_modal",
        title: "分类管理",
        submit: "close_manage",
        submit_text: "完成",
        cancel: "close_manage",
        content: "",
        open: true,
        fields: &[],
        buttons: &[],
        widgets: &widgets,
    };
    let g = modal_geom(&m, 900.0, 500.0);
    let area = g.widgets.expect("带内嵌控件的弹窗该有控件区");
    assert!(
        area.bottom <= g.submit.top - 7.9,
        "控件区不能压住底部按钮行：{area:?} vs {:?}",
        g.submit
    );
    assert!(g.widgets_scroll_max > 0.0, "内容超出可见区时要能滚");
    assert!(g.fields.is_empty(), "夹具没有表单字段");
}

/// 弹窗内嵌控件的滚动条总高必须把已滚过的距离加回来（与面板正文同一把尺子）。
/// 旧实现按可见片段算总高：越往下滚总高越小，滚到底时甚至小于可见区，滑块消失。
#[test]
fn a_modal_widget_scrollbar_keeps_full_content_height_after_scrolling() {
    let widgets = vec![focusflow_core::ui_model::Widget::Table {
        headers: vec!["分类".to_string(), "类型".to_string()],
        rows: (0..30)
            .map(|i| vec![format!("分类{i}"), "支出".to_string()])
            .collect(),
        ids: (0..30).map(|i| format!("分类{i}")).collect(),
        actions: vec![],
        group: "mcat".to_string(),
        onselect: "m_cat".to_string(),
    }];
    let m = ModalRef {
        id: "manage_modal",
        title: "分类管理",
        submit: "close_manage",
        submit_text: "完成",
        cancel: "close_manage",
        content: "",
        open: true,
        fields: &[],
        buttons: &[],
        widgets: &widgets,
    };
    let g = modal_geom(&m, 900.0, 500.0);
    let area = g.widgets.expect("带内嵌控件的弹窗该有控件区");
    let max = g.widgets_scroll_max as i32;
    assert!(max > 0, "夹具前提：内容超出可见区");
    let sel: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let top_ops = widgets_ops(&widgets, area, 0.0, &sel);
    let bottom_ops = widgets_ops(&widgets, area, max as f32, &sel);
    let full = scroll_content_height(&top_ops, area.top, 0);
    let after = scroll_content_height(&bottom_ops, area.top, max);
    assert_eq!(
        full, after,
        "滚到底时内容总高不许缩水（滚前 {full}，滚后 {after}），否则滑块会变短甚至消失"
    );
    assert!(
        full as f32 > area.bottom - area.top,
        "内容总高 {full} 要大于可见高度 {}，才真的需要滚动条",
        area.bottom - area.top
    );
}

/// 字段数量是插件给的、没有上限，而弹窗高度被窗口夹住：装不下的字段行不许
/// 画到「取消 / 确定」底下，也不许在卡片外面留一块看不见的命中区。
/// 最后一行改成「还有几项没显示」——与正文那条同一套口径。
#[test]
fn extra_fields_stop_above_the_action_row_and_say_how_many_are_hidden() {
    let fields: Vec<focusflow_core::ui_model::FormField> = (0..40)
        .map(|i| focusflow_core::ui_model::FormField {
            kind: "text".into(),
            field: format!("f{i}"),
            label: format!("字段{i}"),
            value: String::new(),
            options: Vec::new(),
            refresh: false,
        })
        .collect();
    let m = modal("", &fields, &[]);
    let g = modal_geom(&m, 900.0, 900.0);
    assert!(
        g.fields.len() < fields.len(),
        "四十项都排进去了：这一跑没走到截断那一支"
    );
    assert!(!g.fields.is_empty(), "九百高的窗口至少放得下几项");
    for row in &g.fields {
        assert!(
            row.bottom <= g.dialog.bottom - 48.0 + 0.01,
            "字段行画到了底部动作那一排：{row:?} vs dialog {:?}",
            g.dialog
        );
    }
    let (note_rect, note) = g.fields_note.as_ref().expect("装不下就要有说明行");
    let hidden = fields.len() - g.fields.len();
    assert!(
        note.contains(&hidden.to_string()),
        "说明要说出还有几项：{note}（实有 {hidden} 项没画）"
    );
    assert!(
        note_rect.bottom <= g.dialog.bottom - 48.0 + 0.01,
        "说明行也压到了底部按钮：{note_rect:?}"
    );
    // 命中只认 `g.fields` 里那几行：说明行不是字段，点它不该开编辑框。
    let below_drawn = g.fields.last().unwrap().bottom + 1.0;
    assert!(
        !matches!(
            modal_hit(&m, &g, g.dialog.left + 200.0, below_drawn),
            Some(ModalHit::Field(_))
        ),
        "没画出来的字段还留着看不见的点击区"
    );
}

/// 装得下的时候一个都不许截：这条守住上一条别把正常表单也吞掉。
#[test]
fn a_short_form_is_not_capped_and_gets_no_note() {
    let fields: Vec<focusflow_core::ui_model::FormField> = (0..4)
        .map(|i| focusflow_core::ui_model::FormField {
            kind: "text".into(),
            field: format!("f{i}"),
            label: format!("字段{i}"),
            value: String::new(),
            options: Vec::new(),
            refresh: false,
        })
        .collect();
    let m = modal("", &fields, &[]);
    let g = modal_geom(&m, 900.0, 900.0);
    assert_eq!(g.fields.len(), fields.len(), "正常表单被截了");
    assert!(g.fields_note.is_none(), "正常表单多了说明行");
}
