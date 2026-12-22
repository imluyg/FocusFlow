use super::*;

/// 隔离程序目录，并把串行锁一起交回去（用例期间必须一直持有）。
fn isolated(tag: &str) -> (crate::paths::TestDirLock, crate::paths::TestAppDir) {
    let lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir(tag);
    (lock, dir)
}

fn legacy_path() -> std::path::PathBuf {
    crate::paths::plugin_state_path(LEGACY_STEM).join("state.json")
}

fn write_legacy(json: &str) {
    let dir = crate::paths::plugin_state_dir(LEGACY_STEM);
    std::fs::write(dir.join("state.json"), json).unwrap();
}

/// 新目录：默认值，且**只读不落盘**（Lua 那一侧 `store.get` 同样不建文件）。
#[test]
fn a_brand_new_dir_reads_defaults_and_writes_nothing() {
    let (_lock, _tmp) = isolated("acc_prefs_empty");
    let prefs = load();
    assert_eq!(prefs, Prefs::default());
    assert!(!path().exists(), "只读偏好不该在盘上造文件");
}

/// 迁移：四组值都搬过来，坏模板计数说出来，旧文件一个字节不动，再读走新文件。
#[test]
fn migration_copies_the_four_groups_and_leaves_the_old_file_alone() {
    let (_lock, _tmp) = isolated("acc_prefs_migrate");
    write_legacy(
        r#"{
          "last_type": "收入",
          "last_cat": "餐饮",
          "last_sub": "午餐",
          "last_store": "美团",
          "templates": [
            { "name": "午饭", "type": "支出", "amount": 25, "item": "午饭", "cat": "餐饮", "sub": "午餐" },
            { "name": "缺金额", "type": "支出", "item": "午饭" }
          ],
          "budget": { "total": 3000, "cats": { "餐饮": 1200 } }
        }"#,
    );
    let before = std::fs::read(legacy_path()).unwrap();

    let prefs = load();
    assert_eq!(prefs.last_type, "收入");
    assert_eq!(prefs.last_cat, "餐饮");
    assert_eq!(prefs.last_sub, "午餐");
    assert_eq!(prefs.last_store, "美团");
    assert_eq!(
        prefs.templates,
        vec![Template {
            name: "午饭".into(),
            rtype: "支出".into(),
            amount: 25.0,
            item: "午饭".into(),
            cat: "餐饮".into(),
            sub: "午餐".into(),
        }]
    );
    assert!(
        prefs.template_gap.contains("有 1 条模板读不懂"),
        "读不懂的模板必须点名计数：{}",
        prefs.template_gap
    );
    assert_eq!(prefs.budget.total, 3000.0);
    assert_eq!(prefs.budget.cats.get("餐饮"), Some(&1200.0));
    assert_eq!(prefs.budget_gap, "");

    assert_eq!(
        std::fs::read(legacy_path()).unwrap(),
        before,
        "旧 state.json 一个字节都不能动"
    );
    assert!(path().exists(), "迁移要落一份新文件");

    let again = load();
    assert_eq!(again.templates.len(), 1);
    assert_eq!(
        again.template_gap, "",
        "迁移完再读走的是新文件，不该重复报坏条目"
    );
    // 坏模板没被写进新文件，所以第二次读不该再报一遍；其余字段要原样回来。
    let mut expected = prefs.clone();
    expected.template_gap.clear();
    assert_eq!(again, expected);
}

/// 新文件坏掉：默认值 + 模板/预算各一句，且**不覆盖**（下一轮还能修）。
#[test]
fn a_broken_prefs_file_is_reported_and_not_overwritten() {
    let (_lock, _tmp) = isolated("acc_prefs_bad");
    std::fs::write(path(), "{oops").unwrap();
    let prefs = load();
    assert!(
        prefs.template_gap.contains("模板这次没读出来"),
        "{}",
        prefs.template_gap
    );
    assert!(
        prefs.budget_gap.contains("预算这次没读出来"),
        "{}",
        prefs.budget_gap
    );
    assert_eq!(
        std::fs::read_to_string(path()).unwrap(),
        "{oops",
        "坏文件不许被静默重写成空偏好"
    );
}

/// 坏文件读完还要能拦住下一次保存：旧 plugin_store 的 Load::Failed 是同一个口径。
///
/// 没有这道闸时的症状：文件坏一次之后，用户记一笔账（save_last）或改个预算，默认值
/// 整份盖回去 —— 模板、预算、上次分类全没了，而屏上只说「已记一笔」，一句提示都没有。
#[test]
fn a_corrupt_prefs_file_is_not_overwritten_by_a_later_save() {
    let (_lock, _tmp) = isolated("acc_prefs_barrier");
    std::fs::write(path(), "{oops").unwrap();
    let mut prefs = load();
    assert!(
        prefs.write_blocked.is_some(),
        "读失败必须留下写屏障，否则后面每一次 save 都会覆盖它"
    );

    prefs.last_cat = "餐饮".to_string();
    prefs.budget.total = 500.0;
    let err = prefs.save().expect_err("读失败之后必须拒绝写盘");
    assert!(
        err.contains("没有写盘"),
        "拒绝的话要说清是「没有写盘」，页面直接拼在「模板没存下来：」后面：{err}"
    );
    assert!(
        err.contains("重启程序"),
        "还要说清怎么恢复（修好或删掉文件后重启）：{err}"
    );
    assert_eq!(
        std::fs::read_to_string(path()).unwrap(),
        "{oops",
        "坏文件一个字节都不许被这次保存动到"
    );
}

/// 旧 state.json 读不动（不是「本来就没有」）：既不迁移、也不生成新文件。
///
/// 生成新文件就等价于「迁移已完成」：旧文件从此再也不会被读，用户那份还在却再也用不上；
/// 而新文件里是默认值，之后任何一次保存都落在一份假的偏好上。
#[test]
fn a_failed_legacy_read_blocks_migration_write() {
    let (_lock, _tmp) = isolated("acc_prefs_legacy_fail");
    // 用同名目录占住这一格：read_to_string 必然失败，且不是 NotFound（那才是「新用户」）。
    std::fs::create_dir_all(legacy_path()).unwrap();
    let prefs = load();
    assert!(prefs.write_blocked.is_some(), "旧文件读不动也要挡写");
    assert!(
        !path().exists(),
        "旧文件读不动时不许生成一份含默认值的新偏好文件"
    );
    assert!(prefs.save().is_err());
    assert!(!path().exists(), "被拒绝的保存更不能把文件造出来");
}

/// 合法 JSON 但根不是对象：旧 store 判成读取失败，新写法不许当成「没存过」。
#[test]
fn a_non_object_prefs_file_is_reported_as_unreadable() {
    let (_lock, _tmp) = isolated("acc_prefs_not_object");
    std::fs::write(path(), "[]").unwrap();
    let prefs = load();
    assert!(
        prefs.template_gap.contains("模板这次没读出来"),
        "{}",
        prefs.template_gap
    );
    assert!(
        prefs.budget_gap.contains("预算这次没读出来"),
        "{}",
        prefs.budget_gap
    );
    assert!(prefs.write_blocked.is_some());
    assert!(prefs.save().is_err());
    assert_eq!(
        std::fs::read_to_string(path()).unwrap(),
        "[]",
        "形状不对的文件同样不许被覆盖"
    );
}

/// 模板/预算两组值的容器类型写错（字符串模板、数组预算）：不是「从没设过」，
/// 要各留一句 gap 并挡住后续保存，不能等记一笔账时把它整份覆盖成默认空表。
#[test]
fn wrong_typed_sections_are_reported_and_not_overwritten() {
    for (tag, json, bad) in [
        (
            "acc_prefs_tpl_string",
            r#"{"last_cat":"餐饮","templates":"不是数组","budget":{"total":500}}"#,
            "templates 字段应为数组，实际是字符串",
        ),
        (
            "acc_prefs_budget_array",
            r#"{"last_cat":"餐饮","templates":[],"budget":[]}"#,
            "budget 字段应为对象，实际是数组",
        ),
    ] {
        let (_lock, _tmp) = isolated(tag);
        std::fs::write(path(), json).unwrap();
        let mut prefs = load();
        assert!(
            prefs.template_gap.contains("模板这次没读出来") && prefs.template_gap.contains(bad),
            "模板一侧要说清读不出来的原因：{}",
            prefs.template_gap
        );
        assert!(
            prefs.budget_gap.contains("预算这次没读出来") && prefs.budget_gap.contains(bad),
            "预算一侧要说清读不出来的原因：{}",
            prefs.budget_gap
        );
        assert!(
            prefs.write_blocked.is_some(),
            "形状不对的文件必须留写屏障，修好/删掉前不能覆盖"
        );
        prefs.last_cat = "新分类".to_string();
        prefs.budget.total = 800.0;
        assert!(prefs.save().is_err(), "形状不对时保存要拒绝");
        assert_eq!(
            std::fs::read_to_string(path()).unwrap(),
            json,
            "被拒绝的保存一个字节都不能动原文件"
        );
    }
}

/// 预算对象内部字段形状写错（total 为对象、cats 为数组）同样不能静默归 0/空表
/// 后被下一次保存覆盖；数字串和负数仍按原口径收。
#[test]
fn budget_nested_shapes_are_reported_and_numeric_strings_still_work() {
    let (_lock, _tmp) = isolated("acc_prefs_budget_shape_ok");
    write_legacy(r#"{ "budget": { "total": "300", "cats": { "餐饮": "12.5" } } }"#);
    let ok = load();
    assert_eq!(ok.budget.total, 300.0, "总预算数字串按数字收");
    assert_eq!(ok.budget.cats.get("餐饮"), Some(&12.5));
    assert_eq!(ok.budget_gap, "");
    assert!(ok.write_blocked.is_none(), "合法数字串不应触发写屏障");

    for (tag, json, bad) in [
        (
            "acc_prefs_budget_total_obj",
            r#"{"budget":{"total":{"x":1}}}"#,
            "budget.total 应为数字，实际是对象",
        ),
        (
            "acc_prefs_budget_cats_arr",
            r#"{"budget":{"cats":["餐饮"]}}"#,
            "budget.cats 应为对象，实际是数组",
        ),
    ] {
        let (_lock2, _tmp2) = isolated(tag);
        std::fs::write(path(), json).unwrap();
        let prefs = load();
        assert!(
            prefs.budget_gap.contains("预算这次没读出来") && prefs.budget_gap.contains(bad),
            "预算内部形状不对要说明原因：{}",
            prefs.budget_gap
        );
        assert!(prefs.write_blocked.is_some());
        assert!(prefs.save().is_err(), "形状不对时保存要拒绝");
        assert_eq!(std::fs::read_to_string(path()).unwrap(), json);
    }
}

/// 模板逐条校验 + 20 条上限：收下的都能一键记账。
#[test]
fn templates_need_name_item_amount_and_type_and_stop_at_twenty() {
    let (_lock, _tmp) = isolated("acc_prefs_tpl_cap");
    let mut items = Vec::new();
    for i in 1..=21 {
        items.push(format!(
            r#"{{ "name": "模板{i}", "type": "支出", "amount": {i}, "item": "午饭" }}"#
        ));
    }
    items.push(r#"{ "name": "", "type": "支出", "amount": 5, "item": "午饭" }"#.to_string());
    write_legacy(&format!(r#"{{ "templates": [{}] }}"#, items.join(",")));

    let prefs = load();
    assert_eq!(prefs.templates.len(), TPL_MAX);
    assert!(
        prefs.template_gap.contains("有 2 条模板读不懂"),
        "超额 1 条 + 缺名称 1 条：{}",
        prefs.template_gap
    );
}

/// 预算：负数归 0、空名字丢、非正数丢、数字串照收（Lua 的 tonumber 口径）。
#[test]
fn budget_clamps_negative_totals_and_drops_bad_categories() {
    let (_lock, _tmp) = isolated("acc_prefs_budget");
    write_legacy(
        r#"{ "budget": { "total": -5, "cats": { "餐饮": 100, "饮料": 0, "": 50, "其他": "8" } } }"#,
    );
    let prefs = load();
    assert_eq!(prefs.budget.total, 0.0, "负的总预算归 0");
    assert_eq!(prefs.budget.cats.len(), 2);
    assert_eq!(prefs.budget.cats.get("餐饮"), Some(&100.0));
    assert_eq!(
        prefs.budget.cats.get("其他"),
        Some(&8.0),
        "数字串按 Lua 的 tonumber 收"
    );
}

/// 上次类型只认两个值：别的写法退回「支出」，不许把未知值写进弹窗。
#[test]
fn last_type_only_accepts_the_two_flow_types() {
    {
        let (_lock, _tmp) = isolated("acc_prefs_type_ok");
        write_legacy(r#"{ "last_type": "收入" }"#);
        assert_eq!(load().last_type, "收入");
    }
    {
        let (_lock, _tmp) = isolated("acc_prefs_type_bad");
        write_legacy(r#"{ "last_type": "transfer" }"#);
        assert_eq!(load().last_type, "支出");
    }
}

/// 存→读一圈：模板与预算都要原样回来（这是页面「下次还能一键记」的地基）。
#[test]
fn save_round_trips_templates_and_budget() {
    let (_lock, _tmp) = isolated("acc_prefs_save");
    let mut prefs = Prefs {
        last_type: "收入".to_string(),
        last_cat: "工资".to_string(),
        ..Prefs::default()
    };
    prefs.templates.push(Template {
        name: "午饭".into(),
        rtype: "支出".into(),
        amount: 25.0,
        item: "午饭".into(),
        cat: "餐饮".into(),
        sub: "午餐".into(),
    });
    prefs.budget.total = 500.0;
    prefs.budget.cats.insert("餐饮".to_string(), 300.0);
    prefs.save().expect("写进隔离目录不该失败");

    assert_eq!(load(), prefs);
}

/// 写不进去必须交回原因：页面要把它拼成「模板没存下来：…」。
#[test]
fn a_save_that_cannot_land_says_why() {
    let (_lock, _tmp) = isolated("acc_prefs_save_fail");
    std::fs::create_dir_all(path()).unwrap();
    let err = Prefs::default()
        .save()
        .expect_err("落点被目录占住时写盘必须失败");
    assert!(!err.is_empty(), "失败要带着原因回来");
}
