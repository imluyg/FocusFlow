//! 盈亏表子页：日期范围 + 分类表（投入/赚取/净额/笔数），点一行看这个分类的细分。
//!
//! 对应 Lua 的 `profit_view`（L1754–1846）与 `pl_*` 那几支动作。读数走宿主同一条口
//! （`accounting_category_profit` / 细分版）；没读全的那一轮**不给合计、不说「没有记录」**，
//! 只摆原因（与月度汇总同一套口径）。

use crate::accounting;
use crate::ui_model::{PluginView, Widget};

use super::{
    btn, date_add, fmt2, fmt_net, month_bounds, norm_date, shift_month, today, AccountingPanel,
};

pub(crate) fn handles(id: &str) -> bool {
    matches!(
        id,
        "cat_profit"
            | "pl_close"
            | "pl_back"
            | "pl_range"
            | "pl_range_last"
            | "pl_range_30d"
            | "pl_range_year"
            | "pl_range_all"
    )
}

pub(crate) fn field_handled(field: &str) -> bool {
    matches!(field, "pl_cat" | "pl_from" | "pl_to")
}

/// 页面上的「范围」那句话：两端都空 = 全时段（与改造前那张文字报表同一份数）。
fn range_text(from: &str, to: &str) -> String {
    if from.is_empty() && to.is_empty() {
        return "全部时间".to_string();
    }
    format!(
        "{} ~ {}",
        if from.is_empty() {
            "（不限）"
        } else {
            from
        },
        if to.is_empty() { "（不限）" } else { to }
    )
}

/// 盈亏表子页（Lua 的 `profit_view`）。
pub(crate) fn profit_view(p: &AccountingPanel) -> PluginView {
    let from = norm_date(&p.pl_from).unwrap_or_default();
    let to = norm_date(&p.pl_to).unwrap_or_default();
    let scope = p.pl_scope.clone();
    let title = if scope.is_empty() {
        "盈亏表".to_string()
    } else {
        format!("盈亏表（{scope}）")
    };

    let mut widgets: Vec<Widget> = vec![
        Widget::Heading(if scope.is_empty() {
            "分类盈亏（投入 = 支出合计，赚取 = 收入合计）".to_string()
        } else {
            format!("细分盈亏：{scope}")
        }),
        Widget::Row {
            children: vec![
                btn("pl_range", "本月"),
                btn("pl_range_last", "上月"),
                btn("pl_range_30d", "近 30 天"),
                btn("pl_range_year", "今年"),
                btn("pl_range_all", "全部时间"),
            ],
        },
        Widget::Row {
            children: vec![
                Widget::TextInput {
                    field: "pl_from".to_string(),
                    label: "从".to_string(),
                    value: p.pl_from.clone(),
                },
                Widget::TextInput {
                    field: "pl_to".to_string(),
                    label: "到".to_string(),
                    value: p.pl_to.clone(),
                },
                btn("pl_close", "← 返回统计"),
                btn("pl_back", "← 全部分类"),
            ],
        },
        Widget::Label(format!("范围：{}", range_text(&from, &to))),
    ];
    // 与列表筛选同一条规矩：认不出来的日期要当场说「这一条没生效」，
    // 否则用户以为筛过了，看到的其实是更大范围的一份数。
    for (label, raw) in [("从", &p.pl_from), ("到", &p.pl_to)] {
        if !raw.is_empty() && norm_date(raw).is_none() {
            widgets.push(Widget::Label(format!(
                "日期「{label}」没生效：「{raw}」不是能认的日期，写成 2026-09-01（个位数不用补零）或留空"
            )));
        }
    }
    widgets.push(Widget::Separator);
    if !p.pl_msg.is_empty() {
        widgets.push(Widget::Label(p.pl_msg.clone()));
    }

    let (data, gap) = if scope.is_empty() {
        accounting::category_profit_loss_range(&from, &to)
    } else {
        accounting::subcategory_profit_loss_range(&scope, &from, &to)
    };
    if !gap.is_empty() {
        widgets.push(Widget::Label(format!("这份数没读全：{gap}")));
        widgets.push(Widget::Label(
            "这一次不给合计、也不说「没有记录」：表先不摆，等下一次刷新".to_string(),
        ));
        return PluginView { title, widgets };
    }

    // 空表时 `f64` 的 `sum()` 会交出 `-0.0`（画到屏上就是「-0.00」），用 0 起算的 fold 与 Lua 一致。
    let total_inv = data.iter().fold(0.0_f64, |acc, d| acc + d.1);
    let total_earn = data.iter().fold(0.0_f64, |acc, d| acc + d.2);
    let total_cnt: i64 = data.iter().map(|d| d.3).sum();
    widgets.push(Widget::KeyValue("总投入".to_string(), fmt2(total_inv)));
    widgets.push(Widget::KeyValue("总赚取".to_string(), fmt2(total_earn)));
    widgets.push(Widget::KeyValue(
        "净额".to_string(),
        fmt_net(total_earn - total_inv),
    ));
    widgets.push(Widget::KeyValue(
        "记录数".to_string(),
        total_cnt.to_string(),
    ));

    if data.is_empty() {
        widgets.push(Widget::Label(
            "这个范围里没有记录（换个更大的范围试试）".to_string(),
        ));
        return PluginView { title, widgets };
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (name, inv, earn, count) in &data {
        rows.push(vec![
            name.clone(),
            fmt2(*inv),
            fmt2(*earn),
            fmt_net(earn - inv),
            count.to_string(),
        ]);
        ids.push(name.clone());
    }
    widgets.push(Widget::Table {
        headers: if scope.is_empty() {
            vec!["分类", "投入", "赚取", "净额", "笔数"]
        } else {
            vec!["子分类", "投入", "赚取", "净额", "笔数"]
        }
        .iter()
        .map(|s| s.to_string())
        .collect(),
        rows,
        ids,
        actions: Vec::new(),
        group: String::new(),
        onselect: if scope.is_empty() {
            "pl_cat".to_string()
        } else {
            String::new()
        },
    });
    if scope.is_empty() {
        widgets.push(Widget::Label(
            "点一行看这个分类的细分（同一个日期范围）".to_string(),
        ));
    }
    // 插件表格最多画 50 行（原生端上限）：合计仍按全部行算，先说清只画前 50 行。
    if data.len() > 50 {
        widgets.push(Widget::Label(
            "超过 50 行，页面只画前 50 行；上面的合计仍按全部行算".to_string(),
        ));
    }
    PluginView { title, widgets }
}

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    let this = chrono::Local::now().format("%Y-%m").to_string();
    match id {
        "cat_profit" => {
            // 从统计子页进盈亏：默认全时段，下钻状态每次进来都复位。
            // **刻意不清 `stats_open`**（旧 Lua `cat_profit` 也不清）：关掉盈亏要落回统计页，
            // 不是主列表。清掉它之后 `pl_close` 就没有"从哪儿来回哪儿去"可回了。
            p.pl_open = true;
            p.pl_scope.clear();
            p.pl_msg.clear();
            p.pl_from.clear();
            p.pl_to.clear();
        }
        "pl_close" => p.pl_open = false,
        "pl_back" => {
            p.pl_scope.clear();
            p.pl_msg.clear();
        }
        "pl_range" => {
            let (from, to) = month_bounds(&this);
            p.pl_from = from;
            p.pl_to = to;
        }
        "pl_range_last" => {
            let (from, to) = month_bounds(&shift_month(&this, -1));
            p.pl_from = from;
            p.pl_to = to;
        }
        "pl_range_30d" => {
            p.pl_from = date_add(&today(), -29);
            p.pl_to = today();
        }
        "pl_range_year" => {
            let y = chrono::Local::now().format("%Y").to_string();
            p.pl_from = format!("{y}-01-01");
            p.pl_to = format!("{y}-12-31");
        }
        "pl_range_all" => {
            p.pl_from.clear();
            p.pl_to.clear();
        }
        _ => {}
    }
}

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    match field {
        "pl_cat" => {
            // 盈亏表点了一行：看这个分类的细分（同一个日期范围）。
            p.pl_scope = value.to_string();
            p.pl_msg.clear();
        }
        "pl_from" => p.pl_from = value.to_string(),
        "pl_to" => p.pl_to = value.to_string(),
        _ => {}
    }
}
