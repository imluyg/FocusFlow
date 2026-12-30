//! 主列表块：筛选/排序/分页/合计 + 新增/编辑/删除 + 快捷区间。
//!
//! 对应 Lua 的 `get_view` 主段（L1957–L2181）与 `on_action` 里主列表那几支。
//! 读数全部走 `accounting::*`，这里只负责拼控件树与那几句「读不全不许给零报告」的话。

use crate::accounting::{self, Expense, PageQuery, Sort};
use crate::ui_model::{FormField, PluginView, Widget};

use super::{
    btn, budget_progress_text, cats_readout, date_add, fmt2, fmt_net, modal_btn, month_bounds,
    norm_date, save_last, sel_btn, shift_month, subs_readout, today, AccountingPanel, PendingDel,
    PAGE_SIZE, RANGE_ALL, RANGE_CUSTOM, UNCLASSIFIED,
};

// ===== 读数 =====

/// 当前筛选 → 宿主那张表的形状。分页与合计共用这一份：少一处口径，
/// 屏幕上「共 N 条」与「支出合计」就会各说一套。
fn spec(p: &AccountingPanel) -> PageQuery {
    PageQuery {
        page: p.page,
        page_size: PAGE_SIZE,
        category: filter_value(&p.f_cat),
        subcategory: filter_value(&p.f_sub),
        // 旧宿主对筛选表里每个文本字段都 trim（`page_query_from_lua` 的 `text()`），
        // 关键词同样：` 午饭 ` 该按「午饭」匹配，纯空白等于没筛。
        keyword: (!p.f_kw.trim().is_empty()).then(|| p.f_kw.trim().to_string()),
        date_from: norm_date(&p.f_from),
        date_to: norm_date(&p.f_to),
        rtype: filter_value(&p.f_type),
        sort: Sort::parse(&p.f_sort).unwrap_or_default(),
    }
}

/// 同一份筛选的合计（不是这一页）：分页参数与列表无关，取 1/1 即可。
fn totals_spec(p: &AccountingPanel) -> PageQuery {
    PageQuery {
        page: 1,
        page_size: 1,
        ..spec(p)
    }
}

/// 「全部」是下拉里的哨兵值，不是分类名。
fn filter_value(raw: &str) -> Option<String> {
    (!raw.is_empty() && raw != "全部").then(|| raw.to_string())
}

// ===== 控件小工 =====

fn select(
    field: &str,
    label: &str,
    value: &str,
    options: Vec<(String, String)>,
    refresh: bool,
) -> Widget {
    Widget::Select {
        field: field.to_string(),
        label: label.to_string(),
        value: value.to_string(),
        options,
        refresh,
    }
}

/// `(value, label)` 选项表的简写。
fn opts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

/// 下拉选项：前面加一个「（无）/全部」项（Lua 的 `cat_opts_with`）。
fn cat_opts_with(extra_label: &str, extra_value: &str, cats: &[String]) -> Vec<(String, String)> {
    let mut out = vec![(extra_value.to_string(), extra_label.to_string())];
    out.extend(cats.iter().map(|c| (c.clone(), c.clone())));
    out
}

/// 子分类选项：分类没选时只有那一个「全部/（无）」项（Lua 的 `sub_opts_with`）。
fn sub_opts_with(extra_label: &str, extra_value: &str, cat: &str) -> Vec<(String, String)> {
    let mut out = vec![(extra_value.to_string(), extra_label.to_string())];
    let (subs, _) = subs_readout(cat);
    out.extend(subs.into_iter().map(|s| (s.clone(), s)));
    out
}

/// 筛选栏的分类下拉：在「全部」后面多一个「未分类」——它是最该被找出来补分类的那一批。
fn filter_cat_opts(cats: &[String]) -> Vec<(String, String)> {
    let mut out = vec![
        ("全部".to_string(), "全部".to_string()),
        (UNCLASSIFIED.to_string(), UNCLASSIFIED.to_string()),
    ];
    out.extend(cats.iter().map(|c| (c.clone(), c.clone())));
    out
}

// ===== 状态 =====

/// 第一帧才读盘（Lua 的 `ensure_defaults`）：打开面板之前不碰偏好文件。
pub(crate) fn ensure_defaults(p: &mut AccountingPanel) {
    if p.prefs_loaded {
        return;
    }
    p.prefs_loaded = true;
    if p.f_range.is_empty() {
        p.f_range = RANGE_ALL.to_string();
    }
    p.prefs = crate::accounting::prefs::load();
    // 记住的那一套要过同一把尺子：分类被删了还预填它，下一次保存就会写进一个
    // 不存在的分类（弹窗上看不出来，因为下拉会退回第一项）。
    //
    // 但"这一轮没读全"不等于"分类被删了"：读库失败时只放弃本帧预填，绝不能清
    // 内存里的偏好 —— 否则用户下一笔记账走到 `save_last`，就会把清空后的值永久写回
    // 磁盘（一次瞬时故障变成永久丢偏好）。只有清单完整读出、确认分类/子分类不在
    // 清单里时才清。
    let mut reuse_last = true;
    if !p.prefs.last_cat.is_empty() {
        let (all, why) = cats_readout();
        if !why.is_empty() {
            tracing::info!(
                "记账：分类清单没读全，上次的分类这次先不复用（保留偏好，等清单可读再验证）：{why}"
            );
            reuse_last = false;
        } else if !all.contains(&p.prefs.last_cat) {
            p.prefs.last_cat.clear();
            p.prefs.last_sub.clear();
        }
    }
    if reuse_last && !p.prefs.last_cat.is_empty() && !p.prefs.last_sub.is_empty() {
        let (list, why) = subs_readout(&p.prefs.last_cat);
        if !why.is_empty() {
            tracing::info!(
                "记账：子分类清单没读全，上次的分类这次先不复用（保留偏好，等清单可读再验证）：{why}"
            );
            reuse_last = false;
        } else if !list.contains(&p.prefs.last_sub) {
            p.prefs.last_sub.clear();
        }
    }
    if p.prefs.last_cat.is_empty() {
        p.prefs.last_sub.clear();
    }
    // 第一帧就把草稿摆成「上次那一套」（这时用户还没输入任何东西）。读不全时
    // 分类与子分类都不预填（也免得下一次保存把留着的偏好覆盖成空）。
    if p.draft.item.is_empty()
        && p.draft.amount.is_empty()
        && p.draft.category.is_empty()
        && p.draft.store.is_empty()
    {
        p.draft.rtype = p.prefs.last_type.clone();
        if reuse_last {
            p.draft.category = p.prefs.last_cat.clone();
            p.draft.subcategory = p.prefs.last_sub.clone();
        }
        p.draft.store = p.prefs.last_store.clone();
    }
}

/// 夹页码：外部改库/双开把记录删少之后，不许出现「表格空着 + 第 3 / 3 页」。
fn clamp_page(p: &mut AccountingPanel, total: i64) -> i64 {
    let pages = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    p.page = p.page.clamp(1, pages);
    pages
}

/// 「确认删除」弹窗的正文（Lua 的 `delete_modal_text`）。
fn delete_modal_text(p: &AccountingPanel) -> String {
    let Some(pending) = &p.pending_del else {
        return String::new();
    };
    let mut lines = vec![
        format!(
            "将删除 {} 条记录，金额合计 {}。",
            pending.ids.len(),
            fmt2(pending.sum)
        ),
        "删除后不能撤销。".to_string(),
    ];
    if pending.missing > 0 {
        lines.push(format!(
            "另有 {} 条取不到（可能已被别处删掉），这次不会处理。",
            pending.missing
        ));
    }
    lines.join("\n")
}

/// 八个弹窗字段（新增与编辑共用同一份草稿）。
fn form_fields(p: &AccountingPanel) -> Vec<FormField> {
    fn field(
        kind: &str,
        field: &str,
        label: &str,
        value: &str,
        options: Vec<(String, String)>,
        refresh: bool,
    ) -> FormField {
        FormField {
            kind: kind.to_string(),
            field: field.to_string(),
            label: label.to_string(),
            value: value.to_string(),
            options,
            refresh,
        }
    }
    let (cats, _) = cats_readout();
    vec![
        field(
            "select",
            "d_type",
            "类型",
            &p.draft.rtype,
            opts(&[("支出", "支出"), ("收入", "收入")]),
            false,
        ),
        field("text", "d_item", "名称", &p.draft.item, Vec::new(), false),
        field("text", "d_store", "渠道", &p.draft.store, Vec::new(), false),
        field(
            "text",
            "d_amount",
            "金额",
            &p.draft.amount,
            Vec::new(),
            false,
        ),
        field(
            "select",
            "d_category",
            "分类",
            &p.draft.category,
            cat_opts_with("（无）", "", &cats),
            true,
        ),
        field(
            "select",
            "d_subcategory",
            "子分类",
            &p.draft.subcategory,
            sub_opts_with("（无）", "", &p.draft.category),
            false,
        ),
        field("date", "d_date", "日期", &p.draft.date, Vec::new(), false),
        field("text", "d_note", "备注", &p.draft.note, Vec::new(), false),
    ]
}

// ===== 视图 =====

/// 拼这一帧的视图（会读库；与 Lua 的 `get_view` 同一顺序、同一文案）。
pub(crate) fn build_view(p: &mut AccountingPanel) -> PluginView {
    ensure_defaults(p);

    // 先按当前页查、再判断这一页还在不在；夹过之后重查一次（只在真越界时发生）。
    let asked = p.page;
    let (mut records, mut total, mut gap) = accounting::get_expenses_page_q(&spec(p));
    let mut pages = clamp_page(p, total);
    if p.page != asked {
        (records, total, gap) = accounting::get_expenses_page_q(&spec(p));
        pages = clamp_page(p, total);
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for r in &records {
        rows.push(vec![
            r.purchase_date.clone(),
            r.rtype.clone(),
            r.item_name.clone(),
            r.store.clone().unwrap_or_default(),
            fmt2(r.amount),
            r.category.clone().unwrap_or_default(),
            r.subcategory.clone().unwrap_or_default(),
            r.note.clone().unwrap_or_default(),
        ]);
        ids.push(r.id.to_string());
    }

    let fields = form_fields(p);
    let mut widgets: Vec<Widget> = Vec::new();

    // 操作栏：记录操作（基于选中行，可多选）。统计进子页，分类管理开弹窗。
    widgets.push(Widget::Row {
        children: vec![
            modal_btn("open_add", "＋ 添加记录", "add_modal"),
            sel_btn("edit_", "修改"),
            sel_btn("del_", "删除"),
            sel_btn("days_", "距今多久"),
            btn("open_stats", "统计"),
            btn("open_manage", "分类管理"),
        ],
    });

    widgets.push(Widget::ModalForm {
        id: "add_modal".to_string(),
        title: "新增记录".to_string(),
        submit: "add_record".to_string(),
        submit_text: "保存".to_string(),
        cancel: String::new(),
        content: String::new(),
        open: false,
        fields: fields.clone(),
        buttons: Vec::new(),
        widgets: Vec::new(),
    });
    widgets.push(Widget::ModalForm {
        id: "edit_modal".to_string(),
        title: if p.edit_msg.is_empty() {
            "修改记录".to_string()
        } else {
            "修改记录（没保存）".to_string()
        },
        submit: "save_edit".to_string(),
        submit_text: "保存".to_string(),
        cancel: "cancel_edit".to_string(),
        content: p.edit_msg.clone(),
        open: p.editing_id.is_some(),
        fields,
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    widgets.push(Widget::Separator);

    // 快速记账：一行搞定「25 午饭 食品饮料/午餐」（+ 开头 = 收入）。
    widgets.push(Widget::Label(
        "快速记账：[+]<金额> <名称> [分类[/子分类]] [@日期] —— 例如 25 午饭 食品饮料/午餐；加号开头表示收入；填完点「记一笔」"
            .to_string(),
    ));
    widgets.push(Widget::Row {
        children: vec![
            Widget::TextInput {
                field: "q_input".to_string(),
                label: "快速记账".to_string(),
                value: p.q_input.clone(),
            },
            btn("q_save", "记一笔"),
            btn("open_tpl", "模板"),
            btn("open_budget", "预算"),
        ],
    });

    // 预算进度：只在设了总预算时才算（没设预算的用户一次查询都不多付）。
    if p.prefs.budget.total > 0.0 {
        let this_month = chrono::Local::now().format("%Y-%m").to_string();
        let (bfrom, bto) = month_bounds(&this_month);
        let month_q = PageQuery {
            page: 1,
            page_size: 1,
            date_from: Some(bfrom),
            date_to: Some(bto),
            ..PageQuery::default()
        };
        let (used, _, _, b_gap) = accounting::filter_totals(&month_q);
        if !b_gap.is_empty() {
            widgets.push(Widget::Label(format!("本月预算进度读不出来：{b_gap}")));
        } else {
            let over = used > p.prefs.budget.total;
            widgets.push(Widget::Label(format!(
                "本月{}{}",
                budget_progress_text(p.prefs.budget.total, used),
                if over {
                    "（点「预算」调整，或看分类预算）"
                } else {
                    ""
                }
            )));
        }
    }

    widgets.push(Widget::Separator);

    // 筛选栏：分类/子分类/类型/排序 + 关键词/日期 + 查询/重置 + 快捷区间。
    let (cats, cat_gap) = cats_readout();
    widgets.push(Widget::Row {
        children: vec![
            select("f_cat", "分类", &p.f_cat, filter_cat_opts(&cats), true),
            select(
                "f_sub",
                "子分类",
                &p.f_sub,
                sub_opts_with("全部", "全部", &p.f_cat),
                true,
            ),
            select(
                "f_type",
                "类型",
                &p.f_type,
                opts(&[("全部", "全部"), ("支出", "支出"), ("收入", "收入")]),
                true,
            ),
            select(
                "f_sort",
                "排序",
                &p.f_sort,
                opts(&[
                    ("date_desc", "日期 ↓"),
                    ("date_asc", "日期 ↑"),
                    ("amount_desc", "金额 ↓"),
                    ("amount_asc", "金额 ↑"),
                ]),
                true,
            ),
        ],
    });
    // 下拉里没有的名字不等于分类被删了：这一头没读全时必须说出来。
    if !cat_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "分类清单这次没读全：{cat_gap}。下拉里缺的名字不代表已被删除，筛选条件也按原样保留"
        )));
    }
    widgets.push(Widget::Row {
        children: vec![
            Widget::TextInput {
                field: "f_kw".to_string(),
                label: "关键词".to_string(),
                value: p.f_kw.clone(),
            },
            select("f_range", "日期范围", &p.f_range, range_opts(), true),
            btn("do_query", "查询"),
            btn("reset_query", "重置"),
        ],
    });
    // 当前生效的日期范围写出来：下拉里显示的是档名，自定义档要把起止日期摆明。
    if !p.f_from.is_empty() || !p.f_to.is_empty() {
        let from = if p.f_from.is_empty() {
            "不限"
        } else {
            p.f_from.as_str()
        };
        let to = if p.f_to.is_empty() {
            "不限"
        } else {
            p.f_to.as_str()
        };
        widgets.push(Widget::Label(format!("日期范围：{from} ~ {to}（含当天）")));
    }
    // 日期是自由文本框：认不出来的写法必须点名说「这一条没生效」。
    for (label, raw) in [("从", &p.f_from), ("到", &p.f_to)] {
        if !raw.is_empty() && norm_date(raw).is_none() {
            widgets.push(Widget::Label(format!(
                "日期筛选「{label}」没生效：「{raw}」不是能认的日期，写成 2026-09-01（年-月-日，个位数不用补零）或留空"
            )));
        }
    }

    widgets.push(Widget::Separator);

    // 记录列表（点击行选中，配合顶部 修改/删除/距今多久 按钮）。
    widgets.push(Widget::Heading(
        "收支记录（点击行选中；排序见上方筛选栏）".to_string(),
    ));
    if !p.list_msg.is_empty() {
        widgets.push(Widget::Label(p.list_msg.clone()));
    }
    if !gap.is_empty() {
        // 读不完整时不许再摆一张空表 + 「共 0 条」：那两句合起来就是一句
        // 「你一条记录都没有」，而库里的记录一条都没少。
        widgets.push(Widget::Label(format!("收支记录没读全：{gap}")));
    } else {
        // 合计行：整批（不是这一页）。两个数与列表来自同一次筛选（宿主共用 WHERE）。
        let (exp, inc, _, t_gap) = accounting::filter_totals(&totals_spec(p));
        if !t_gap.is_empty() {
            widgets.push(Widget::Label(format!("合计读不出来：{t_gap}")));
        } else if total == 0 {
            widgets.push(Widget::Label("本筛选没有记录".to_string()));
        } else {
            widgets.push(Widget::Label(format!(
                "本筛选共 {total} 条：支出 {} · 收入 {} · 净额 {}",
                fmt2(exp),
                fmt2(inc),
                fmt_net(inc - exp)
            )));
        }
        widgets.push(Widget::Table {
            headers: [
                "日期",
                "类型",
                "名称",
                "渠道",
                "金额",
                "分类",
                "子分类",
                "备注",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            rows,
            ids,
            actions: Vec::new(),
            group: String::new(),
            onselect: String::new(),
        });
        widgets.push(Widget::Pager {
            page: p.page,
            pages,
            total,
            prev_id: "page_prev".to_string(),
            next_id: "page_next".to_string(),
        });
    }

    // 删除确认：destructive 动作先落这一层，取消是默认结局。
    widgets.push(Widget::ModalForm {
        id: "del_modal".to_string(),
        title: "确认删除".to_string(),
        content: delete_modal_text(p),
        submit: "del_confirm".to_string(),
        submit_text: "删除".to_string(),
        cancel: "del_cancel".to_string(),
        open: p.pending_del.is_some(),
        fields: Vec::new(),
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    // 自定义日期范围：点「自定义日期…」打开，两个日期字段走原生日期选择器（不手输）。
    widgets.push(Widget::ModalForm {
        id: "range_modal".to_string(),
        title: "自定义日期范围".to_string(),
        submit: "apply_range".to_string(),
        submit_text: "确定".to_string(),
        cancel: "cancel_range".to_string(),
        content: "点击日期打开日历选择起止日期（都包含当天）；可只填一端，留空表示不限".to_string(),
        open: p.range_custom_open,
        fields: vec![
            FormField {
                kind: "date".to_string(),
                field: "r_from".to_string(),
                label: "从".to_string(),
                value: p.r_from.clone(),
                options: Vec::new(),
                refresh: false,
            },
            FormField {
                kind: "date".to_string(),
                field: "r_to".to_string(),
                label: "到".to_string(),
                value: p.r_to.clone(),
                options: Vec::new(),
                refresh: false,
            },
        ],
        buttons: Vec::new(),
        widgets: Vec::new(),
    });

    // 统计结果的弹窗（月度汇总 / 距今多久）。**每个自绘页都要把这一份放进 widgets**：
    // 原生端只扫 view.widgets（find_modal），漏一个就等于按钮按了没反应。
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

    // 分类管理是弹窗（`manage_modal` 内嵌两张表与操作按钮），主列表原样留在后面；
    // 它的小弹窗排在管理弹窗前面，这样 `find_modal` 先找到「删除确认/修改分类」这些。
    if p.manage_open {
        widgets.extend(super::manage::modals(p));
        widgets.push(super::manage::modal(p));
    }
    PluginView {
        title: "记账本".to_string(),
        widgets,
    }
}

// ===== 日期范围 =====

/// 日期范围下拉的全部档位：展示文字即 `value`（原生下拉画的就是 value，菜单高亮也按它比）。
fn range_opts() -> Vec<(String, String)> {
    [
        RANGE_ALL,
        "本月",
        "上月",
        "近 7 天",
        "近 30 天",
        "今年",
        RANGE_CUSTOM,
    ]
    .iter()
    .map(|s| (s.to_string(), s.to_string()))
    .collect()
}

/// 选了某一档日期范围：预设档直接算好起止日期；自定义档打开弹窗（日期用原生选择器挑）。
fn apply_range_key(p: &mut AccountingPanel, key: &str) {
    match key {
        RANGE_ALL => {
            p.f_range = RANGE_ALL.to_string();
            p.f_from.clear();
            p.f_to.clear();
            p.page = 1;
        }
        "本月" | "上月" => {
            let this = chrono::Local::now().format("%Y-%m").to_string();
            let ym = if key == "本月" {
                this
            } else {
                shift_month(&this, -1)
            };
            let (from, to) = month_bounds(&ym);
            p.f_range = key.to_string();
            p.f_from = from;
            p.f_to = to;
            p.page = 1;
        }
        "近 7 天" | "近 30 天" => {
            let n = if key == "近 7 天" { 7 } else { 30 };
            p.f_range = key.to_string();
            p.f_from = date_add(&today(), -(n - 1));
            p.f_to = today();
            p.page = 1;
        }
        "今年" => {
            let y = chrono::Local::now().format("%Y").to_string();
            p.f_range = key.to_string();
            p.f_from = format!("{y}-01-01");
            p.f_to = format!("{y}-12-31");
            p.page = 1;
        }
        RANGE_CUSTOM => {
            // 每次都记下“打开前”的档位。已经生效的自定义档再次打开弹窗时，若沿用更早
            // 的预设档（旧实现只在当前不是自定义时刷新），取消会把下拉改回“全部时间”/
            // “本月”，而 f_from / f_to 仍是上一次的自定义日期 —— 档位与筛选对不上。
            p.range_prev = p.f_range.clone();
            p.f_range = RANGE_CUSTOM.to_string();
            p.r_from = p.f_from.clone();
            p.r_to = p.f_to.clone();
            p.range_custom_open = true;
        }
        _ => {}
    }
}

/// 自定义范围弹窗点「确定」：把草稿写进筛选；两端都空就退回「全部时间」。
fn apply_range(p: &mut AccountingPanel) {
    p.f_from = norm_date(&p.r_from).unwrap_or_else(|| p.r_from.trim().to_string());
    p.f_to = norm_date(&p.r_to).unwrap_or_else(|| p.r_to.trim().to_string());
    p.range_custom_open = false;
    p.f_range = if p.f_from.is_empty() && p.f_to.is_empty() {
        RANGE_ALL.to_string()
    } else {
        RANGE_CUSTOM.to_string()
    };
    p.r_from.clear();
    p.r_to.clear();
    p.page = 1;
}

/// 自定义范围弹窗点「取消」/✕：还原打开前选中的范围。
fn cancel_range(p: &mut AccountingPanel) {
    p.range_custom_open = false;
    p.r_from.clear();
    p.r_to.clear();
    p.f_range = p.range_prev.clone();
}

// ===== 动作 =====

pub(crate) fn on_action(p: &mut AccountingPanel, id: &str) {
    if id == "del_confirm" {
        del_confirm(p);
        return;
    }
    if id == "del_cancel" {
        p.pending_del = None;
        p.list_msg = "已取消删除".to_string();
        return;
    }
    if id == "page_prev" {
        if p.page > 1 {
            p.page -= 1;
        }
    } else if id == "page_next" {
        let (_, total, _) = accounting::get_expenses_page_q(&spec(p));
        let pages = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
        if p.page < pages {
            p.page += 1;
        }
    } else if id == "do_query" {
        p.page = 1;
    } else if id == "reset_query" {
        p.f_cat = "全部".to_string();
        p.f_sub = "全部".to_string();
        p.f_kw.clear();
        p.f_from.clear();
        p.f_to.clear();
        p.f_range = RANGE_ALL.to_string();
        p.range_prev = RANGE_ALL.to_string();
        p.range_custom_open = false;
        p.r_from.clear();
        p.r_to.clear();
        p.f_type = "全部".to_string();
        p.f_sort = "date_desc".to_string();
        p.page = 1;
    } else if id == "add_record" {
        add_record(p);
    } else if id == "save_edit" {
        save_edit(p);
    } else if let Some(sel) = id.strip_prefix("edit_") {
        open_edit(p, sel);
    } else if let Some(raw) = id.strip_prefix("del_") {
        prepare_delete(p, raw);
    } else if let Some(raw) = id.strip_prefix("days_") {
        days_ago_action(p, raw);
    } else if id == "cancel_edit" {
        p.editing_id = None;
        p.edit_msg.clear();
    } else if id == "apply_range" {
        apply_range(p);
    } else if id == "cancel_range" {
        cancel_range(p);
    } else if let Some(key) = match id {
        "range_month" => Some("本月"),
        "range_last_month" => Some("上月"),
        "range_7d" => Some("近 7 天"),
        "range_30d" => Some("近 30 天"),
        "range_year" => Some("今年"),
        "range_all" => Some(RANGE_ALL),
        _ => None,
    } {
        apply_range_key(p, key);
    } else if id == "clear_result" {
        // 标题也要复位（旧 Lua 的 `clear_result` 同样把 `result_title` 收回「统计结果」）：
        // 月度汇总之后打开「距今多久」，上面还顶着「月度汇总 2026-12」那张标题。
        p.result_text.clear();
        p.result_title = "统计结果".to_string();
    }
}

fn del_confirm(p: &mut AccountingPanel) {
    let Some(pending) = p.pending_del.take() else {
        p.list_msg = "没有待确认的删除（刷新后再试）".to_string();
        return;
    };
    let mut deleted = 0usize;
    let mut failed = 0usize;
    for rid in &pending.ids {
        if accounting::delete_expense(*rid) {
            deleted += 1;
        } else {
            failed += 1;
        }
    }
    // 每次删除都要写一句结论：成功失败都写，上一句「没删掉」不许挂在页上。
    if failed == 0 && pending.missing == 0 {
        p.list_msg = format!("已删除 {deleted} 条记录");
    } else {
        let head = if deleted > 0 {
            format!("删掉了 {deleted} 条，")
        } else {
            String::new()
        };
        p.list_msg = format!(
            "{head}这 {} 条没删掉（记录可能已被别处删掉，或记账库正被占用），刷新后还在的就是没删掉的",
            failed + pending.missing
        );
    }
    let (_, total, _) = accounting::get_expenses_page_q(&spec(p));
    clamp_page(p, total);
}

fn add_record(p: &mut AccountingPanel) {
    let amount = p.draft.amount.trim().parse::<f64>().unwrap_or(0.0);
    // 首尾空白先去掉：题干显示「请填写名称」，只打空格不算填写；成功时库里也存
    // 去空白后的名字（否则列表/导出看到的名字与提示里说的不一致）。
    let item = p.draft.item.trim().to_string();
    if item.is_empty() || amount <= 0.0 {
        p.list_msg =
            "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）".to_string();
        return;
    }
    // 「排在后面页」只在它比今天**早**时成立：列表是 purchase_date 降序，
    // 比今天晚的日期反而排在第 1 页最前。比较前先收成补零形态（与宿主同一把尺子）。
    let mut backdated = false;
    if p.draft.date.is_empty() {
        p.draft.date = today();
    } else {
        let nd = norm_date(&p.draft.date);
        backdated = nd.is_some_and(|d| d < today());
    }
    let saved_date = p.draft.date.clone();
    let rtype = p.draft.rtype.clone();
    let store = p.draft.store.clone();
    let category = p.draft.category.clone();
    let subcategory = p.draft.subcategory.clone();
    let note = p.draft.note.clone();
    match accounting::add_expense_outcome(
        &rtype,
        &item,
        Some(&store),
        &saved_date,
        amount,
        Some(&category),
        Some(&subcategory),
        Some(&note),
    ) {
        Ok(new_id) => {
            p.list_msg = format!("已保存 #{new_id}：{saved_date} {item}");
            // 名称/金额/备注/日期清空；类型与分类/渠道留着 —— 下一次打开弹窗就是「上次那一套」。
            p.draft.item.clear();
            p.draft.amount.clear();
            p.draft.date.clear();
            p.draft.note.clear();
            save_last(p);
            if !backdated {
                p.page = 1;
            } else {
                p.list_msg = format!(
                    "{}（记在 {saved_date}，按日期排在后面页，用日期筛选能找到）",
                    p.list_msg
                );
            }
        }
        Err(why) => {
            let reason = if why.is_empty() {
                "记账库写入失败（库正被占用或打不开）".to_string()
            } else {
                why
            };
            p.list_msg = format!("没保存：{reason}，没有生成记录");
            tracing::warn!("记账没保存：{reason}");
        }
    }
}

fn save_edit(p: &mut AccountingPanel) {
    let Some(editing) = p.editing_id else {
        return;
    };
    let amount = p.draft.amount.trim().parse::<f64>().unwrap_or(0.0);
    let item = p.draft.item.trim().to_string();
    if item.is_empty() || amount <= 0.0 {
        // 刻意不清 editing_id：弹窗带着原草稿重新开出来，改完就能再保存。
        p.list_msg =
            "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）".to_string();
        p.edit_msg = p.list_msg.clone();
        return;
    }
    let date = if p.draft.date.is_empty() {
        today()
    } else {
        p.draft.date.clone()
    };
    let e = Expense {
        id: editing,
        rtype: p.draft.rtype.clone(),
        item_name: item,
        store: non_blank(&p.draft.store),
        purchase_date: date,
        amount,
        category: non_blank(&p.draft.category),
        subcategory: non_blank(&p.draft.subcategory),
        delivery_date: None,
        record_time: String::new(),
        note: non_blank(&p.draft.note),
    };
    match accounting::update_expense_outcome(editing, &e) {
        Ok(()) => {
            p.list_msg = format!("已更新记录 #{editing}");
            p.edit_msg.clear();
            p.editing_id = None;
            p.draft.item.clear();
            p.draft.amount.clear();
            p.draft.date.clear();
            p.draft.note.clear();
            save_last(p);
            // 改日期（或改成当前筛选不再命中的分类/名称）会把这条移出**当前这一页**：
            // 判据是「再查一次当前页里还有没有它」，不是在面板里重抄一遍 SQL 的筛选条件。
            let (records, _, _) = accounting::get_expenses_page_q(&spec(p));
            let still_here = records.iter().any(|r| r.id == editing);
            if !still_here {
                p.page = 1;
                p.list_msg = format!(
                    "{}（按当前筛选或日期排序，它已不在这一页，已回到第 1 页；找不到就用日期或关键词筛选）",
                    p.list_msg
                );
            }
        }
        Err(why) => {
            let reason = if why.is_empty() {
                "写入失败（库被占用或记录已被删除）".to_string()
            } else {
                why
            };
            p.list_msg = format!("没更新 #{editing}：{reason}");
            p.edit_msg = p.list_msg.clone();
            tracing::warn!("记账没更新 #{editing}：{reason}");
        }
    }
}

fn non_blank(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

fn open_edit(p: &mut AccountingPanel, sel: &str) {
    // 支持多选拼出来的 id（edit_42,43），但修改一次只能一条：
    // 从前 tonumber("42,43") 是 nil ⇒ 直接 return，按了等于没按。
    if sel.contains(',') {
        p.list_msg = "一次只能改一条：请只选一行，再按「修改」".to_string();
        return;
    }
    let Ok(rid) = sel.parse::<i64>() else {
        return;
    };
    let (rec, why) = accounting::get_expense_readout(rid);
    match rec {
        Some(rec) => {
            p.draft.rtype = rec.rtype;
            p.draft.item = rec.item_name;
            p.draft.store = rec.store.unwrap_or_default();
            p.draft.amount = rec.amount.to_string();
            p.draft.category = rec.category.unwrap_or_default();
            p.draft.subcategory = rec.subcategory.unwrap_or_default();
            p.draft.date = rec.purchase_date;
            p.draft.note = rec.note.unwrap_or_default();
            p.editing_id = Some(rid);
            p.edit_msg.clear();
        }
        None if !why.is_empty() => {
            // 读不出来时弹窗开不了；更糟的是草稿里躺着上一条的内容，下一次保存会改到别的记录上。
            p.list_msg = format!("没打开 #{rid}：{why}");
            tracing::warn!("记账编辑没打开 #{rid}：{why}");
        }
        None => {
            p.list_msg = format!("没打开 #{rid}：这一条已经不在了（可能刚被删掉）");
        }
    }
}

fn prepare_delete(p: &mut AccountingPanel, raw: &str) {
    if raw.is_empty() {
        p.pending_del = None;
        p.list_msg = "没有选中任何记录：先在列表里点一行，再按「删除」".to_string();
        return;
    }
    // **这里只立状态、不删**：真正的删除在 del_confirm 那一支（确认弹窗里带条数与金额合计）。
    let mut ids: Vec<i64> = Vec::new();
    let mut sum = 0.0f64;
    let mut missing = 0usize;
    for token in raw.split(',').filter(|t| !t.is_empty()) {
        match token.parse::<i64>() {
            Ok(n) => {
                let (rec, why) = accounting::get_expense_readout(n);
                match rec {
                    Some(rec) => {
                        ids.push(n);
                        sum += rec.amount;
                    }
                    None => {
                        missing += 1;
                        if !why.is_empty() {
                            tracing::warn!("记账：删除前读 #{n} 失败：{why}");
                        }
                    }
                }
            }
            Err(_) => missing += 1,
        }
    }
    if ids.is_empty() {
        p.pending_del = None;
        p.list_msg = format!("这 {missing} 条没删掉（记录可能已被别处删掉，或记账库正被占用）");
    } else {
        p.pending_del = Some(PendingDel { ids, sum, missing });
        p.list_msg.clear();
    }
}

fn days_ago_action(p: &mut AccountingPanel, raw: &str) {
    let mut lines: Vec<String> = Vec::new();
    let mut misses: Vec<String> = Vec::new();
    let mut asked = 0usize;
    for token in raw.split(',').filter(|t| !t.is_empty()) {
        let Ok(n) = token.parse::<i64>() else {
            misses.push(format!("选中的编号「{token}」不是数字，没去查"));
            continue;
        };
        asked += 1;
        let (rec, rec_why) = accounting::get_expense_readout(n);
        let (data, why) = accounting::days_ago(&[n]);
        if let Some((_, years, days)) = data.first().copied() {
            let name = rec
                .as_ref()
                .map(|r| r.item_name.clone())
                .unwrap_or_else(|| format!("#{n}"));
            if rec.is_none() && !rec_why.is_empty() {
                // 名字回退成编号时要说清为什么：读不出来与已被删掉不是一回事。
                misses.push(rec_why);
            }
            // 负数是宿主的「日期在未来」约定：明天的账不叫「距今 0 天」。
            if days < 0 {
                lines.push(format!("《{name}》 还有 {} 天（日期在未来）", -days));
            } else if years > 0 {
                lines.push(format!("《{name}》 距今 {years} 年 {days} 天"));
            } else {
                lines.push(format!("《{name}》 距今 {days} 天"));
            }
        }
        // 宿主交回的原因一律贴出来：就算这一条答上了，它同时说的话也不能被丢掉。
        misses.extend(why);
    }
    if asked == 0 && misses.is_empty() {
        misses.push("没有选中任何记录：先在列表里点一行，再按「距今多久」".to_string());
    }
    if !misses.is_empty() {
        lines.push(String::new());
        lines.push("这几条算不出来：".to_string());
        for w in &misses {
            lines.push(format!("  {w}"));
        }
    }
    p.result_text = lines.join("\n");
}

// ===== 输入回写 =====

pub(crate) fn set_field(p: &mut AccountingPanel, field: &str, value: &str) {
    // 一改字段，上一轮「没保存」就不再代表当前这份草稿了：从弹窗正文里撤掉。
    if p.editing_id.is_some() && field.starts_with("d_") {
        p.edit_msg.clear();
    }
    match field {
        "d_type" => p.draft.rtype = value.to_string(),
        "d_item" => p.draft.item = value.to_string(),
        "d_store" => p.draft.store = value.to_string(),
        "d_amount" => p.draft.amount = value.to_string(),
        "d_category" => {
            p.draft.category = value.to_string();
            p.draft.subcategory.clear();
        }
        "d_subcategory" => p.draft.subcategory = value.to_string(),
        "d_date" => p.draft.date = value.to_string(),
        "d_note" => p.draft.note = value.to_string(),
        "f_cat" => {
            p.f_cat = value.to_string();
            p.f_sub = "全部".to_string();
            p.page = 1;
        }
        "f_sub" => {
            p.f_sub = value.to_string();
            p.page = 1;
        }
        "f_type" => {
            p.f_type = value.to_string();
            p.page = 1;
        }
        "f_sort" => {
            p.f_sort = value.to_string();
            p.page = 1;
        }
        "f_range" => apply_range_key(p, value),
        "r_from" | "r_to" => {
            let v = norm_date(value).unwrap_or_else(|| value.to_string());
            if field == "r_from" {
                p.r_from = v;
            } else {
                p.r_to = v;
            }
        }
        "q_input" => p.q_input = value.to_string(),
        "f_kw" => {
            p.f_kw = value.to_string();
            p.page = 1;
        }
        "f_from" | "f_to" => {
            // 认得出来就收成补零形态（与弹窗的日期控件同一套口径）；
            // 认不出来留着原样给用户改，视图上另有一行说明它没生效。
            let v = norm_date(value).unwrap_or_else(|| value.to_string());
            if field == "f_from" {
                p.f_from = v;
            } else {
                p.f_to = v;
            }
            p.page = 1;
        }
        _ => {}
    }
}
