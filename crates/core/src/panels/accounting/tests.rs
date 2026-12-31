//! 记账本面板的用例：主列表块（视图骨架、读数、增删改、分页、筛选、关面板）。
//!
//! 读数走真库（`test_app_dir` 隔离 + `accounting::init_db`），与 `accounting::tests` 同一套夹具：
//! 这一页的逻辑本来就是「读库 + 拼字符串」，把读数换成假数据反而测不到「读不全不许给零报告」那一族。

use crate::accounting;
use crate::accounting::prefs::Prefs;
use crate::panels::{Panel, PANEL_CLOSED};
use crate::ui_model::{PluginView, Widget};

use super::quick::parse_quick;
use super::{AccountingPanel, PAGE_SIZE};

/// 隔离程序目录 + 建库；锁与目录一起交回，用例期间必须一直持有。
fn setup(tag: &str) -> (crate::paths::TestDirLock, crate::paths::TestAppDir) {
    let lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir(tag);
    accounting::init_db().expect("建库");
    (lock, tmp)
}

fn add(item: &str, rtype: &str, amount: f64) -> i64 {
    accounting::add_expense_outcome(rtype, item, None, &super::today(), amount, None, None, None)
        .expect("插一条")
}

fn labels(v: &PluginView) -> Vec<String> {
    v.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Label(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn texts(v: &PluginView) -> Vec<String> {
    v.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Heading(t) | Widget::Label(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn modal<'a>(v: &'a PluginView, id: &str) -> &'a Widget {
    v.widgets
        .iter()
        .find(|w| matches!(w, Widget::ModalForm { id: mid, .. } if mid == id))
        .unwrap_or_else(|| panic!("视图上没有弹窗 {id}"))
}

/// 视图上有没有一个指定 id 的弹窗，且它处于打开态。
fn modal_open(v: &PluginView, id: &str) -> bool {
    v.widgets
        .iter()
        .any(|w| matches!(w, Widget::ModalForm { id: mid, open: true, .. } if mid == id))
}

fn modal_parts(w: &Widget) -> (String, String, String, bool) {
    match w {
        Widget::ModalForm {
            title,
            submit,
            content,
            open,
            ..
        } => (title.clone(), submit.clone(), content.clone(), *open),
        _ => panic!("不是弹窗"),
    }
}

fn modal_field_labels(w: &Widget) -> Vec<String> {
    match w {
        Widget::ModalForm { fields, .. } => fields.iter().map(|f| f.label.clone()).collect(),
        _ => panic!("不是弹窗"),
    }
}

fn button_texts(v: &PluginView) -> Vec<String> {
    fn walk(ws: &[Widget], out: &mut Vec<String>) {
        for w in ws {
            match w {
                Widget::Button { text, .. } => out.push(text.clone()),
                Widget::Row { children } => walk(children, out),
                Widget::ModalForm { widgets, .. } => walk(widgets, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&v.widgets, &mut out);
    out
}

fn kv(v: &PluginView, key: &str) -> String {
    v.widgets
        .iter()
        .find_map(|w| match w {
            Widget::KeyValue(k, val) if k == key => Some(val.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("视图上没有「{key}」这一格"))
}

fn all_tables(v: &PluginView) -> Vec<(Vec<String>, Vec<Vec<String>>)> {
    v.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .collect()
}

fn add_in(item: &str, rtype: &str, amount: f64, cat: &str, sub: &str) -> i64 {
    accounting::add_expense_outcome(
        rtype,
        item,
        None,
        &super::today(),
        amount,
        Some(cat),
        Some(sub),
        None,
    )
    .expect("插一条带分类的")
}

fn table_ids(v: &PluginView) -> Vec<String> {
    v.widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { ids, .. } => Some(ids.clone()),
            _ => None,
        })
        .expect("视图上没有表格")
}

fn table(v: &PluginView) -> (Vec<String>, Vec<Vec<String>>) {
    v.widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .expect("视图上没有表格")
}

fn pager(v: &PluginView) -> (i64, i64, i64) {
    v.widgets
        .iter()
        .find_map(|w| match w {
            Widget::Pager {
                page, pages, total, ..
            } => Some((*page, *pages, *total)),
            _ => None,
        })
        .expect("视图上没有分页条")
}

fn row_texts(v: &PluginView, index: usize) -> Vec<String> {
    match &v.widgets[index] {
        Widget::Row { children } => children
            .iter()
            .filter_map(|w| match w {
                Widget::Button { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => panic!("第 {index} 个控件不是 row"),
    }
}

/// 骨架：标题、操作栏六颗按钮、两个弹窗、快速记账说明、筛选栏、表头、分页。
#[test]
fn the_page_skeleton_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_panel_skeleton");
    let mut p = AccountingPanel::new();
    let v = p.view();
    assert_eq!(v.title, "记账本");
    assert_eq!(
        row_texts(&v, 0),
        vec![
            "＋ 添加记录".to_string(),
            "修改".to_string(),
            "删除".to_string(),
            "距今多久".to_string(),
            "统计".to_string(),
            "分类管理".to_string(),
        ]
    );
    let (title, submit, _, open) = modal_parts(modal(&v, "add_modal"));
    assert_eq!(
        (title.as_str(), submit.as_str(), open),
        ("新增记录", "add_record", false)
    );
    let (title, submit, content, open) = modal_parts(modal(&v, "edit_modal"));
    assert_eq!(
        (title.as_str(), submit.as_str(), content.as_str(), open),
        ("修改记录", "save_edit", "", false)
    );
    assert!(texts(&v)
        .iter()
        .any(|t| t.starts_with("快速记账：[+]<金额> <名称>")));
    assert!(texts(&v)
        .iter()
        .any(|t| t == "收支记录（点击行选中；排序见上方筛选栏）"));
    assert!(labels(&v).iter().any(|t| t == "本筛选没有记录"));
    let (headers, rows) = table(&v);
    assert_eq!(
        headers,
        vec![
            "日期",
            "类型",
            "名称",
            "渠道",
            "金额",
            "分类",
            "子分类",
            "备注"
        ]
    );
    assert!(rows.is_empty());
    assert_eq!(pager(&v), (1, 1, 0));
    assert!(!modal_parts(modal(&v, "del_modal")).3);
    assert!(!modal_parts(modal(&v, "result_modal")).3);
}

/// 列表、表头与合计来自同一份筛选。
#[test]
fn the_list_and_the_total_lines_come_from_one_filter() {
    let (_lock, _tmp) = setup("acc_panel_rows");
    add("午饭", "支出", 12.5);
    add("工资", "收入", 100.0);
    let mut p = AccountingPanel::new();
    let v = p.view();
    let (_, rows) = table(&v);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r[2] == "午饭" && r[4] == "12.50"));
    assert!(rows.iter().any(|r| r[2] == "工资" && r[1] == "收入"));
    assert!(
        labels(&v)
            .iter()
            .any(|t| t == "本筛选共 2 条：支出 12.50 · 收入 100.00 · 净额 +87.50"),
        "{:?}",
        labels(&v)
    );
    assert_eq!(pager(&v), (1, 1, 2));
}

/// 库读不动：不许摆空表 + 「共 0 条」，两处 gap 各说各的。
#[test]
fn a_broken_library_is_not_reported_as_zero_records() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_panel_broken");
    // 落点被目录占住：`open()` 真的失败（页面自己的建库也会失败）。
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    let v = p.view();
    let all = labels(&v);
    assert!(
        all.iter().any(|t| t.starts_with("收支记录没读全：")),
        "{all:?}"
    );
    assert!(
        all.iter().any(|t| t.starts_with("分类清单这次没读全：")),
        "{all:?}"
    );
    assert!(!all.iter().any(|t| t == "本筛选没有记录"));
    assert!(!all.iter().any(|t| t.starts_with("本筛选共")));
    assert!(!v.widgets.iter().any(|w| matches!(w, Widget::Table { .. })));
}

/// 新增：先按面板那句校验拦下，再报「已保存 #N」并把草稿清成「上次那一套」。
#[test]
fn add_record_validates_then_reports_the_new_id() {
    let (_lock, _tmp) = setup("acc_panel_add");
    let mut p = AccountingPanel::new();
    p.set_field("d_item", "午饭");
    p.set_field("d_amount", "0");
    p.action("add_record");
    assert_eq!(
        p.list_msg,
        "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）"
    );
    p.set_field("d_amount", "12.5");
    p.action("add_record");
    assert_eq!(p.list_msg, format!("已保存 #1：{} 午饭", super::today()));
    assert!(p.draft.item.is_empty());
    assert!(p.draft.amount.is_empty());
    assert_eq!(p.page, 1);
    assert_eq!(accounting::get_all_expenses(10).len(), 1);
    assert!(
        crate::accounting::prefs::path().exists(),
        "记住上次要落到偏好文件"
    );
    assert_eq!(crate::accounting::prefs::load().last_type, "支出");
}

/// 补记的账不跳回第 1 页，但必须在提示里说清去哪儿找。
#[test]
fn a_backdated_record_says_where_it_went() {
    let (_lock, _tmp) = setup("acc_panel_backdated");
    let mut p = AccountingPanel::new();
    p.set_field("d_item", "旧账");
    p.set_field("d_amount", "5");
    p.set_field("d_date", "2020-01-02");
    p.action("add_record");
    assert!(
        p.list_msg
            .ends_with("（记在 2020-01-02，按日期排在后面页，用日期筛选能找到）"),
        "{}",
        p.list_msg
    );
    assert_eq!(p.page, 1);
}

/// 改一条：打开态、失败时弹窗标题与正文都带原因、再改字段就撤掉那句原因。
#[test]
fn editing_carries_the_draft_and_the_rejection_reason() {
    let (_lock, _tmp) = setup("acc_panel_edit");
    add("午饭", "支出", 12.5);
    let mut p = AccountingPanel::new();
    p.view();
    p.action("edit_1");
    assert_eq!(p.editing_id, Some(1));
    assert_eq!(p.draft.item, "午饭");
    assert_eq!(p.draft.amount, "12.5");

    p.set_field("d_amount", "abc");
    p.action("save_edit");
    assert_eq!(p.editing_id, Some(1), "被拒时弹窗不关");
    let v = p.view();
    let (title, content, open) = {
        let (t, _, c, o) = modal_parts(modal(&v, "edit_modal"));
        (t, c, o)
    };
    assert_eq!(title, "修改记录（没保存）");
    assert_eq!(content, p.list_msg);
    assert!(open);

    p.set_field("d_amount", "13");
    let v = p.view();
    assert_eq!(modal_parts(modal(&v, "edit_modal")).0, "修改记录");
}

/// 改成了：报编号、写进库。
#[test]
fn saving_the_edit_writes_the_row() {
    let (_lock, _tmp) = setup("acc_panel_edit_ok");
    add("午饭", "支出", 12.5);
    let mut p = AccountingPanel::new();
    p.view();
    p.action("edit_1");
    p.set_field("d_item", "改后");
    p.action("save_edit");
    assert_eq!(p.list_msg, "已更新记录 #1");
    assert_eq!(p.editing_id, None);
    assert_eq!(accounting::get_expense_by_id(1).unwrap().item_name, "改后");
}

/// 删除：先立确认态（带条数与金额合计），确认后才真删。
#[test]
fn delete_needs_a_confirmation_with_the_batch_total() {
    let (_lock, _tmp) = setup("acc_panel_delete");
    add("午饭", "支出", 12.5);
    add("工资", "收入", 100.0);
    let mut p = AccountingPanel::new();
    p.view();
    p.action("del_1,2");
    let pending = p.pending_del.as_ref().expect("该有确认态");
    assert_eq!(pending.ids, vec![1, 2]);
    assert_eq!(pending.missing, 0);
    let v = p.view();
    let (title, content, open) = {
        let (t, _, c, o) = modal_parts(modal(&v, "del_modal"));
        (t, c, o)
    };
    assert_eq!(title, "确认删除");
    assert_eq!(
        content,
        "将删除 2 条记录，金额合计 112.50。\n删除后不能撤销。"
    );
    assert!(open);

    p.action("del_confirm");
    assert_eq!(p.list_msg, "已删除 2 条记录");
    assert!(p.pending_del.is_none());
    assert!(accounting::get_all_expenses(10).is_empty());
}

/// 删不掉的那一批：照实报条数，不许装成功。
#[test]
fn deleting_a_missing_row_says_it_did_not_delete_anything() {
    let (_lock, _tmp) = setup("acc_panel_delete_missing");
    let mut p = AccountingPanel::new();
    p.action("del_99");
    assert!(p.pending_del.is_none());
    assert_eq!(
        p.list_msg,
        "这 1 条没删掉（记录可能已被别处删掉，或记账库正被占用）"
    );
}

/// 分页：11 条 = 2 页，越界那一下不许多翻。
#[test]
fn paging_stops_at_the_last_page() {
    let (_lock, _tmp) = setup("acc_panel_paging");
    for i in 1..=11 {
        add(&format!("第{i}条"), "支出", i as f64);
    }
    let mut p = AccountingPanel::new();
    assert_eq!(pager(&p.view()), (1, 2, 11));
    p.action("page_next");
    assert_eq!(pager(&p.view()), (2, 2, 11));
    p.action("page_next");
    assert_eq!(pager(&p.view()).0, 2);
    p.action("page_prev");
    assert_eq!(pager(&p.view()).0, 1);
}

/// 筛选：改分类清掉子分类、日期收成补零形态、认不出的日期留原样并说一句。
#[test]
fn filters_normalize_dates_and_say_when_they_did_not_apply() {
    let (_lock, _tmp) = setup("acc_panel_filters");
    let mut p = AccountingPanel::new();
    p.set_field("f_cat", "餐饮");
    assert_eq!(p.f_cat, "餐饮");
    assert_eq!(p.f_sub, "全部");
    assert_eq!(p.page, 1);

    p.set_field("f_from", "2026-9-1");
    assert_eq!(p.f_from, "2026-09-01", "与宿主同一把尺子");
    p.set_field("f_from", "昨天");
    assert_eq!(p.f_from, "昨天", "认不出来就留着给用户改");
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t.starts_with("日期筛选「从」没生效：")),
        "{:?}",
        labels(&v)
    );
}

/// 快捷区间：本月 = 这个月第一天/最后一天。
#[test]
fn quick_ranges_fill_both_ends() {
    let (_lock, _tmp) = setup("acc_panel_ranges");
    let mut p = AccountingPanel::new();
    p.action("range_month");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let (from, to) = super::month_bounds(&this);
    assert_eq!(p.f_from, from);
    assert_eq!(p.f_to, to);
    assert_eq!(p.page, 1);

    p.action("range_all");
    assert!(p.f_from.is_empty() && p.f_to.is_empty());
}

/// 上限年份 9999-12 没有可解析的「下个月 1 号」，月末仍必须是 12-31，不能退成 1 号。
#[test]
fn month_bounds_covers_the_last_month_of_year_9999() {
    assert_eq!(
        super::month_bounds("9999-12"),
        ("9999-12-01".to_string(), "9999-12-31".to_string()),
        "9999-12 的月末被算成 1 号时，整个月的筛选只剩一天"
    );
    assert_eq!(
        super::month_bounds("9999-01"),
        ("9999-01-01".to_string(), "9999-01-31".to_string())
    );
    assert_eq!(
        super::month_bounds("2026-02"),
        ("2026-02-01".to_string(), "2026-02-28".to_string())
    );
    assert_eq!(super::shift_month("9999-12", 1), "9999-12", "上限处停住");
}

/// 日期范围下拉：选预设档直接算好起止；选「自定义」打开弹窗，日期字段走原生日期选择器。
#[test]
fn the_date_range_dropdown_opens_a_picker_modal_for_custom_dates() {
    let (_lock, _tmp) = setup("acc_panel_date_range_select");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("f_range", "本月");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let (from, to) = super::month_bounds(&this);
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        (from.as_str(), to.as_str())
    );
    assert_eq!(p.f_range, "本月");

    p.set_field("f_range", super::RANGE_CUSTOM);
    assert!(p.range_custom_open, "选自定义要打开日期弹窗");
    let v = p.view();
    let (title, _, _, open) = modal_parts(modal(&v, "range_modal"));
    assert_eq!(title, "自定义日期范围");
    assert!(open);
    match modal(&v, "range_modal") {
        Widget::ModalForm { fields, .. } => {
            assert_eq!(fields.len(), 2);
            assert!(
                fields.iter().all(|f| f.kind == "date"),
                "起止日期都要用日期选择器"
            );
            assert_eq!(fields[0].field, "r_from");
            assert_eq!(fields[1].field, "r_to");
        }
        _ => unreachable!(),
    }

    // 取消：还原打开前列选中的档，不能留在「自定义」上。
    p.action("cancel_range");
    assert!(!p.range_custom_open);
    assert_eq!(p.f_range, "本月");

    // 自定义：从日期选择器回写到草稿，点确定才进筛选。
    p.set_field("f_range", super::RANGE_CUSTOM);
    p.set_field("r_from", "2026-9-1");
    p.set_field("r_to", "2026-09-30");
    assert_eq!(p.f_from, from, "草稿阶段还不改筛选");
    p.action("apply_range");
    assert!(!p.range_custom_open);
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        ("2026-09-01", "2026-09-30")
    );
    assert_eq!(p.f_range, super::RANGE_CUSTOM);

    // 两端都清空 → 自动退回「全部时间」。
    p.set_field("f_range", super::RANGE_CUSTOM);
    p.set_field("r_from", "");
    p.set_field("r_to", "");
    p.action("apply_range");
    assert_eq!(p.f_range, super::RANGE_ALL);
    assert!(p.f_from.is_empty() && p.f_to.is_empty());
}

/// 已生效的自定义范围再次打开弹窗后取消：恢复的应当仍是「自定义」与原来的起止日期。
///
/// 旧实现只在 `f_range != 自定义` 时刷新 `range_prev`：第一次从「全部时间」打开再应用后，
/// `range_prev` 永远停在「全部时间」。再次打开改草稿再取消，下拉被改回「全部时间」，
/// 生效的 f_from/f_to 却仍是上一次自定义范围 —— 下拉写的档位与实际列表筛选不是一回事。
#[test]
fn cancelling_a_reopened_custom_range_keeps_custom_mode_and_the_applied_dates() {
    let (_lock, _tmp) = setup("acc_panel_custom_range_cancel_twice");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("f_range", super::RANGE_CUSTOM);
    p.set_field("r_from", "2026-09-01");
    p.set_field("r_to", "2026-09-30");
    p.action("apply_range");
    assert_eq!(p.f_range, super::RANGE_CUSTOM);
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        ("2026-09-01", "2026-09-30")
    );

    p.set_field("f_range", super::RANGE_CUSTOM);
    assert!(p.range_custom_open, "再次选择自定义仍要打开日期选择器");
    p.set_field("r_from", "2026-10-01");
    p.set_field("r_to", "2026-10-31");
    p.action("cancel_range");

    assert!(!p.range_custom_open);
    assert!(
        p.r_from.is_empty() && p.r_to.is_empty(),
        "取消应丢掉弹窗草稿"
    );
    assert_eq!(
        p.f_range,
        super::RANGE_CUSTOM,
        "取消后下拉档位必须仍是原来的自定义档"
    );
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        ("2026-09-01", "2026-09-30"),
        "取消不能改动已经生效的起止日期"
    );
}

/// 「距今多久」：今天的账就是「距今 0 天」，结果进弹窗。
#[test]
fn days_since_writes_the_result_modal() {
    let (_lock, _tmp) = setup("acc_panel_days");
    add("午饭", "支出", 12.5);
    let mut p = AccountingPanel::new();
    p.view();
    p.action("days_1");
    assert_eq!(p.result_text, "《午饭》 距今 0 天");
    let v = p.view();
    let (_, _, content, open) = modal_parts(modal(&v, "result_modal"));
    assert_eq!(content, "《午饭》 距今 0 天");
    assert!(open);
}

/// 设了总预算时主页面多一行进度；没设时一次查询都不多付（没有那一行）。
#[test]
fn the_budget_line_only_shows_when_a_total_is_set() {
    let (_lock, _tmp) = setup("acc_panel_budget");
    let mut prefs = crate::accounting::prefs::Prefs::default();
    prefs.budget.total = 100.0;
    prefs.save().expect("写偏好");
    add("午饭", "支出", 30.0);
    let mut p = AccountingPanel::new();
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t == "本月预算 100.00：已用 30.00（30.0%），还剩 70.00"),
        "{:?}",
        labels(&v)
    );
}

/// 关面板：清瞬时态，保留筛选与页码（那是用户选的「看哪一批」）。
#[test]
fn closing_clears_transients_but_keeps_the_filters_and_page() {
    let (_lock, _tmp) = setup("acc_panel_close");
    for i in 1..=11 {
        add(&format!("第{i}条"), "支出", i as f64);
    }
    let mut p = AccountingPanel::new();
    p.view();
    p.action("page_next");
    p.set_field("f_kw", "第");
    p.action("edit_1");
    p.action("del_2");
    p.action(PANEL_CLOSED);

    assert_eq!(p.f_kw, "第");
    assert_eq!(p.page, 1, "改关键词会回到第 1 页；关面板不再动它");
    assert!(p.list_msg.is_empty());
    assert!(p.edit_msg.is_empty());
    assert!(p.editing_id.is_none());
    assert!(p.pending_del.is_none());
    assert!(p.q_input.is_empty());
    assert!(p.result_text.is_empty());
    assert_eq!(p.result_title, "统计结果");
    assert_eq!(p.draft.category, p.prefs.last_cat);
}

/// 关掉记账面板必须撤掉「删除分类」的待确认：重开再进分类管理不能带着旧选择直接弹确认框。
#[test]
fn closing_the_panel_clears_a_pending_category_delete_confirmation() {
    let (_lock, _tmp) = setup("acc_panel_close_cat_del");
    add_in("午饭", "支出", 25.0, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_manage");
    p.action("m_del_cat_sel食品饮料");
    assert!(
        p.pending_cat_del.is_some(),
        "分类下有记录：应进入待确认删除态"
    );
    p.set_field("m_del_mode", "move");
    p.set_field("m_del_target", "工资收入");

    p.action(PANEL_CLOSED);
    assert!(
        p.pending_cat_del.is_none(),
        "关面板必须撤掉待确认的删除分类"
    );
    assert_eq!(p.m_del_mode, "keep");
    assert!(p.m_del_target.is_empty());

    p.action("open_manage");
    let v = p.view();
    assert!(
        !modal_open(&v, "m_cat_del_modal"),
        "重开分类管理不能自动弹出上一次的删除确认框"
    );
    assert!(crate::accounting::get_all_categories()
        .0
        .iter()
        .any(|c| c.name == "食品饮料"));
    assert_eq!(
        crate::accounting::category_record_count("食品饮料").0,
        1,
        "未确认删除，记录必须还在"
    );
}

/// 自定义日期范围也是筛选的一部分：关面板只收起瞬时弹窗，不能把下拉档位改回旧档
/// 却把自定义起止日期留着 —— 重新打开时下拉写「本月」、实际数据却是 9 月。
#[test]
fn closing_keeps_a_custom_date_range_in_step_with_its_dates() {
    let (_lock, _tmp) = setup("acc_panel_close_custom_range");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("f_range", "本月");
    p.set_field("f_range", super::RANGE_CUSTOM);
    p.set_field("r_from", "2026-09-01");
    p.set_field("r_to", "2026-09-30");
    p.action("apply_range");
    assert_eq!(p.f_range, super::RANGE_CUSTOM);
    p.action(PANEL_CLOSED);
    assert!(!p.range_custom_open, "弹窗这种瞬时态要关掉");
    assert!(p.r_from.is_empty() && p.r_to.is_empty());
    assert_eq!(p.f_range, super::RANGE_CUSTOM, "下拉档位仍是自定义");
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        ("2026-09-01", "2026-09-30"),
        "起止日期保留，档位与日期必须一致"
    );
}

/// 自定义日期弹窗还开着（尚未点确定/取消）就关面板：下拉档位必须回到打开弹窗前的
/// 那一档，不能停在「自定义」上却继续沿用上一档的起止日期。
#[test]
fn closing_with_the_custom_date_picker_still_open_restores_the_previous_range() {
    let (_lock, _tmp) = setup("acc_panel_close_open_custom_picker");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("f_range", "本月");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let (from, to) = super::month_bounds(&this);
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        (from.as_str(), to.as_str())
    );

    p.set_field("f_range", super::RANGE_CUSTOM);
    p.set_field("r_from", "2026-09-01");
    p.set_field("r_to", "2026-09-30");
    assert!(p.range_custom_open);

    p.action(PANEL_CLOSED);
    assert!(!p.range_custom_open, "关面板要收起未确认的日期弹窗");
    assert!(
        p.r_from.is_empty() && p.r_to.is_empty(),
        "未确认的草稿要清掉"
    );
    assert_eq!(
        p.f_range, "本月",
        "未应用自定义就关面板，下拉档位要回到打开弹窗前的本月"
    );
    assert_eq!(
        (p.f_from.as_str(), p.f_to.as_str()),
        (from.as_str(), to.as_str()),
        "起止日期仍应是本月的实际范围，不能留下错配"
    );
    let v = p.view();
    assert!(!modal_open(&v, "range_modal"));
}

/// 分类清单读不出来时，预算页必须说「没读全」，不能把空表画成「没有分类」。
#[test]
fn budget_page_reports_an_unreadable_category_list() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_budget_categories_unreadable");
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("open_budget");
    let v = p.view();
    let all = labels(&v);
    assert!(
        all.iter().any(|t| t.contains("分类清单这次没读全")),
        "分类清单没读出来必须上屏：{all:?}"
    );
}

/// 分类管理弹窗同样不能把分类清单读取失败显示成空分类表。
#[test]
fn manage_modal_reports_an_unreadable_category_list() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_manage_categories_unreadable");
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    let v = p.view();
    let Widget::ModalForm { widgets, .. } = modal(&v, "manage_modal") else {
        panic!("不是弹窗");
    };
    let shown = widgets
        .iter()
        .any(|w| matches!(w, Widget::Label(t) if t.contains("分类清单这次没读全")));
    assert!(shown, "分类管理也要说明分类清单这次没读全：{widgets:?}");
}

// ===== R-06 子页返回链（清态集合照 697834a 的 Lua） =====

/// 统计 → 盈亏表 → ← 返回统计：要落回统计子页，不是主列表。
///
/// 旧 Lua 的 `cat_profit` 刻意**不**清 `stats_open`，于是 `pl_close` 有"从哪儿来"可回；
/// 原生化时多写了一句 `stats_open = false`，返回链就断在主列表上了。
#[test]
fn closing_profit_returns_to_stats() {
    let (_lock, _tmp) = setup("acc_r06_profit_back");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    assert!(p.view().title.starts_with("统计"));
    p.action("cat_profit");
    assert_eq!(p.view().title, "盈亏表");
    p.action("pl_close");
    let title = p.view().title;
    assert!(
        title.starts_with("统计"),
        "关掉盈亏要落回统计子页，实际落到: {title}"
    );
}

/// 分类管理里点「统计」：管理态必须清掉，关掉统计回主列表而不是分类管理。
#[test]
fn opening_stats_from_manage_clears_manage() {
    let (_lock, _tmp) = setup("acc_r06_manage_stats");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    assert!(modal_parts(modal(&p.view(), "manage_modal")).3);
    p.action("open_stats");
    assert!(p.view().title.starts_with("统计"));
    assert!(!modal_open(&p.view(), "manage_modal"));
    p.action("close_stats");
    assert_eq!(p.view().title, "记账本", "关掉统计不该再弹出分类管理");
    assert!(!modal_open(&p.view(), "manage_modal"));
}

/// 统计里点「预算」：统计态要清掉，关掉预算回主列表。
#[test]
fn opening_budget_from_stats_returns_to_main() {
    let (_lock, _tmp) = setup("acc_r06_budget_back");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.action("open_budget");
    assert_eq!(p.view().title, "预算");
    p.action("close_budget");
    assert_eq!(p.view().title, "记账本", "关掉预算不该落回统计");
}

/// 分类管理里点「模板」：管理态清掉，关掉模板回主列表。
#[test]
fn opening_tpl_from_manage_clears_manage() {
    let (_lock, _tmp) = setup("acc_r06_tpl_back");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("open_tpl");
    assert_eq!(p.view().title, "模板");
    p.action("close_tpl");
    assert_eq!(p.view().title, "记账本", "关掉模板不该落回分类管理");
}

// ===== R-13 日期解析三条入口 =====

/// 自由分隔的日期在筛选、盈亏范围、快速记账 `@日期` 三条入口上都要认（同一把尺子）。
#[test]
fn free_separator_dates_work_on_all_three_entries() {
    let (_lock, _tmp) = setup("acc_r13_entries");
    accounting::add_expense_outcome(
        "支出",
        "午饭",
        None,
        "2026-09-01",
        25.0,
        Some("食品饮料"),
        Some("午餐"),
        None,
    )
    .expect("插一条 9 月 1 日的账");
    let mut p = AccountingPanel::new();
    p.view();

    // ① 筛选：起止都用自由分隔，要落在同一天
    p.set_field("f_from", "2026年9月1");
    p.set_field("f_to", "2026 9 1");
    let (_, rows) = table(&p.view());
    assert_eq!(rows.len(), 1, "筛选入口没认自由分隔: {rows:?}");
    p.action("range_all");

    // ② 盈亏表范围：认不出来时那一行会明说「没认出来」
    p.action("open_stats");
    p.action("cat_profit");
    p.set_field("pl_from", "2026 9 1");
    p.set_field("pl_to", "2026--09--30");
    let all = labels(&p.view()).join("\n");
    assert!(!all.contains("没认出来"), "盈亏范围入口没认自由分隔: {all}");

    // ③ 快速记账的 @日期：同一个解析器，token 里没有空格时直接吃
    let rec =
        parse_quick("25 午饭 食品饮料/午餐 @2026年9月2").expect("快速记账要认自由分隔的 @日期");
    assert_eq!(rec.date, "2026-09-02");
    let rec = parse_quick("25 午饭 @2026--09--03").expect("双横线也要认");
    assert_eq!(rec.date, "2026-09-03");
}

// ===== R-07 结果弹窗标题复位 =====

/// 关掉结果弹窗时标题一起复位：下一张（距今多久）不许顶着「月度汇总 2026-12」。
#[test]
fn clear_result_resets_the_title() {
    let (_lock, _tmp) = setup("acc_r07_title");
    add("午饭", "支出", 12.5);
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.action("monthly_detail");
    assert!(
        p.result_title.starts_with("月度汇总"),
        "月度汇总该有自己的标题: {}",
        p.result_title
    );

    p.action("clear_result");
    assert_eq!(p.result_title, "统计结果", "关闭时标题要一并复位");

    p.action("days_1");
    let v = p.view();
    let (title, _, content, open) = modal_parts(modal(&v, "result_modal"));
    assert!(open);
    assert!(
        title == "统计结果",
        "下一张弹窗的标题要复位成默认值，实际 {title}（正文 {content}）"
    );
}

// ===== R-08 关键词 trim =====

/// 旧宿主对筛选表里所有文本都 trim：` 午饭 ` 命中「午饭」，纯空白等于没筛。
#[test]
fn keyword_is_trimmed_like_the_old_host() {
    let (_lock, _tmp) = setup("acc_r08_kw");
    add("午饭", "支出", 12.5);
    add("打车", "支出", 8.0);
    let mut p = AccountingPanel::new();
    p.view();

    p.set_field("f_kw", " 午饭 ");
    let (_, rows) = table(&p.view());
    assert_eq!(rows.len(), 1, "带空格的关键词要按「午饭」匹配: {rows:?}");
    assert!(rows[0].iter().any(|c| c == "午饭"), "{rows:?}");

    p.set_field("f_kw", "   ");
    let (_, rows) = table(&p.view());
    assert_eq!(
        rows.len(),
        2,
        "纯空白 = 没筛，不是「按空格 LIKE」: {rows:?}"
    );
}

// ===== R-09 无分类保存保留上次分类 =====

/// 保存一条「（无）」的记录不该清掉记住的上次分类/子分类（旧 Lua 只在非空时更新）。
#[test]
fn saving_without_category_keeps_the_last_category() {
    let (_lock, _tmp) = setup("acc_r09_keep_cat");
    let prefs = Prefs {
        last_cat: "食品饮料".to_string(),
        last_sub: "午餐".to_string(),
        ..Prefs::default()
    };
    prefs.save().expect("写偏好");

    let mut p = AccountingPanel::new();
    p.view();
    assert_eq!(p.draft.category, "食品饮料", "第一帧该把上次那一套摆出来");
    assert_eq!(p.draft.subcategory, "午餐");

    p.set_field("d_item", "打车");
    p.set_field("d_amount", "8");
    p.set_field("d_category", "");
    p.action("add_record");
    assert!(p.list_msg.starts_with("已保存"), "{}", p.list_msg);

    let after = crate::accounting::prefs::load();
    assert_eq!(
        after.last_cat, "食品饮料",
        "无分类保存不该把记住的上次分类清空"
    );
    assert_eq!(after.last_sub, "午餐");

    // 反向腿：真带分类时照旧更新（别把这半也一起冻住）
    p.set_field("d_item", "地铁");
    p.set_field("d_amount", "3");
    p.set_field("d_category", "交通出行");
    p.set_field("d_subcategory", "地铁");
    p.action("add_record");
    let after = crate::accounting::prefs::load();
    assert_eq!(after.last_cat, "交通出行");
    assert_eq!(after.last_sub, "地铁");
}

/// 分类清单这一次读不出来，不能把"上次的分类/子分类"当成已被删除而清掉：
/// 读失败只该让本帧不预填；用户随后记一笔时 `save_last` 会把内存里的偏好写回磁盘，
/// 所以内存里一清，瞬时故障就变成了永久丢失。
#[test]
fn unreadable_category_list_keeps_last_category_prefs_on_disk() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_prefs_keep_unreadable");
    let prefs = Prefs {
        last_cat: "食品饮料".to_string(),
        last_sub: "午餐".to_string(),
        last_store: "美团".to_string(),
        ..Prefs::default()
    };
    prefs.save().expect("写偏好");
    // 库的落点被目录占住：本轮分类清单一定读不出来。
    std::fs::create_dir_all(accounting::db_path()).expect("把库落点占成目录");
    let mut p = AccountingPanel::new();
    let _ = p.view();
    assert_eq!(
        p.prefs.last_cat, "食品饮料",
        "读失败不能清掉内存里的上次分类"
    );
    assert_eq!(p.prefs.last_sub, "午餐");
    assert!(
        p.draft.category.is_empty(),
        "清单没读全的当帧先不复用上次分类"
    );

    // 故障恢复（目录挪走、重建库），用户正常记一笔（不选分类）。
    std::fs::remove_dir(accounting::db_path()).expect("挪走占位目录");
    accounting::init_db().expect("恢复建库");
    crate::db::connection::clear_aux_cache();
    let _ = p.view();
    p.set_field("d_item", "午饭");
    p.set_field("d_amount", "25");
    p.action("add_record");
    assert!(p.list_msg.starts_with("已保存"), "{}", p.list_msg);

    let saved = crate::accounting::prefs::load();
    assert_eq!(
        saved.last_cat, "食品饮料",
        "一次读失败后的下一笔记账，不能把清空的上次分类永久写回磁盘"
    );
    assert_eq!(saved.last_sub, "午餐");
    assert_eq!(saved.last_store, "美团");
}

/// 添加表单：切了收支类型又没写分类，旧类型记下的分类不能继续预填（d02f3c4 修过快速
/// 记账那一腿，表单这条 `save_last` 漏了）。
#[test]
fn the_add_form_clears_the_last_category_when_the_type_changes_without_one() {
    let (_lock, _tmp) = setup("acc_form_type_change_no_cat");
    let prefs = Prefs {
        last_cat: "食品饮料".to_string(),
        last_sub: "午餐".to_string(),
        ..Prefs::default()
    };
    prefs.save().expect("写偏好");

    let mut p = AccountingPanel::new();
    p.view();
    assert_eq!(p.draft.rtype, "支出");
    assert_eq!(p.draft.category, "食品饮料");
    p.set_field("d_type", "收入");
    p.set_field("d_category", "");
    p.set_field("d_item", "红包");
    p.set_field("d_amount", "50");
    p.action("add_record");
    assert!(p.list_msg.starts_with("已保存"), "{}", p.list_msg);
    assert_eq!(p.prefs.last_type, "收入");
    assert_eq!(
        p.prefs.last_cat, "",
        "切换类型又没写分类，旧支出分类必须清掉，不能留给下一次收入预填"
    );
    assert_eq!(p.prefs.last_sub, "");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.last_type, "收入");
    assert_eq!(saved.last_cat, "", "清掉的旧分类也要落盘");
    assert_eq!(saved.last_sub, "");

    p.action(PANEL_CLOSED);
    p.view();
    assert_eq!(p.draft.rtype, "收入");
    assert_eq!(p.draft.category, "", "重开不能预填 收入 + 食品饮料");
    assert_eq!(p.draft.subcategory, "");
}

/// 编辑表单走同一个 `save_last`：把一条无分类的收入记录保存后，旧支出分类同样要清。
#[test]
fn editing_a_record_into_a_type_without_category_clears_the_last_category() {
    let (_lock, _tmp) = setup("acc_edit_type_change_no_cat");
    add("红包", "收入", 50.0);
    let prefs = Prefs {
        last_cat: "食品饮料".to_string(),
        last_sub: "午餐".to_string(),
        ..Prefs::default()
    };
    prefs.save().expect("写偏好");

    let mut p = AccountingPanel::new();
    p.view();
    assert_eq!(p.draft.rtype, "支出");
    p.action("edit_1");
    assert_eq!(p.draft.rtype, "收入");
    assert_eq!(p.draft.category, "");
    p.action("save_edit");
    assert!(p.list_msg.starts_with("已更新记录 #1"), "{}", p.list_msg);
    assert_eq!(p.prefs.last_type, "收入");
    assert_eq!(p.prefs.last_cat, "", "编辑保存后旧支出分类不能留给收入");
    assert_eq!(p.prefs.last_sub, "");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.last_type, "收入");
    assert_eq!(saved.last_cat, "");
    assert_eq!(saved.last_sub, "");
}

// ===== R-10 添加分类失败要说原因 =====

/// 重名分类：原因要指到「已经存在，要改类型请用『修改分类』」，不是光秃秃一句失败。
#[test]
fn adding_a_duplicate_category_says_why() {
    let (_lock, _tmp) = setup("acc_r10_dup");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.set_field("m_add_name", "食品饮料");
    p.action("m_add_cat");
    assert!(
        p.result_text.starts_with("添加分类失败："),
        "{}",
        p.result_text
    );
    assert!(
        p.result_text.contains("已经存在") && p.result_text.contains("修改分类"),
        "原因要能指导下一步: {}",
        p.result_text
    );
}

/// 库打不开 / 查重读不出来：既要保留「添加分类失败：」，也要交代这一轮说不出是否已存在。
#[test]
fn adding_a_category_with_unreadable_db_says_why() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_r10_broken");
    // 库的落点被目录占住 ⇒ 打不开；此时查重也答不上来。
    std::fs::create_dir_all(accounting::db_path()).expect("把库落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.set_field("m_add_name", "新分类");
    p.action("m_add_cat");
    assert!(
        p.result_text.starts_with("添加分类失败："),
        "{}",
        p.result_text
    );
    assert!(
        p.result_text.contains("说不出它是否已存在"),
        "读不出来时两种说法都不许说，要交代这一轮没做成查重: {}",
        p.result_text
    );
}

/// id / 标题 / 自刷节拍。
#[test]
fn the_panel_declares_its_id_title_and_cadence() {
    let p = AccountingPanel::new();
    assert_eq!(p.id(), "accounting");
    assert_eq!(p.title(), "记账本");
    assert_eq!(p.refresh_ms(), 5000);
}

#[test]
fn the_page_size_matches_the_lua_constant() {
    assert_eq!(PAGE_SIZE, 10);
}

// ===== 分类管理 =====

#[test]
fn the_manage_section_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_manage_skeleton");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    let v = p.view();
    // 分类管理是弹窗：主列表标题不变，管理内容装在 manage_modal 里。
    assert_eq!(v.title, "记账本");
    let (title, submit, _, open) = modal_parts(modal(&v, "manage_modal"));
    assert_eq!(title, "分类管理");
    assert_eq!(submit, "close_manage");
    assert!(open, "点开分类管理后 manage_modal 要处于打开态");
    let Widget::ModalForm {
        widgets: manage_widgets,
        fields,
        ..
    } = modal(&v, "manage_modal")
    else {
        unreachable!()
    };
    assert!(fields.is_empty(), "管理弹窗用内嵌控件，不再塞表单字段");
    fn headings(widgets: &[Widget]) -> Vec<String> {
        let mut out = Vec::new();
        for w in widgets {
            match w {
                Widget::Heading(t) | Widget::Label(t) => out.push(t.clone()),
                Widget::Row { children } => out.extend(headings(children)),
                _ => {}
            }
        }
        out
    }
    let heads = headings(manage_widgets);
    assert!(
        heads.iter().any(|t| t.contains("点击分类行选中分类")),
        "{heads:?}"
    );
    assert!(heads.iter().any(|t| t == "分类列表"));
    assert!(heads.iter().any(|t| t == "子分类列表"));
    let btns = button_texts(&v);
    for t in [
        "＋ 添加分类",
        "修改分类",
        "删除分类",
        "＋ 添加子分类",
        "修改子分类",
        "删除子分类",
    ] {
        assert!(btns.iter().any(|b| b == t), "缺按钮 {t}：{btns:?}");
    }
    let tables: Vec<(Vec<String>, Vec<Vec<String>>)> = manage_widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .collect();
    let cat_table = tables
        .iter()
        .find(|(h, _)| h == &vec!["分类", "类型"])
        .expect("该有分类表");
    assert!(!cat_table.1.is_empty());
    assert!(cat_table.1.iter().any(|r| r[0] == "食品饮料"));
    let sub_table = tables
        .iter()
        .find(|(h, _)| h == &vec!["子分类"])
        .expect("该有子分类表");
    assert!(!sub_table.1.is_empty(), "默认选中的分类有子分类");
    let (title, _, _, open) = modal_parts(modal(&v, "m_cat_modal"));
    assert_eq!((title.as_str(), open), ("添加分类", false));
    assert_eq!(
        modal_field_labels(modal(&v, "m_cat_modal")),
        vec!["分类名", "类型"]
    );
    assert_eq!(modal_parts(modal(&v, "m_sub_modal")).0, "添加子分类");
    assert!(!modal_parts(modal(&v, "m_cat_del_modal")).3);
}

#[test]
fn adding_a_category_validates_then_selects_it() {
    let (_lock, _tmp) = setup("acc_manage_add");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.set_field("m_add_name", "  ");
    p.action("m_add_cat");
    assert_eq!(p.result_text, "分类名不能是空的（也别只打空格）");

    p.set_field("m_add_name", "测试类");
    p.set_field("m_add_type", "income");
    p.action("m_add_cat");
    assert_eq!(p.result_text, "分类 [测试类] 已添加");
    assert_eq!(p.m_cat, "测试类", "建完就选中它");
    let (all, _) = accounting::get_all_categories();
    assert!(all
        .iter()
        .any(|c| c.name == "测试类" && c.ctype == "income"));
}

/// 添加分类不能沿用上一次编辑分类的名称/类型：编辑弹窗与新增弹窗共用草稿时，
/// 改完/取消一个支出分类后新增，新分类会悄悄落成「支出」，而默认应是「双向」。
#[test]
fn adding_a_category_after_editing_another_uses_fresh_defaults() {
    let (_lock, _tmp) = setup("acc_manage_add_fresh_defaults");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    assert_eq!(p.m_type, "expense", "夹具前提：编辑弹窗读到了支出类型");
    p.action("m_cancel_edit_cat");
    assert_eq!(p.m_add_name, "", "取消编辑后新增弹窗不该预填旧分类名");
    assert_eq!(p.m_add_type, "both", "取消编辑后新增弹窗必须回到默认类型");
    p.set_field("m_add_name", "宠物");
    p.action("m_add_cat");
    assert_eq!(p.result_text, "分类 [宠物] 已添加");
    assert_eq!(
        accounting::category_type("宠物"),
        crate::accounting::CategoryType::Value("both".to_string()),
        "没改类型的新分类必须按默认的「双向」落库，不能继承上一个编辑对象的支出类型"
    );

    // 成功保存一次编辑后同样不能把类型漏给下一次添加。
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");
    p.action("m_save_edit_cat");
    assert_eq!(p.m_add_name, "");
    assert_eq!(p.m_add_type, "both");
    p.set_field("m_add_name", "游戏");
    p.action("m_add_cat");
    assert_eq!(
        accounting::category_type("游戏"),
        crate::accounting::CategoryType::Value("both".to_string()),
        "成功改名后新增分类也不能继承上一次编辑的类型"
    );
}

/// 分类改名必须同步模板里的分类/子分类引用（模板按名字快照保存）。
/// 否则预算已经迁走，模板却仍指向旧名，点「记一笔」会被「已不在分类清单里」拒绝。
#[test]
fn renaming_a_category_also_updates_template_references() {
    let (_lock, _tmp) = setup("acc_manage_rename_template");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");
    p.action("close_tpl");
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");
    p.action("m_save_edit_cat");
    assert!(
        p.result_text.contains("分类已更新为 [餐饮]") && p.result_text.contains("模板"),
        "结果要说明模板引用也同步了: {}",
        p.result_text
    );
    assert_eq!(p.prefs.templates[0].cat, "餐饮");
    assert_eq!(p.prefs.templates[0].sub, "午餐");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.templates[0].cat, "餐饮");
    assert_eq!(saved.templates[0].sub, "午餐");

    // 模板必须还能一键记账，并且记到新分类下。
    p.action("open_tpl");
    p.set_field("tpl_row", "1");
    p.action("tpl_use");
    assert!(
        p.list_msg.starts_with("已按模板「午饭」记一笔"),
        "模板改名后仍应可用: {}",
        p.list_msg
    );
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows[0].category.as_deref(), Some("餐饮"));
    assert_eq!(rows[0].subcategory.as_deref(), Some("午餐"));
}

/// 模板迁移没落盘时，数据库改名与内存里的预算/模板都必须回到原样，让用户能重试。
#[test]
fn a_failed_template_save_rolls_back_the_category_rename() {
    let (_lock, _tmp) = setup("acc_manage_rename_template_save_failed");
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写分类预算");

    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");
    p.action("close_tpl");
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.action("m_save_edit_cat");
    assert!(p.m_edit_open, "没改成时保留编辑弹窗");
    assert!(
        p.result_text.contains("没有改名") && p.result_text.contains("模板"),
        "要说清模板/预算没存下且已撤回: {}",
        p.result_text
    );
    assert_eq!(
        accounting::category_type("食品饮料"),
        crate::accounting::CategoryType::Value("expense".to_string()),
        "偏好写失败后数据库改名必须撤回"
    );
    assert_eq!(
        accounting::category_type("餐饮"),
        crate::accounting::CategoryType::Absent
    );
    assert_eq!(p.prefs.budget.cats.get("食品饮料"), Some(&300.0));
    assert!(!p.prefs.budget.cats.contains_key("餐饮"));
    assert_eq!(p.prefs.templates[0].cat, "食品饮料", "模板引用也要回滚");
    assert_eq!(p.prefs.templates[0].sub, "午餐");
}

#[test]
fn renaming_a_category_moves_its_records() {
    let (_lock, _tmp) = setup("acc_manage_rename");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    assert!(p.m_edit_open);
    assert_eq!(p.m_name, "食品饮料");
    assert_eq!(p.m_type, "expense");
    p.set_field("m_name", "伙食");
    p.action("m_save_edit_cat");
    assert_eq!(p.result_text, "分类已更新为 [伙食]");
    assert_eq!(p.m_cat, "伙食");
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows[0].category.as_deref(), Some("伙食"));
}

/// 分类预算按分类名字存：分类改名后预算键必须跟着迁过去，否则预算还挂在旧名下失效，
/// 新名字的分类显示没设预算，统计里“已用”永远不扣、剩余金额也不再真实。
#[test]
fn renaming_a_category_moves_its_budget_and_it_keeps_counting_new_records() {
    let (_lock, _tmp) = setup("acc_manage_rename_budget");
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写分类预算");

    let mut p = AccountingPanel::new();
    p.view(); // 第一帧才从磁盘读偏好（预算在其中）
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");
    p.action("m_save_edit_cat");
    assert_eq!(p.result_text, "分类已更新为 [餐饮]");

    assert_eq!(
        p.prefs.budget.cats.get("餐饮"),
        Some(&300.0),
        "预算键要跟着分类改名，否则新分类显示没设预算"
    );
    assert!(!p.prefs.budget.cats.contains_key("食品饮料"));
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.budget.cats.get("餐饮"), Some(&300.0));
    assert!(
        !saved.budget.cats.contains_key("食品饮料"),
        "旧预算键也必须从磁盘偏好中移走，重启不能留下幽灵预算"
    );

    // 改完名之后继续用新分类记账：预算的已用/剩余必须继续扣这笔钱。
    add_in("午饭", "支出", 30.0, "餐饮", "");
    p.action("open_stats");
    let v = p.view();
    let budget_table = all_tables(&v)
        .into_iter()
        .find(|(h, _)| h == &vec!["分类", "预算", "已用", "剩余"])
        .expect("该有分类预算表");
    assert_eq!(
        budget_table.1,
        vec![vec!["餐饮", "300.00", "30.00", "270.00"]],
        "改名前设置的预算要落到新分类名下并继续扣减"
    );
}

/// 新名字已经挂着一条旧的幽灵预算：两笔不能相加也不能悄悄丢一笔，改名应先被拦下并说清。
#[test]
fn renaming_onto_a_category_with_an_existing_budget_is_refused_with_a_reason() {
    let (_lock, _tmp) = setup("acc_manage_rename_budget_collision");
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.budget.cats.insert("餐饮".to_string(), 500.0);
    prefs.save().expect("写两条分类预算");

    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");
    p.action("m_save_edit_cat");
    assert!(p.m_edit_open, "被拦下的改名不能把编辑弹窗关掉");
    assert!(
        p.result_text.contains("预算") && p.result_text.contains("餐饮"),
        "要说明是哪条预算挡住了改名: {}",
        p.result_text
    );
    assert_eq!(
        accounting::category_type("食品饮料"),
        crate::accounting::CategoryType::Value("expense".to_string()),
        "预算冲突要在改库之前拦下"
    );
    assert_eq!(
        accounting::category_type("餐饮"),
        crate::accounting::CategoryType::Absent
    );
    assert_eq!(p.prefs.budget.cats.get("食品饮料"), Some(&300.0));
    assert_eq!(p.prefs.budget.cats.get("餐饮"), Some(&500.0));
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.budget.cats.get("食品饮料"), Some(&300.0));
    assert_eq!(saved.budget.cats.get("餐饮"), Some(&500.0));
}

/// 数据库改名成功后，若预算迁移落盘失败，必须把数据库改名撤回并保留旧预算，让用户能重试；
/// 不能出现分类已叫新名，而预算还只存在旧名下的半改状态。
#[test]
fn a_failed_budget_prefs_save_rolls_back_the_category_rename() {
    let (_lock, _tmp) = setup("acc_manage_rename_budget_save_failed");
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写分类预算");

    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    p.set_field("m_name", "餐饮");

    // 写屏障让偏好落盘返回失败（同预算写失败测试的造法）：数据库改名后会走到补偿分支。
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.action("m_save_edit_cat");

    assert!(p.m_edit_open, "没改成时保留编辑弹窗并让用户能修好重试");
    assert!(
        p.result_text.contains("预算") && p.result_text.contains("没有改名"),
        "要把为什么没改说清: {}",
        p.result_text
    );
    assert_eq!(
        accounting::category_type("食品饮料"),
        crate::accounting::CategoryType::Value("expense".to_string()),
        "预算落盘失败后数据库改名必须撤回"
    );
    assert_eq!(
        accounting::category_type("餐饮"),
        crate::accounting::CategoryType::Absent
    );
    assert_eq!(
        p.prefs.budget.cats.get("食品饮料"),
        Some(&300.0),
        "预算留在原名下才能重试"
    );
    assert!(!p.prefs.budget.cats.contains_key("餐饮"));
}

/// 旧库分类的 `type=''` 是合法值（显示为「双向」）。改名同时改类型、偏好落盘又失败时，
/// 回滚必须把类型也还原成空串 —— 不能只撤名字，把本次写进去的新类型留在库里。
#[test]
fn a_failed_rename_rollback_restores_the_legacy_empty_type() {
    let (_lock, _tmp) = setup("acc_manage_rename_empty_type_rollback");
    {
        let conn = rusqlite::Connection::open(accounting::db_path()).expect("连上隔离记账库");
        conn.execute(
            "INSERT INTO categories(name, type) VALUES('旧空类型', '')",
            [],
        )
        .expect("造一条旧库空类型分类");
    }
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("旧空类型".to_string(), 200.0);
    prefs
        .save()
        .expect("写分类预算（确保回滚路径会尝试落盘偏好）");

    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_manage");
    p.action("m_edit_cat_sel旧空类型");
    assert_eq!(p.m_type, "both", "旧库空类型在编辑下拉里显示为双向");
    p.set_field("m_name", "旧空类型新名");
    p.set_field("m_type", "expense");
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.action("m_save_edit_cat");

    assert!(p.m_edit_open, "没改成时保留编辑弹窗并让用户能修好重试");
    assert!(
        p.result_text.contains("没有改名"),
        "要把为什么没改说清: {}",
        p.result_text
    );
    assert_eq!(
        accounting::category_type("旧空类型"),
        crate::accounting::CategoryType::Value(String::new()),
        "回滚必须把旧库空类型原样还原，而不是留下本次写入的 expense/both"
    );
    assert_eq!(
        accounting::category_type("旧空类型新名"),
        crate::accounting::CategoryType::Absent,
        "新名字不应留在库里"
    );
    assert_eq!(p.prefs.budget.cats.get("旧空类型"), Some(&200.0));
    assert!(!p.prefs.budget.cats.contains_key("旧空类型新名"));
}

/// 原类型这一轮读不出来时，若用户还要顺手改类型，改完再遇偏好落盘失败就没有
/// 可信的旧值可回滚（回滚传 None 会留下新类型）。这种组合必须在改库前拦下，
/// 不能像上一轮修过的空类型分支那样只撤名字不撤类型。
#[test]
fn changing_type_is_refused_when_the_original_type_cannot_be_read_for_rollback() {
    let (_lock, _tmp) = setup("acc_manage_rename_unreadable_type");
    {
        let conn = rusqlite::Connection::open(accounting::db_path()).expect("连上隔离记账库");
        // type 列存 BLOB：类型这条读数会报「这一行读不动」（Unreadable），而不是空串/缺失。
        conn.execute(
            "INSERT INTO categories(name, type) VALUES('旧类型读不出', X'00')",
            [],
        )
        .expect("造一条原类型读不出的分类");
    }
    assert!(matches!(
        accounting::category_type("旧类型读不出"),
        crate::accounting::CategoryType::Unreadable(_)
    ));
    let mut prefs = Prefs::default();
    prefs.budget.cats.insert("旧类型读不出".to_string(), 200.0);
    prefs.save().expect("写分类预算");

    let mut p = AccountingPanel::new();
    p.view();
    p.action("open_manage");
    p.action("m_edit_cat_sel旧类型读不出");
    p.set_field("m_name", "旧类型读不出新名");
    p.set_field("m_type", "expense");
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.action("m_save_edit_cat");

    assert!(
        p.m_edit_open,
        "没改成时保留编辑弹窗，用户可只改名或稍后重试"
    );
    assert!(
        p.result_text.contains("没有改") && p.result_text.contains("类型"),
        "要说清因为原类型读不出来所以这次没有改: {}",
        p.result_text
    );
    assert!(
        matches!(
            accounting::category_type("旧类型读不出"),
            crate::accounting::CategoryType::Unreadable(_)
        ),
        "改库前就应拦下，原行和它读不出的类型值都不能被动过"
    );
    assert_eq!(
        accounting::category_type("旧类型读不出新名"),
        crate::accounting::CategoryType::Absent,
        "分类不能已经被改名"
    );
    assert_eq!(
        p.prefs.budget.cats.get("旧类型读不出"),
        Some(&200.0),
        "预算仍留在原名下"
    );
    assert!(!p.prefs.budget.cats.contains_key("旧类型读不出新名"));
}

#[test]
fn deleting_an_empty_category_does_not_ask() {
    let (_lock, _tmp) = setup("acc_manage_del_empty");
    accounting::add_category("空类", "expense", &[]);
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_del_cat_sel空类");
    assert_eq!(p.result_text, "分类 [空类] 已删除（这一类下面没有记录）");
    assert!(p.pending_cat_del.is_none());
    let (all, _) = accounting::get_all_categories();
    assert!(!all.iter().any(|c| c.name == "空类"));
}

#[test]
fn deleting_a_category_with_records_asks_where_the_records_go() {
    let (_lock, _tmp) = setup("acc_manage_del_move");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_del_cat_sel食品饮料");
    let pending = p.pending_cat_del.as_ref().expect("该问一句");
    assert_eq!(pending.count, 1);
    assert_eq!(p.m_del_mode, "keep");
    assert!(p.result_text.is_empty());

    let v = p.view();
    let (title, content, open) = {
        let (t, _, c, o) = modal_parts(modal(&v, "m_cat_del_modal"));
        (t, c, o)
    };
    assert_eq!(title, "删除分类 [食品饮料]");
    assert_eq!(
        content,
        "这个分类下有 1 条记录。删分类不会删这些账，但要先决定它们的分类怎么处理。"
    );
    assert!(open);

    // 选「改到别的分类」却没选目标：这一支不许关弹窗
    p.set_field("m_del_mode", "move");
    p.action("m_del_cat_confirm");
    assert_eq!(
        p.result_text,
        "要「改到别的分类」得先在下拉里选一个目标分类（不能是它自己）"
    );
    assert!(p.pending_cat_del.is_some(), "留着弹窗让用户接着选");

    p.set_field("m_del_target", "日用百货");
    p.action("m_del_cat_confirm");
    assert_eq!(
        p.result_text,
        "分类 [食品饮料] 已删除；1 条记录已改到分类 [日用百货]（子分类已清空）"
    );
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows[0].category.as_deref(), Some("日用百货"));
    assert!(rows[0].subcategory.is_none());
}

#[test]
fn keeping_the_old_name_keeps_the_records_filterable() {
    let (_lock, _tmp) = setup("acc_manage_del_keep");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_del_cat_sel食品饮料");
    p.action("m_del_cat_confirm");
    assert_eq!(
        p.result_text,
        "分类 [食品饮料] 已删除；1 条记录保留旧分类名（分类排行里还能看到，可筛出来改）"
    );
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows[0].category.as_deref(), Some("食品饮料"));
}

#[test]
fn unclassified_clears_the_records_category() {
    let (_lock, _tmp) = setup("acc_manage_del_unc");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_del_cat_sel食品饮料");
    p.set_field("m_del_mode", "unclassified");
    p.action("m_del_cat_confirm");
    assert_eq!(
        p.result_text,
        "分类 [食品饮料] 已删除；1 条记录已改成未分类"
    );
    let rows = accounting::get_all_expenses(10);
    assert!(rows[0].category.is_none() && rows[0].subcategory.is_none());
}

/// 删除（空）分类后，引用它的模板必须清掉分类引用，不能留给用户一个永远被拒的模板。
#[test]
fn deleting_an_empty_category_clears_template_references() {
    let (_lock, _tmp) = setup("acc_manage_del_empty_template");
    accounting::add_category("宠物", "expense", &[]);
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "喂猫");
    p.set_field("tpl_syntax", "10 猫粮 宠物");
    p.action("tpl_add");
    p.action("close_tpl");
    p.action("open_manage");
    p.action("m_del_cat_sel宠物");
    assert!(
        p.result_text.contains("分类 [宠物] 已删除") && p.result_text.contains("模板"),
        "要说明模板引用同步了: {}",
        p.result_text
    );
    assert_eq!(p.prefs.templates[0].cat, "");
    assert_eq!(p.prefs.templates[0].sub, "");
    assert_eq!(crate::accounting::prefs::load().templates[0].cat, "");

    p.action("open_tpl");
    p.set_field("tpl_row", "1");
    p.action("tpl_use");
    assert!(
        p.list_msg.starts_with("已按模板「喂猫」记一笔"),
        "清掉失效分类的模板仍应可用于未分类记账: {}",
        p.list_msg
    );
    let rows = accounting::get_all_expenses(10);
    assert!(rows[0].category.is_none());
}

/// 分类删除时选「改到别的分类」，模板的分类引用要跟着搬走并清空子分类。
#[test]
fn deleting_a_category_by_move_retargets_template_references() {
    let (_lock, _tmp) = setup("acc_manage_del_move_template");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");
    p.action("close_tpl");
    p.action("open_manage");
    p.action("m_del_cat_sel食品饮料");
    p.set_field("m_del_mode", "move");
    p.set_field("m_del_target", "日用百货");
    p.action("m_del_cat_confirm");
    assert!(
        p.result_text.contains("分类 [食品饮料] 已删除") && p.result_text.contains("模板"),
        "要说明模板引用跟着改到新分类: {}",
        p.result_text
    );
    assert_eq!(p.prefs.templates[0].cat, "日用百货");
    assert_eq!(
        p.prefs.templates[0].sub, "",
        "目标分类的子分类不通用，必须清空"
    );
    assert_eq!(
        crate::accounting::prefs::load().templates[0].cat,
        "日用百货"
    );
}

/// 子分类改名/删除也要同步模板引用。
#[test]
fn subcategory_rename_and_delete_update_template_references() {
    let (_lock, _tmp) = setup("acc_manage_sub_template_sync");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");
    p.action("close_tpl");
    p.action("open_manage");
    p.action("m_edit_sub_sel午餐");
    p.set_field("m_sub_name", "午餐2");
    p.action("m_save_edit_sub");
    assert!(
        p.result_text.contains("子分类已更新为 [午餐2]") && p.result_text.contains("模板"),
        "{}",
        p.result_text
    );
    assert_eq!(p.prefs.templates[0].cat, "食品饮料");
    assert_eq!(p.prefs.templates[0].sub, "午餐2");
    assert_eq!(crate::accounting::prefs::load().templates[0].sub, "午餐2");

    p.action("m_del_sub_sel午餐2");
    assert!(
        p.result_text.contains("子分类 [午餐2] 已删除") && p.result_text.contains("模板"),
        "{}",
        p.result_text
    );
    assert_eq!(p.prefs.templates[0].cat, "食品饮料");
    assert_eq!(p.prefs.templates[0].sub, "");
    assert_eq!(crate::accounting::prefs::load().templates[0].sub, "");
}

#[test]
fn subcategories_can_be_added_renamed_and_deleted() {
    let (_lock, _tmp) = setup("acc_manage_subs");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.set_field("m_sub_name", "夜宵");
    p.action("m_add_sub");
    assert_eq!(p.result_text, "子分类 [夜宵] 已添加到 [食品饮料]");
    assert!(accounting::get_subcategories("食品饮料").contains(&"夜宵".to_string()));

    p.action("m_edit_sub_sel夜宵");
    assert!(p.m_sub_edit_open);
    assert_eq!(p.m_sub_name, "夜宵");
    p.set_field("m_sub_name", "夜宵2");
    p.action("m_save_edit_sub");
    assert_eq!(p.result_text, "子分类已更新为 [夜宵2]");
    assert!(accounting::get_subcategories("食品饮料").contains(&"夜宵2".to_string()));

    p.action("m_del_sub_sel夜宵2");
    assert_eq!(p.result_text, "子分类 [夜宵2] 已删除");
    assert!(!accounting::get_subcategories("食品饮料").contains(&"夜宵2".to_string()));
}

/// 子分类改名后，主表单草稿与「上次用的子分类」不能还留着旧名。
///
/// 复现：用「食品饮料 / 午餐」记一笔，再去分类管理把「午餐」改名「午餐2」。旧实现只清
/// 失效的分类名、不清子分类名，下一笔新账会把已不存在的「午餐」重新写进库，变成一条
/// 只存在于记录里的幽灵子分类。
#[test]
fn renaming_a_subcategory_clears_it_from_draft_and_last_used() {
    let (_lock, _tmp) = setup("acc_sub_stale_rename");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("d_category", "食品饮料");
    p.set_field("d_subcategory", "午餐");
    p.set_field("d_item", "午饭");
    p.set_field("d_amount", "12.5");
    p.action("add_record");
    assert_eq!(p.prefs.last_sub, "午餐", "夹具：上一笔记住了子分类");

    p.action("open_manage");
    p.set_field("m_cat", "食品饮料");
    p.action("m_edit_sub_sel午餐");
    p.set_field("m_sub_name", "午餐2");
    p.action("m_save_edit_sub");
    assert_eq!(p.result_text, "子分类已更新为 [午餐2]");
    assert_eq!(p.draft.subcategory, "", "改名后草稿不能还拿着旧子分类");
    assert_eq!(p.prefs.last_sub, "", "改名后记住的上次子分类也要清掉");

    p.set_field("d_item", "晚饭");
    p.set_field("d_amount", "20");
    p.action("add_record");
    let rows = accounting::get_all_expenses(10);
    let dinner = rows
        .iter()
        .find(|r| r.item_name == "晚饭")
        .expect("新账应写进去");
    assert_eq!(dinner.subcategory, None, "新账不能把旧子分类名写活");
    let subs = accounting::get_subcategories("食品饮料");
    assert!(
        !subs.contains(&"午餐".to_string()),
        "已改名的旧子分类不能再出现在清单里: {subs:?}"
    );
}

/// 删除子分类后同样要清掉草稿与「上次用的子分类」，否则下一笔会把它复活。
#[test]
fn deleting_a_subcategory_clears_it_from_draft_and_last_used() {
    let (_lock, _tmp) = setup("acc_sub_stale_delete");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("d_category", "食品饮料");
    p.set_field("d_subcategory", "午餐");
    p.set_field("d_item", "午饭");
    p.set_field("d_amount", "12.5");
    p.action("add_record");
    assert_eq!(p.prefs.last_sub, "午餐", "夹具：上一笔记住了子分类");

    p.action("open_manage");
    p.set_field("m_cat", "食品饮料");
    p.action("m_del_sub_sel午餐");
    assert_eq!(p.result_text, "子分类 [午餐] 已删除");
    assert_eq!(p.draft.subcategory, "", "删除后草稿不能还拿着旧子分类");
    assert_eq!(p.prefs.last_sub, "", "删除后记住的上次子分类也要清掉");

    p.set_field("d_item", "晚饭");
    p.set_field("d_amount", "20");
    p.action("add_record");
    let rows = accounting::get_all_expenses(10);
    let dinner = rows
        .iter()
        .find(|r| r.item_name == "晚饭")
        .expect("新账应写进去");
    assert_eq!(dinner.subcategory, None, "新账不能把删掉的子分类写活");
    let subs = accounting::get_subcategories("食品饮料");
    assert!(
        !subs.contains(&"午餐".to_string()),
        "已删掉的子分类不能因新账回到清单里: {subs:?}"
    );
}

#[test]
fn deleting_a_subcategory_without_a_category_says_pick_one() {
    let (_lock, _tmp) = setup("acc_manage_sub_no_cat");
    let mut p = AccountingPanel::new();
    p.action("m_del_sub_sel早饭");
    assert_eq!(p.result_text, "请先在左侧分类列表点击选中一个分类");
}

#[test]
fn an_unreadable_category_type_is_not_printed_as_both() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_manage_type_broken");
    // 落点被目录占住：`open()` 真的失败 ⇒ 这一格是「读不出来」，不是「没有这条分类」。
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("m_edit_cat_sel食品饮料");
    assert!(p.m_type_unknown, "读不出来要记下来，保存时只改名");
    assert_eq!(p.m_type, "both");
    assert!(
        p.result_text.contains("的类型这一轮读不出来"),
        "{}",
        p.result_text
    );
    assert!(p.m_edit_open);
}

/// 旧库里 `type` 是空串仍是读全了的合法旧数据（表格把空类型显示为「双向」）。
/// 编辑它时必须固定落到「双向」，不能沿用上一个编辑对象留在 `m_type` 里的支出/收入，
/// 否则只改个名字点保存，就会把旧分类的类型悄悄改成上一个分类的那一种。
#[test]
fn editing_an_empty_legacy_type_does_not_inherit_the_previous_category_type() {
    let (_lock, _tmp) = setup("acc_manage_empty_type_edit");
    {
        let conn = rusqlite::Connection::open(accounting::db_path()).expect("连上隔离记账库");
        conn.execute(
            "INSERT INTO categories(name, type) VALUES('旧空类型', '')",
            [],
        )
        .expect("造一条旧库空类型分类");
    }
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.action("m_edit_cat_sel食品饮料");
    assert_eq!(p.m_type, "expense", "先让弹窗带上一个非空类型");
    p.action("m_cancel_edit_cat");
    p.action("m_edit_cat_sel旧空类型");
    assert_eq!(
        p.m_type, "both",
        "旧库空类型显示为双向，编辑下拉也必须回到双向，不能残留上一个分类的支出"
    );

    p.set_field("m_name", "旧空类型改名");
    p.action("m_save_edit_cat");
    let conn = rusqlite::Connection::open(accounting::db_path()).expect("重开隔离记账库");
    let saved: String = conn
        .query_row(
            "SELECT type FROM categories WHERE name='旧空类型改名'",
            [],
            |r| r.get(0),
        )
        .expect("改名后的分类应存在");
    assert_eq!(
        saved, "both",
        "只改名保存不能把旧库空类型写成上一个分类的支出"
    );
}

#[test]
fn closing_the_manage_section_returns_to_the_main_list() {
    let (_lock, _tmp) = setup("acc_manage_close");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    assert!(modal_parts(modal(&p.view(), "manage_modal")).3);
    p.action("close_manage");
    assert_eq!(p.view().title, "记账本");
    assert!(!modal_open(&p.view(), "manage_modal"));
}

#[test]
fn closing_the_panel_clears_the_manage_state() {
    let (_lock, _tmp) = setup("acc_manage_transient");
    let mut p = AccountingPanel::new();
    p.action("open_manage");
    p.set_field("m_name", "半截");
    p.action(PANEL_CLOSED);
    assert!(!p.manage_open);
    assert!(p.m_cat.is_empty());
    assert!(p.m_name.is_empty());
    assert!(!p.m_edit_open);
    assert!(!p.m_type_unknown);
}

// ===== 盈亏表子页 =====

#[test]
fn the_profit_page_skeleton_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_profit_skeleton");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    add_in("月薪", "收入", 100.0, "工资收入", "月薪");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    let v = p.view();
    assert_eq!(v.title, "盈亏表");
    match &v.widgets[0] {
        Widget::Heading(t) => {
            assert_eq!(t, "分类盈亏（投入 = 支出合计，赚取 = 收入合计）")
        }
        _ => panic!("第一格应是标题"),
    }
    assert_eq!(
        row_texts(&v, 1),
        vec![
            "本月".to_string(),
            "上月".to_string(),
            "近 30 天".to_string(),
            "今年".to_string(),
            "全部时间".to_string(),
        ]
    );
    assert_eq!(
        row_texts(&v, 2),
        vec!["← 返回统计".to_string(), "← 全部分类".to_string()]
    );
    assert!(labels(&v).iter().any(|t| t == "范围：全部时间"));
    assert_eq!(kv(&v, "总投入"), "12.50");
    assert_eq!(kv(&v, "总赚取"), "100.00");
    assert_eq!(kv(&v, "净额"), "+87.50");
    assert_eq!(kv(&v, "记录数"), "2");
    let (headers, rows) = table(&v);
    assert_eq!(headers, vec!["分类", "投入", "赚取", "净额", "笔数"]);
    assert_eq!(
        rows.iter()
            .find(|r| r[0] == "食品饮料")
            .expect("该有食品饮料这一行"),
        &vec!["食品饮料", "12.50", "0.00", "-12.50", "1"]
    );
    assert!(labels(&v)
        .iter()
        .any(|t| t == "点一行看这个分类的细分（同一个日期范围）"));
}

#[test]
fn clicking_a_category_drills_into_its_subcategories_and_back() {
    let (_lock, _tmp) = setup("acc_profit_drill");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    p.set_field("pl_cat", "食品饮料");
    let v = p.view();
    assert_eq!(v.title, "盈亏表（食品饮料）");
    match &v.widgets[0] {
        Widget::Heading(t) => assert_eq!(t, "细分盈亏：食品饮料"),
        _ => panic!("第一格应是标题"),
    }
    let (headers, rows) = table(&v);
    assert_eq!(headers, vec!["子分类", "投入", "赚取", "净额", "笔数"]);
    assert_eq!(rows[0][0], "午餐");
    assert!(!labels(&v)
        .iter()
        .any(|t| t == "点一行看这个分类的细分（同一个日期范围）"));
    p.action("pl_back");
    assert!(p.pl_scope.is_empty());
    assert_eq!(p.view().title, "盈亏表");
}

#[test]
fn profit_ranges_fill_both_ends() {
    let (_lock, _tmp) = setup("acc_profit_ranges");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    p.action("pl_range");
    let (from, to) = super::month_bounds(&this);
    assert_eq!(
        (p.pl_from.as_str(), p.pl_to.as_str()),
        (from.as_str(), to.as_str())
    );
    p.action("pl_range_30d");
    assert_eq!(p.pl_from, super::date_add(&super::today(), -29));
    assert_eq!(p.pl_to, super::today());
    p.action("pl_range_all");
    assert!(p.pl_from.is_empty() && p.pl_to.is_empty());
    assert!(labels(&p.view()).iter().any(|t| t == "范围：全部时间"));
}

#[test]
fn an_unreadable_profit_table_gives_no_total_and_no_empty_claim() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_profit_broken");
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    let v = p.view();
    assert!(
        labels(&v).iter().any(|t| t.starts_with("这份数没读全：")),
        "{:?}",
        labels(&v)
    );
    assert!(labels(&v)
        .iter()
        .any(|t| t == "这一次不给合计、也不说「没有记录」：表先不摆，等下一次刷新"));
    assert!(!v.widgets.iter().any(|w| matches!(w, Widget::KeyValue(..))));
    assert!(!v.widgets.iter().any(|w| matches!(w, Widget::Table { .. })));
}

#[test]
fn an_empty_profit_range_says_so_after_the_zero_totals() {
    let (_lock, _tmp) = setup("acc_profit_empty");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    p.action("pl_range");
    let v = p.view();
    assert_eq!(kv(&v, "总投入"), "0.00");
    assert!(labels(&v)
        .iter()
        .any(|t| t == "这个范围里没有记录（换个更大的范围试试）"));
}

/// 0.10 + 0.20 在 f64 里是 0.30000000000000004：与收入 0.30 相减得极小负数，
/// 旧 fmt_net 会印出「-0.00」，与同屏的「总投入 0.30 / 总赚取 0.30」自相矛盾。
#[test]
fn profit_total_that_nets_to_zero_is_not_negative_zero() {
    let (_lock, _tmp) = setup("acc_profit_net_zero");
    add_in("A", "支出", 0.10, "食品饮料", "午餐");
    add_in("B", "支出", 0.20, "交通出行", "打车");
    add_in("C", "收入", 0.30, "工资收入", "月薪");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    p.action("pl_range_all");
    let v = p.view();
    assert_eq!(kv(&v, "总投入"), "0.30");
    assert_eq!(kv(&v, "总赚取"), "0.30");
    assert_eq!(kv(&v, "净额"), "0.00", "数学上相抵的净额不能是 -0.00");
}

/// 旧库里已经存着的分以下金额：明细的两位小数展示必须与 SQL 汇总按分舍入同一边。
/// 0.015 / 2.675 / 0.125 以前会分别显示成 0.01 / 2.67 / 0.12，但合计按分算成
/// 0.02 / 2.68 / 0.13，同一笔账在两个地方差 1 分。
#[test]
fn money_display_rounds_to_cents_like_the_sql_totals() {
    assert_eq!(super::fmt2(0.015), "0.02");
    assert_eq!(super::fmt2(2.675), "2.68");
    assert_eq!(super::fmt2(0.125), "0.13");
    assert_eq!(super::fmt2(-0.004), "0.00", "分以下噪声不能印成 -0.00");
    assert_eq!(super::fmt_net(0.015), "+0.02");
    assert_eq!(super::fmt_net(-0.015), "-0.02");
}

#[test]
fn profit_date_filters_say_when_they_did_not_apply() {
    let (_lock, _tmp) = setup("acc_profit_bad_date");
    let mut p = AccountingPanel::new();
    p.action("cat_profit");
    p.set_field("pl_from", "昨天");
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t.starts_with("日期「从」没生效：")),
        "{:?}",
        labels(&v)
    );
    // 认不出的那一端按「不限」显示：两端都空就是「全部时间」（与 Lua 的 `pl_range_text` 同一口径）。
    assert!(
        labels(&v).iter().any(|t| t == "范围：全部时间"),
        "{}",
        labels(&v).join(" / ")
    );
}

// ===== 统计子页 =====

#[test]
fn the_stats_page_skeleton_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_stats_skeleton");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    let v = p.view();
    assert_eq!(v.title, format!("统计（{this}）"));
    match &v.widgets[0] {
        Widget::Heading(t) => assert_eq!(t, &format!("统计月份 {this}（本月）")),
        _ => panic!("第一格应是月份标题"),
    }
    assert_eq!(
        row_texts(&v, 1),
        vec![
            "‹ 上一月".to_string(),
            "下一月 ›".to_string(),
            "回到本月".to_string(),
            "← 返回记账".to_string(),
        ]
    );
    assert_eq!(kv(&v, "本月支出"), "12.50");
    assert_eq!(kv(&v, "本月收入"), "0.00");
    assert_eq!(kv(&v, "本月结余"), "-12.50");
    assert_eq!(kv(&v, "记录数"), "1");
    assert_eq!(
        kv(&v, "最大一笔"),
        format!("午饭 12.50（{}）", super::today())
    );

    let chart = v.widgets.iter().find_map(|w| match w {
        Widget::Chart {
            kind,
            labels,
            points,
        } => Some((kind.clone(), labels.clone(), points.clone())),
        _ => None,
    });
    let (kind, labels, points) = chart.expect("该有趋势图");
    assert_eq!(kind, "bar");
    assert_eq!(labels.len(), super::stats::STAT_MONTHS as usize);
    assert_eq!(labels.last().unwrap(), &this[2..]);
    assert_eq!(points.len(), labels.len());

    let (headers, rows) = table(&v);
    assert_eq!(headers, vec!["分类", "支出", "占比"]);
    assert_eq!(rows[0], vec!["食品饮料", "12.50", "100.0%"]);
    assert!(!modal_parts(modal(&v, "result_modal")).3);
}

/// 库根本打不开（落点被目录占住）：整份统计只能印原因，一格数都不许给。
#[test]
fn the_stats_page_flags_a_broken_library() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_stats_broken");
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t.starts_with("这一份统计读不出来：")),
        "{:?}",
        labels(&v)
    );
    assert!(!v.widgets.iter().any(|w| matches!(w, Widget::KeyValue(..))));
}

/// 某几段没读全：每段各说一句，格子里写「读不出来」，不许印 0（注入 gap，直接测拼图）。
#[test]
fn a_partially_readable_stats_page_names_each_section() {
    let (_lock, _tmp) = setup("acc_stats_partial");
    let p = AccountingPanel::new();
    let ov = crate::accounting::Overview {
        ym: p.stat_month.clone(),
        expense: 0.0,
        income: 0.0,
        count: 0,
        days: 1,
        month_days: 31,
        max_expense: None,
        months: Vec::new(),
        cats: Vec::new(),
    };
    let gap = "本月合计没读全：x；最大一笔没读全：y；近 12 个月没读全：z；分类排行没读全：w";
    let v = super::stats::stats_view_of(&p, Some(ov), gap.to_string());
    assert!(
        labels(&v)
            .iter()
            .any(|t| t.starts_with("这份统计没读全：本月合计没读全")),
        "{:?}",
        labels(&v)
    );
    assert_eq!(kv(&v, "本月支出"), "读不出来");
    assert_eq!(kv(&v, "最大一笔"), "读不出来");
    assert!(labels(&v)
        .iter()
        .any(|t| t == "趋势这次没读出来（原因见上面），不是这 12 个月没有支出"));
    assert!(labels(&v)
        .iter()
        .any(|t| t == "分类排行这次没读出来（原因见上面），不是这个月没有分类支出"));
}

/// 本月合计读失败、分类排行读成功：占比不能把未知总额当 0 而全印成 0.0%，
/// 要用完整读出的分类支出之和作分母。
#[test]
fn stats_ranking_keeps_real_shares_when_totals_failed() {
    let (_lock, _tmp) = setup("acc_stats_partial_share");
    let p = AccountingPanel::new();
    let ov = crate::accounting::Overview {
        ym: p.stat_month.clone(),
        expense: 0.0,
        income: 0.0,
        count: 0,
        days: 1,
        month_days: 31,
        max_expense: None,
        months: Vec::new(),
        cats: vec![
            crate::accounting::CatTotal {
                category: "食品饮料".to_string(),
                expense: 30.0,
                income: 0.0,
                count: 2,
            },
            crate::accounting::CatTotal {
                category: "交通出行".to_string(),
                expense: 10.0,
                income: 0.0,
                count: 1,
            },
        ],
    };
    let v = super::stats::stats_view_of(&p, Some(ov), "本月合计没读全：x".to_string());
    assert_eq!(kv(&v, "本月支出"), "读不出来");
    let (_, rows) = table(&v);
    assert_eq!(rows[0], vec!["食品饮料", "30.00", "75.0%"]);
    assert_eq!(rows[1], vec!["交通出行", "10.00", "25.0%"]);
}

#[test]
fn month_switching_moves_the_heading() {
    let (_lock, _tmp) = setup("acc_stats_months");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let prev = super::shift_month(&this, -1);
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.action("stat_prev");
    let v = p.view();
    match &v.widgets[0] {
        Widget::Heading(t) => assert_eq!(t, &format!("统计月份 {prev}（历史月份）")),
        _ => panic!("第一格应是月份标题"),
    }
    p.action("stat_today");
    let v = p.view();
    match &v.widgets[0] {
        Widget::Heading(t) => assert_eq!(t, &format!("统计月份 {this}（本月）")),
        _ => panic!("第一格应是月份标题"),
    }
}

#[test]
fn monthly_detail_reports_the_month_and_its_ring() {
    let (_lock, _tmp) = setup("acc_stats_monthly");
    add_in("午饭", "支出", 12.5, "食品饮料", "午餐");
    let this = chrono::Local::now().format("%Y-%m").to_string();
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.action("monthly_detail");
    assert_eq!(p.result_title, format!("月度汇总 {this}"));
    let text = p.result_text.clone();
    for line in [
        format!("【{this} 月度汇总】"),
        "  总支出：12.50".to_string(),
        "  总收入：0.00".to_string(),
        "  净额：-12.50".to_string(),
        "  记录数：1".to_string(),
        "  较上月：上月没有支出记录，环比不适用".to_string(),
        "分类明细（净额，收入为正/支出为负）：".to_string(),
        "  食品饮料: -12.50".to_string(),
    ] {
        assert!(text.contains(&line), "缺这一行：{line}\n---\n{text}");
    }
    let v = p.view();
    let (_, _, content, open) = modal_parts(modal(&v, "result_modal"));
    assert!(open);
    assert_eq!(content, text);
}

#[test]
fn monthly_detail_without_records_says_instead_of_zero() {
    let (_lock, _tmp) = setup("acc_stats_monthly_empty");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.action("monthly_detail");
    assert!(p.result_text.contains("  较上月：本月还没有支出"));
    assert!(p.result_text.contains("（本月暂无分类明细）"));
}

/// 1970-01 的上月会被 shift_month 夹回 1970-01；不能再拿本月当上月算环比，
/// 把「基本持平（上月 100.00）」这种自比自的假结论印出来。
#[test]
fn monthly_detail_at_1970_01_does_not_compare_with_itself() {
    let (_lock, _tmp) = setup("acc_stats_monthly_1970");
    accounting::add_expense_outcome(
        "支出",
        "旧账",
        None,
        "1970-01-05",
        100.0,
        Some("食品饮料"),
        Some("午餐"),
        None,
    )
    .expect("插一条 1970-01 的账");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.stat_month = "1970-01".to_string();
    p.action("monthly_detail");
    let text = p.result_text.clone();
    assert!(
        text.contains("  总支出：100.00"),
        "1970-01 的账应照常计入本月: {text}"
    );
    assert!(
        text.contains("  较上月：上月早于 1970-01，不在可计算范围，环比不适用"),
        "上月不可表示时应明说环比不适用: {text}"
    );
    assert!(
        !text.contains("基本持平") && !text.contains("较上月：支出 "),
        "不能拿本月当上月算环比: {text}"
    );
}

#[test]
fn clicking_a_ranking_row_filters_the_list() {
    let (_lock, _tmp) = setup("acc_stats_rank_click");
    let mut p = AccountingPanel::new();
    p.action("open_stats");
    p.set_field("ov_cat", "食品饮料");
    assert!(!p.stats_open);
    assert_eq!(p.f_cat, "食品饮料");
    assert_eq!(p.f_sub, "全部");
    assert_eq!(p.page, 1);
    assert_eq!(
        p.list_msg,
        "已按分类「食品饮料」筛选（在统计子页点的那一行）"
    );
    assert_eq!(p.view().title, "记账本");
}

#[test]
fn the_stats_page_compares_total_and_category_budgets() {
    let (_lock, _tmp) = setup("acc_stats_budget");
    let mut prefs = Prefs::default();
    prefs.budget.total = 100.0;
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写偏好");
    add_in("午饭", "支出", 30.0, "食品饮料", "午餐");

    let mut p = AccountingPanel::new();
    p.action("open_stats");
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t == "预算 100.00：已用 30.00（30.0%），还剩 70.00"),
        "{:?}",
        labels(&v)
    );
    let budget_table = all_tables(&v)
        .into_iter()
        .find(|(h, _)| h == &vec!["分类", "预算", "已用", "剩余"])
        .expect("该有分类预算表");
    assert_eq!(
        budget_table.1[0],
        vec!["食品饮料", "300.00", "30.00", "270.00"]
    );
}

/// 打开这一页就要把库建起来：以前是宿主那层 Lua API 负责惰性建库，原生页得自己补。
#[test]
fn opening_the_page_creates_the_accounting_schema() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_panel_fresh_db");
    let mut p = AccountingPanel::new();
    let v = p.view();
    assert!(accounting::db_path().is_file(), "打开页面就该建出库文件");
    let (all, why) = accounting::get_all_categories();
    assert!(why.is_empty(), "建库后分类要读得出来：{why}");
    assert!(!all.is_empty(), "预置分类该在");
    assert!(!labels(&v)
        .iter()
        .any(|t| t.starts_with("分类清单这次没读全")));
    assert!(labels(&v).iter().any(|t| t == "本筛选没有记录"));
}

// ===== 快速记账：一行写法 =====

/// 语法：`[+]<金额> <名称...> [分类[/子分类]] [@日期]`，从右往左摘。
#[test]
fn parse_quick_reads_amount_name_category_and_date() {
    let (_lock, _tmp) = setup("acc_quick_parse");
    let rec = parse_quick("25 午饭 食品饮料/午餐 @2026-12-05").expect("该解析出来");
    assert_eq!(rec.rtype, "支出");
    assert_eq!(rec.amount, 25.0);
    assert_eq!(rec.item, "午饭");
    assert_eq!(rec.category, "食品饮料");
    assert_eq!(rec.subcategory, "午餐");
    assert_eq!(rec.date, "2026-12-05");

    let rec = parse_quick("+100 工资 工资收入").expect("加号 = 收入，分类名单独出现也认");
    assert_eq!(rec.rtype, "收入");
    assert_eq!(rec.amount, 100.0);
    assert_eq!(rec.item, "工资");
    assert_eq!(rec.category, "工资收入");
    assert!(rec.subcategory.is_empty());
    assert_eq!(rec.date, super::today());

    let rec = parse_quick("8.5 打车").expect("不带分类也能记");
    assert_eq!(rec.item, "打车");
    assert!(rec.category.is_empty());
}

/// 每一条拒绝都要说清是哪一步：金额、名称、分类、子分类、日期各一句。
#[test]
fn parse_quick_names_the_step_that_failed() {
    let (_lock, _tmp) = setup("acc_quick_errors");
    assert_eq!(
        parse_quick("  ").unwrap_err(),
        "先写金额和名称（例如 25 午饭 食品饮料/午餐）"
    );
    assert_eq!(
        parse_quick("abc 午饭").unwrap_err(),
        "第一个词得是金额（例如 25 或 12.50，加号开头表示收入）"
    );
    assert_eq!(
        parse_quick("25").unwrap_err(),
        "金额后面要有名称（例如 25 午饭）"
    );
    assert_eq!(
        parse_quick("25 午饭 不存在的分类/子").unwrap_err(),
        "分类「不存在的分类」不在分类清单里（要新建请去「分类管理」）"
    );
    assert!(parse_quick("25 午饭 食品饮料/没有这个子")
        .unwrap_err()
        .starts_with("分类「食品饮料」下没有子分类「没有这个子」（现有："));
    assert_eq!(
        parse_quick("25 午饭 食品饮料/").unwrap_err(),
        "分类写成「分类/子分类」两截（例如 食品饮料/午餐）"
    );
    assert_eq!(
        parse_quick("25 @2026-12-01 @2026-12-02 午饭").unwrap_err(),
        "日期只能写一次"
    );
    assert_eq!(
        parse_quick("25 午饭 @昨天").unwrap_err(),
        "日期「昨天」认不出来（写成 @2026-12-05 或省略）"
    );
}

/// 快速记账那一行：记上了要说清记到哪儿；没写分类要指着「未分类」那个筛法。
#[test]
fn quick_entry_records_and_says_where_it_landed() {
    let (_lock, _tmp) = setup("acc_quick_save");
    let mut p = AccountingPanel::new();
    p.set_field("q_input", "25 午饭 食品饮料/午餐");
    p.action("q_save");
    assert_eq!(
        p.list_msg,
        format!(
            "已记一笔 #1：{} 午饭 25.00（食品饮料/午餐）",
            super::today()
        )
    );
    assert!(p.q_input.is_empty());
    assert_eq!(p.page, 1);
    assert_eq!(crate::accounting::prefs::load().last_cat, "食品饮料");

    p.set_field("q_input", "8 打车");
    p.action("q_save");
    assert!(
        p.list_msg.ends_with("（没写分类，可用「未分类」筛出来补）"),
        "{}",
        p.list_msg
    );

    p.set_field("q_input", "x 打车");
    p.action("q_save");
    assert_eq!(
        p.list_msg,
        "没记上：第一个词得是金额（例如 25 或 12.50，加号开头表示收入）"
    );
}

/// 快速记账也要更新「上次类型」并同步草稿：收入那笔之后重开面板，新增表单不能还是
/// 「支出 + 工资收入」这种把收入科目记成支出的错配预填。
#[test]
fn quick_entry_remembers_its_type_for_the_next_form() {
    let (_lock, _tmp) = setup("acc_quick_save_type");
    let mut p = AccountingPanel::new();
    p.view();
    assert_eq!(p.draft.rtype, "支出");
    p.set_field("q_input", "+100 工资 工资收入");
    p.action("q_save");
    assert!(p.list_msg.starts_with("已记一笔 #"), "{}", p.list_msg);
    assert_eq!(p.prefs.last_type, "收入");
    assert_eq!(p.prefs.last_cat, "工资收入");
    assert_eq!(p.draft.rtype, "收入", "当前草稿要立即跟上这次记的类型");
    assert_eq!(p.draft.category, "工资收入");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.last_type, "收入");
    assert_eq!(saved.last_cat, "工资收入");

    p.action(PANEL_CLOSED);
    p.view();
    assert_eq!(p.draft.rtype, "收入", "重开面板不能退回旧的支出预填");
    assert_eq!(p.draft.category, "工资收入");

    // 没写分类的收入也要更新类型（分类沿用上一次的规则不变）。
    p.set_field("q_input", "+50 红包");
    p.action("q_save");
    assert_eq!(p.prefs.last_type, "收入");
    p.set_field("q_input", "20 午饭");
    p.action("q_save");
    assert_eq!(p.prefs.last_type, "支出");
    assert_eq!(
        crate::accounting::prefs::load().last_type,
        "支出",
        "从收入切回支出也要落盘"
    );
    assert_eq!(
        p.prefs.last_cat, "",
        "切到支出又没写分类，不能继续带着旧收入分类（工资收入）预填"
    );
    assert_eq!(p.prefs.last_sub, "");
    assert_eq!(p.draft.category, "", "当前草稿也必须清掉不再适用的旧分类");
    assert_eq!(p.draft.subcategory, "");
    assert_eq!(
        crate::accounting::prefs::load().last_cat,
        "",
        "清掉错配分类也要落盘，重开后不能复活"
    );
    p.action(PANEL_CLOSED);
    p.view();
    assert_eq!(p.draft.rtype, "支出");
    assert_eq!(
        p.draft.category, "",
        "关面板重开，新增表单不能再预填 支出 + 工资收入"
    );
}

// ===== 模板子页 =====

#[test]
fn the_templates_page_skeleton_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_tpl_skeleton");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    let v = p.view();
    assert_eq!(v.title, "模板");
    assert_eq!(
        row_texts(&v, 1),
        vec![
            "← 返回记账".to_string(),
            "＋ 存模板".to_string(),
            "记一笔".to_string(),
            "删除".to_string(),
        ]
    );
    assert!(labels(&v)
        .iter()
        .any(|t| t
            == "还没有模板：点「＋ 存模板」，例如 模板名「午饭」、内容「25 午饭 食品饮料/午餐」"));
    let (title, submit, _, open) = modal_parts(modal(&v, "tpl_add_modal"));
    assert_eq!(
        (title.as_str(), submit.as_str(), open),
        ("存为模板", "tpl_add", false)
    );
    assert_eq!(
        modal_field_labels(modal(&v, "tpl_add_modal")),
        vec!["模板名", "内容（同快速记账）"]
    );
}

/// 一键用模板记账也是最近一笔：必须像快速记账/表单保存那样更新“上次类型/分类”和
/// 当前草稿，并落盘。旧实现只写库并关模板页，下一笔新增还会预填更早的手工账组合。
#[test]
fn using_a_template_remembers_its_type_and_category_for_the_next_form() {
    let (_lock, _tmp) = setup("acc_tpl_use_remembers_last");
    let mut p = AccountingPanel::new();
    p.view();
    // 先手工快速记一笔支出，把“上次”设成 支出 + 食品饮料/午餐。
    p.set_field("q_input", "25 午饭 食品饮料/午餐");
    p.action("q_save");
    assert_eq!(p.prefs.last_type, "支出");
    assert_eq!(p.prefs.last_cat, "食品饮料");

    // 模板记的是收入：使用后，“上次”和草稿都要切到收入 + 工资收入。
    p.action("open_tpl");
    p.set_field("tpl_name", "工资");
    p.set_field("tpl_syntax", "+100 工资 工资收入");
    p.action("tpl_add");
    p.set_field("tpl_row", "1");
    p.action("tpl_use");
    assert!(
        p.list_msg.starts_with("已按模板「工资」记一笔 #2："),
        "{}",
        p.list_msg
    );
    assert_eq!(p.prefs.last_type, "收入");
    assert_eq!(p.prefs.last_cat, "工资收入");
    assert_eq!(p.prefs.last_sub, "");
    assert_eq!(p.draft.rtype, "收入", "当前草稿要立即跟上模板记的类型");
    assert_eq!(p.draft.category, "工资收入");
    assert_eq!(p.draft.subcategory, "");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.last_type, "收入");
    assert_eq!(saved.last_cat, "工资收入");
    assert_eq!(saved.last_sub, "");

    p.action(PANEL_CLOSED);
    p.view();
    assert_eq!(p.draft.rtype, "收入", "重开面板不能退回旧的支出预填");
    assert_eq!(p.draft.category, "工资收入");

    // 反例：上次是收入，这次用“支出且没写分类”的模板 → 旧收入分类必须清掉。
    p.action("open_tpl");
    p.set_field("tpl_name", "小零食");
    p.set_field("tpl_syntax", "5 小零食");
    p.action("tpl_add");
    p.set_field("tpl_row", "2");
    p.action("tpl_use");
    assert_eq!(p.prefs.last_type, "支出");
    assert_eq!(p.prefs.last_cat, "", "切到支出又没写分类，不能留着收入分类");
    assert_eq!(p.prefs.last_sub, "");
    assert_eq!(p.draft.rtype, "支出");
    assert_eq!(p.draft.category, "");
    assert_eq!(p.draft.subcategory, "");
    let saved = crate::accounting::prefs::load();
    assert_eq!(saved.last_type, "支出");
    assert_eq!(saved.last_cat, "", "清掉的旧分类也必须落盘");
    assert_eq!(saved.last_sub, "");
}

#[test]
fn saving_a_template_validates_then_persists() {
    let (_lock, _tmp) = setup("acc_tpl_add");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");
    assert_eq!(p.tpl_msg, "已存模板「午饭」：午饭 25.00");
    assert!(p.tpl_name.is_empty() && p.tpl_syntax.is_empty());
    assert_eq!(crate::accounting::prefs::load().templates.len(), 1);

    // 重名
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭");
    p.action("tpl_add");
    assert_eq!(
        p.tpl_msg,
        "没存模板：已经有叫「午饭」的模板了（先删掉旧的）"
    );
    assert_eq!(p.prefs.templates.len(), 1);

    // 名字空
    p.set_field("tpl_name", "  ");
    p.action("tpl_add");
    assert_eq!(p.tpl_msg, "没存模板：先写个模板名（例如 午饭）");

    // 内容写错
    p.set_field("tpl_name", "坏模板");
    p.set_field("tpl_syntax", "");
    p.action("tpl_add");
    assert_eq!(
        p.tpl_msg,
        "没存模板：先写金额和名称（例如 25 午饭 食品饮料/午餐）"
    );
}

#[test]
fn using_a_template_records_a_row_and_closes_the_page() {
    let (_lock, _tmp) = setup("acc_tpl_use");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭 食品饮料/午餐");
    p.action("tpl_add");

    p.action("tpl_use");
    assert_eq!(p.tpl_msg, "先在模板列表里点一行，再按「记一笔」");

    p.set_field("tpl_row", "1");
    p.action("tpl_use");
    assert_eq!(
        p.list_msg,
        format!("已按模板「午饭」记一笔 #1：{} 午饭 25.00", super::today())
    );
    assert!(!p.tpl_open, "记完回主列表");
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].item_name, "午饭");
    assert_eq!(rows[0].amount, 25.0);
    assert_eq!(rows[0].category.as_deref(), Some("食品饮料"));
    assert_eq!(rows[0].subcategory.as_deref(), Some("午餐"));
}

#[test]
fn deleting_a_template_needs_a_selection_and_persists() {
    let (_lock, _tmp) = setup("acc_tpl_del");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭");
    p.action("tpl_add");

    p.action("tpl_del_sel");
    assert_eq!(p.tpl_msg, "先在模板列表里点一行，再按「删除」");
    assert_eq!(p.prefs.templates.len(), 1);

    p.set_field("tpl_row", "1");
    p.action("tpl_del_sel");
    assert_eq!(p.tpl_msg, "已删除模板「午饭」");
    assert!(crate::accounting::prefs::load().templates.is_empty());
}

/// 偏好写盘失败时，模板的新增/删除必须回滚内存：不能页面显示一条并不存在的模板
/// （再次保存同名还会被查重挡住），也不能界面里删掉了、磁盘上还在。
#[test]
fn a_failed_template_save_rolls_back_the_in_memory_change() {
    let (_lock, _tmp) = setup("acc_tpl_failed_save");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.set_field("tpl_name", "午饭");
    p.set_field("tpl_syntax", "25 午饭");
    p.action("tpl_add");
    assert!(
        p.tpl_msg.starts_with("模板没存下来："),
        "失败要说出来: {}",
        p.tpl_msg
    );
    assert!(
        p.prefs.templates.is_empty(),
        "写盘失败后内存里不能留下一条未落盘的模板"
    );
    assert_eq!(p.tpl_name, "午饭", "输入保留，修好偏好后可直接重试");
    assert_eq!(p.tpl_syntax, "25 午饭");
    // 没有假模板挡路：再存同名不该被查重拒绝（这里仍被写屏障拒绝，但提示应是「没存下来」）。
    p.action("tpl_add");
    assert!(
        p.tpl_msg.starts_with("模板没存下来："),
        "不能被查重挡住: {}",
        p.tpl_msg
    );

    // 先正常存一条，再让删除失败：磁盘上那条还在，内存里也要放回原位。
    p.prefs.write_blocked = None;
    p.action("tpl_add");
    assert_eq!(p.prefs.templates.len(), 1);
    p.set_field("tpl_row", "1");
    p.prefs.write_blocked = Some("测试：偏好只读".to_string());
    p.action("tpl_del_sel");
    assert!(
        p.tpl_msg.starts_with("模板没存下来："),
        "失败要说出来: {}",
        p.tpl_msg
    );
    assert_eq!(p.prefs.templates.len(), 1, "写盘失败不能把内存里的模板删掉");
    assert_eq!(p.prefs.templates[0].name, "午饭");
    assert_eq!(p.tpl_sel, "1", "选择保留，修好后可重试删除");
}

// ===== 预算子页 =====

#[test]
fn the_budget_page_skeleton_matches_the_lua_baseline() {
    let (_lock, _tmp) = setup("acc_budget_skeleton");
    let mut p = AccountingPanel::new();
    p.action("open_budget");
    let v = p.view();
    assert_eq!(v.title, "预算");
    assert_eq!(row_texts(&v, 1), vec!["← 返回记账".to_string()]);
    assert!(labels(&v)
        .iter()
        .any(|t| t.starts_with("总预算可以留空（= 不设）")));
    assert!(labels(&v)
        .iter()
        .any(|t| t == "点上面一行分类，才会出现填金额的那一栏"));
    let (headers, rows) = table(&v);
    assert_eq!(headers, vec!["分类", "预算", "本月已用", "剩余"]);
    assert!(!rows.is_empty(), "默认分类要摆出来");
    assert!(rows.iter().all(|r| r[1] == "（未设）"));
    assert!(table_ids(&v).contains(&"食品饮料".to_string()));
}

#[test]
fn saving_the_total_budget_validates_and_persists() {
    let (_lock, _tmp) = setup("acc_budget_total");
    let mut p = AccountingPanel::new();
    p.action("open_budget");
    p.set_field("bud_total", "3000");
    p.action("bud_save_total");
    assert_eq!(p.bud_msg, "总预算已存：3000.00（每月同一份，只算支出）");
    assert_eq!(crate::accounting::prefs::load().budget.total, 3000.0);

    p.set_field("bud_total", "-5");
    p.action("bud_save_total");
    assert_eq!(
        p.bud_msg,
        "没存：总预算要写一个不小于 0 的数字（留空 = 不设总预算）"
    );
    assert_eq!(p.prefs.budget.total, 3000.0, "被拒的那次不改值");

    p.set_field("bud_total", "");
    p.action("bud_save_total");
    assert_eq!(p.bud_msg, "总预算已清空（分类预算不受影响）");
    assert_eq!(crate::accounting::prefs::load().budget.total, 0.0);
}

#[test]
fn setting_a_category_budget_needs_a_row_and_a_positive_number() {
    let (_lock, _tmp) = setup("acc_budget_cat");
    let mut p = AccountingPanel::new();
    p.action("open_budget");
    p.action("bud_set");
    assert_eq!(p.bud_msg, "先在分类预算表里点一行，再填金额");

    p.set_field("bud_sel", "食品饮料");
    assert!(p.bud_amount.is_empty(), "没设过就留空");
    p.set_field("bud_amount", "0");
    p.action("bud_set");
    assert_eq!(p.bud_msg, "没存：分类预算要写一个大于 0 的数字");

    p.set_field("bud_amount", "300");
    p.action("bud_set");
    assert_eq!(p.bud_msg, "分类 [食品饮料] 的预算已存：300.00");
    assert_eq!(
        crate::accounting::prefs::load().budget.cats.get("食品饮料"),
        Some(&300.0)
    );

    // 选回那一行：已设的金额要回填进输入框
    p.set_field("bud_sel", "食品饮料");
    assert_eq!(p.bud_amount, "300.00");

    p.action("bud_clear");
    assert_eq!(p.bud_msg, "分类 [食品饮料] 的预算已清掉");
    assert!(p.prefs.budget.cats.is_empty());
    p.action("bud_clear");
    assert_eq!(p.bud_msg, "分类 [食品饮料] 本来就没有预算");
}

/// R-02 的页面出口：偏好读不动时，「存预算」必须说出来，而且一个字节都不许写回去。
///
/// 写屏障本身在 `accounting::prefs` 那一侧有专项用例；这条钉的是页面不会把 Err 吞掉、
/// 也不会在屏障拦下之后还报「已存」。坏文件在这里是「用户上一次编辑把它弄坏了」的形状。
#[test]
fn a_corrupt_prefs_file_blocks_saving_the_budget_from_the_page() {
    let (_lock, _tmp) = setup("acc_prefs_barrier_page");
    let path = crate::accounting::prefs::path();
    std::fs::write(&path, "{oops").unwrap();

    let mut p = AccountingPanel::new();
    // 第一帧读偏好（Lua 的 ensure_defaults）：坏文件在这一步被记成写阻塞。
    p.view();
    p.action("open_budget");
    p.set_field("bud_total", "3000");
    p.action("bud_save_total");
    assert!(
        p.bud_msg.starts_with("预算没存下来："),
        "存不进去要说出来，而不是报「已存」：{}",
        p.bud_msg
    );
    assert!(
        p.bud_msg.contains("没有写盘"),
        "原因要指到「没有写盘」，别只剩一句存不进去：{}",
        p.bud_msg
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{oops",
        "坏文件不许被这一笔预算覆盖掉"
    );
}

/// 写盘失败时，页面内存里的预算必须回到保存前：总预算、已有分类、新分类、清空分类
/// 四条路径都不能出现「界面显示改了、磁盘却没改」的假状态。
#[test]
fn a_failed_budget_save_rolls_back_the_in_memory_budget() {
    let (_lock, _tmp) = setup("acc_budget_failed_save");
    let mut p = AccountingPanel::new();
    p.action("open_budget");
    p.set_field("bud_total", "3000");
    p.action("bud_save_total");
    p.set_field("bud_sel", "食品饮料");
    p.set_field("bud_amount", "300");
    p.action("bud_set");
    assert_eq!(p.prefs.budget.total, 3000.0);
    assert_eq!(p.prefs.budget.cats.get("食品饮料"), Some(&300.0));

    p.prefs.write_blocked = Some("测试：偏好只读".to_string());

    // 改总预算失败：回到 3000
    p.set_field("bud_total", "5000");
    p.action("bud_save_total");
    assert!(p.bud_msg.starts_with("预算没存下来："), "{}", p.bud_msg);
    assert_eq!(
        p.prefs.budget.total, 3000.0,
        "写盘失败后内存里的总预算要回滚"
    );

    // 改已有分类预算失败：回到 300
    p.set_field("bud_sel", "食品饮料");
    p.set_field("bud_amount", "500");
    p.action("bud_set");
    assert!(p.bud_msg.starts_with("预算没存下来："), "{}", p.bud_msg);
    assert_eq!(
        p.prefs.budget.cats.get("食品饮料"),
        Some(&300.0),
        "写盘失败后分类预算要回滚"
    );

    // 新分类预算失败：不能留下一条未落盘的分类
    p.set_field("bud_sel", "交通出行");
    p.set_field("bud_amount", "100");
    p.action("bud_set");
    assert!(p.bud_msg.starts_with("预算没存下来："), "{}", p.bud_msg);
    assert!(
        !p.prefs.budget.cats.contains_key("交通出行"),
        "写盘失败后不能留下新分类预算"
    );

    // 清已有分类预算失败：原来的 300 还在
    p.set_field("bud_sel", "食品饮料");
    p.action("bud_clear");
    assert!(p.bud_msg.starts_with("预算没存下来："), "{}", p.bud_msg);
    assert_eq!(
        p.prefs.budget.cats.get("食品饮料"),
        Some(&300.0),
        "写盘失败后清掉的分类预算要放回"
    );

    // 去掉屏障后可以正常保存，说明内存没有被失败尝试污染
    p.prefs.write_blocked = None;
    p.set_field("bud_total", "5000");
    p.action("bud_save_total");
    assert_eq!(p.prefs.budget.total, 5000.0);
    assert!(p.bud_msg.starts_with("总预算已存："), "{}", p.bud_msg);
}

/// 库读不动时「本月已用」这一列必须写「读不出来」，不许当成 0。
#[test]
fn the_budget_page_marks_an_unreadable_usage_column() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_budget_broken");
    std::fs::create_dir_all(accounting::db_path()).expect("把库的落点占成目录");
    let mut prefs = Prefs::default();
    prefs.budget.total = 100.0;
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写偏好");

    let mut p = AccountingPanel::new();
    p.action("open_budget");
    let v = p.view();
    assert!(
        labels(&v)
            .iter()
            .any(|t| t.starts_with("本月已用这一列这次没读全：")),
        "{:?}",
        labels(&v)
    );
    let (_, rows) = table(&v);
    let row = rows
        .iter()
        .find(|r| r[0] == "食品饮料")
        .expect("这一行要在");
    assert_eq!(row[1], "300.00");
    assert_eq!(row[2], "读不出来");
    assert_eq!(row[3], "读不出来");
}

/// 预算页只依赖概览里的「分类排行」这一段。别的段（最大一笔）读不出来，
/// 不能把分类已用/剩余整列抹成「读不出来」。
#[test]
fn an_unrelated_overview_gap_does_not_hide_valid_budget_usage() {
    let (_lock, _tmp) = setup("acc_budget_unrelated_gap");
    add_in("午饭", "支出", 30.0, "食品饮料", "");
    {
        let conn = rusqlite::Connection::open(accounting::db_path()).expect("连上隔离记账库");
        // item_name 存成 BLOB：本月合计与分类排行只读金额/日期/分类，照常读全；
        // 只有「最大一笔」要按 TEXT 读 item_name，会在这一行失败。
        conn.execute(
            "INSERT INTO expenses(type, item_name, purchase_date, amount, category, record_time) \
             VALUES('支出', X'00', ?1, 999.0, '食品饮料', '2026-01-01 00:00:00')",
            [super::today()],
        )
        .expect("插入 item_name 为 BLOB 的账");
    }
    let mut prefs = Prefs::default();
    prefs.budget.total = 100.0;
    prefs.budget.cats.insert("食品饮料".to_string(), 300.0);
    prefs.save().expect("写偏好");

    let mut p = AccountingPanel::new();
    p.action("open_budget");
    let v = p.view();
    let ls = labels(&v);
    assert!(
        !ls.iter()
            .any(|t| t.starts_with("本月已用这一列这次没读全：")),
        "只有最大一笔读不出来时，已用列不该说读全失败: {ls:?}"
    );
    let (_, rows) = table(&v);
    let row = rows
        .iter()
        .find(|r| r[0] == "食品饮料")
        .expect("这一行要在");
    assert_eq!(row[1], "300.00");
    assert_eq!(row[2], "1029.00", "分类排行读全了，已用要照常给数");
    assert_eq!(row[3], "超 729.00", "剩余要按同一份已用算出来");

    // 反向腿：分类排行真的读不出来时，仍必须写「读不出来」而不是给数。
    {
        let conn = rusqlite::Connection::open(accounting::db_path()).expect("连上隔离记账库");
        conn.execute(
            "INSERT INTO expenses(type, item_name, purchase_date, amount, category, record_time) \
             VALUES('支出', '坏分类行', ?1, 10.0, X'00', '2026-01-01 00:00:00')",
            [super::today()],
        )
        .expect("插入 category 为 BLOB 的账");
    }
    let v = p.view();
    let ls = labels(&v);
    assert!(
        ls.iter()
            .any(|t| t.starts_with("本月已用这一列这次没读全：")),
        "分类排行读不全时要说出来: {ls:?}"
    );
    let (_, rows) = table(&v);
    let row = rows
        .iter()
        .find(|r| r[0] == "食品饮料")
        .expect("这一行要在");
    assert_eq!(row[2], "读不出来");
    assert_eq!(row[3], "读不出来");
}

/// 子页之间是互斥的：开一个就关另一个。
#[test]
fn opening_one_subpage_closes_the_other() {
    let (_lock, _tmp) = setup("acc_subpage_switch");
    let mut p = AccountingPanel::new();
    p.action("open_tpl");
    assert!(p.tpl_open && !p.budget_open);
    p.action("open_budget");
    assert!(p.budget_open && !p.tpl_open);
    p.action("close_budget");
    assert!(!p.budget_open);
    assert_eq!(p.view().title, "记账本");
}

/// 表单与编辑框只打空格不能保存成无名账；正常名称保存时首尾空白去掉，
/// 被拒时草稿/弹窗保持原样方便改。
#[test]
fn whitespace_only_names_are_refused_and_real_names_are_saved_trimmed() {
    let (_lock, _tmp) = setup("acc_panel_blank_item");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("d_item", " \t ");
    p.set_field("d_amount", "25");
    p.action("add_record");
    assert_eq!(
        p.list_msg,
        "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）"
    );
    assert!(
        accounting::get_all_expenses(10).is_empty(),
        "只打空格不许生成无名账"
    );
    assert_eq!(p.draft.item, " \t ", "被拒时保留用户输入方便改");

    p.set_field("d_item", "  午饭  ");
    p.set_field("d_amount", "25");
    p.action("add_record");
    assert!(p.list_msg.starts_with("已保存 #1："), "{}", p.list_msg);
    let rows = accounting::get_all_expenses(10);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].item_name, "午饭", "存的名字要去掉首尾空白");

    p.action("edit_1");
    p.set_field("d_item", "   ");
    p.action("save_edit");
    assert_eq!(
        p.list_msg,
        "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）"
    );
    assert_eq!(p.editing_id, Some(1), "被拒时编辑弹窗保持打开");
    assert_eq!(
        accounting::get_expense_by_id(1).unwrap().item_name,
        "午饭",
        "编辑成空白名的更新不许落库"
    );
}

/// 表单填 1e17 这类超大金额：宿主拒绝，面板显示原因、不生成记录，草稿保留给用户改。
#[test]
fn an_absurd_amount_in_the_form_is_refused_with_the_cap_reason_and_draft_kept() {
    let (_lock, _tmp) = setup("acc_panel_amount_cap");
    let mut p = AccountingPanel::new();
    p.view();
    p.set_field("d_item", "大额");
    p.set_field("d_amount", "100000000000000000");
    p.action("add_record");
    assert!(
        p.list_msg.starts_with("没保存：")
            && p.list_msg.contains("超过单条上限")
            && p.list_msg.ends_with("没有生成记录"),
        "要显示金额上限的原因且说清没生成记录: {}",
        p.list_msg
    );
    assert!(
        accounting::get_all_expenses(10).is_empty(),
        "超大金额不许落库"
    );
    assert_eq!(
        p.draft.amount, "100000000000000000",
        "被拒时保留草稿，用户能直接改小再存"
    );
}
