//! 插件视图的 JSON 出口（`focusflow-plugin run` 的那张嘴，方案 P2 第 18 步）。
//!
//! 为什么这份序列化住在 core 而不是工具里：`Widget` 的定义在这儿，写在这儿才能用
//! **穷尽 `match`** 把"新加一档控件忘了跟着改"变成编译错误。放在工具里那份只能靠人记得，
//! 而本仓为"新变体漏登记"吃过好几次 —— 病状不是崩，是"别的状态坏了"。
//!
//! 印的是**宿主读出来的那一份**，不是插件源文件里那段 Lua 的回声：解析时已经折过的东西
//! （图表夹到 90 点、`type` 写错整档被摘、嵌套超深被停）在这里就是折过的样子。
//! 这正是作者要在动手之前看见的那件事。
//!
//! 一处判定都不重算：口径在 [`super::manager`] 的解析里，这里只搬运。

use super::{FormField, PluginView, Widget};
use serde_json::{Map, Value};

/// 整张视图，印成给人（和 `jq`）看的那一份。
///
/// 出口只给字符串：工具的活是"把这一张贴到 stdout"，让 `serde_json` 渗进工具那一侧
/// 就等于给它多一个能自己排版的机会 —— 两处各排一份，`run` 的输出与判据核的就不是一对。
///
/// 手搭的这棵树里没有会变序列化成失败的键（无 f64、无循环引用、无非法字符），
/// 所以排版失败属于"这不可能发生"那一类：真发生了就是结构被改坏了，要让出声。
pub fn view_to_json_string(view: &PluginView) -> String {
    serde_json::to_string_pretty(&view_to_json(view))
        .expect("视图的 Value 树排不出 JSON —— 序列化侧被改成了会失败的那一种")
}

/// 整张视图（标题 + 控件树）。
pub(crate) fn view_to_json(view: &PluginView) -> Value {
    let mut map = Map::new();
    map.insert("title".to_string(), Value::String(view.title.clone()));
    map.insert(
        "widgets".to_string(),
        Value::Array(view.widgets.iter().map(widget_to_json).collect()),
    );
    Value::Object(map)
}

/// 单个控件。`type` 用解析侧那一套名字（`label` / `keyvalue` / `modal_form` / …），
/// 这样工具的 JSON 与插件作者写的 Lua 是同一本词汇表；字段名同样照解析侧。
pub fn widget_to_json(widget: &Widget) -> Value {
    let mut map = Map::new();
    match widget {
        Widget::Label(text) => {
            map.insert("type".into(), Value::String("label".into()));
            map.insert("text".into(), Value::String(text.clone()));
        }
        Widget::Heading(text) => {
            map.insert("type".into(), Value::String("heading".into()));
            map.insert("text".into(), Value::String(text.clone()));
        }
        Widget::KeyValue(key, value) => {
            map.insert("type".into(), Value::String("keyvalue".into()));
            map.insert("key".into(), Value::String(key.clone()));
            map.insert("value".into(), Value::String(value.clone()));
        }
        Widget::Separator => {
            map.insert("type".into(), Value::String("separator".into()));
        }
        Widget::TextArea(text) => {
            map.insert("type".into(), Value::String("textarea".into()));
            map.insert("text".into(), Value::String(text.clone()));
        }
        Widget::TextInput {
            field,
            label,
            value,
        } => {
            map.insert("type".into(), Value::String("textinput".into()));
            map.insert("field".into(), Value::String(field.clone()));
            map.insert("label".into(), Value::String(label.clone()));
            map.insert("value".into(), Value::String(value.clone()));
        }
        Widget::Button {
            id,
            text,
            disabled,
            modal,
            sel,
            group,
        } => {
            map.insert("type".into(), Value::String("button".into()));
            map.insert("id".into(), Value::String(id.clone()));
            map.insert("text".into(), Value::String(text.clone()));
            map.insert("disabled".into(), Value::Bool(*disabled));
            map.insert(
                "modal".into(),
                match modal {
                    Some(m) => Value::String(m.clone()),
                    None => Value::Null,
                },
            );
            map.insert("sel".into(), Value::Bool(*sel));
            map.insert("group".into(), Value::String(group.clone()));
        }
        Widget::Select {
            field,
            label,
            value,
            options,
            refresh,
        } => {
            map.insert("type".into(), Value::String("select".into()));
            map.insert("field".into(), Value::String(field.clone()));
            map.insert("label".into(), Value::String(label.clone()));
            map.insert("value".into(), Value::String(value.clone()));
            map.insert("options".into(), options_to_json(options));
            map.insert("refresh".into(), Value::Bool(*refresh));
        }
        Widget::ModalForm {
            id,
            title,
            submit,
            submit_text,
            cancel,
            content,
            open,
            fields,
            buttons,
            widgets,
        } => {
            map.insert("type".into(), Value::String("modal_form".into()));
            map.insert("id".into(), Value::String(id.clone()));
            map.insert("title".into(), Value::String(title.clone()));
            map.insert("submit".into(), Value::String(submit.clone()));
            map.insert("submit_text".into(), Value::String(submit_text.clone()));
            map.insert("cancel".into(), Value::String(cancel.clone()));
            map.insert("content".into(), Value::String(content.clone()));
            map.insert("open".into(), Value::Bool(*open));
            map.insert(
                "fields".into(),
                Value::Array(fields.iter().map(field_to_json).collect()),
            );
            map.insert(
                "buttons".into(),
                Value::Array(
                    buttons
                        .iter()
                        .map(|(action, text)| {
                            let mut b = Map::new();
                            b.insert("id".into(), Value::String(action.clone()));
                            b.insert("text".into(), Value::String(text.clone()));
                            Value::Object(b)
                        })
                        .collect(),
                ),
            );
            map.insert(
                "widgets".into(),
                Value::Array(widgets.iter().map(widget_to_json).collect()),
            );
        }
        Widget::Row { children } => {
            map.insert("type".into(), Value::String("row".into()));
            map.insert(
                "children".into(),
                Value::Array(children.iter().map(widget_to_json).collect()),
            );
        }
        Widget::Pager {
            page,
            pages,
            total,
            prev_id,
            next_id,
        } => {
            map.insert("type".into(), Value::String("pager".into()));
            map.insert("page".into(), Value::from(*page));
            map.insert("pages".into(), Value::from(*pages));
            map.insert("total".into(), Value::from(*total));
            // 字段名照解析侧：插件写的是 `prev` / `next`，工具印回同名才对得上
            map.insert("prev".into(), Value::String(prev_id.clone()));
            map.insert("next".into(), Value::String(next_id.clone()));
        }
        Widget::Table {
            headers,
            rows,
            ids,
            actions,
            group,
            onselect,
        } => {
            map.insert("type".into(), Value::String("table".into()));
            map.insert(
                "headers".into(),
                Value::Array(headers.iter().map(|h| Value::String(h.clone())).collect()),
            );
            map.insert(
                "rows".into(),
                Value::Array(
                    rows.iter()
                        .map(|r| Value::Array(r.iter().map(|c| Value::String(c.clone())).collect()))
                        .collect(),
                ),
            );
            map.insert(
                "ids".into(),
                Value::Array(ids.iter().map(|i| Value::String(i.clone())).collect()),
            );
            map.insert(
                "actions".into(),
                Value::Array(
                    actions
                        .iter()
                        .map(|(prefix, text)| {
                            let mut a = Map::new();
                            a.insert("prefix".into(), Value::String(prefix.clone()));
                            a.insert("text".into(), Value::String(text.clone()));
                            Value::Object(a)
                        })
                        .collect(),
                ),
            );
            map.insert("group".into(), Value::String(group.clone()));
            map.insert("onselect".into(), Value::String(onselect.clone()));
        }
        Widget::Chart {
            kind,
            labels,
            points,
        } => {
            map.insert("type".into(), Value::String("chart".into()));
            map.insert("kind".into(), Value::String(kind.clone()));
            map.insert(
                "labels".into(),
                Value::Array(labels.iter().map(|l| Value::String(l.clone())).collect()),
            );
            map.insert(
                "points".into(),
                Value::Array(points.iter().map(|p| Value::from(*p)).collect()),
            );
        }
    }
    Value::Object(map)
}

/// 弹窗里的一个字段。
fn field_to_json(field: &FormField) -> Value {
    let mut map = Map::new();
    map.insert("kind".into(), Value::String(field.kind.clone()));
    map.insert("field".into(), Value::String(field.field.clone()));
    map.insert("label".into(), Value::String(field.label.clone()));
    map.insert("value".into(), Value::String(field.value.clone()));
    map.insert("refresh".into(), Value::Bool(field.refresh));
    map.insert("options".into(), options_to_json(&field.options));
    Value::Object(map)
}

/// `(value, label)` 选项对。印成对象数组而不是二元组：工具的输出是给人读的，
/// 而 `["A","A 的显示名"]` 那种位置依赖的写法正是"看着像反了"的来源。
fn options_to_json(options: &[(String, String)]) -> Value {
    Value::Array(
        options
            .iter()
            .map(|(value, label)| {
                let mut o = Map::new();
                o.insert("value".into(), Value::String(value.clone()));
                o.insert("label".into(), Value::String(label.clone()));
                Value::Object(o)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
