use super::*;
use crate::plugins::MAX_CHART_POINTS;

/// 解析侧认的那些 `type` 名（`manager.rs` 的 `parse_widget` 那一张表）。
///
/// 这份清单是**故意手抄**的：它唯一的用途是把"序列化器印出一个解析器不认的名字"
/// 变成一条红的判据。两边同源的话这条判据就永远绿着，而病状是工具的 JSON
/// 在插件页与工具里是两种词汇。
const PARSER_TYPE_NAMES: &[&str] = &[
    "label",
    "heading",
    "keyvalue",
    "separator",
    "textarea",
    "textinput",
    "button",
    "select",
    "modal_form",
    "row",
    "pager",
    "table",
    "chart",
];

fn all_variants() -> Vec<Widget> {
    vec![
        Widget::Label("l".into()),
        Widget::Heading("h".into()),
        Widget::KeyValue("k".into(), "v".into()),
        Widget::Separator,
        Widget::TextArea("t".into()),
        Widget::TextInput {
            field: "f".into(),
            label: "L".into(),
            value: "v".into(),
        },
        Widget::Button {
            id: "b".into(),
            text: "按钮".into(),
            disabled: true,
            modal: Some("m1".into()),
            sel: false,
            group: String::new(),
        },
        Widget::Select {
            field: "cat".into(),
            label: "分类".into(),
            value: "a".into(),
            options: vec![("a".into(), "A".into()), ("b".into(), "B".into())],
            refresh: true,
        },
        Widget::ModalForm {
            id: "m1".into(),
            title: "编辑".into(),
            submit: "save".into(),
            submit_text: "保存".into(),
            cancel: "cancel".into(),
            content: String::new(),
            open: true,
            fields: vec![FormField {
                kind: "select".into(),
                field: "sub".into(),
                label: "子分类".into(),
                value: "x".into(),
                options: vec![("x".into(), "X".into())],
                refresh: true,
            }],
            buttons: vec![("extra".into(), "多做一件事".into())],
            widgets: vec![Widget::Separator],
        },
        Widget::Row {
            children: vec![Widget::Label("在里面".into())],
        },
        Widget::Pager {
            page: 2,
            pages: 5,
            total: 41,
            prev_id: "prev_page".into(),
            next_id: "next_page".into(),
        },
        Widget::Table {
            headers: vec!["名".into(), "数".into()],
            rows: vec![vec!["甲".into(), "7".into()]],
            ids: vec!["42".into()],
            actions: vec![("edit_".into(), "编辑".into())],
            group: "g".into(),
            onselect: "sel".into(),
        },
        Widget::Chart {
            kind: "bar".into(),
            labels: vec!["1".into(), "2".into()],
            points: vec![3, 4],
        },
    ]
}

/// 十三档控件每一档都要被印出来，且 `type` 名必须是解析侧认的那一个。
///
/// 这条是"新变体漏登记"的那把尺子：穷尽 `match` 只保证编译得过，
/// 保证不了新那档印出来的名字宿主认得。
#[test]
fn every_widget_variant_prints_a_type_the_parser_accepts() {
    let variants = all_variants();
    assert_eq!(
        variants.len(),
        PARSER_TYPE_NAMES.len(),
        "夹具的档数与解析侧认的 `type` 名数不一样 —— 有一侧漏了一项"
    );
    let mut seen: Vec<String> = Vec::new();
    for widget in &variants {
        let json = widget_to_json(widget);
        let got = json
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{json:?} 没有 type 那一句"))
            .to_string();
        assert!(
            PARSER_TYPE_NAMES.contains(&got.as_str()),
            "序列化器印出 {got} —— 解析侧不认这个名字，工具的 JSON 与插件页是两套词汇"
        );
        seen.push(got);
    }
    for name in PARSER_TYPE_NAMES {
        assert!(
            seen.iter().any(|s| s == name),
            "{name} 那一档没被夹具覆盖：新加控件时这条该红，而不是静悄悄少一档"
        );
    }
}

/// 嵌套要跟着走：`row` 里的子控件、弹窗里的控件与字段，都得在 JSON 里看得见。
///
/// 少一层的话症状是"工具说视图是空的，页面上却画得出来"。
#[test]
fn nested_children_survive_into_the_json() {
    let variants = all_variants();
    let row = widget_to_json(&variants[9]);
    assert_eq!(
        row.get("children")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0),
        1,
        "row 里的子控件没了"
    );
    let modal = widget_to_json(&variants[8]);
    assert_eq!(
        modal
            .get("widgets")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0),
        1,
        "弹窗内嵌控件没了"
    );
    let field = modal
        .get("fields")
        .and_then(Value::as_array)
        .and_then(|a| a.first().cloned())
        .expect("弹窗字段没了");
    assert_eq!(
        field.get("options").and_then(Value::as_array).map(Vec::len),
        Some(1),
        "字段里的选项没了 —— 下拉在 JSON 里变成空的就是这一处"
    );
    assert_eq!(field.get("refresh").and_then(Value::as_bool), Some(true));
}

/// 分页那档的字段名照解析侧写回 `prev` / `next`，不是 Rust 结构体里的 `prev_id`。
///
/// 这条专门盯"结构体改了名、工具的词汇跟着改了"那种漂移：作者照着工具的 JSON
/// 回写插件，宿主读不出来。
#[test]
fn the_pager_names_follow_the_parser_not_the_struct() {
    let variants = all_variants();
    let pager = widget_to_json(&variants[10]);
    assert_eq!(
        pager.get("prev").and_then(Value::as_str),
        Some("prev_page"),
        "分页的 prev 没按解析侧那一个名字印"
    );
    assert_eq!(pager.get("next").and_then(Value::as_str), Some("next_page"));
    assert_eq!(pager.get("page").and_then(Value::as_i64), Some(2));
    assert_eq!(pager.get("total").and_then(Value::as_i64), Some(41));
    assert!(
        pager.get("prev_id").is_none(),
        "把 Rust 字段名当成了对外的键名"
    );
}

/// 图表的点数与标签一起出来，且**夹过之后**的长度就是页面上画的那个长度。
#[test]
fn the_chart_prints_what_was_parsed_not_what_was_written() {
    let widget = Widget::Chart {
        kind: "line".into(),
        labels: (0..MAX_CHART_POINTS).map(|i| i.to_string()).collect(),
        points: (0..MAX_CHART_POINTS).map(|i| i as i64).collect(),
    };
    let json = widget_to_json(&widget);
    assert_eq!(
        json.get("points").and_then(Value::as_array).map(Vec::len),
        Some(MAX_CHART_POINTS),
        "上限那一档没印满 —— 少印就等于换了一把尺子"
    );
    assert_eq!(
        json.get("labels").and_then(Value::as_array).map(Vec::len),
        Some(MAX_CHART_POINTS)
    );
    assert_eq!(json.get("kind").and_then(Value::as_str), Some("line"));
}

/// 整张视图：标题 + widgets；这是 `run` 交出去的那个顶层形状。
#[test]
fn the_view_carries_title_and_widgets() {
    let view = PluginView {
        title: "我的插件".into(),
        widgets: vec![Widget::Label("一行".into())],
    };
    let json = view_to_json(&view);
    assert_eq!(json.get("title").and_then(Value::as_str), Some("我的插件"));
    assert_eq!(
        json.get("widgets").and_then(Value::as_array).map(Vec::len),
        Some(1)
    );
}
