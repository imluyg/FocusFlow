//! 预算子页：总预算 + 每个分类的预算（每月同一份，只算支出），顺带摆本月的已用与剩余。
//!
//! 对应 Lua 的 `budget_view`（L1891–1955）与 `on_action` 里 `open_budget` / `close_budget` /
//! `bud_save_total` / `bud_set` / `bud_clear` 那五支。预算是跨会话偏好（`accounting::prefs`）。

use crate::accounting;
use crate::ui_model::{PluginView, Widget};

use super::{btn, cats_readout, fmt2, AccountingPanel};

pub(crate) fn handles(id: &str) -> bool {
    matches!(
        id,
        "open_budget" | "close_budget" | "bud_save_total" | "bud_set" | "bud_clear"
    )
}

pub(crate) fn field_handled(field: &str) -> bool {
    matches!(field, "bud_total" | "bud_amount" | "bud_sel")
}

/// 预算子页（Lua 的 `budget_view`）。
pub(crate) fn budget_view(p: &AccountingPanel) -> PluginView {
    let ym = chrono::Local::now().format("%Y-%m").to_string();
    let mut widgets: Vec<Widget> = vec![
        Widget::Heading("月度预算（每月同一份，只算支出）".to_string()),
        Widget::Row {
            children: vec![btn("close_budget", "← 返回记账")],
        },
        Widget::Label(
            "总预算可以留空（= 不设）；分类预算是可选的，只有设了预算的分类才会在统计页里比一比。"
                .to_string(),
        ),
    ];
    if !p.prefs.budget_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "预算这一栏没读全：{}",
            p.prefs.budget_gap
        )));
    }
    if !p.bud_msg.is_empty() {
        widgets.push(Widget::Label(p.bud_msg.clone()));
    }
    widgets.push(Widget::Row {
        children: vec![
            Widget::TextInput {
                field: "bud_total".to_string(),
                label: "本月总预算（元）".to_string(),
                value: p.bud_total_input.clone(),
            },
            btn("bud_save_total", "保存总预算"),
        ],
    });

    // 只有设过预算才去问概览：没设预算的用户一次查询都不多付。
    let has_budget = p.prefs.budget.total > 0.0 || !p.prefs.budget.cats.is_empty();
    let (ov, ov_gap) = if has_budget {
        accounting::overview(&ym, 1)
    } else {
        (None, String::new())
    };
    // 这一页只摆「本月已用」：概览里另几段（最大一笔、趋势序列、本月合计）读不到，
    // 不影响分类支出这一段的数。以前只要 gap 非空就把整列写成「读不出来」，等于
    // 因为最大一笔那一行读不出，把每一类明明读全的已用与剩余全抹掉。
    let cats_unreadable =
        has_budget && (ov.is_none() || super::stats::ov_gap_has(&ov_gap, "分类排行没读全"));
    let usage_gap = if cats_unreadable {
        if ov_gap.is_empty() {
            "记账库打不开".to_string()
        } else {
            ov_gap.clone()
        }
    } else {
        String::new()
    };

    widgets.push(Widget::Separator);
    widgets.push(Widget::Heading(
        "分类预算（点一行选中，再填金额）".to_string(),
    ));
    let (cat_names, cat_gap) = budget_cat_names_with_gap(p);
    if !cat_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "分类清单这次没读全：{cat_gap}。表里只剩已设过预算的那几项，不代表分类已被删除"
        )));
    }
    if !usage_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "本月已用这一列这次没读全：{usage_gap}。下面写「读不出来」的那一格不是 0"
        )));
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for name in cat_names {
        let limit = p.prefs.budget.cats.get(&name).copied();
        // 概览里的分类只收「支出 > 0」的那一批，所以「不在表里」与 0 是同一件事 —— 这与 Lua 的
        // `cat_spent` 同一口径：不许把「这个月这一类没花钱」画成「—」（那是读不到的意思）。
        let used = if cats_unreadable {
            None
        } else {
            ov.as_ref().map(|o| {
                o.cats
                    .iter()
                    .find(|c| c.category == name)
                    .map(|c| c.expense)
                    .unwrap_or(0.0)
            })
        };
        let used_txt = if cats_unreadable {
            "读不出来".to_string()
        } else {
            used.map(fmt2).unwrap_or_else(|| "—".to_string())
        };
        let left_txt = match limit {
            None => "—".to_string(),
            Some(limit) => {
                if cats_unreadable {
                    "读不出来".to_string()
                } else if let Some(used) = used {
                    let left = limit - used;
                    if left < 0.0 {
                        format!("超 {}", fmt2(-left))
                    } else {
                        fmt2(left)
                    }
                } else {
                    "—".to_string()
                }
            }
        };
        rows.push(vec![
            name.clone(),
            match limit {
                Some(v) => fmt2(v),
                None => "（未设）".to_string(),
            },
            used_txt,
            left_txt,
        ]);
        ids.push(name);
    }
    widgets.push(Widget::Table {
        headers: ["分类", "预算", "本月已用", "剩余"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        rows,
        ids,
        actions: Vec::new(),
        group: String::new(),
        onselect: "bud_sel".to_string(),
    });

    if p.bud_sel.is_empty() {
        widgets.push(Widget::Label(
            "点上面一行分类，才会出现填金额的那一栏".to_string(),
        ));
    } else {
        widgets.push(Widget::Row {
            children: vec![
                Widget::TextInput {
                    field: "bud_amount".to_string(),
                    label: format!("[{}] 的预算（元）", p.bud_sel),
                    value: p.bud_amount.clone(),
                },
                btn("bud_set", "设置"),
                btn("bud_clear", "清除"),
            ],
        });
    }

    PluginView {
        title: "预算".to_string(),
        widgets,
    }
}

/// 要摆的名字：先按分类清单的顺序，再补上「预算还挂着但分类已被删」的（不摆出来就永远清不掉）。
pub(crate) fn budget_cat_names(p: &AccountingPanel) -> Vec<String> {
    budget_cat_names_with_gap(p).0
}

/// 与 [`budget_cat_names`] 同一份名单，同时把分类清单没读全的原因带出来。
fn budget_cat_names_with_gap(p: &AccountingPanel) -> (Vec<String>, String) {
    let (all, gap) = cats_readout();
    let mut names: Vec<String> = Vec::new();
    for c in all {
        if !names.contains(&c) {
            names.push(c);
        }
    }
    for name in p.prefs.budget.cats.keys() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    (names, gap)
}

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    match id {
        "open_budget" => {
            p.budget_open = true;
            p.tpl_open = false;
            // 旧 Lua 的 `open_budget` 把其余子页一并清掉（统计/盈亏/分类管理）：
            // 任何一格留着都会在关掉预算之后把页面落回上一次那个子页。
            p.stats_open = false;
            p.pl_open = false;
            p.manage_open = false;
            p.bud_msg.clear();
            p.bud_sel.clear();
            p.bud_amount.clear();
            p.bud_total_input = if p.prefs.budget.total > 0.0 {
                fmt2(p.prefs.budget.total)
            } else {
                String::new()
            };
        }
        "close_budget" => p.budget_open = false,
        "bud_save_total" => {
            let raw = p.bud_total_input.trim().to_string();
            let n = if raw.is_empty() {
                0.0
            } else {
                match raw.parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => v,
                    _ => {
                        p.bud_msg =
                            "没存：总预算要写一个不小于 0 的数字（留空 = 不设总预算）".to_string();
                        return;
                    }
                }
            };
            let old = p.prefs.budget.total;
            p.prefs.budget.total = n;
            if save_budget(p) {
                p.bud_msg = if n > 0.0 {
                    format!("总预算已存：{}（每月同一份，只算支出）", fmt2(n))
                } else {
                    "总预算已清空（分类预算不受影响）".to_string()
                };
            } else {
                // 写盘失败：内存里的预算要回到保存前的值，否则界面显示已改、磁盘却没改。
                p.prefs.budget.total = old;
            }
        }
        "bud_set" => {
            if p.bud_sel.is_empty() {
                p.bud_msg = "先在分类预算表里点一行，再填金额".to_string();
                return;
            }
            let raw = p.bud_amount.trim().to_string();
            let n = match raw.parse::<f64>() {
                Ok(v) if v.is_finite() && v > 0.0 => v,
                _ => {
                    p.bud_msg = "没存：分类预算要写一个大于 0 的数字".to_string();
                    return;
                }
            };
            let old = p.prefs.budget.cats.insert(p.bud_sel.clone(), n);
            if save_budget(p) {
                p.bud_msg = format!("分类 [{}] 的预算已存：{}", p.bud_sel, fmt2(n));
            } else {
                match old {
                    Some(v) => {
                        p.prefs.budget.cats.insert(p.bud_sel.clone(), v);
                    }
                    None => {
                        p.prefs.budget.cats.remove(&p.bud_sel);
                    }
                }
            }
        }
        "bud_clear" => {
            if p.bud_sel.is_empty() {
                p.bud_msg = "先在分类预算表里点一行".to_string();
                return;
            }
            let Some(old) = p.prefs.budget.cats.remove(&p.bud_sel) else {
                p.bud_msg = format!("分类 [{}] 本来就没有预算", p.bud_sel);
                return;
            };
            if save_budget(p) {
                p.bud_msg = format!("分类 [{}] 的预算已清掉", p.bud_sel);
            } else {
                // 写盘失败：磁盘上那条预算还在，内存里放回去，界面不能先当它没了。
                p.prefs.budget.cats.insert(p.bud_sel.clone(), old);
            }
        }
        _ => {}
    }
}

fn save_budget(p: &mut AccountingPanel) -> bool {
    // 一份悄悄丢掉的预算，第二天就会变成「我没设过预算吗」：写失败必须说出来。
    match p.prefs.save() {
        Ok(()) => true,
        Err(e) => {
            p.bud_msg = format!("预算没存下来：{e}");
            tracing::warn!("记账：预算没存下来：{e}");
            false
        }
    }
}

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    match field {
        "bud_total" => p.bud_total_input = value.to_string(),
        "bud_amount" => p.bud_amount = value.to_string(),
        "bud_sel" => {
            // 点分类预算那一行：把已设的金额填进输入框，改起来只动一个数。
            p.bud_sel = value.to_string();
            p.bud_amount = p
                .prefs
                .budget
                .cats
                .get(value)
                .map(|v| fmt2(*v))
                .unwrap_or_default();
        }
        _ => {}
    }
}
