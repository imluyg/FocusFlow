//! 记账本面板的用例：主列表块（视图骨架、读数、增删改、分页、筛选、关面板）。
//!
//! 读数走真库（`test_app_dir` 隔离 + `accounting::init_db`），与 `accounting::tests` 同一套夹具：
//! 这一页的逻辑本来就是「读库 + 拼字符串」，把读数换成假数据反而测不到「读不全不许给零报告」那一族。

use crate::accounting;
use crate::panels::{Panel, PANEL_CLOSED};
use crate::ui_model::{PluginView, Widget};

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

/// id / 标题 / 自刷节拍 / 迁移期认领 `accounting_plugin`。
#[test]
fn the_panel_declares_its_id_title_and_cadence() {
    let p = AccountingPanel::new();
    assert_eq!(p.id(), "accounting");
    assert_eq!(p.title(), "记账本");
    assert_eq!(p.refresh_ms(), 5000);
    assert_eq!(p.lua_stem(), Some("accounting_plugin"));
}

#[test]
fn the_page_size_matches_the_lua_constant() {
    assert_eq!(PAGE_SIZE, 10);
}
