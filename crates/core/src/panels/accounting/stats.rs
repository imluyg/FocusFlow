//! 统计子页：月度概览 + 近 12 个月支出柱状图 + 本月分类排行 + 月度汇总。
//!
//! 对应 Lua 的 `stats_view`（L1586–1741）、`monthly_detail`（L992–1053）与 `stat_*` 那几支。
//! 四样读数由宿主一次给齐（`accounting::overview`），哪一段没读全就只藏那一段 ——
//! 不许把「没读到」印成「这个月没花钱」。

use crate::accounting::{self, Overview};
use crate::ui_model::{PluginView, Widget};

use super::{btn, budget::budget_cat_names, fmt2, fmt_net, shift_month, AccountingPanel};

/// 趋势图要几个月的序列（Lua 的 `STAT_MONTHS`）。
pub(crate) const STAT_MONTHS: i64 = 12;
/// 分类排行最多摆几行（Lua 的 `STAT_CAT_ROWS`）。
pub(crate) const STAT_CAT_ROWS: usize = 8;

pub(crate) fn this_month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

pub(crate) fn handles(id: &str) -> bool {
    matches!(
        id,
        "open_stats" | "close_stats" | "stat_prev" | "stat_next" | "stat_today" | "monthly_detail"
    )
}

pub(crate) fn field_handled(field: &str) -> bool {
    field == "ov_cat"
}

/// 概览的 gap 里有没有某一段（宿主按段给前缀，见 `accounting::overview`）。
pub(crate) fn ov_gap_has(gap: &str, needle: &str) -> bool {
    !gap.is_empty() && gap.contains(needle)
}

/// 月度汇总的头一句：这份数能不能当结论。
fn gap_head(lines: &mut Vec<String>, gap: &str) -> bool {
    if gap.is_empty() {
        return false;
    }
    lines.push(format!("  这份数没读全：{gap}"));
    true
}

const SUMMARY_FIELDS: [&str; 4] = ["支出合计", "收入合计", "条数", "分类明细"];

/// 月度汇总里某一格要不要念「读不出来」：库打不开/月份写错时整份不可用（gap 里不含任何字段名），
/// 那一档每格都不许给数。
fn summary_field_failed(gap: &str, label: &str) -> bool {
    if gap.is_empty() {
        return false;
    }
    if !SUMMARY_FIELDS.iter().any(|k| gap.contains(k)) {
        return true;
    }
    gap.contains(label)
}

/// 统计子页：先把四样读数一次问齐，再交给 [`stats_view_of`] 拼图。
pub(crate) fn stats_view(p: &AccountingPanel) -> PluginView {
    let (ov, gap) = accounting::overview(&p.stat_month, STAT_MONTHS);
    stats_view_of(p, ov, gap)
}

/// 拼统计子页（纯拼图：`ov` 与 `gap` 由调用方给，便于把「哪一段没读全」逐段测出来）。
pub(crate) fn stats_view_of(p: &AccountingPanel, ov: Option<Overview>, gap: String) -> PluginView {
    let this = this_month();
    let mut widgets: Vec<Widget> = vec![
        Widget::Heading(format!(
            "统计月份 {}{}",
            p.stat_month,
            if p.stat_month == this {
                "（本月）"
            } else {
                "（历史月份）"
            }
        )),
        Widget::Row {
            children: vec![
                btn("stat_prev", "‹ 上一月"),
                btn("stat_next", "下一月 ›"),
                btn("stat_today", "回到本月"),
                btn("close_stats", "← 返回记账"),
            ],
        },
    ];

    let Some(ov) = ov else {
        widgets.push(Widget::Label(format!(
            "这一份统计读不出来：{}",
            if gap.is_empty() {
                "记账库打不开".to_string()
            } else {
                gap
            }
        )));
        return PluginView {
            title: format!("统计（{}）", p.stat_month),
            widgets,
        };
    };
    if !gap.is_empty() {
        widgets.push(Widget::Label(format!("这份统计没读全：{gap}")));
    }
    let bad_total = ov_gap_has(&gap, "本月合计没读全");
    let bad_max = ov_gap_has(&gap, "最大一笔没读全");
    let bad_months = ov_gap_has(&gap, &format!("近 {STAT_MONTHS} 个月没读全"));
    let bad_cats = ov_gap_has(&gap, "分类排行没读全");

    if bad_total {
        for key in ["本月支出", "本月收入", "本月结余", "记录数", "日均支出"] {
            widgets.push(Widget::KeyValue(key.to_string(), "读不出来".to_string()));
        }
    } else {
        widgets.push(Widget::KeyValue("本月支出".to_string(), fmt2(ov.expense)));
        widgets.push(Widget::KeyValue("本月收入".to_string(), fmt2(ov.income)));
        widgets.push(Widget::KeyValue(
            "本月结余".to_string(),
            fmt_net(ov.income - ov.expense),
        ));
        widgets.push(Widget::KeyValue("记录数".to_string(), ov.count.to_string()));
        if ov.days > 0 {
            widgets.push(Widget::KeyValue(
                "日均支出".to_string(),
                format!(
                    "{}（按已过 {} 天）",
                    fmt2(ov.expense / ov.days as f64),
                    ov.days
                ),
            ));
        } else {
            widgets.push(Widget::KeyValue(
                "日均支出".to_string(),
                "—（这个月还没开始）".to_string(),
            ));
        }
    }
    if bad_max {
        widgets.push(Widget::KeyValue(
            "最大一笔".to_string(),
            "读不出来".to_string(),
        ));
    } else if let Some(top) = &ov.max_expense {
        widgets.push(Widget::KeyValue(
            "最大一笔".to_string(),
            format!("{} {}（{}）", top.item, fmt2(top.amount), top.date),
        ));
    } else {
        widgets.push(Widget::KeyValue(
            "最大一笔".to_string(),
            "这个月还没有支出".to_string(),
        ));
    }

    widgets.push(Widget::Separator);
    widgets.push(Widget::Heading(format!("近 {STAT_MONTHS} 个月支出（元）")));
    if bad_months {
        widgets.push(Widget::Label(format!(
            "趋势这次没读出来（原因见上面），不是这 {STAT_MONTHS} 个月没有支出"
        )));
    } else {
        let mut labels: Vec<String> = Vec::new();
        let mut points: Vec<i64> = Vec::new();
        for m in &ov.months {
            // Lua 用 `sub(3)`："2026-12" → "26-12"。
            labels.push(m.ym.get(2..).unwrap_or(&m.ym).to_string());
            // 图表的 points 是整数：按元取整画柱，精确数在合计与分类表里。
            points.push((m.expense + 0.5).floor() as i64);
        }
        widgets.push(Widget::Chart {
            kind: "bar".to_string(),
            labels,
            points,
        });
    }

    widgets.push(Widget::Separator);
    widgets.push(Widget::Heading(
        "本月分类排行（点一行回到列表并按该分类筛选）".to_string(),
    ));
    if bad_cats {
        widgets.push(Widget::Label(
            "分类排行这次没读出来（原因见上面），不是这个月没有分类支出".to_string(),
        ));
    } else {
        // 本月合计没读出来时 ov.expense 只是占位的 0，不能拿它当占比分母（否则每个分类
        // 都显示 0.0%）。分类排行这一份是完整读出来的，用各分类支出之和作分母（同口径）。
        let total_exp = if bad_total {
            ov.cats.iter().map(|c| c.expense).sum()
        } else {
            ov.expense
        };
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut ids: Vec<String> = Vec::new();
        for c in ov.cats.iter().take(STAT_CAT_ROWS) {
            let share = if total_exp > 0.0 {
                c.expense / total_exp * 100.0
            } else {
                0.0
            };
            rows.push(vec![
                c.category.clone(),
                fmt2(c.expense),
                format!("{share:.1}%"),
            ]);
            ids.push(c.category.clone());
        }
        if rows.is_empty() {
            widgets.push(Widget::Label("这个月还没有支出记录".to_string()));
        } else {
            widgets.push(Widget::Table {
                headers: ["分类", "支出", "占比"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                rows,
                ids,
                actions: Vec::new(),
                group: String::new(),
                onselect: "ov_cat".to_string(),
            });
            let more = ov.cats.len().saturating_sub(STAT_CAT_ROWS);
            if more > 0 {
                widgets.push(Widget::Label(format!(
                    "只列支出前 {STAT_CAT_ROWS} 类（还有 {more} 类，见「分类盈亏」）"
                )));
            }
        }
    }

    // 预算进度：只比「设了预算」的那几项（总预算 + 分类预算）。
    // 没读全时明说「这次不算」，不许把 0 当成「没花超」。
    if p.prefs.budget.total > 0.0 || !p.prefs.budget.cats.is_empty() {
        widgets.push(Widget::Separator);
        widgets.push(Widget::Heading("预算（每月同一份，只算支出）".to_string()));
        if !p.prefs.budget_gap.is_empty() {
            widgets.push(Widget::Label(format!(
                "预算这一栏没读全：{}",
                p.prefs.budget_gap
            )));
        }
        if p.prefs.budget.total > 0.0 {
            if bad_total {
                widgets.push(Widget::Label(
                    "本月支出读不出来，总预算这次不算".to_string(),
                ));
            } else {
                widgets.push(Widget::Label(super::budget_progress_text(
                    p.prefs.budget.total,
                    ov.expense,
                )));
            }
        }
        if bad_cats {
            widgets.push(Widget::Label(
                "分类排行这次没读全，分类预算这次不算（不是这个月没花）".to_string(),
            ));
        } else {
            let mut rows: Vec<Vec<String>> = Vec::new();
            let mut ids: Vec<String> = Vec::new();
            for name in budget_cat_names(p) {
                if let Some(limit) = p.prefs.budget.cats.get(&name).copied() {
                    let used = cat_spent(&ov, &name);
                    let left = limit - used;
                    rows.push(vec![
                        name.clone(),
                        fmt2(limit),
                        fmt2(used),
                        if left < 0.0 {
                            format!("超 {}", fmt2(-left))
                        } else {
                            fmt2(left)
                        },
                    ]);
                    ids.push(name);
                }
            }
            if rows.is_empty() {
                widgets.push(Widget::Label(
                    "还没设分类预算（去「预算」里设）".to_string(),
                ));
            } else {
                widgets.push(Widget::Table {
                    headers: ["分类", "预算", "已用", "剩余"]
                        .iter()
                        .map(|s| s.to_string())
                        .collect(),
                    rows,
                    ids,
                    actions: Vec::new(),
                    group: String::new(),
                    onselect: String::new(),
                });
            }
        }
    }

    widgets.push(Widget::Separator);
    widgets.push(Widget::Row {
        children: vec![
            btn("monthly_detail", "月度汇总"),
            btn("cat_profit", "盈亏表（可选时间范围）"),
            btn("open_budget", "预算"),
        ],
    });
    // 统计结果弹窗（月度汇总）：每个自绘页都要把这一份放进 widgets。
    widgets.push(Widget::ModalForm {
        id: "result_modal".to_string(),
        title: p.result_title.clone(),
        content: p.result_text.clone(),
        submit: "clear_result".to_string(),
        submit_text: "关闭".to_string(),
        cancel: "clear_result".to_string(),
        open: !p.result_text.is_empty(),
        fields: Vec::new(),
        buttons: Vec::new(),
        widgets: Vec::new(),
    });
    PluginView {
        title: format!("统计（{}）", p.stat_month),
        widgets,
    }
}

/// 概览里某个分类「本月已用」：不在表里 = 这个月这一类没花钱（与 Lua 的 `cat_spent` 同义）。
fn cat_spent(ov: &Overview, name: &str) -> f64 {
    ov.cats
        .iter()
        .find(|c| c.category == name)
        .map(|c| c.expense)
        .unwrap_or(0.0)
}

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    match id {
        "open_stats" => {
            p.stats_open = true;
            p.budget_open = false;
            p.tpl_open = false;
            // 旧 Lua 的 `open_stats` 还清这两格：不清 `pl_open` 的话统计页被盈亏盖住，
            // 不清 `manage_open` 的话关掉统计之后主列表还停在分类管理上。
            p.pl_open = false;
            p.manage_open = false;
            p.stat_month = this_month();
        }
        "close_stats" => p.stats_open = false,
        "stat_prev" => p.stat_month = shift_month(&p.stat_month, -1),
        "stat_next" => p.stat_month = shift_month(&p.stat_month, 1),
        "stat_today" => p.stat_month = this_month(),
        "monthly_detail" => monthly_detail(p),
        _ => {}
    }
}

/// 月度汇总：翻到哪个月就报哪个月，环比三种「算不出来」各有专句。
fn monthly_detail(p: &mut AccountingPanel) {
    let ym = p.stat_month.clone();
    p.result_title = format!("月度汇总 {ym}");
    let (expense, income, count, stats, gap) = accounting::monthly_summary_detail(&ym);
    let mut lines: Vec<String> = vec![format!("【{ym} 月度汇总】")];
    let partial = gap_head(&mut lines, &gap);
    let money_line = |label: &str, field: &str, value: f64| -> String {
        if summary_field_failed(&gap, field) {
            format!("  {label}：读不出来")
        } else {
            format!("  {label}：{}", fmt2(value))
        }
    };
    lines.push(money_line("总支出", "支出合计", expense));
    lines.push(money_line("总收入", "收入合计", income));
    if summary_field_failed(&gap, "支出合计") || summary_field_failed(&gap, "收入合计") {
        lines.push("  净额：读不出来".to_string());
    } else {
        lines.push(format!("  净额：{}", fmt_net(income - expense)));
    }
    if summary_field_failed(&gap, "条数") {
        lines.push("  记录数：读不出来".to_string());
    } else {
        lines.push(format!("  记录数：{count}"));
    }
    // 环比：三种「算不出来」各有专句 —— 上月没有记录不编 +100%，上月没读全不给假百分比。
    if summary_field_failed(&gap, "支出合计") {
        lines.push("  较上月：这次的支出没读全，不算".to_string());
    } else if expense <= 0.0 {
        lines.push("  较上月：本月还没有支出".to_string());
    } else {
        let prev_ym = shift_month(&ym, -1);
        if prev_ym == ym {
            // shift_month 在 1970-01 会夹回 1970-01：再查一次就是拿本月当上月，
            // 把「基本持平」或假百分比印出来。这里必须说清环比不适用。
            lines.push("  较上月：上月早于 1970-01，不在可计算范围，环比不适用".to_string());
        } else {
            let (p_expense, _, _, _, p_gap) = accounting::monthly_summary_detail(&prev_ym);
            if !p_gap.is_empty() {
                lines.push(format!("  较上月：上月没读全，环比这次不算（{p_gap}）"));
            } else if p_expense <= 0.0 {
                lines.push("  较上月：上月没有支出记录，环比不适用".to_string());
            } else {
                let pct = (expense - p_expense) / p_expense * 100.0;
                if pct.abs() < 0.05 {
                    lines.push(format!("  较上月：基本持平（上月 {}）", fmt2(p_expense)));
                } else {
                    lines.push(format!(
                        "  较上月：支出 {pct:+.1}%（上月 {}）",
                        fmt2(p_expense)
                    ));
                }
            }
        }
    }
    lines.push(String::new());
    if !stats.is_empty() {
        lines.push("分类明细（净额，收入为正/支出为负）：".to_string());
        for (category, net) in &stats {
            lines.push(format!("  {category}: {}", fmt_net(*net)));
        }
    } else if partial {
        // 没读全的那一次不许说「本月暂无」：库里可能正躺着这个月的明细。
        lines.push("分类明细这一次没列出来（见上面那句原因），这不算「本月没有明细」".to_string());
    } else {
        lines.push("（本月暂无分类明细）".to_string());
    }
    p.result_text = lines.join("\n");
}

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    if field == "ov_cat" {
        // 统计子页点了一行分类：回到记账页，并把它筛好（列表在那一页）。
        p.f_cat = value.to_string();
        p.f_sub = "全部".to_string();
        p.page = 1;
        p.stats_open = false;
        p.list_msg = format!("已按分类「{value}」筛选（在统计子页点的那一行）");
    }
}
