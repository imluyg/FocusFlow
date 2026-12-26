//! 模板与快速记账：一行写法（`parse_quick`）+ 常用模板子页。
//!
//! 对应 Lua 的 `parse_quick`（L466–538）、`templates_view`（L1850–1888）与 `on_action` 里
//! `open_tpl` / `close_tpl` / `tpl_add` / `tpl_del_sel` / `tpl_use` 那几支。模板存在
//! `accounting::prefs`（跨会话），子页状态住面板里。
//!
//! 与 Lua 的唯一一处差异（刻意）：删除模板时若写盘失败，显示「模板没存下来：<原因>」而不是
//! 「已删除模板」。Lua 那边 `save_templates()` 写失败先设了失败句子、紧接着又被「已删除」盖掉，
//! 而这份文件自己的规矩是「写失败必须说出来」。

use crate::accounting::prefs::{Template, TPL_MAX};
use crate::ui_model::{FormField, PluginView, Widget};

use super::{
    btn, cats_readout, fmt2, modal_btn, norm_date, sel_btn, subs_readout, today, AccountingPanel,
};

/// 快速记账/模板内容解析出来的一笔。
#[derive(Debug)]
pub(crate) struct QuickRec {
    pub(crate) rtype: String,
    pub(crate) amount: f64,
    pub(crate) item: String,
    pub(crate) category: String,
    pub(crate) subcategory: String,
    pub(crate) date: String,
}

pub(crate) fn handles(id: &str) -> bool {
    matches!(
        id,
        "open_tpl" | "close_tpl" | "tpl_add" | "tpl_del_sel" | "tpl_use" | "q_save"
    )
}

pub(crate) fn field_handled(field: &str) -> bool {
    matches!(field, "tpl_name" | "tpl_syntax" | "tpl_row")
}

/// 语法：`[+]<金额> <名称...> [分类[/子分类]] [@日期]`。
///
/// 从右往左摘 `@日期` 与分类（或 `分类/子分类`），剩下的第一个词必须是金额、其后是名称。
pub(crate) fn parse_quick(raw: &str) -> Result<QuickRec, String> {
    let mut tokens: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    if tokens.is_empty() {
        return Err("先写金额和名称（例如 25 午饭 食品饮料/午餐）".to_string());
    }
    let mut first = tokens[0].as_str();
    let rtype = match first.strip_prefix('+') {
        Some(rest) => {
            first = rest;
            "收入"
        }
        None => "支出",
    };
    let amount = first
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| "第一个词得是金额（例如 25 或 12.50，加号开头表示收入）".to_string())?;
    let (cats, cat_why) = cats_readout();
    let mut date: Option<String> = None;
    let mut cat: Option<String> = None;
    let mut sub: Option<String> = None;
    let mut i = tokens.len() - 1;
    while i >= 1 {
        let tok = tokens[i].clone();
        if let Some(rest) = tok.strip_prefix('@') {
            if date.is_some() {
                return Err("日期只能写一次".to_string());
            }
            let d = norm_date(rest)
                .ok_or_else(|| format!("日期「{rest}」认不出来（写成 @2026-12-05 或省略）"))?;
            date = Some(d);
            tokens.remove(i);
        } else if cat.is_none() {
            if let Some((c, sb)) = tok.split_once('/') {
                if c.is_empty() || sb.is_empty() {
                    return Err("分类写成「分类/子分类」两截（例如 食品饮料/午餐）".to_string());
                }
                cat = Some(c.to_string());
                sub = Some(sb.to_string());
                tokens.remove(i);
            } else if cats.iter().any(|c| c == &tok) {
                cat = Some(tok);
                tokens.remove(i);
            }
        }
        i -= 1;
    }
    if tokens.len() < 2 {
        return Err("金额后面要有名称（例如 25 午饭）".to_string());
    }
    let item = tokens[1..].join(" ");
    if let Some(c) = &cat {
        if !cats.iter().any(|k| k == c) && cat_why.is_empty() {
            return Err(format!(
                "分类「{c}」不在分类清单里（要新建请去「分类管理」）"
            ));
        }
    }
    if let (Some(c), Some(s)) = (&cat, &sub) {
        if !s.is_empty() && cats.iter().any(|k| k == c) {
            let (list, sub_why) = subs_readout(c);
            if sub_why.is_empty() && !list.iter().any(|x| x == s) {
                let names = if list.is_empty() {
                    "（这个分类还没有子分类）".to_string()
                } else {
                    list.join("、")
                };
                return Err(format!("分类「{c}」下没有子分类「{s}」（现有：{names}）"));
            }
        }
    }
    Ok(QuickRec {
        rtype: rtype.to_string(),
        amount,
        item,
        category: cat.unwrap_or_default(),
        subcategory: sub.unwrap_or_default(),
        date: date.unwrap_or_else(today),
    })
}

/// 模板子页（Lua 的 `templates_view`）。
pub(crate) fn templates_view(p: &AccountingPanel) -> PluginView {
    let mut widgets: Vec<Widget> = vec![
        Widget::Heading("常用模板（点一行选中，再按「记一笔」）".to_string()),
        Widget::Row {
            children: vec![
                btn("close_tpl", "← 返回记账"),
                modal_btn("open_tpl_add", "＋ 存模板", "tpl_add_modal"),
                sel_btn("tpl_use", "记一笔"),
                sel_btn("tpl_del_sel", "删除"),
            ],
        },
        Widget::Label(
            "存模板用与快速记账同一套写法：[+]<金额> <名称> [分类[/子分类]]；日期不存（每次记在今天），渠道沿用上次那个"
                .to_string(),
        ),
    ];
    if !p.prefs.template_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "模板这一栏没读全：{}",
            p.prefs.template_gap
        )));
    }
    if !p.tpl_msg.is_empty() {
        widgets.push(Widget::Label(p.tpl_msg.clone()));
    }
    if p.prefs.templates.is_empty() {
        widgets.push(Widget::Label(
            "还没有模板：点「＋ 存模板」，例如 模板名「午饭」、内容「25 午饭 食品饮料/午餐」"
                .to_string(),
        ));
    } else {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut ids: Vec<String> = Vec::new();
        for (i, t) in p.prefs.templates.iter().enumerate() {
            rows.push(vec![
                t.name.clone(),
                t.rtype.clone(),
                fmt2(t.amount),
                t.item.clone(),
                if t.cat.is_empty() {
                    "（无）".to_string()
                } else {
                    t.cat.clone()
                },
                t.sub.clone(),
            ]);
            ids.push((i + 1).to_string());
        }
        widgets.push(Widget::Table {
            headers: ["模板", "类型", "金额", "名称", "分类", "子分类"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            rows,
            ids,
            actions: Vec::new(),
            group: String::new(),
            onselect: "tpl_row".to_string(),
        });
    }
    widgets.push(Widget::ModalForm {
        id: "tpl_add_modal".to_string(),
        title: "存为模板".to_string(),
        submit: "tpl_add".to_string(),
        submit_text: "保存".to_string(),
        cancel: String::new(),
        content: String::new(),
        open: false,
        fields: vec![
            FormField {
                kind: "text".to_string(),
                field: "tpl_name".to_string(),
                label: "模板名".to_string(),
                value: p.tpl_name.clone(),
                options: Vec::new(),
                refresh: false,
            },
            FormField {
                kind: "text".to_string(),
                field: "tpl_syntax".to_string(),
                label: "内容（同快速记账）".to_string(),
                value: p.tpl_syntax.clone(),
                options: Vec::new(),
                refresh: false,
            },
        ],
        buttons: Vec::new(),
        widgets: Vec::new(),
    });
    PluginView {
        title: "模板".to_string(),
        widgets,
    }
}

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    match id {
        "open_tpl" => {
            p.tpl_open = true;
            p.budget_open = false;
            // 旧 Lua 的 `open_tpl` 清统计与分类管理（模板页从主列表进，但管理态会残留）。
            p.stats_open = false;
            p.manage_open = false;
            p.tpl_msg.clear();
            p.tpl_sel.clear();
        }
        "close_tpl" => p.tpl_open = false,
        "tpl_add" => tpl_add(p),
        "tpl_del_sel" => tpl_del_sel(p),
        "tpl_use" => tpl_use(p),
        "q_save" => q_save(p),
        _ => {}
    }
}

/// 主页面那一行「快速记账」：解析 → 写库 → 换掉「上次那一套」→ 说清记到哪儿了。
///
/// 分类刻意**不沿用上次**（错分类比「未分类」更难发现）；渠道沿用，并在结果里说出来。
fn q_save(p: &mut AccountingPanel) {
    let rec = match parse_quick(&p.q_input) {
        Ok(rec) => rec,
        Err(why) => {
            p.list_msg = format!("没记上：{why}");
            return;
        }
    };
    let store = p.prefs.last_store.clone();
    match crate::accounting::add_expense_outcome(
        &rec.rtype,
        &rec.item,
        Some(&store),
        &rec.date,
        rec.amount,
        Some(&rec.category),
        Some(&rec.subcategory),
        Some(""),
    ) {
        Ok(new_id) => {
            let where_ = if rec.category.is_empty() {
                "（没写分类，可用「未分类」筛出来补）".to_string()
            } else if rec.subcategory.is_empty() {
                format!("（{}）", rec.category)
            } else {
                format!("（{}/{}）", rec.category, rec.subcategory)
            };
            p.list_msg = format!(
                "已记一笔 #{new_id}：{} {} {}{}",
                rec.date,
                rec.item,
                fmt2(rec.amount),
                where_
            );
            if !store.is_empty() {
                p.list_msg = format!("{} · 渠道沿用：{store}", p.list_msg);
            }
            remember_type_and_category(p, &rec.rtype, &rec.category, &rec.subcategory);
            p.q_input.clear();
            // 补记的（日期早于今天）不跳回第 1 页：它本来就排在后面的页里。
            if rec.date.as_str() >= today().as_str() {
                p.page = 1;
            }
        }
        Err(why) => {
            let reason = if why.is_empty() {
                "记账库写入失败（库正被占用或打不开）".to_string()
            } else {
                why
            };
            p.list_msg = format!("没记上：{reason}");
            tracing::warn!("快速记账没保存：{reason}");
        }
    }
}

fn save_templates(p: &mut AccountingPanel) -> bool {
    // 失败必须说出来：模板是「下次还能一键记」的东西，静默丢掉等于骗人。
    match p.prefs.save() {
        Ok(()) => true,
        Err(e) => {
            p.tpl_msg = format!("模板没存下来：{e}");
            tracing::warn!("记账：模板没存下来：{e}");
            false
        }
    }
}

/// 一笔账成功落库后，更新“上次类型/分类”与当前草稿，并落盘。
///
/// 快速记账与一键模板都走这里（表单/编辑保存走 `mod::save_last` 的同口径规则）。
/// 类型无条件更新；分类只在这次真填了才换，否则类型切换时要把上一个类型的旧分类清掉
/// —— 不然下一次新增/重开面板会预填“支出 + 工资收入”这种错配。
fn remember_type_and_category(
    p: &mut AccountingPanel,
    rtype: &str,
    category: &str,
    subcategory: &str,
) {
    let type_changed = p.prefs.last_type != rtype;
    p.prefs.last_type = rtype.to_string();
    p.draft.rtype = rtype.to_string();
    if !category.is_empty() {
        p.prefs.last_cat = category.to_string();
        p.prefs.last_sub = subcategory.to_string();
        p.draft.category = category.to_string();
        p.draft.subcategory = subcategory.to_string();
    } else if type_changed {
        p.prefs.last_cat.clear();
        p.prefs.last_sub.clear();
        p.draft.category.clear();
        p.draft.subcategory.clear();
    }
    if type_changed || !category.is_empty() {
        if let Err(e) = p.prefs.save() {
            tracing::warn!("记账：上次分类/类型没存下来（不影响记账）：{e}");
        }
    }
}

fn tpl_add(p: &mut AccountingPanel) {
    let name = p.tpl_name.trim();
    if name.is_empty() {
        p.tpl_msg = "没存模板：先写个模板名（例如 午饭）".to_string();
        return;
    }
    if p.prefs.templates.iter().any(|t| t.name == name) {
        p.tpl_msg = format!("没存模板：已经有叫「{name}」的模板了（先删掉旧的）");
        return;
    }
    if p.prefs.templates.len() >= TPL_MAX {
        p.tpl_msg = format!("没存模板：最多 {TPL_MAX} 条（先删一条）");
        return;
    }
    // 内容沿用快速记账那套写法：分类/子分类照现有清单校验，日期不存（记的时候写今天）。
    let rec = match parse_quick(&p.tpl_syntax) {
        Ok(rec) => rec,
        Err(why) => {
            p.tpl_msg = format!("没存模板：{why}");
            return;
        }
    };
    let name = name.to_string();
    p.prefs.templates.push(Template {
        name: name.clone(),
        rtype: rec.rtype,
        amount: rec.amount,
        item: rec.item.clone(),
        cat: rec.category,
        sub: rec.subcategory,
    });
    if save_templates(p) {
        p.tpl_msg = format!("已存模板「{name}」：{} {}", rec.item, fmt2(rec.amount));
        p.tpl_name.clear();
        p.tpl_syntax.clear();
    } else {
        // 写盘失败：把刚加进内存的那条撤回来。否则页面上显示一条并不存在的模板，
        // 再次保存同名模板还会被查重挡住（写屏障期间永远保存不上）。
        p.prefs.templates.pop();
    }
}

fn tpl_del_sel(p: &mut AccountingPanel) {
    let idx = p.tpl_sel.parse::<usize>().ok();
    let bad = idx
        .map(|i| i < 1 || i > p.prefs.templates.len())
        .unwrap_or(true);
    if bad {
        p.tpl_msg = "先在模板列表里点一行，再按「删除」".to_string();
        return;
    }
    let idx = idx.unwrap();
    let removed = p.prefs.templates.remove(idx - 1);
    let name = removed.name.clone();
    if save_templates(p) {
        p.tpl_sel.clear();
        p.tpl_msg = format!("已删除模板「{name}」");
    } else {
        // 写盘失败：磁盘上那条还在，内存里也要放回原位，否则界面消失、重启又复现。
        // tpl_sel 保留，修好偏好后可以直接重试删除。
        p.prefs.templates.insert(idx - 1, removed);
    }
}

fn tpl_use(p: &mut AccountingPanel) {
    let idx = p.tpl_sel.parse::<usize>().ok();
    let bad = idx
        .map(|i| i < 1 || i > p.prefs.templates.len())
        .unwrap_or(true);
    if bad {
        p.tpl_msg = "先在模板列表里点一行，再按「记一笔」".to_string();
        return;
    }
    let t = p.prefs.templates[idx.unwrap() - 1].clone();
    // 模板里的分类/子分类可能已经被删掉：不许照旧写进一个不存在的分类。
    let (all, cat_why) = cats_readout();
    if !t.cat.is_empty() {
        if !cat_why.is_empty() {
            p.tpl_msg = format!("没记上：分类清单这次没读全（{cat_why}），先刷新再试");
            return;
        }
        if !all.iter().any(|c| c == &t.cat) {
            p.tpl_msg = format!(
                "没记上：模板「{}」里的分类「{}」已经不在分类清单里了（删掉这条模板重新存一个）",
                t.name, t.cat
            );
            return;
        }
    }
    if !t.cat.is_empty() && !t.sub.is_empty() {
        let (list, sub_why) = subs_readout(&t.cat);
        if !sub_why.is_empty() {
            p.tpl_msg = format!("没记上：子分类清单这次没读全（{sub_why}），先刷新再试");
            return;
        }
        if !list.iter().any(|x| x == &t.sub) {
            p.tpl_msg = format!(
                "没记上：模板「{}」里的子分类「{}」已经不在「{}」下了（删掉这条模板重新存一个）",
                t.name, t.sub, t.cat
            );
            return;
        }
    }
    // 渠道不存进模板（存了就是一次性的旧值）：沿用「上次的渠道」，与快速记账同一条规矩。
    let store = p.prefs.last_store.clone();
    let date = today();
    match crate::accounting::add_expense_outcome(
        &t.rtype,
        &t.item,
        Some(&store),
        &date,
        t.amount,
        Some(&t.cat),
        Some(&t.sub),
        Some(""),
    ) {
        Ok(new_id) => {
            p.list_msg = format!(
                "已按模板「{}」记一笔 #{new_id}：{date} {} {}",
                t.name,
                t.item,
                fmt2(t.amount)
            );
            if !store.is_empty() {
                p.list_msg = format!("{} · 渠道沿用：{store}", p.list_msg);
            }
            // 与快速记账同一口径：模板也是最近一笔，下一次新增会沿用这次的类型与分类。
            remember_type_and_category(p, &t.rtype, &t.cat, &t.sub);
            p.tpl_open = false;
            p.page = 1;
        }
        Err(why) => {
            let reason = if why.is_empty() {
                "记账库写入失败（库正被占用或打不开）".to_string()
            } else {
                why
            };
            p.tpl_msg = format!("没记上：{reason}");
            tracing::warn!("按模板记账没保存：{reason}");
        }
    }
}

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    match field {
        "tpl_row" => p.tpl_sel = value.to_string(),
        "tpl_name" => p.tpl_name = value.to_string(),
        "tpl_syntax" => p.tpl_syntax = value.to_string(),
        _ => {}
    }
}
