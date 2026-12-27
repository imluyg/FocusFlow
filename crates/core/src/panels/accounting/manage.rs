//! 分类管理：分类/子分类的增删改 + 「删除分类时这批账怎么办」三选一。
//!
//! 对应 Lua `get_view` 末尾的 `manage_open` 段（L2198–2374）与 `on_action` 里的 `m_*` 动作。
//! 入口是主列表上的「分类管理」按钮：打开一个弹窗（`ModalForm` 内嵌两张表与操作按钮），
//! 不再把整段管理内容接在主列表最下面；关闭后回到主列表。

use crate::accounting::{self, CategoryDeleteMode, CategoryType};
use crate::ui_model::{FormField, Widget};

use super::{cats_readout, fmt2, modal_btn, subs_readout, AccountingPanel};

pub(crate) fn handles(id: &str) -> bool {
    matches!(
        id,
        "open_manage"
            | "close_manage"
            | "m_add_cat"
            | "m_del_cat_cancel"
            | "m_del_cat_confirm"
            | "m_save_edit_cat"
            | "m_cancel_edit_cat"
            | "m_add_sub"
            | "m_save_edit_sub"
            | "m_cancel_edit_sub"
    ) || id.starts_with("m_edit_cat_sel")
        || id.starts_with("m_del_cat_sel")
        || id.starts_with("m_edit_sub_sel")
        || id.starts_with("m_del_sub_sel")
}

pub(crate) fn field_handled(field: &str) -> bool {
    matches!(
        field,
        "m_del_mode" | "m_del_target" | "m_cat" | "m_name" | "m_type" | "m_sub_name"
    )
}

fn text_field(field: &str, label: &str, value: &str) -> FormField {
    FormField {
        kind: "text".to_string(),
        field: field.to_string(),
        label: label.to_string(),
        value: value.to_string(),
        options: Vec::new(),
        refresh: false,
    }
}

fn type_field(value: &str) -> FormField {
    FormField {
        kind: "select".to_string(),
        field: "m_type".to_string(),
        label: "类型".to_string(),
        value: value.to_string(),
        options: vec![
            ("expense".to_string(), "支出".to_string()),
            ("income".to_string(), "收入".to_string()),
            ("both".to_string(), "双向".to_string()),
        ],
        refresh: false,
    }
}

/// 分类类型 → 表格里那一格的中文；读不出来时不许印成「双向」。
fn type_label(name: &str) -> String {
    match accounting::category_type(name) {
        CategoryType::Unreadable(_) => "读不出来".to_string(),
        CategoryType::Value(t) if t == "income" => "收入".to_string(),
        CategoryType::Value(t) if t == "expense" => "支出".to_string(),
        _ => "双向".to_string(),
    }
}

/// 第一个分类（删掉当前分类之后要落回一个能看的位置）。
fn first_category() -> String {
    let (all, _) = cats_readout();
    all.into_iter().next().unwrap_or_default()
}

/// 分类管理弹窗的正文控件：提示 + 操作按钮 + 分类表 + 子分类表。
pub(crate) fn body(p: &AccountingPanel) -> Vec<Widget> {
    let (cats, cat_gap) = cats_readout();
    let (subs, sub_gap) = subs_readout(&p.m_cat);

    let mut widgets: Vec<Widget> = Vec::new();

    let mut cat_rows: Vec<Vec<String>> = Vec::new();
    let mut cat_ids: Vec<String> = Vec::new();
    for c in &cats {
        cat_rows.push(vec![c.clone(), type_label(c)]);
        cat_ids.push(c.clone());
    }
    let mut sub_rows: Vec<Vec<String>> = Vec::new();
    let mut sub_ids: Vec<String> = Vec::new();
    for s in &subs {
        sub_rows.push(vec![s.clone()]);
        sub_ids.push(s.clone());
    }

    widgets.push(Widget::Label(
        "点击分类行选中分类，下方显示它的子分类；选中后可修改或删除".to_string(),
    ));
    widgets.push(Widget::Row {
        children: vec![
            modal_btn("m_add_cat", "＋ 添加分类", "m_cat_modal"),
            sel_group_btn("m_edit_cat_sel", "修改分类", "mcat"),
            sel_group_btn("m_del_cat_sel", "删除分类", "mcat"),
            modal_btn("m_add_sub", "＋ 添加子分类", "m_sub_modal"),
            sel_group_btn("m_edit_sub_sel", "修改子分类", "msub"),
            sel_group_btn("m_del_sub_sel", "删除子分类", "msub"),
        ],
    });
    widgets.push(Widget::Heading("分类列表".to_string()));
    if !cat_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "（分类清单这次没读全：{cat_gap}。表里缺的分类不代表已被删除）"
        )));
    }
    widgets.push(Widget::Table {
        headers: vec!["分类".to_string(), "类型".to_string()],
        rows: cat_rows,
        ids: cat_ids,
        actions: Vec::new(),
        group: "mcat".to_string(),
        onselect: "m_cat".to_string(),
    });
    widgets.push(Widget::Heading("子分类列表".to_string()));
    widgets.push(Widget::Table {
        headers: vec!["子分类".to_string()],
        rows: sub_rows,
        ids: sub_ids,
        actions: Vec::new(),
        group: "msub".to_string(),
        onselect: String::new(),
    });
    if !sub_gap.is_empty() {
        // 读不动的那一轮交回的是空清单：这一句要是照旧印「暂无子分类」，屏上就把
        // 「没读到」说成了「这个分类没有」。
        widgets.push(Widget::Label(format!(
            "（子分类这一栏这次没读全：{sub_gap}。表里缺的项不代表已被删除）"
        )));
    } else if subs.is_empty() && !p.m_cat.is_empty() {
        widgets.push(Widget::Label(format!(
            "（分类 [{}] 暂无子分类，点上方 ＋ 添加子分类）",
            p.m_cat
        )));
    }
    widgets
}

/// 分类管理弹窗本体（`open = p.manage_open`）。
pub(crate) fn modal(p: &AccountingPanel) -> Widget {
    Widget::ModalForm {
        id: "manage_modal".to_string(),
        title: "分类管理".to_string(),
        submit: "close_manage".to_string(),
        submit_text: "完成".to_string(),
        cancel: "close_manage".to_string(),
        content: String::new(),
        open: p.manage_open,
        fields: Vec::new(),
        buttons: Vec::new(),
        widgets: body(p),
    }
}

/// 分类管理下面那几个小弹窗（添加分类 / 添加子分类 / 删除确认 / 修改分类 / 修改子分类）。
/// 它们仍是顶层 `ModalForm`，由桌面端按 `pv_modal` / `open=true` 找到并盖在管理弹窗上面。
pub(crate) fn modals(p: &AccountingPanel) -> Vec<Widget> {
    let (cats, _) = cats_readout();
    let mut widgets: Vec<Widget> = Vec::new();

    // 添加分类弹窗。
    widgets.push(Widget::ModalForm {
        id: "m_cat_modal".to_string(),
        title: "添加分类".to_string(),
        submit: "m_add_cat".to_string(),
        submit_text: "添加".to_string(),
        cancel: String::new(),
        content: String::new(),
        open: false,
        fields: vec![
            text_field("m_name", "分类名", &p.m_name),
            type_field(&p.m_type),
        ],
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    // 删除分类的「这些记录怎么办」：只有该分类下**有记录**时才会打开。
    let mut del_opts: Vec<(String, String)> = vec![("".to_string(), "（选一个分类）".to_string())];
    for c in &cats {
        let is_self = p.pending_cat_del.as_ref().is_some_and(|d| &d.name == c);
        if !is_self {
            del_opts.push((c.clone(), c.clone()));
        }
    }
    let (del_title, del_content) = match &p.pending_cat_del {
        Some(d) => (
            format!("删除分类 [{}]", d.name),
            format!(
                "这个分类下有 {} 条记录。删分类不会删这些账，但要先决定它们的分类怎么处理。",
                d.count
            ),
        ),
        None => ("删除分类".to_string(), String::new()),
    };
    widgets.push(Widget::ModalForm {
        id: "m_cat_del_modal".to_string(),
        title: del_title,
        submit: "m_del_cat_confirm".to_string(),
        submit_text: "删除".to_string(),
        cancel: "m_del_cat_cancel".to_string(),
        content: del_content,
        open: p.pending_cat_del.is_some(),
        fields: vec![
            FormField {
                kind: "select".to_string(),
                field: "m_del_mode".to_string(),
                label: "这些记录".to_string(),
                value: p.m_del_mode.clone(),
                options: vec![
                    ("keep".to_string(), "保留旧分类名（只删分类）".to_string()),
                    ("unclassified".to_string(), "改成未分类".to_string()),
                    ("move".to_string(), "改到别的分类".to_string()),
                ],
                refresh: false,
            },
            FormField {
                kind: "select".to_string(),
                field: "m_del_target".to_string(),
                label: "改到".to_string(),
                value: p.m_del_target.clone(),
                options: del_opts,
                refresh: false,
            },
        ],
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    // 添加子分类弹窗。
    widgets.push(Widget::ModalForm {
        id: "m_sub_modal".to_string(),
        title: "添加子分类".to_string(),
        submit: "m_add_sub".to_string(),
        submit_text: "添加".to_string(),
        cancel: String::new(),
        content: String::new(),
        open: false,
        fields: vec![text_field("m_sub_name", "子分类名", &p.m_sub_name)],
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    // 分类编辑小弹窗（选中后点「修改分类」）。
    if p.m_edit_open {
        widgets.push(Widget::ModalForm {
            id: "m_edit_cat_modal".to_string(),
            title: "修改分类".to_string(),
            submit: "m_save_edit_cat".to_string(),
            submit_text: "保存".to_string(),
            cancel: "m_cancel_edit_cat".to_string(),
            content: String::new(),
            open: true,
            fields: vec![
                text_field("m_name", "分类名", &p.m_name),
                type_field(&p.m_type),
            ],
            buttons: Vec::new(),
            widgets: Vec::new(),
        });
    }

    // 子分类编辑小弹窗（选中后点「修改子分类」）。
    if p.m_sub_edit_open {
        widgets.push(Widget::ModalForm {
            id: "m_edit_sub_modal".to_string(),
            title: "修改子分类".to_string(),
            submit: "m_save_edit_sub".to_string(),
            submit_text: "保存".to_string(),
            cancel: "m_cancel_edit_sub".to_string(),
            content: String::new(),
            open: true,
            fields: vec![text_field("m_sub_name", "子分类名", &p.m_sub_name)],
            buttons: Vec::new(),
            widgets: Vec::new(),
        });
    }
    widgets
}

fn sel_group_btn(id: &str, text: &str, group: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: None,
        sel: true,
        group: group.to_string(),
    }
}

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    match id {
        "open_manage" => {
            p.manage_open = true;
            p.stats_open = false;
            if p.m_cat.is_empty() {
                p.m_cat = first_category();
            }
        }
        "close_manage" => p.manage_open = false,
        "m_add_cat" => m_add_cat(p),
        "m_del_cat_cancel" => {
            p.pending_cat_del = None;
            p.result_text = "已取消删除分类".to_string();
        }
        "m_del_cat_confirm" => m_del_cat_confirm(p),
        "m_save_edit_cat" => m_save_edit_cat(p),
        "m_cancel_edit_cat" => {
            p.m_edit_open = false;
            p.m_edit_old.clear();
            p.m_type_unknown = false;
        }
        "m_add_sub" => m_add_sub(p),
        "m_save_edit_sub" => m_save_edit_sub(p),
        "m_cancel_edit_sub" => {
            p.m_sub_edit_open = false;
            p.m_sub_edit_old.clear();
        }
        _ => {
            if let Some(name) = id.strip_prefix("m_edit_cat_sel") {
                m_edit_cat_sel(p, name);
            } else if let Some(name) = id.strip_prefix("m_del_cat_sel") {
                m_del_cat_sel(p, name);
            } else if let Some(name) = id.strip_prefix("m_edit_sub_sel") {
                if name.is_empty() || p.m_cat.is_empty() {
                    return;
                }
                p.m_sub_edit_old = name.to_string();
                p.m_sub_name = name.to_string();
                p.m_sub_edit_open = true;
            } else if let Some(name) = id.strip_prefix("m_del_sub_sel") {
                m_del_sub_sel(p, name);
            }
        }
    }
}

fn m_add_cat(p: &mut AccountingPanel) {
    // 空名/纯空格就地拦下：宿主的 add_category 只回 id，没有原因串。
    p.m_name = p.m_name.trim().to_string();
    if p.m_name.is_empty() {
        p.result_text = "分类名不能是空的（也别只打空格）".to_string();
        return;
    }
    // 用「带原因」那一版：只回 id 的 `add_category` 让这一句永远停在
    // 「添加分类失败：」四个字上，而旧 Lua 把宿主交回的原因拼在后面
    // （空名 / 已经存在 / 库打不开 / 查重读不出来各是一句话）。
    let (new_id, why) = accounting::add_category_outcome(&p.m_name, &p.m_type, &[]);
    if new_id > 0 {
        p.result_text = format!("分类 [{}] 已添加", p.m_name);
        p.m_cat = p.m_name.clone();
        p.m_name.clear();
    } else if why.is_empty() {
        p.result_text = "添加分类失败：".to_string();
    } else {
        p.result_text = format!("添加分类失败：{why}");
    }
}

fn m_edit_cat_sel(p: &mut AccountingPanel, name: &str) {
    if name.is_empty() {
        return;
    }
    p.m_edit_old = name.to_string();
    p.m_name = name.to_string();
    match accounting::category_type(name) {
        CategoryType::Unreadable(why) => {
            // 读不出来时下拉留默认值；保存只改名、不动类型。
            p.m_type_unknown = true;
            p.m_type = "both".to_string();
            p.result_text = format!(
                "分类 [{name}] 的类型这一轮读不出来：{why}；下拉里是默认值，保存只改名、不动类型"
            );
        }
        CategoryType::Value(t) => {
            p.m_type_unknown = false;
            // 空串是旧库合法值「没设类型」，表格里按「双向」显示。下拉也必须明确落到
            // both：不能跳过赋值，把上一个编辑对象留在 m_type 里的支出/收入带进来
            // —— 那样只改个名字保存，就会把这个旧分类的类型悄悄改掉。
            p.m_type = if t.is_empty() { "both".to_string() } else { t };
        }
        CategoryType::Absent => p.m_type_unknown = false,
    }
    p.m_edit_open = true;
}

fn m_del_cat_sel(p: &mut AccountingPanel, name: &str) {
    if name.is_empty() {
        return;
    }
    let (count, why) = accounting::category_record_count(name);
    if !why.is_empty() {
        // 不知道有几条就不许删：把「读不动」当成「0 条、放心删」等于许了一个不知道的诺。
        p.result_text =
            format!("没删分类：这一轮读不出 [{name}] 下有几条记录（{why}），先刷新再试");
        return;
    }
    if count == 0 {
        let (ok, msg) = accounting::delete_category(name);
        p.result_text = if ok {
            format!("分类 [{name}] 已删除（这一类下面没有记录）")
        } else {
            format!("删除失败：{msg}")
        };
        if ok {
            p.m_cat = first_category();
        }
        super::reset_stale_filters(p);
    } else {
        // 有记录：先问这批账怎么处理，取消是默认结局。
        p.pending_cat_del = Some(super::PendingCatDel {
            name: name.to_string(),
            count,
        });
        p.m_del_mode = "keep".to_string();
        p.m_del_target.clear();
        p.result_text.clear();
    }
}

fn m_del_cat_confirm(p: &mut AccountingPanel) {
    let Some(pending) = p.pending_cat_del.clone() else {
        p.result_text = "没有待确认的删除分类（刷新后再试）".to_string();
        return;
    };
    let name = pending.name.clone();
    if p.m_del_mode == "move" && (p.m_del_target.is_empty() || p.m_del_target == name) {
        // 与 Lua 一致：这一支**不关弹窗**（pending 留着），用户才能接着选目标分类。
        p.result_text = "要「改到别的分类」得先在下拉里选一个目标分类（不能是它自己）".to_string();
        return;
    }
    p.pending_cat_del = None;
    let mode = CategoryDeleteMode::parse(&p.m_del_mode, &p.m_del_target);
    let (ok, msg) = match &mode {
        Ok(m) => accounting::delete_category_with(&name, m.clone()),
        Err(e) => (false, e.clone()),
    };
    if ok {
        let went = match &mode {
            Ok(CategoryDeleteMode::Unclassified) => {
                format!("{} 条记录已改成未分类", pending.count)
            }
            Ok(CategoryDeleteMode::Move(target)) => format!(
                "{} 条记录已改到分类 [{}]（子分类已清空）",
                pending.count, target
            ),
            _ => format!(
                "{} 条记录保留旧分类名（分类排行里还能看到，可筛出来改）",
                pending.count
            ),
        };
        p.result_text = format!("分类 [{name}] 已删除；{went}");
        p.m_cat = first_category();
        super::reset_stale_filters(p);
    } else {
        p.result_text = format!("删除失败：{msg}");
    }
}

fn m_save_edit_cat(p: &mut AccountingPanel) {
    if p.m_edit_old.is_empty() {
        return;
    }
    // 与「添加分类」同一前置：先 trim、空名就地拦下（否则 m_cat 会指向一个不存在的名字）。
    p.m_name = p.m_name.trim().to_string();
    if p.m_name.is_empty() {
        p.result_text = "分类名不能是空的（也别只打空格）".to_string();
        return;
    }
    let old_name = p.m_edit_old.clone();
    let new_name = p.m_name.clone();
    // 分类预算以分类名为键存在偏好里。改名必须把这条键一起迁走，否则旧预算挂成幽灵、
    // 新名字的分类没预算，之后记在新分类下的支出一条都不扣。
    let budget_to_move = if old_name != new_name {
        p.prefs.budget.cats.get(&old_name).copied()
    } else {
        None
    };
    if let Some(amount) = budget_to_move {
        if let Some(other) = p.prefs.budget.cats.get(&new_name).copied() {
            p.result_text = format!(
                "没改名：新名字 [{new_name}] 下已经挂着一条旧的分类预算（{} 元），而 [{old_name}] 还有 {} 元预算。请先到预算页清掉 [{new_name}] 那条旧预算再回来改名；两条不能相加，也不能悄悄丢掉一条",
                fmt2(other),
                fmt2(amount)
            );
            return;
        }
    }
    // 撤回改名时用：尽量保留改名前原来的类型。
    let original_type = match accounting::category_type(&old_name) {
        CategoryType::Value(t) if !t.is_empty() => Some(t),
        _ => None,
    };
    // 类型这一轮没读出来 ⇒ 交 None（宿主那侧的解释是「保持原类型」）。
    let ctype = if p.m_type_unknown {
        None
    } else {
        Some(p.m_type.as_str())
    };
    let (ok, msg) = accounting::update_category(&old_name, &new_name, ctype);
    if !ok {
        p.result_text = format!("更新失败：{msg}");
        p.m_edit_open = false;
        p.m_edit_old.clear();
        p.m_type_unknown = false;
        super::reset_stale_filters(p);
        return;
    }

    if let Some(amount) = budget_to_move {
        p.prefs.budget.cats.remove(&old_name);
        p.prefs.budget.cats.insert(new_name.clone(), amount);
        if let Err(e) = p.prefs.save() {
            // 数据库已经改完名，但预算迁移没落盘：先把内存预算放回原名，再撤回数据库改名。
            p.prefs.budget.cats.remove(&new_name);
            p.prefs.budget.cats.insert(old_name.clone(), amount);
            let (rolled, rollback_why) =
                accounting::update_category(&new_name, &old_name, original_type.as_deref());
            if rolled {
                p.result_text = format!(
                    "分类没有改名：分类预算没存下来（{e}）。已撤回数据库里的改名，分类与预算都留在 [{old_name}]；修好偏好存储后再试"
                );
                // 保留编辑弹窗与编辑态，预算与数据库都已回到改名前，用户可直接重试。
                return;
            }
            // 撤回也失败：数据库实际已是新名字。内存里保留迁移后的预算，保持本进程可继续用，
            // 但必须把“偏好盘上可能还是旧键”这个后果明确说出来。
            p.prefs.budget.cats.remove(&old_name);
            p.prefs.budget.cats.insert(new_name.clone(), amount);
            p.result_text = format!(
                "分类已改名为 [{new_name}]，但分类预算没存下来（{e}），且撤回改名也失败（{rollback_why}）。本次运行按新分类与迁移后的预算显示；重启后请到预算页核对，必要时重设 [{new_name}] 的预算"
            );
            p.m_edit_open = false;
            p.m_edit_old.clear();
            p.m_type_unknown = false;
            p.m_cat = new_name;
            p.m_name.clear();
            super::reset_stale_filters(p);
            return;
        }
    }

    p.result_text = format!(
        "分类已更新为 [{}]{}",
        p.m_name,
        if p.m_type_unknown {
            "（类型没动：这一轮没读出来）"
        } else {
            ""
        }
    );
    p.m_edit_open = false;
    p.m_edit_old.clear();
    p.m_type_unknown = false;
    p.m_cat = p.m_name.clone();
    p.m_name.clear();
    super::reset_stale_filters(p);
}

fn m_add_sub(p: &mut AccountingPanel) {
    if p.m_cat.is_empty() {
        p.result_text = "请先在左侧分类列表点击选中一个分类".to_string();
        return;
    }
    let (ok, msg) = accounting::add_subcategory(&p.m_cat, &p.m_sub_name);
    p.result_text = if ok {
        format!("子分类 [{}] 已添加到 [{}]", p.m_sub_name, p.m_cat)
    } else {
        format!("添加失败：{msg}")
    };
    if ok {
        p.m_sub_name.clear();
    }
}

fn m_save_edit_sub(p: &mut AccountingPanel) {
    if p.m_cat.is_empty() || p.m_sub_edit_old.is_empty() {
        return;
    }
    let (ok, msg) = accounting::update_subcategory(&p.m_cat, &p.m_sub_edit_old, &p.m_sub_name);
    p.result_text = if ok {
        format!("子分类已更新为 [{}]", p.m_sub_name)
    } else {
        format!("更新失败：{msg}")
    };
    p.m_sub_edit_open = false;
    p.m_sub_edit_old.clear();
    if ok {
        p.m_sub_name.clear();
    }
    super::reset_stale_filters(p);
}

fn m_del_sub_sel(p: &mut AccountingPanel, name: &str) {
    if name.is_empty() || p.m_cat.is_empty() {
        p.result_text = "请先在左侧分类列表点击选中一个分类".to_string();
        return;
    }
    let (ok, msg) = accounting::delete_subcategory(&p.m_cat, name);
    p.result_text = if ok {
        format!("子分类 [{name}] 已删除")
    } else {
        format!("删除失败：{msg}")
    };
    if ok {
        p.m_sub_name.clear();
    }
    super::reset_stale_filters(p);
}

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    match field {
        "m_del_mode" => p.m_del_mode = value.to_string(),
        "m_del_target" => p.m_del_target = value.to_string(),
        "m_cat" => p.m_cat = value.to_string(),
        "m_name" => p.m_name = value.to_string(),
        "m_type" => {
            p.m_type = value.to_string();
            // 用户在这个下拉里挑过一次，这一格就不再是「我们不知道的值」了：
            // 保存要按他挑的写（不设这条，读不出来那一轮就永远改不了类型）。
            p.m_type_unknown = false;
        }
        "m_sub_name" => p.m_sub_name = value.to_string(),
        _ => {}
    }
}
