/// 断言"读出来的那一格"时的写法：三种结局各回各的字，所以"读不出来"与"没这条分类"
/// 都不会被压成某个合法类型值而蒙过 `assert_eq!`（它们各自是独有的一句）。
fn ctype_of(name: &str) -> String {
    match category_type(name) {
        CategoryType::Value(v) => v,
        CategoryType::Absent => "（没有这条分类）".to_string(),
        CategoryType::Unreadable(w) => format!("（读不出来：{w}）"),
    }
}

/// 宿主侧这道日期规范化得有自己的网。
///
/// 面板与宿主两侧都做（同规则、双保险），于是面板级用例**证明不了宿主这半边**：
/// 注掉宿主那侧、面板照样补零，端到端用例仍然绿 —— 本场做注入验证时就是这么发现的。
#[test]
fn normalize_date_filter_pads_and_rejects_junk() {
    let norm = |s: &str| super::normalize_date_filter(s);
    assert_eq!(
        norm("2026-9-1").as_deref(),
        Some("2026-09-01"),
        "不补零的要收成库里的形态"
    );
    assert_eq!(norm("2026/9/1").as_deref(), Some("2026-09-01"));
    assert_eq!(
        norm("20260901").as_deref(),
        Some("2026-09-01"),
        "紧凑八位也认"
    );
    assert_eq!(
        norm("  2026-09-05  ").as_deref(),
        Some("2026-09-05"),
        "首尾空白不算错"
    );
    assert_eq!(norm(""), None, "空 = 不参与筛选");
    assert_eq!(norm("2026-13-1"), None, "没有 13 月，不能静默当成没筛");
    assert_eq!(norm("2026-2-30"), None, "数字都对但日子不存在");
    assert_eq!(norm("昨天"), None, "认不出来必须报出来");
}

/// R-13：分隔符口径照旧 Lua 的 `^(%d+)%D+(%d+)%D+(%d+)$` —— 中间任意非数字都算分隔。
///
/// 原生化时只认 `-`/`/`/`.`，于是用户手写的 `2026 9 1`、`2026年9月1`、`2026--09--01`
/// 一律「认不出来」：筛选与盈亏范围静默不筛、快速记账的 `@日期` 直接拒绝。
#[test]
fn dates_with_free_separators_match_the_old_parser() {
    let norm = |s: &str| super::normalize_date_filter(s);
    for raw in [
        "2026 9 1",
        "2026年9月1",
        "2026--09--01",
        "2026.9.1",
        "2026/9/1",
        "2026-9-1",
    ] {
        assert_eq!(
            norm(raw).as_deref(),
            Some("2026-09-01"),
            "{raw} 要归一到补零形态"
        );
    }
    // 首尾必须是数字：旧正则锚到两端，`-2026-9-1` / `2026-9-1x` / `2026年9月1日` 都不认。
    assert_eq!(norm("-2026-9-1"), None);
    assert_eq!(norm("2026-9-1x"), None);
    assert_eq!(norm("2026年9月1日"), None);
    // 日历校验照旧把着：数字段都对但日子不存在 / 月份越界仍然拒绝。
    assert_eq!(norm("2026 13 1"), None);
    assert_eq!(norm("2026 2 30"), None);
}
use super::schema::*;
use super::*;

/// 「几年几天」按日历周年，不按 365 天一块切。
///
/// 老实现是 `days/365, days%365`：2021-03-16 → 2024-03-15 正好 1095 天，
/// 除完报「3 年」，而那天还差一天才满三年。跨闰年时误差必然出现，
/// 因为一年从来不是 365 天。
#[test]
fn years_and_days_counts_calendar_anniversaries_not_365_day_blocks() {
    let d = |y, m, day| chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap();
    assert_eq!(
        years_and_days(d(2021, 3, 16), d(2024, 3, 15)),
        (2, 365),
        "差一天满三年：不能报成 3 年"
    );
    assert_eq!(
        years_and_days(d(2021, 3, 16), d(2024, 3, 16)),
        (3, 0),
        "整三年那天才是 3 年"
    );
    assert_eq!(years_and_days(d(2020, 1, 1), d(2020, 1, 31)), (0, 30));
    assert_eq!(years_and_days(d(2026, 1, 1), d(2026, 1, 1)), (0, 0));
    assert_eq!(
        years_and_days(d(2026, 5, 1), d(2026, 1, 1)),
        (0, 0),
        "未来日期（手填错了购买日期）不该给出负数"
    );
    // 2 月 29 日出生的记录：周年被夹到 2/28，不该因此少算一整年
    assert_eq!(years_and_days(d(2024, 2, 29), d(2025, 2, 28)), (1, 0));
}

/// 从旧版库迁移过来的分类，`subs` 列里躺的是建表默认值 `'[]'` 而不是空串
/// （`ALTER TABLE categories ADD COLUMN subs TEXT NOT NULL DEFAULT '[]'`：只有
/// 旧 `subcategories` 表里有行的那批会被 UPDATE 覆盖，一条子分类都没有的那批
/// 就留着字面量 `[]`）。各读取点原先只 `split(',')` 去空串，于是界面上凭空多出
/// 一个名叫 `[]` 的子分类，还能被选中写进记录。
#[test]
fn migrated_empty_subs_is_not_a_subcategory() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs");
    init_db().expect("建库失败");
    {
        let conn = open().expect("打开库失败");
        conn.execute(
            "INSERT INTO categories (name,type,subs) VALUES ('迁移来的','both','[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO categories (name,type,subs) VALUES ('新建的','both','')",
            [],
        )
        .unwrap();
    }

    let migrated = get_all_categories()
        .0
        .into_iter()
        .find(|c| c.name == "迁移来的")
        .expect("应读到该分类");
    assert!(
        migrated.subs.is_empty(),
        "默认值 [] 不该变成一个可选中的子分类: {:?}",
        migrated.subs
    );
    assert_eq!(get_subcategories("迁移来的"), Vec::<String>::new());
    // 给它加子分类时，也不能把 [] 一并写回库里
    let (ok, msg) = add_subcategory("迁移来的", "零食");
    assert!(ok, "{msg}");
    assert_eq!(get_subcategories("迁移来的"), vec!["零食".to_string()]);
    // 逗号是 subs 列的内部分隔符：带逗号的名字会被存成**两个**子分类，
    // 之后按其中一个名字去删会把另一个也带走。只能堵在入口。
    let (ok, msg) = add_subcategory("迁移来的", "零食,饮料");
    assert!(!ok, "带逗号的名字必须被拒");
    assert!(msg.contains("逗号"), "{msg}");
    assert_eq!(
        get_subcategories("迁移来的"),
        vec!["零食".to_string()],
        "被拒的名字不该落库"
    );

    // 反向腿：真实子分类必须照旧读得到，否则上面几条只是"什么都没读到"
    {
        let conn = open().expect("打开库失败");
        conn.execute(
            "UPDATE categories SET subs='饮料,零食' WHERE name='新建的'",
            [],
        )
        .unwrap();
    }
    assert_eq!(
        get_subcategories("新建的"),
        vec!["饮料".to_string(), "零食".to_string()]
    );
}

/// 「没有分类」在库里可以有两种写法，聚合必须把它们当成同一件事。
///
/// 插件的下拉框用空串表示"（无）/（请选择）"，旧版 Python 导入的记录用的是 NULL。
/// 旧实现按 `category` 原样 GROUP BY、只在 NULL 上兜 `(未分类)`，于是分类盈亏
/// 里出现一个**名字为空**的行（插件把它拼成 `"  : 12.00"`），而同一件"没分类"
/// 被拆成两行、两边的数都不对。
#[test]
fn empty_and_null_category_are_the_same_bucket() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_blank_cat");
    init_db().expect("建库失败");
    let ym = chrono::Local::now().format("%Y-%m").to_string();
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();

    // ① 写入侧：空串/纯空白的分类与子分类不该落成一个空名字
    let a = add_expense(
        "支出",
        "无分类甲",
        None,
        &day,
        10.0,
        Some(""),
        Some("  "),
        None,
    );
    let b = add_expense(
        "支出",
        "无分类乙",
        None,
        &day,
        5.0,
        Some("  "),
        Some(""),
        None,
    );
    assert!(a > 0 && b > 0, "写入应成功: {a} {b}");
    let rec = get_expense_by_id(a).expect("记录应能读回");
    assert_eq!(rec.category, None, "空白分类该落成 NULL");
    assert_eq!(rec.subcategory, None, "空白子分类该落成 NULL");
    // 反向腿：非空白的照原样留下（首尾空格被 trim，否则 GROUP BY 里又是两个分类）
    let c = add_expense(
        "支出",
        "有分类",
        None,
        &day,
        2.0,
        Some(" 餐饮 "),
        Some(" 零食 "),
        None,
    );
    assert_eq!(
        get_expense_by_id(c).unwrap().category.as_deref(),
        Some("餐饮"),
        "有效分类不该被动"
    );

    // ② 库里再补两条旧形态 —— 写入侧管不到历史数据：NULL 一类、真空串一类
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type,item_name,purchase_date,amount,category,subcategory,record_time)
             VALUES ('收入','旧版导入',?1,25.0,NULL,NULL,?2)",
            rusqlite::params![day, day],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO expenses (type,item_name,purchase_date,amount,category,subcategory,record_time)
             VALUES ('支出','修复前写入',?1,7.0,'','',?2)",
            rusqlite::params![day, day],
        )
        .unwrap();
    }

    // ③ 读取侧：NULL 与空串并成一行 (未分类)，且不许出现空名字的行
    let (profit, profit_gap) = category_profit_loss();
    assert!(profit_gap.is_empty(), "读全了不该带原因: {profit_gap}");
    let names: Vec<&str> = profit.iter().map(|(n, ..)| n.as_str()).collect();
    assert!(
        !names.iter().any(|n| n.is_empty()),
        "不该出现名字为空的分类行: {names:?}"
    );
    let blank: Vec<&(String, f64, f64, i64)> =
        profit.iter().filter(|(n, ..)| n == "(未分类)").collect();
    assert_eq!(blank.len(), 1, "NULL 与空串必须并成一行: {names:?}");
    let row = blank[0];
    assert_eq!(
        (row.1, row.2, row.3),
        (22.0, 25.0, 4),
        "(未分类) 的四笔应并成一行（10+5+7 支出、25 收入）: {row:?}"
    );
    assert!(names.contains(&"餐饮"), "非空白分类照常成行: {names:?}");

    // ④ 月度分类明细同一口径
    let (_, _, _, detail, detail_gap) = monthly_summary_detail(&ym);
    assert!(detail_gap.is_empty(), "读全了不该带原因: {detail_gap}");
    assert_eq!(
        detail.iter().filter(|(n, _)| n == "(未分类)").count(),
        1,
        "月度明细不该把同一件事拆成两行: {detail:?}"
    );
    assert!(
        detail.iter().all(|(n, _)| !n.is_empty()),
        "月度明细里不该有空名字: {detail:?}"
    );

    // ⑤ 子分类：同一分类下 '' 与 NULL 不能各占一行 "(未分细类)"
    add_expense(
        "支出",
        "细类空",
        None,
        &day,
        1.0,
        Some("餐饮"),
        Some(""),
        None,
    );
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type,item_name,purchase_date,amount,category,subcategory,record_time)
             VALUES ('支出','细类NULL',?1,2.0,'餐饮',NULL,?2)",
            rusqlite::params![day, day],
        )
        .unwrap();
    }
    let (sub, sub_gap) = subcategory_profit_loss("餐饮");
    assert!(sub_gap.is_empty(), "读全了不该带原因: {sub_gap}");
    let sub_names: Vec<&str> = sub.iter().map(|(n, ..)| n.as_str()).collect();
    assert_eq!(
        sub_names.iter().filter(|n| **n == "(未分细类)").count(),
        1,
        "不该出现两行 (未分细类): {sub_names:?}"
    );
    let merged = sub.iter().find(|(n, ..)| n == "(未分细类)").unwrap();
    assert_eq!(
        (merged.1, merged.3),
        (3.0, 2),
        "两笔空白子分类该并成一行: {merged:?}"
    );
    assert!(
        sub_names.contains(&"零食"),
        "有名字的子分类照常成行: {sub_names:?}"
    );
}

/// 「这个分类没有子分类」与「这一次没读到」必须是两个答案。
///
/// 旧写法两处查询读不动都直接折进空清单，而「分类管理」右侧那张表只有这一份清单可看
/// —— 屏上照样印「暂无子分类」，用户读到的是一句关于他数据的假话（本文件
/// `get_all_categories` 与界面那句「分类清单这次没读全」已经是同一口径）。
#[test]
fn the_declared_column_names_itself_when_it_cannot_be_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_gap_cat");
    init_db().expect("建库失败");
    assert!(add_category("读不动", "both", &["零食".to_string()]) > 0);
    let ((subs, why), logs) = crate::logger::capture_logs(|| subcategories_readout("读不动"));
    assert_eq!(subs, vec!["零食".to_string()], "夹具没建好，后面都无意义");
    assert!(why.is_empty(), "两栏都答上了不该有原因: {why}");
    assert!(
        !logs.iter().any(|l| l.contains("读取子分类")),
        "读全了不许出声（这一问每开一次面板就跑一遍）: {logs:?}"
    );
    // 声明那一栏整个读不动（表没了）：原因必须点名是哪一栏，不许只交回一张空表
    {
        let conn = open().expect("库该打得开");
        conn.execute("DROP TABLE categories", []).unwrap();
    }
    let ((subs, why), logs) = crate::logger::capture_logs(|| subcategories_readout("读不动"));
    assert!(subs.is_empty(), "表没了不该凭空多出项: {subs:?}");
    assert!(
        why.contains("声明的那一栏"),
        "读不出来必须说是哪一栏，实得「{why}」"
    );
    assert!(
        logs.iter().any(|l| l.contains("读取子分类")),
        "读不动要留下一行日志，否则界面那句「没读全」没人能核对: {logs:?}"
    );
}

/// 第二问读不动时，第一问读到的那些照常交回，并另说一句是哪一栏没答上。
#[test]
fn the_records_column_does_not_void_what_the_declared_one_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_gap_rec");
    init_db().expect("建库失败");
    assert!(add_category("食品", "both", &["零食".to_string()]) > 0);
    assert!(
        add_expense(
            "支出",
            "糖果",
            None,
            "2026-09-05",
            12.0,
            Some("食品"),
            Some("饮料"),
            None,
        ) > 0,
        "记录没写进去，后面的断言都没有意义"
    );
    let ((subs, why), _) = crate::logger::capture_logs(|| subcategories_readout("食品"));
    assert_eq!(why, "", "夹具该两栏都答得上: {why}");
    assert_eq!(subs, vec!["零食".to_string(), "饮料".to_string()]);
    {
        let conn = open().expect("库该打得开");
        conn.execute("DROP TABLE expenses", []).unwrap();
    }
    let ((subs, why), logs) = crate::logger::capture_logs(|| subcategories_readout("食品"));
    assert_eq!(
        subs,
        vec!["零食".to_string()],
        "记录那一栏读不动，不能把声明读到的也一起吞掉: {subs:?}"
    );
    assert!(
        why.contains("记录里出现过的那一栏"),
        "要说是哪一栏没答上，实得「{why}」"
    );
    assert!(
        logs.iter().any(|l| l.contains("读取子分类")),
        "读不动要留下一行日志: {logs:?}"
    );
}

/// 接线守卫：这个"原因"必须一路走到那句印在屏上的话。
///
/// 宿主只交清单、或页面接不住，Rust 侧上面那两条照样全绿，而面板继续把
/// "没读到"印成"暂无子分类" —— 这一族的病状从来都在最后一环，不在判据里。
/// P5 之后这一环是 panels/accounting：「分类管理」必须接住 subs_readout 交回的
/// 第二个返回值，读不全时不许照印「暂无子分类」。
#[test]
fn the_gap_reaches_the_panel_that_prints_the_claim() {
    let panel = include_str!("../panels/accounting/manage.rs").replace("\r\n", "\n");
    assert!(
        panel.contains("let (subs, sub_gap) = subs_readout("),
        "「分类管理」那一页没接住原因"
    );
    assert!(
        panel.contains("if !sub_gap.is_empty()"),
        "没读全时那句「暂无子分类」又照印不误"
    );
    let mod_src = include_str!("../panels/accounting/mod.rs").replace("\r\n", "\n");
    assert!(
        mod_src.contains("crate::accounting::subcategories_readout(cat)"),
        "页面那一路又回到只拿清单、丢掉原因的接口"
    );
}

/// 回归（第 23 轮）：`delete_subcategory` 曾经只改 `categories.subs`，不像
/// `update_subcategory` / `update_category` 那样同步清 `expenses.subcategory`。
/// 而 `get_subcategories` 刻意会把"记录里出现过的子分类"并回列表 ⇒ 删了立刻又长回来，
/// 面板刚说完"子分类 […] 已删除"，细分盈亏里它也还在。
#[test]
fn deleted_subcategory_goes_away_from_records_too() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_del_sub");
    init_db().expect("建库失败");
    // 分类名刻意避开 `init_db` 预置的那批（"游戏" 就是预置分类，且自带六个子分类）
    assert!(add_category("虚拟道具", "both", &["点卡".to_string()]) > 0);
    let hit = add_expense(
        "支出",
        "月卡",
        None,
        "2026-09-05",
        68.0,
        Some("虚拟道具"),
        Some("点卡"),
        None,
    );
    assert!(hit > 0, "记账没写进去，后面的断言都没有意义");
    let (ok, msg) = delete_subcategory("虚拟道具", "点卡");
    assert!(ok, "删除子分类该成功，实得: {msg}");
    // ① 列表面：删掉的不能因为"记录里出现过"又长回来
    let subs = get_subcategories("虚拟道具");
    assert!(subs.is_empty(), "删掉的子分类不能还在列表里: {subs:?}");
    // ② 记录面：那条记录的 subcategory 必须一起清掉
    let sub: Option<String> = {
        let conn = open().unwrap();
        conn.query_row("SELECT subcategory FROM expenses WHERE id=?1", [hit], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert!(
        sub.clone().unwrap_or_default().is_empty(),
        "记录里的子分类要一起清掉，实得 {sub:?}"
    );
    // ③ 反向腿：UPDATE 必须带 category 条件，别的分类不能被牵连
    assert!(add_category("食品", "both", &["零食".to_string(), "饮料".to_string()]) > 0);
    let other = add_expense(
        "支出",
        "薯片",
        None,
        "2026-09-06",
        8.0,
        Some("食品"),
        Some("零食"),
        None,
    );
    assert!(delete_subcategory("食品", "饮料").0);
    assert_eq!(
        get_subcategories("食品"),
        vec!["零食".to_string()],
        "同分类下别的子分类要留着"
    );
    let kept: Option<String> = {
        let conn = open().unwrap();
        conn.query_row(
            "SELECT subcategory FROM expenses WHERE id=?1",
            [other],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
    };
    assert_eq!(kept.as_deref(), Some("零食"), "没删的子分类不能被顺手清空");
}

/// 月份写法必须归一（`normalize_month`），否则月度汇总是**前缀**匹配出的另一个窗口。
#[test]
fn normalize_month_pads_and_rejects() {
    let m = |s: &str| super::normalize_month(s);
    assert_eq!(m("2026-1").as_deref(), Some("2026-01"), "人手写的一月");
    assert_eq!(m("2026-09").as_deref(), Some("2026-09"), "已经补零的不变");
    assert_eq!(m("2026/9").as_deref(), Some("2026-09"));
    assert_eq!(m("202609").as_deref(), Some("2026-09"), "紧凑六位也认");
    assert_eq!(m(" 2026-12 ").as_deref(), Some("2026-12"), "首尾空白不算错");
    assert_eq!(m(""), None, "空串会变成前缀 % = 全时段，必须拒");
    assert_eq!(m("2026-%"), None, "LIKE 通配符不能进前缀");
    assert_eq!(m("2026-13"), None, "没有 13 月");
    assert_eq!(m("2026-09-27"), None, "这不是一个月");
    assert_eq!(m("昨天"), None, "认不出来必须报出来");
}

/// 回归（第 23 轮）：`year_month` 以前原样拼成 `LIKE 'x%'`。
/// `"2026-1"` ⇒ 命中 2026-10/11/12 三个月、真正的一月一条不算；
/// `""` ⇒ 前缀 `%` ⇒ 全时段总额被当成一个月报出去（Lua 表头还照原样印那个空 ym）。
#[test]
fn monthly_summary_only_counts_the_month_it_was_asked_about() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_ym");
    init_db().expect("建库失败");
    for (d, amt) in [
        ("2026-01-15", 10.0),
        ("2026-10-05", 20.0),
        ("2026-11-05", 40.0),
    ] {
        assert!(
            add_expense("支出", "x", None, d, amt, None, None, None) > 0,
            "{d} 没写进去"
        );
    }
    assert_eq!(monthly_summary("2026-10").0, 20.0, "对照腿：整月照旧");
    assert_eq!(monthly_summary("2026-11").0, 40.0);
    assert_eq!(
        monthly_summary("2026-1").0,
        10.0,
        "「2026-1」必须归一成 2026-01：既不能吞下十月/十一月，也不能丢掉一月"
    );
    assert_eq!(
        monthly_summary("").0,
        0.0,
        "空月份不能把全时段总额当成一个月"
    );
    assert_eq!(monthly_summary("2026-%").0, 0.0, "通配符不能当月份");
    assert_eq!(
        monthly_summary_detail("2026-1").2,
        1,
        "明细面的条数必须与总额同一把尺子"
    );
}

/// 回归（第 23 轮）：写入侧以前既不规范化 `purchase_date`，也不校验 `type`。
/// 一条 `"2026-9-1"` 在列表里永远可见、却不在**任何**月度合计里（读侧全是字符串
/// 前缀/区间比较）；`type="expense"` 在支出与收入两侧的字面量比较下都算 0，
/// 对用户的表现就是"记录在、钱对不上"，一句错都不报。
#[test]
fn write_side_pads_dates_and_rejects_unknown_type() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_write");
    init_db().expect("建库失败");
    let id = add_expense("支出", "早餐", None, "2026-9-1", 12.0, None, None, None);
    assert!(id > 0, "合法日期（只是没补零）不能被拒");
    let stored: String = {
        let conn = open().unwrap();
        conn.query_row(
            "SELECT purchase_date FROM expenses WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(stored, "2026-09-01", "写入侧要把日期补成库里的形态");
    assert_eq!(
        monthly_summary("2026-09").0,
        12.0,
        "补零之后这笔必须在九月合计里"
    );

    // 类型白名单：非 支出/收入 一律拒写，且不能留下半条记录
    assert_eq!(
        add_expense("expense", "笔误", None, "2026-09-02", 5.0, None, None, None),
        -1,
        "type 只能是 支出/收入"
    );
    assert_eq!(
        add_expense("", "空类型", None, "2026-09-02", 5.0, None, None, None),
        -1
    );
    // 认不出来的日期拒，而不是存进去变成合计里的幽灵
    assert_eq!(
        add_expense("支出", "坏日期", None, "昨天", 5.0, None, None, None),
        -1
    );
    let rows: i64 = {
        let conn = open().unwrap();
        conn.query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(rows, 1, "被拒的三条一条都不能留在库里，实得 {rows}");
    // 反向腿（第 63 轮改口）：空日期现在也**拒**。原先放行是因为面板提交前
    // 自己会填今天 —— 那是面板的私有知识；宿主收下空值就等于允许任何调用方
    // 写出一行"对月度合计与日期区间隐身、却照常进分类盈亏"的账。
    assert_eq!(
        add_expense("收入", "没日期", None, "", 5.0, None, None, None),
        -1,
        "空日期不是一个合法日期"
    );
    assert!(add_expense("支出", "斜杠日期", None, "2026/9/3", 3.0, None, None, None) > 0);
    assert_eq!(monthly_summary("2026-09").0, 15.0, "斜杠写法也要落进九月");

    // 非有限金额：面板那格是自由文本，`tonumber("1e999")` 就是 inf，能过
    // "金额要大于 0"；NaN 被 SQLite 存成 NULL（读取侧整行丢掉、条数照算），
    // inf 则跟着进合计 —— 两种都不是金额，必须在写入口拒掉。
    assert_eq!(
        add_expense(
            "支出",
            "无穷",
            None,
            "2026-09-02",
            f64::INFINITY,
            None,
            None,
            None
        ),
        -1,
        "inf 不是金额，写进去月度合计会变成 inf"
    );
    assert_eq!(
        add_expense(
            "支出",
            "NaN",
            None,
            "2026-09-02",
            f64::NAN,
            None,
            None,
            None
        ),
        -1,
        "NaN 会被 SQLite 存成 NULL：那一行读取侧整行丢掉，条数却照算"
    );
    // 改一笔同样要过这道闸：金额换成 inf 时旧值必须原样留着。
    let mut edited = Expense {
        id,
        rtype: "支出".to_string(),
        item_name: "早餐".to_string(),
        store: None,
        purchase_date: "2026-09-01".to_string(),
        amount: f64::INFINITY,
        category: None,
        subcategory: None,
        delivery_date: None,
        record_time: String::new(),
        note: None,
    };
    assert!(
        update_expense_outcome(id, &edited).is_err(),
        "更新也不能把 inf 写进去"
    );
    edited.amount = 99.0;
    assert!(
        update_expense_outcome(id, &edited).is_ok(),
        "有限金额的更新照常该成功"
    );
    let rows: i64 = {
        let conn = open().unwrap();
        conn.query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(rows, 2, "被拒的两条一条都不能留在库里，实得 {rows}");
    assert_eq!(monthly_summary("2026-09").0, 102.0, "99 + 3，inf 没进来");
}

/// 分类的 `ctype` 原先收任意字符串：既不报错也不生效，唯一的症状是面板上那个
/// 分类永远显示「双向」（插件的标签兜底臂把不认识的值念成双向）。
/// 合法域是 `expense/income/both` —— **不是** [`EXPENSE_TYPES`] 那两串中文，
/// 那是流水的收支；拿它当分类白名单会把面板的三个选项与预置分类一起拒掉。
#[test]
fn category_type_is_whitelisted_at_every_write_door() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_ctype");
    init_db().expect("建库失败");

    // 先钉合法域本身：预置分类必须全部过闸，否则这道闸会把默认值自己拒掉
    for (name, ctype, _) in DEFAULT_CATEGORIES {
        assert!(
            CATEGORY_TYPES.contains(ctype),
            "预置分类 [{name}] 的类型「{ctype}」不在白名单里"
        );
    }

    assert!(add_category("食品", "expense", &[]) > 0);
    assert_eq!(
        add_category("交通", "支出", &[]),
        -1,
        "流水那两串中文不是分类类型"
    );
    assert_eq!(
        add_category("交通", "typo", &[]),
        -1,
        "打错的值不能默默落库"
    );
    assert!(
        get_all_categories().0.iter().all(|c| c.name != "交通"),
        "被拒的分类一条都不能留在库里"
    );
    assert!(add_category("交通", "both", &[]) > 0, "换个合法值照常建");

    // 三个写入口都要挡，且被拒的那次不能改到原值
    assert!(!update_category_type("食品", "支出"));
    assert_eq!(
        ctype_of("食品"),
        "expense",
        "被拒的那次不该已经把库改了（读出别的三种结局也算这条红）"
    );
    assert!(update_category_type("食品", "income"));
    assert_eq!(ctype_of("食品"), "income");
    let (ok, msg) = update_category("交通", "交通", Some("双向"));
    assert!(!ok, "中文名不是合法分类类型: {msg}");
    assert_eq!(ctype_of("交通"), "both", "被拒的那次不该已经把库改了");
    // 正向腿：带空格但合法的取值照常收（与分类名同口径的 trim）
    let (ok, msg) = update_category("交通", "交通", Some(" expense "));
    assert!(ok, "trim 之后合法就该收: {msg}");
    assert_eq!(ctype_of("交通"), "expense");
}

/// `add_category_outcome` 必须与 `add_category` 按同一顺序校验：类型不合法时，
/// 无论分类已经存在还是根本不存在，都要说「类型不在允许值里」，不能误报成
/// 「已经存在」或「记账库没打开或写入失败」。
#[test]
fn category_add_outcome_reports_an_invalid_type_before_existence_or_db_errors() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_ctype_outcome");
    init_db().expect("建库失败");
    assert!(add_category("食品", "expense", &[]) > 0);

    for name in ["食品", "交通"] {
        let (id, why) = add_category_outcome(name, "typo", &[]);
        assert!(id < 0, "非法类型不能建成 [{name}]");
        assert!(
            why.contains("类型") && why.contains("expense/income/both"),
            "[{name}] 要指出是类型不合法: {why}"
        );
        assert!(
            !why.contains("已经存在") && !why.contains("库没打开"),
            "不能把类型错误误报成已存在或库打不开: {why}"
        );
    }
    assert!(
        get_all_categories().0.iter().all(|c| c.name != "交通"),
        "被拒的新分类不能落库"
    );
    let (id, why) = add_category_outcome("食品", "expense", &[]);
    assert!(
        id < 0 && why.contains("已经存在"),
        "合法类型走原来的已存在提示: {why}"
    );
}

/// 「这个分类是什么类型」要交出**这一轮到底答没答上**，三种结局三种写法。
///
/// 旧签名回 `Option<String>`，`open().ok()?` 与 `.ok()` 把三件事折成同一个 `None`：
/// 库打不开（被别的连接握着、那个位置被同步盘换成目录）、没有 `categories` 这张表、
/// 真没有这个名字。宿主再把它印成空串给插件，于是"没读出来"与"库里没设类型"共用一个
/// 「双向」，而「修改分类」弹窗在拿不到类型时留着**上一个分类**的值 —— 用户按保存
/// 就把那个旧值写进了这个分类，一句错都不报。
#[test]
fn the_category_type_says_which_question_it_answered() {
    let _lock = crate::paths::test_app_dir_lock();

    // —— 表都还没有（全新目录，一句建表 SQL 都没跑过）⇒ 是"没有这条分类"，不是"读不出来" ——
    let _fresh = crate::paths::test_app_dir("cat_type_no_table");
    assert_eq!(
        category_type("食品"),
        CategoryType::Absent,
        "没有这张表＝没有数据；报成 Unreadable 会把「还没建」说成「坏了」"
    );

    // —— 读全了：有值、库里这格是空串、以及没有这个名字 ——
    let _db = crate::paths::test_app_dir("cat_type_three_reads");
    init_db().expect("建库失败");
    assert!(add_category("食品", "expense", &[]) > 0);
    assert_eq!(
        category_type("食品"),
        CategoryType::Value("expense".to_string()),
        "读出来就照实给"
    );
    {
        // 表里那一格可以是空串（列是 NOT NULL DEFAULT 'both'，所以只有"没设类型"这一种空）
        let conn = open().expect("这里要的就是刚建的那个库");
        conn.execute(
            "INSERT INTO categories(name, type) VALUES('空类型', '')",
            [],
        )
        .expect("插一行空类型的分类");
    }
    assert_eq!(
        category_type("空类型"),
        CategoryType::Value(String::new()),
        "库里那格是空串＝读全了只是没设类型，不许混进「读不出来」"
    );
    assert_eq!(
        category_type("没建过的名字"),
        CategoryType::Absent,
        "读全了才知道是真没有"
    );

    // —— 这一**列**查不动（旧库缺列、迁移只跑了一半）：与"没有这张表"两种结局 ——
    // 立这一条是因为探针暴露过：把这一臂折成 Absent 时，库里位置被占成目录那条夹具
    // 走的是 `open()` 那一臂，整条查询失败的分支没有任何行为用例覆盖。
    {
        let conn = open().expect("还是刚建的那个库");
        conn.execute("ALTER TABLE categories DROP COLUMN type", [])
            .expect("把类型列去掉，模拟一条会失败的查询");
    }
    let (got, logs) = crate::logger::capture_logs(|| category_type("食品"));
    let CategoryType::Unreadable(why) = got else {
        panic!("这一列查不动时必须交 Unreadable，实得 {got:?}");
    };
    assert!(
        why.contains("no such column"),
        "原因里要留着 SQLite 的原始说法，否则没法对着日志查: {why}"
    );
    assert!(
        logs.iter().any(|l| l.contains("读不出来")),
        "这一臂同样要出声: {logs:?}"
    );

    // —— 这一轮答不上来：库那个位置被占成目录 ⇒ Unreadable 并出声 ——
    let _blocked = crate::paths::test_app_dir("cat_type_blocked");
    std::fs::create_dir_all(db_path()).expect("把库的位置做成一个目录");
    let (got, logs) = crate::logger::capture_logs(|| category_type("食品"));
    let CategoryType::Unreadable(why) = got else {
        panic!("库打不开必须交出原因并归到 Unreadable，实得 {got:?}");
    };
    assert!(!why.is_empty(), "原因不许是空串，否则日志里等于没说: {why}");
    assert!(
        logs.iter()
            .any(|l| l.contains("读不出来") && l.contains("记账库打不开")),
        "这一轮的错要出声，而且要说清是打不开导致的读不出来: {logs:?}"
    );

    // 形状腿：页面那一层必须把三种结局分开（只留一个字符串就等于又折一次）
    let panel = include_str!("../panels/accounting/manage.rs").replace("\r\n", "\n");
    assert!(
        panel.contains("CategoryType::Unreadable(why) =>"),
        "读不出来的那条没把原因接住，页面就没有两种结局可分"
    );
    for arm in [
        "CategoryType::Unreadable(why) =>",
        "CategoryType::Value(t) =>",
        "CategoryType::Absent =>",
    ] {
        assert!(
            panel.contains(arm),
            "三种结局各要有一条映射，缺了这一条就是又被折起来了：{arm}"
        );
    }
}

/// 「距今多久」答不上来时要说是**哪一条、为什么**，不许一行都不拼。
///
/// 立这一条的理由在面板那头的形状：`result_text ~= ""` 才开结果弹窗。原先五条失败臂
/// （库打不开 / 语句准备不了 / 这一条查不动 / 这一行是坏值 / 日期认不出来）全折成空
/// `Vec` ⇒ 「这条没填日期」「库正被别处占着」「这条已经被删掉」三种结局在用户眼里都是
/// 「这个按钮按了没反应」。
#[test]
fn a_record_days_ago_cannot_answer_names_the_record() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_days_ago_misses");
    init_db().expect("建库失败");
    assert!(add_category("餐饮", "expense", &[]) > 0);
    let mut ids: Vec<i64> = Vec::new();
    for name in ["有日期", "空的", "坏的"] {
        let id = add_expense(
            "支出",
            name,
            None,
            "2026-01-05",
            1.0,
            Some("餐饮"),
            None,
            None,
        );
        assert!(id > 0, "夹具：{name} 该写进去");
        ids.push(id);
    }
    let (ok, blank, junk) = (ids[0], ids[1], ids[2]);
    {
        let conn = open().unwrap();
        conn.execute("UPDATE expenses SET purchase_date='' WHERE id=?1", [blank])
            .unwrap();
        conn.execute(
            "UPDATE expenses SET purchase_date='不是日期' WHERE id=?1",
            [junk],
        )
        .unwrap();
    }

    let missing = 9_999_999_i64;
    let (got, misses) = days_ago(&[ok, blank, junk, missing]);
    assert_eq!(got.len(), 1, "只有那一条日期正常: {got:?}");
    assert_eq!(got[0].0, ok, "{got:?}");
    assert_eq!(misses.len(), 3, "三条没答上的都要点名: {misses:?}");
    assert!(
        misses
            .iter()
            .any(|m| m.contains("没填日期") && m.contains(&format!("id={blank}"))),
        "空日期要说的是没填，而不是隐身: {misses:?}"
    );
    assert!(
        misses
            .iter()
            .any(|m| m.contains("不是能认的写法") && m.contains("不是日期")),
        "坏日期要把原值带出来，人才知道去改哪一条: {misses:?}"
    );
    assert!(
        misses
            .iter()
            .any(|m| m.contains("库里没有") && m.contains(&missing.to_string())),
        "查无此条也要说一句: {misses:?}"
    );

    // 库整个读不动时：一批都没查，那句话必须说成"没查"，不能像"这几条没日期"
    // 顺序是判据的一半：先放掉池里那份句柄（关连接会把 WAL 检查点并删掉），
    // 再把文件写坏 —— 反过来的话，关闭时的检查点正好把我们刚写的坏字节盖回去。
    crate::db::connection::clear_aux_cache();
    std::fs::write(db_path(), "这不是一个 SQLite 文件").unwrap();
    let (got2, misses2) = days_ago(&[ok]);
    assert!(got2.is_empty(), "{got2:?}");
    assert_eq!(misses2.len(), 1, "{misses2:?}");
    assert!(misses2[0].contains("一条都没查"), "{misses2:?}");

    // 空输入不该编出一句"没答上"
    let (got3, misses3) = days_ago(&[]);
    assert!(
        got3.is_empty() && misses3.is_empty(),
        "{got3:?} {misses3:?}"
    );
}

/// 同一列只该有一把日期尺子。
///
/// 回归两半：
/// 1. `days_ago` 原先用 `%Y-%m-%d` 解析 `purchase_date`，而这一列声明的尺子是
///    [`normalize_date_filter`]。实测前者**能**解没补零的 `2026-9-1`（chrono 数字
///    位宽弹性），却只认破折号分隔 ⇒ `2026/9/1`、`20260901` 这类行在"距今多久"里隐身。
/// 2. 更要紧的是这一列**所有**读侧都是字符串比较（`LIKE 'YYYY-MM%'`、`>=`/`<=`、
///    `ORDER BY`）⇒ 没补零的行在月度合计与日期区间里隐身，却照常进分类盈亏
///    （那条 SQL 不看日期）—— 同一个数两本账。修法：读侧换成同一把尺子，
///    并由 `init_db` 把历史行补齐成补零形态。
#[test]
fn one_date_ruler_for_the_column_days_ago_and_the_backfill() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_ruler");
    init_db().expect("建库失败");

    // 绕过写入侧的规范化，造出旧库里那种两种形态（写入侧从 2026-09-27 起才规范化）
    let (unpadded, slashed) = {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('支出', '没补零', '2026-9-1', 12.0, '2026-09-01 08:00:00')",
            [],
        )
        .expect("造一条没补零的历史行");
        let a = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('收入', '斜杠写法', '2026/9/2', 8.0, '2026-09-02 08:00:00')",
            [],
        )
        .expect("造一条斜杠写法的历史行");
        (a, conn.last_insert_rowid())
    };
    let stored = |id: i64| -> String {
        let conn = open().unwrap();
        conn.query_row(
            "SELECT purchase_date FROM expenses WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        stored(unpadded),
        "2026-9-1",
        "前提：这一行真是没补零的旧形态"
    );
    assert_eq!(stored(slashed), "2026/9/2", "前提：这一行真是斜杠写法");

    // 第一腿（读侧）：补齐之前这两行就该在「距今多久」里看得见
    let (seen_rows, seen_misses) = days_ago(&[unpadded, slashed]);
    assert!(
        seen_misses.is_empty(),
        "这两种写法都该答上: {seen_misses:?}"
    );
    let seen: Vec<i64> = seen_rows.into_iter().map(|(id, _, _)| id).collect();
    assert_eq!(
        seen,
        vec![unpadded, slashed],
        "没补零与斜杠写法都不该在「距今多久」里隐身"
    );

    // 第二腿（症状）：这两行此刻对月度合计完全隐身（分类盈亏却照常算它们）
    assert_eq!(
        monthly_summary("2026-09").0,
        0.0,
        "前提：补齐之前这两笔不在九月合计里 —— 这就是「两本账」少掉的那一本"
    );

    // 第三腿（补齐）：再走一次 init_db 就该写成这一列的尺子
    init_db().expect("init_db 要幂等");
    assert_eq!(stored(unpadded), "2026-09-01");
    assert_eq!(stored(slashed), "2026-09-02");
    assert_eq!(
        monthly_summary("2026-09").0,
        12.0,
        "补齐之后没补零那笔要落进九月合计（斜杠那笔是收入，不进支出侧）"
    );
    assert_eq!(monthly_summary("2026-09").1, 8.0, "收入侧同理");

    // 认不出来的值原样留着：补齐格式不是清洗数据，不替用户猜一个日期
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('支出', '垃圾行', '昨天', 9.0, '2026-09-01 08:00:00')",
            [],
        )
        .expect("造一条认不出的行");
    }
    init_db().expect("第三次 init_db 仍要幂等");
    let junk: String = {
        let conn = open().unwrap();
        conn.query_row(
            "SELECT purchase_date FROM expenses WHERE item_name='垃圾行'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(junk, "昨天", "认不出的值不能被改掉");
}

/// 补格式那一步写不进去时，不许把整次初始化判成失败。
///
/// 记账 API 每次调用都惰性走 `init_db`，而 `host.rs` 那个闩只在成功时落下：
/// 一条 UPDATE 写不动（盘满、库被别的连接长期握着）就让闩永不落下，
/// 之后每一次 `accounting_add` 都回「记账库没打开或写入失败」——
/// 而那个库其实开得好好的、数据也完整，少的只是"某些旧行能被月度合计查到"。
#[test]
fn a_stuck_date_backfill_does_not_fail_the_whole_init() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_backfill_stuck");
    init_db().expect("建库失败");
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('支出', '没补零', '2026-9-1', 12.0, '2026-09-01 08:00:00')",
            [],
        )
        .unwrap();
        // 读还是好的，只有 UPDATE 被挡 —— 这是"写不动"最稳定的无头形态
        conn.execute_batch(
            "CREATE TRIGGER block_expense_update BEFORE UPDATE ON expenses
             BEGIN SELECT RAISE(ABORT, '夹具：写被挡'); END;",
        )
        .unwrap();
    }

    init_db().expect("补齐写不动不能让整次初始化失败");

    let still = {
        let conn = open().unwrap();
        conn.query_row(
            "SELECT purchase_date FROM expenses WHERE item_name='没补零'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(
        still, "2026-9-1",
        "没写成的那一行要原样留着，不能被清空、也不能替用户猜一个日期"
    );
}

/// 一条非文本的 purchase_date 不许把整轮补格式拖死。
///
/// SQLite 是动态类型：Python 时代或外部工具能往这一列写 BLOB/NULL。旧实现按
/// `String` 取整批，一遇到这种行就整段 `Err` ⇒ 同一张表里别的没补零的行也一条
/// 都补不上，而每次启动都白试一遍（它们在月度合计与日期区间里一直隐身）。
#[test]
fn a_non_text_date_does_not_block_the_rest_of_the_backfill() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_heal_blob");
    init_db().expect("建库失败");
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('支出', '坏行', ?1, 1.0, '')",
            rusqlite::params![vec![0x32u8, 0x30, 0x32]],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO expenses (type, item_name, purchase_date, amount, record_time)
             VALUES ('支出', '旧行', '2026-9-1', 1.0, '')",
            [],
        )
        .unwrap();
    }
    let stuck = {
        let conn = open().unwrap();
        heal_purchase_date_format(&conn)
    };
    assert!(stuck.is_empty(), "写都该写得动: {stuck:?}");
    let conn = open().unwrap();
    let fixed: String = conn
        .query_row(
            "SELECT purchase_date FROM expenses WHERE item_name='旧行'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fixed, "2026-09-01", "BLOB 那一行不该把这条拖住");
    let raw: rusqlite::types::Value = conn
        .query_row(
            "SELECT purchase_date FROM expenses WHERE item_name='坏行'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        matches!(raw, rusqlite::types::Value::Blob(_)),
        "非文本日期要原样留着，不许被改写成别的形态: {raw:?}"
    );
}

/// 「没有这一条」与「读不出来」必须分得开：面板的编辑按钮拿不到就什么都不做，
/// 两种结局在用户眼里都是"按了没反应"，而读不出来时草稿里还留着上一条。
#[test]
fn a_missing_record_and_an_unreadable_one_are_different_answers() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_get_readout");
    init_db().expect("建库失败");
    let id = add_expense("支出", "午饭", None, "2026-09-05", 12.5, None, None, None);
    assert!(id > 0);
    let (found, why) = get_expense_readout(id);
    assert!(
        found.is_some() && why.is_empty(),
        "正常一条不该带原因: {why}"
    );

    let (missing, why) = get_expense_readout(id + 999_999);
    assert!(
        missing.is_none() && why.is_empty(),
        "没有这一条不是故障: {why}"
    );

    // 库还开得住、但查不出来（表被外部工具删了）：这才是"读不出来"
    open()
        .unwrap()
        .execute_batch("DROP TABLE expenses")
        .unwrap();
    let (unreadable, why) = get_expense_readout(id);
    assert!(
        unreadable.is_none() && !why.is_empty(),
        "读不出来必须交回原因，不能与「没有这一条」同形"
    );
    assert!(why.contains("读不出来"), "原因要能直接上屏: {why}");
}

/// 读侧点名要哪些列 —— 列序不该决定"哪一个值是金额"。
///
/// 旧版（Python 时代）整份导入的账本里 `expenses` 可以是同一批列名、不同列序，
/// 而 `init_db` 对 `expenses` 只做 `CREATE TABLE IF NOT EXISTS`（老表原样留着）。
/// `SELECT *` + 按位置读的那种库上会出两种错：类型对不上的整行被
/// `rows.flatten()` 静默丢掉（分页那头条数取 COUNT(*) ⇒「共 N 条」与实际列出的
/// 行数不一致，零日志），类型碰巧能读的则变成一条数字与文字互换的记录。
#[test]
fn expenses_are_read_by_column_name_not_by_position() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_col_order");
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TABLE expenses (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                item_name TEXT NOT NULL,
                store TEXT,
                type TEXT NOT NULL DEFAULT '支出',
                purchase_date TEXT NOT NULL,
                category TEXT,
                subcategory TEXT,
                delivery_date TEXT,
                amount REAL NOT NULL,
                note TEXT,
                record_time TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO expenses (item_name, store, type, purchase_date, amount, record_time)
             VALUES ('书', '旧书店', '支出', '2026-09-05', 12.5, '2026-09-05 10:00:00')",
            [],
        )
        .unwrap();
    }

    let (rows, total, gap) = get_expenses_page(1, 20, None, None, None, None, None);
    assert_eq!(total, 1, "COUNT(*) 看得见这一行");
    assert_eq!(gap, "", "这一页读全了，gap 必须是空串");
    assert_eq!(
        rows.len(),
        1,
        "列表里也得有这一行 —— 旧写法按位置读，这一行会整行消失而条数照旧"
    );
    assert_eq!(rows[0].item_name, "书");
    assert_eq!(
        rows[0].amount, 12.5,
        "金额要来自 amount 那一列，不是按位置撞上的某一列"
    );
    assert_eq!(rows[0].purchase_date, "2026-09-05");
    assert_eq!(rows[0].rtype, "支出");

    // 同一个尺子也要管住另外三条读路（一处修好、三处照旧是本仓最常见的错）
    let all = get_all_expenses(50);
    assert_eq!(all.len(), 1, "「全部记录」那条路同样不许按位置读");
    assert_eq!(all[0].amount, 12.5);
    let by_date = get_expenses_by_date("2026-09-05");
    assert_eq!(by_date.len(), 1, "「按日期筛选」那条路同理");
    assert_eq!(by_date[0].store.as_deref(), Some("旧书店"));
    let one = get_expense_by_id(all[0].id);
    assert!(one.is_some(), "「按 id 取一条」同理");
    assert_eq!(one.map(|e| e.amount), Some(12.5));
}

/// 建一张"上一轮只补完 subs 列、旧表还没并掉"的库（`ALTER ADD COLUMN` 自带提交，
/// 这就是合并中途失败后留下的形状）。
fn build_half_done_legacy_db() {
    let conn = open().unwrap();
    conn.execute_batch(
        "CREATE TABLE categories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            type TEXT NOT NULL DEFAULT 'both',
            subs TEXT NOT NULL DEFAULT '[]'
         );
         CREATE TABLE subcategories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            category_id INTEGER NOT NULL,
            sort_order INTEGER DEFAULT 0
         );
         INSERT INTO categories (name, type) VALUES ('游戏','both');
         INSERT INTO subcategories (name, category_id, sort_order) VALUES ('梦幻西游',1,0);
         INSERT INTO subcategories (name, category_id, sort_order) VALUES ('充值',1,1);",
    )
    .unwrap();
}

fn legacy_table_still_there() -> bool {
    let conn = open().unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='subcategories'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        > 0
}

/// 旧子分类的合并要盯住"旧表还在不在"，不能盯"这一列是不是刚补的"。
///
/// 旧写法把合并整段套在 `if !has_subs {…}` 里：`ALTER TABLE … ADD COLUMN` 自带提交，
/// 于是补完列之后任何一步失败（合并查询、UPDATE 写不动、DROP 被握着），
/// 下一次进来 `has_subs` 已经是真 ⇒ 整段合并**从此不再执行**。
/// 表现是 Python 时代的子分类永远进不了下拉，而旧表还躺在库里，日志只有一行报错。
#[test]
fn a_half_done_legacy_migration_is_retried_instead_of_abandoned() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_mig_retry");
    build_half_done_legacy_db();

    init_db().expect("半截迁移不能让初始化失败");

    let game = get_all_categories()
        .0
        .into_iter()
        .find(|c| c.name == "游戏")
        .expect("分类还在");
    assert_eq!(
        game.subs,
        vec!["梦幻西游".to_string(), "充值".to_string()],
        "上一轮没并完的旧子分类这一轮要补上（并按当年的 sort_order 排）"
    );
    assert!(
        !legacy_table_still_there(),
        "并成功之后旧表要收掉，否则每次启动都重并一次"
    );
}

/// 旧表里带逗号的名字整条跳过，不许并进 `subs`。
///
/// `subs` 这一列拿逗号当分隔符，这条不变量在 `add_subcategory` / `update_subcategory`
/// 的入口都守着，唯独合并这一支直接接进 `all.join(",")`。旧表那一列是随便写的 TEXT，
/// Python 时代没人拦逗号 —— 所以这不是假想输入。症状不是报错而是**换意思**：
/// 「点卡,充值卡」在清单里成为两条谁也没建过的名字，真那条反倒改不掉也删不掉，
/// 而用户会往那两条幽灵下面记账。
///
/// 第二条腿钉的是这一轮选的那条口径（跳这一条而不是拒整份合并）：旧表要被收掉。
/// 写成"整轮失败"也一样能让第一条腿绿，但每次启动都重并一次、每启动一行告警，
/// 而别的子分类被一个名字扣住永远进不了下拉。
#[test]
fn a_legacy_name_with_a_comma_does_not_become_two_ghost_subcategories() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_comma_merge");
    build_half_done_legacy_db();
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO subcategories (name, category_id, sort_order) \
             VALUES ('点卡,充值卡',1,2)",
            [],
        )
        .unwrap();
    }

    init_db().expect("旧表里一个带逗号的名字不能让记账初始化失败");

    let game = get_all_categories()
        .0
        .into_iter()
        .find(|c| c.name == "游戏")
        .expect("分类还在");
    assert_eq!(
        game.subs,
        vec!["梦幻西游".to_string(), "充值".to_string()],
        "带逗号那条要整条跳过、其余按 sort_order 并进来（清单里多出「点卡」「充值卡」＝把它拆成了幽灵）"
    );
    assert!(
        !legacy_table_still_there(),
        "跳过一个名字不算整轮失败：旧表这一轮照样要收掉，否则每次启动重并一次、\
         而别的子分类被这一个名字扣住永远进不了下拉"
    );
}

/// 「有没有 subs 这一列」要按**列名**问，不能在建表 SQL 的文本里数子串。
///
/// 旧判据是 `sqlite_master.sql` 里 `contains("subs")`。一份没有这一列、但那句话里带着
/// "subs" 字样的旧库就被判成"已经有了"⇒ 不补列；之后每一次
/// `INSERT INTO categories (name, type, subs)` 与 `UPDATE categories SET subs=`
/// 都撞 "no such column: subs" —— 分类与子分类整个用不了，而 `init_db` 回的是成功、
/// 日志零字。旧库那一列当年叫什么我们无法保证（`subsidy`、`subscribe` 这类都会命中），
/// 所以这不是假想输入。
#[test]
fn a_schema_text_lookalike_still_gets_the_subs_column() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_ruler");
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TABLE categories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                type TEXT NOT NULL DEFAULT 'both',
                subsidy TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO categories (name, type) VALUES ('游戏', 'both');",
        )
        .unwrap();
    }

    init_db().expect("补列这一步不该让初始化失败");

    // 列真的被补上了（数子串那把尺子在这一刻还以为已经有了）
    assert!(
        matches!(
            crate::db::connection::column_presence(&open().unwrap(), "categories", "subs"),
            crate::db::connection::Presence::Yes
        ),
        "subs 这一列必须补上：旧库里那格叫 subsidy，不算它"
    );
    // 分类这条路要真的能用（旧写法在这里撞 no such column: subs）
    let (ok, why) = add_subcategory("游戏", "梦幻西游");
    assert!(ok, "写子分类必须成功，实得: {why}");
    assert_eq!(get_subcategories("游戏"), vec!["梦幻西游".to_string()]);
}

/// 合并没做成时：旧表必须留着等下一次，而 `init_db` 不许因此失败。
///
/// 旧写法一条 `?` 抛出去 ⇒ 记账整个模块起不来（`host.rs` 那个闩只在成功时落下），
/// 而重试时又因为 `has_subs` 已为真而不再合并 —— 一次写不进去就把数据永久锁在旧表里。
#[test]
fn a_failed_legacy_merge_keeps_the_old_table_and_the_module_usable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_mig_stuck");
    build_half_done_legacy_db();
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_cat_update BEFORE UPDATE ON categories
             BEGIN SELECT RAISE(ABORT, '夹具：写被挡'); END;",
        )
        .unwrap();
    }

    init_db().expect("合并写不进去不能让整次初始化失败");
    assert!(
        legacy_table_still_there(),
        "没并成就不能把旧表删掉 —— 它是那批子分类唯一的副本"
    );

    // 障碍撤掉之后，下一次启动真的能把它并完（这条才是"重试"而不是"少失败一次"）
    {
        let conn = open().unwrap();
        conn.execute("DROP TRIGGER block_cat_update", []).unwrap();
    }
    init_db().expect("障碍移开后要能继续");
    let game = get_all_categories()
        .0
        .into_iter()
        .find(|c| c.name == "游戏")
        .expect("分类还在");
    assert_eq!(
        game.subs.len(),
        2,
        "重试那一次要把两份旧子分类都并进来：{:?}",
        game.subs
    );
    assert!(!legacy_table_still_there(), "并完了就该收掉旧表");
}

/// `add_category` 交回的 id 必须是"这一次插进去的那一条"的 id，传来的子分类要落库。
#[test]
fn add_category_returns_the_id_of_the_row_it_inserted() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_cat_id");
    init_db().expect("建库失败");
    let id = add_category("交通", "expense", &["地铁".to_string(), "打车".to_string()]);
    assert!(id > 0, "正常添加要回一个正 id");
    let stored: i64 = {
        let conn = open().unwrap();
        conn.query_row("SELECT id FROM categories WHERE name='交通'", [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(id, stored, "交回的 id 就是这一条的 id");
    let got = get_all_categories()
        .0
        .into_iter()
        .find(|c| c.name == "交通")
        .expect("分类在库里");
    assert_eq!(
        got.subs,
        vec!["地铁".to_string(), "打车".to_string()],
        "这次传的子分类要真的落库"
    );
}

/// 月度汇总不许自己抄一份读数：它原先是面板那份月报的第二套实现，且读不动时一个字不记。
///
/// 旧代码是两条 `SELECT … LIKE ?1` 各写一处 `unwrap_or(0.0)`，`open()` 失败直接交
/// `(0.0, 0.0)` —— 插件拿这两个零画报表，看不出手上那份其实是**读不动的账**；而面板
/// 那一头同一次失败说的是另一套话。现在两个口共用一把尺子，留痕也只有一处。
#[test]
fn monthly_summary_reads_through_the_detail_ruler_instead_of_its_own_copy() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_monthly_summary_ruler");
    init_db().expect("建库失败");
    assert!(add_category("餐饮", "expense", &[]) > 0);
    assert!(
        add_expense(
            "支出",
            "午饭",
            None,
            "2026-08-01",
            30.0,
            Some("餐饮"),
            None,
            None
        ) > 0
    );
    assert!(
        add_expense(
            "收入",
            "退款",
            None,
            "2026-08-02",
            5.0,
            Some("餐饮"),
            None,
            None
        ) > 0
    );

    // 同一次读：两个口给的是同一对数
    let summary = monthly_summary("2026-08");
    let (de, di, _, _, gap) = monthly_summary_detail("2026-08");
    assert!(gap.is_empty(), "夹具：这一轮该读全: {gap}");
    assert_eq!(summary, (30.0, 5.0), "{summary:?}");
    assert_eq!(summary, (de, di), "{summary:?} 对 {de} {di}");

    // 库读不动：这一路也必须把那句留痕说出口（旧行为是安静地交零）
    crate::db::connection::clear_aux_cache();
    std::fs::write(db_path(), "这不是一个 SQLite 文件").unwrap();
    let (s2, logs) = crate::logger::capture_logs(|| monthly_summary("2026-08"));
    assert_eq!(s2, (0.0, 0.0), "{s2:?}");
    assert!(
        logs.iter()
            .any(|l| l.contains("记账读数（月度汇总）没读全")),
        "月度汇总读不动时不能一个字不记: {logs:?}"
    );

    // 认不出的月份写法同样要说得出为什么（旧代码有那句 error，共用尺子后不许把它弄丢）
    let (_, logs2) = crate::logger::capture_logs(|| monthly_summary("2026-13"));
    assert!(
        logs2
            .iter()
            .any(|l| l.contains("没读全") && l.contains("认不出来")),
        "非法月份写法要带上原因: {logs2:?}"
    );

    // 形状腿：这一路只许转读那个共用口。注释会被自己的说明文字喂绿，所以先切函数体、
    // 再摘掉注释行，最后数它有没有第二次自己开库、自己发 SQL。
    // O1.2：`monthly_summary` 已抽到 `report.rs`，生产段拼起来扫。
    let mut src = include_str!("mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("report.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    let at = prod
        .find("pub fn monthly_summary(")
        .expect("月度汇总函数找不到了");
    let rest = &prod[at..];
    let end = rest.find("\n}\n").expect("函数切不出来");
    let code: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("monthly_summary_detail("),
        "月度汇总不再转读共用口，两份读数就会各自漂: {code}"
    );
    assert!(
        !code.contains("query_row") && !code.contains("open()"),
        "月度汇总里不许再有第二套 SQL / 再一次开库: {code}"
    );
}

/// 接线腿：查重与插入必须共用一个连接，"插没插进去"要由这一次插入的结果回答。
///
/// 三条形状各对一个真实后果：另开一次连接的查重在库被握着时回 `None`
/// （＝"没有这个分类"），于是 `INSERT OR IGNORE` 被 UNIQUE 挡下、再按名字回读
/// 拿到已存在那条的 id ⇒ 面板说「已添加」而什么都没写；打开库失败被折成 -1
/// 时面板那句「详见日志」指向一条不存在的记录。
#[test]
fn add_category_uses_one_connection_and_the_insert_answer() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("pub fn add_category(")
        .expect("添加分类函数找不到了");
    let rest = &prod[at..];
    let end = rest.find("\n}\n").expect("函数切不出来");
    // 注释里写着被替换掉的旧调用名，比原文会被自己的说明文字喂绿
    let code: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 四条腿攒齐了一次断：头一条先 panic 就把后面三条的敏感度藏起来了
    let mut bad: Vec<String> = Vec::new();
    if code.contains("category_type(name)") {
        bad.push("查重又开了第二个连接：读不动时会被当成「没有这个分类」继续往下写".to_string());
    }
    if code.contains("Err(_) => return -1") {
        bad.push("打开库失败被静默折成 -1：面板那句「详见日志」会指向一条不存在的记录".to_string());
    }
    if code.contains("INSERT OR IGNORE") {
        bad.push("又用 OR IGNORE 把冲突吞成成功".to_string());
    }
    if !code.contains("last_insert_rowid()") {
        bad.push("id 改为按这一次插入的结果给，不再事后回读猜".to_string());
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// 写入被拒时，原因要分得开：日期不认、类型不合法、库打不开是三种不同的下一步。
///
/// 旧形状是几个出口全折成 `-1`，而面板对 `-1` 只会念「记账库写入失败（库正被占用或
/// 打不开）」——填了 `2026-13-01` 的人被告知去查数据库，方向是错的。
#[test]
fn a_rejected_expense_names_which_rule_rejected_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_add_reasons");
    init_db().expect("建库失败");
    let ok = add_expense_outcome("支出", "午饭", None, "2026-09-05", 12.5, None, None, None);
    assert!(matches!(ok, Ok(id) if id > 0), "正常一条要写得进: {ok:?}");
    let why = match add_expense_outcome("支出", "午饭", None, "2026-13-01", 12.5, None, None, None)
    {
        Err(w) => w,
        Ok(_) => panic!("不存在的日子不该写得进"),
    };
    assert!(why.contains("2026-13-01"), "要原样念出那个值: {why}");
    assert!(
        !why.contains("打不开") && !why.contains("占用"),
        "日期不认不该说库坏了: {why}"
    );
    let bad_type = add_expense_outcome("转账", "午饭", None, "2026-09-05", 12.5, None, None, None)
        .expect_err("类型不在允许值里要交回原因");
    assert!(bad_type.contains("转账"), "要点名是哪个类型: {bad_type}");
    // 对外那条 `add_expense` 的语义不变：失败还是 -1（CLI 与既有用例照旧）
    assert_eq!(
        add_expense("转账", "午饭", None, "2026-09-05", 12.5, None, None, None),
        -1
    );
}

/// 非正金额挡在宿主写入口：面板那句「金额要大于 0」是面板的校验，而宿主是插件
/// 可直接调用的入口（`focusflow.accounting_add`）。一笔 -50 会让「本月总支出」
/// 倒着走、分类净额翻号；0 则是一行看得见却不进任何合计的账。
#[test]
fn non_positive_amounts_are_refused_at_the_host_door() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_amount_sign");
    init_db().expect("建库失败");
    let count = || -> i64 {
        open()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    let before = count();
    for bad in [0.0, -50.0] {
        let why = add_expense_outcome("支出", "退款", None, "2026-09-05", bad, None, None, None)
            .expect_err("非正金额不该写得进");
        assert!(why.contains("大于 0"), "要念出这一条规矩: {why}");
    }
    assert_eq!(count(), before, "被拒的写入不许留下任何一行");

    let id = add_expense("支出", "午饭", None, "2026-09-05", 12.5, None, None, None);
    assert!(id > 0, "夹具：先写一条正常的");
    let mut e = get_expense_by_id(id).expect("刚写的那条要读得回来");
    e.amount = -1.0;
    let why = update_expense_outcome(id, &e).expect_err("改成负数也要拒");
    assert!(why.contains("大于 0"), "改动被拒的原因要说清: {why}");
    assert_eq!(
        get_expense_by_id(id).map(|r| r.amount),
        Some(12.5),
        "被拒的改动不许落到库里"
    );
}

/// 分以下的金额写进来先统一按分四舍五入：否则 0.015 / 2.675 在明细用两位小数
/// 格式化与汇总 SQL 的 ROUND(amount*100) 之间会各舍一边，同一条账差 1 分。
/// 写入后库里只有两位小数，明细显示与月度/筛选合计才是同一本账。
#[test]
fn sub_cent_amounts_are_rounded_once_when_written() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_amount_round_cents");
    init_db().expect("建库失败");

    let cases = [(0.015, 0.02), (2.675, 2.68), (0.125, 0.13)];
    for (i, (raw, expected)) in cases.into_iter().enumerate() {
        let id = add_expense_outcome("支出", "分以下", None, "2026-03-05", raw, None, None, None)
            .expect("按分舍入后是正数，应当能写入");
        let got = get_expense_by_id(id).unwrap().amount;
        assert!(
            (got - expected).abs() < 1e-12,
            "第 {} 条 {raw} 写入后应成为 {expected}（按分），实际 {got}",
            i + 1
        );
    }
    let total = monthly_summary("2026-03").0;
    assert!(
        (total - 2.83).abs() < 1e-9,
        "明细已经是 0.02+2.68+0.13，月度合计也必须正好 2.83，实际 {total}"
    );

    // 编辑路同样按分归一，不能新增走一套、编辑走另一套。
    let id = add_expense("支出", "改金额", None, "2026-04-05", 1.0, None, None, None);
    let mut e = get_expense_by_id(id).unwrap();
    e.amount = 0.125;
    update_expense_outcome(id, &e).expect("0.125 应归一为 0.13 后保存");
    let got = get_expense_by_id(id).unwrap().amount;
    assert!(
        (got - 0.13).abs() < 1e-12,
        "编辑后金额应归一为 0.13，实际 {got}"
    );

    // 分以下四舍五入后为 0 的金额仍是零金额，不能写进去。
    let count = || -> i64 {
        open()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    let before = count();
    let why = add_expense_outcome("支出", "更小", None, "2026-03-05", 0.004, None, None, None)
        .expect_err("0.004 元按分舍入是 0，不该入库");
    assert!(why.contains("0.01"), "要说清最小记账单位是分: {why}");
    assert_eq!(count(), before, "被拒的分以下零金额不许留下任何一行");
}

/// 改一笔被拒时同样分得开：日期不认、类型不合法、那条已经不在了是三种下一步。
///
/// 旧形状只回 `bool`，五种败法在面板上都念成「没更新 #id：写入失败（库被占用或记录
/// 已被删除）」——而最常见的一种是日期框里少打两个零，那句把人支去看一个根本不存在的
/// 库占用。与上面 `add` 那条同族，尺子也共用同一份措辞。
#[test]
fn a_rejected_update_names_which_rule_rejected_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_upd_reasons");
    init_db().expect("建库失败");
    let id = add_expense("支出", "午饭", None, "2026-09-05", 12.5, None, None, None);
    assert!(id > 0, "夹具：先建一条");
    let with = |date: &str, rtype: &str| Expense {
        id,
        rtype: rtype.to_string(),
        item_name: "午饭".to_string(),
        store: None,
        purchase_date: date.to_string(),
        amount: 12.5,
        category: None,
        subcategory: None,
        delivery_date: None,
        record_time: String::new(),
        note: None,
    };
    assert!(
        update_expense_outcome(id, &with("2026-09-06", "支出")).is_ok(),
        "正常的一改该改得动"
    );
    let date_why = update_expense_outcome(id, &with("2026-13-01", "支出"))
        .expect_err("不存在的日子不该写得进");
    assert!(
        date_why.contains("2026-13-01"),
        "要原样念出那个值: {date_why}"
    );
    assert!(
        !date_why.contains("打不开") && !date_why.contains("占用"),
        "日期不认不该说库坏了: {date_why}"
    );
    let type_why = update_expense_outcome(id, &with("2026-09-06", "转账"))
        .expect_err("类型不在允许值里要交回原因");
    assert!(type_why.contains("转账"), "要点名是哪个类型: {type_why}");
    let gone = update_expense_outcome(id + 999_999, &with("2026-09-06", "支出"))
        .expect_err("那一行不在要单独说");
    assert!(
        gone.contains("不在了"),
        "「这一条已经不在了」不许混进写入失败: {gone}"
    );
    // 三条说法互不相同（挡住「所有臂返回同一句」的修法）
    assert_ne!(date_why, type_why, "日期与类型是两种改法: {date_why}");
    assert_ne!(type_why, gone, "类型与「那条不在」是两种改法: {gone}");
    // 对外那条 `update_expense` 的语义不变：失败还是 false（既有调用方照旧）
    assert!(
        !update_expense(id + 999_999, &with("2026-09-06", "支出")),
        "老包装不许变成 true"
    );
}

/// 删除一条记录有三种结局，不许折成一个 bool 还不留日志。
///
/// 旧写法是一条 `open().and_then(execute).map(n| n>0).unwrap_or(false)`：
/// 库打不开、DELETE 被挡、那一行本来就不在，全都是同一个 false，而整条链上
/// 一行日志都没有 —— 面板那句「有 N 条没删成」既查不到原因，也没法告诉用户
/// 该刷新一下（那条其实已经没了）还是该去看磁盘（那条还站着）。
#[test]
fn a_delete_tells_gone_apart_from_refused() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_delete_kinds");
    init_db().expect("建库失败");
    let id = add_expense("支出", "一笔", None, "2026-09-05", 3.0, None, None, None);
    assert!(id > 0, "夹具：先建一条");
    assert!(delete_expense(id), "删得掉时要回 true");
    assert!(
        matches!(try_delete_expense(id), Ok(false)),
        "已经不在的那一条是「执行成功但没删到」，不是错误"
    );

    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_expense_delete BEFORE DELETE ON expenses
             BEGIN SELECT RAISE(ABORT, '夹具：删不动'); END;",
        )
        .unwrap();
    }
    let id2 = add_expense("支出", "第二笔", None, "2026-09-06", 4.0, None, None, None);
    match try_delete_expense(id2) {
        Err(e) => assert!(e.contains("DELETE 失败"), "要说清是哪一步没做成: {e}"),
        Ok(v) => panic!("删不动不许被说成「这一条本来就不在」: Ok({v})"),
    }
    assert!(
        !delete_expense(id2),
        "对外口径仍是 false（宿主的 bool 契约不变）"
    );
    let left: i64 = {
        let conn = open().unwrap();
        conn.query_row("SELECT COUNT(*) FROM expenses WHERE id=?1", [id2], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(
        left, 1,
        "写被挡下时那一行必须还在 —— 这正是它必须与「已经没了」分开的原因"
    );
}

/// 接线腿：写入口不许把"库打不开"静默折成哨兵值。
///
/// 面板与宿主对 -1/false 说的话都指向"写入失败"，可旧代码在这一支一个字都不留，
/// 于是那句提示成了查不到的死路（同 `add_category` 那处，一起钉住这一类）。
#[test]
fn write_doors_say_why_the_database_could_not_be_opened() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for fold in ["Err(_) => return false", "Err(_) => return -1"] {
        assert!(
            !code.contains(fold),
            "又有写入口把「库打不开」静默折成 {fold}：面板的提示会指向一条不存在的日志"
        );
    }
}

/// 分类清单没读全时要交出**原因**并留下日志，不许看着像"用户把分类删光了"。
///
/// 这一头少一个值就等于界面多说一句假话：`accounting_plugin.lua` 的
/// `reset_stale_filters` 拿这份清单判「用户筛的那个分类还在不在」。原先三个失败臂
/// （库打不开 / 语句准备不了 / 某一行整行读不出来）全部折成 `Vec::new()` 且零日志，
/// 于是面板会把用户的筛选条件与弹窗草稿清零，看起来像用户自己删的。
#[test]
fn an_incomplete_category_list_says_so_instead_of_looking_empty() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_cats_partial");
    init_db().expect("建库失败");
    assert!(add_category("收藏", "both", &["充值".to_string()]) > 0);
    assert!(add_category("交通", "expense", &[]) > 0);

    // 读全的那一轮：原因必须是空串 —— 界面只在这一轮才允许校正筛选条件
    let ((cats, gap), logs) = crate::logger::capture_logs(get_all_categories);
    assert!(gap.is_empty(), "读全了不该带原因: {gap}");
    assert!(
        cats.iter().any(|c| c.name == "收藏") && cats.iter().any(|c| c.name == "交通"),
        "夹具应读到这两个分类: {cats:?}"
    );
    assert!(
        !logs.iter().any(|l| l.contains("读取分类清单")),
        "读全了不该出声: {logs:?}"
    );

    // 第一档：某一行整行读不出来（subs 换成非文本值）。
    // 读得出来的那一行照常交出，但这份清单从此不可当完整答案用。
    {
        let conn = open().unwrap();
        conn.execute(
            "UPDATE categories SET subs=?1 WHERE name='收藏'",
            [rusqlite::types::Value::Blob("充值".as_bytes().to_vec())],
        )
        .unwrap();
    }
    let ((cats, gap), logs) = crate::logger::capture_logs(get_all_categories);
    assert!(
        cats.iter().any(|c| c.name == "交通"),
        "读得出来的那一行仍要交出: {cats:?}"
    );
    assert!(
        !cats.iter().any(|c| c.name == "收藏"),
        "读不出来那一行不该凭空出现: {cats:?}"
    );
    assert!(gap.contains("1 行"), "要说清少了几行: {gap}");
    assert!(
        logs.iter()
            .any(|l| l.contains("读取分类清单") && l.contains("行分类整行读不出来")),
        "读不全必须留下日志: {logs:?}"
    );

    // 第二档：整个文件不是数据库（移动盘上的半截文件、被同步盘换成的占位内容）。
    // 这一档连一行都没有，原因照样要交出，且不许与"一个分类都没有"同形。
    crate::db::connection::clear_aux_cache();
    std::fs::write(db_path(), "这不是一个 SQLite 文件").unwrap();
    let ((cats, gap), logs) = crate::logger::capture_logs(get_all_categories);
    assert!(cats.is_empty(), "读不动时不该凭空给出分类: {cats:?}");
    assert!(!gap.is_empty(), "库读不动时原因不能是空串");
    assert!(
        logs.iter().any(|l| l.contains("读取分类清单失败")),
        "库读不动必须留下日志: {logs:?}"
    );
}

/// 三个汇总读数口都不许把「这次读不动」折成一份格式完整的零报告。
///
/// 症状现量：`open()` 失败时月度汇总交回 `0.0 / 0.0 / 0 / []`，面板接着印
/// 「总支出 0.00 / 记录数 0 /（本月暂无分类明细）」；分类盈亏与细分盈亏同理，
/// 交回空 `Vec` 后写「总投入 0.00 总赚取 0.00」加一句「（暂无数据）」。
/// 那两句都是关于用户账本的**结论**，而这一次什么都没读到 —— 隔壁列表同一帧还写着「共 N 条」。
#[test]
fn a_summary_that_could_not_be_read_says_so_instead_of_printing_zero() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_summary_gap");
    init_db().expect("建库失败");
    assert!(add_category("餐饮", "expense", &[]) > 0);
    assert!(
        add_expense(
            "支出",
            "午饭",
            None,
            "2026-08-01",
            12.5,
            Some("餐饮"),
            None,
            None
        ) > 0,
        "夹具：当月记一笔"
    );

    // 第一档：读全。三个口的原因都必须是空串，数照常给。
    let (exp, inc, cnt, cats, gap) = monthly_summary_detail("2026-08");
    assert!(gap.is_empty(), "读全了不该带原因: {gap}");
    assert_eq!((exp, inc, cnt), (12.5, 0.0, 1), "{exp} {inc} {cnt}");
    assert_eq!(cats.len(), 1, "夹具: {cats:?}");
    let (rows, gap2) = category_profit_loss();
    assert!(gap2.is_empty() && rows.len() == 1, "{gap2} {rows:?}");
    let (srows, gap3) = subcategory_profit_loss("餐饮");
    assert!(gap3.is_empty(), "读全了不该带原因: {gap3}");
    assert_eq!(
        srows.iter().map(|(n, ..)| n.as_str()).collect::<Vec<_>>(),
        vec!["(未分细类)"],
        "没填子分类的那一笔该并进 (未分细类): {srows:?}"
    );

    // 第二档：某一行的名字列是坏值（`category` 是动态类型列，塞 BLOB 就让它读不出来）。
    // 读得出的合计仍要交出，但这份清单是残缺的 —— 不许被念成「这个分类没了」。
    {
        let conn = open().unwrap();
        conn.execute(
            "UPDATE expenses SET category=?1",
            [rusqlite::types::Value::Blob(vec![1u8, 2, 3])],
        )
        .unwrap();
    }
    let ((exp2, _, _, cats2, gap4), logs) =
        crate::logger::capture_logs(|| monthly_summary_detail("2026-08"));
    assert!(
        gap4.contains("有一行读不出来"),
        "分类明细少一行要说出来: {gap4}"
    );
    assert!(
        cats2.is_empty(),
        "读不出名字的那行不该凭空编一个名字: {cats2:?}"
    );
    assert_eq!(exp2, 12.5, "合计那一读没坏，就照常交出: {exp2}");
    assert!(
        logs.iter()
            .any(|l| l.contains("记账读数（月度汇总）没读全") && l.contains("不是结论")),
        "没读全必须留日志: {logs:?}"
    );
    let (rows2, gap5) = category_profit_loss();
    assert!(gap5.contains("有一行读不出来"), "{gap5}");
    assert!(rows2.is_empty(), "{rows2:?}");

    // 第三档：整个文件不是数据库（半截文件 / 被同步盘换成的占位内容）。
    crate::db::connection::clear_aux_cache();
    let _ = std::fs::write(db_path(), "这不是一个 SQLite 文件");
    let (_, _, _, _, gap6) = monthly_summary_detail("2026-08");
    assert!(
        gap6.contains("打不开") || gap6.contains("读不出来"),
        "{gap6}"
    );
    let (_, gap7) = category_profit_loss();
    assert!(!gap7.is_empty(), "库读不动时分类盈亏的原因不能是空串");
    let (_, gap8) = subcategory_profit_loss("餐饮");
    assert!(!gap8.is_empty(), "库读不动时细分盈亏的原因不能是空串");
}

/// 读不出来时，不许把整列子分类覆盖成"只剩刚加的那一个"。
///
/// `subs` 为 NULL（旧库可空列 / 手改）不能被当成"读不出来"：按非 Option 的 String
/// 读会让整行解码失败，这个分类从清单里消失、连增删改都拒绝它。NULL 应读成"没有子分类"；
/// 真正的非文本坏值（BLOB）仍按 Unreadable 处理（整列覆盖会丢数据，必须拒绝）。
/// 造一张旧版"可空 subs"的分类表来触发，因为 init_db 建的是 NOT NULL DEFAULT '[]'。
#[test]
fn null_subs_is_read_as_no_subcategories() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_null");
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TABLE categories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                type TEXT NOT NULL DEFAULT 'both',
                subs TEXT
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO categories (name,type,subs) VALUES ('旧分类','both',NULL)",
            [],
        )
        .unwrap();
    }
    // 列表面：这一行必须在，subs 读成空清单
    let cats = get_all_categories().0;
    let c = cats
        .iter()
        .find(|c| c.name == "旧分类")
        .expect("NULL subs 的分类不能从清单里消失");
    assert!(c.subs.is_empty(), "NULL 要当成没有子分类: {:?}", c.subs);
    // 读写面：read_subs 要把 NULL 当 Present(空)，而不是 Unreadable（否则增删改全被拒）
    let conn = open().unwrap();
    match read_subs(&conn, "旧分类") {
        SubsRead::Present(v) => assert!(v.is_empty(), "NULL 当没有子分类"),
        SubsRead::MissingCategory => panic!("分类明明在，不能说没有"),
        SubsRead::Unreadable(e) => panic!("NULL 不该被读成读不出来: {e}"),
    }
}

/// 这三个调用点接下来写的都是 `UPDATE categories SET subs=<整列>` —— 覆盖而不是追加。
/// 旧写法把 `SELECT subs` 包成 `.unwrap_or_default()`，于是"读不出来"与"这个分类没有
/// 子分类"是同一个答案：`add_subcategory` 拿到空清单、加上一个、整列写回去、回一句
/// 「添加成功」—— 用户当年排好的子分类全没了。另外两个（改名/删除）因为后面还有一道
/// "清单里找不到"的检查，坏的是一个错消息而不是丢数据，这次一并分开。
#[test]
fn an_unreadable_subs_column_is_not_treated_as_an_empty_one() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_unreadable");
    init_db().expect("建库失败");
    assert!(
        add_category("收藏", "both", &["充值".to_string(), "道具".to_string()],) > 0,
        "夹具：先建一个带子分类的分类"
    );
    // `subs` 这一列是动态类型的：换成非文本值就能让"读出来"这一步稳定失败，
    // 这就是页面坏了 / 库被握着那一类形态的最小可复现版本
    {
        let conn = open().unwrap();
        conn.execute(
            "UPDATE categories SET subs=?1 WHERE name='收藏'",
            [rusqlite::types::Value::Blob(
                "充值,道具".as_bytes().to_vec(),
            )],
        )
        .unwrap();
    }

    let (ok, msg) = add_subcategory("收藏", "新手村");
    assert!(!ok, "读不出来时不能报成功：{msg}");
    assert!(msg.contains("失败"), "要说清是这一步读不出来: {msg}");
    let raw: Vec<u8> = {
        let conn = open().unwrap();
        conn.query_row("SELECT subs FROM categories WHERE name='收藏'", [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(
        raw,
        "充值,道具".as_bytes().to_vec(),
        "读失败之后整列被覆盖 = 用户当年的子分类没了"
    );

    // 「分类不存在」与「读不出来」是两件事，得各说各的
    let (ok2, msg2) = add_subcategory("没有这个分类", "随便");
    assert!(
        !ok2 && msg2.contains("不存在"),
        "缺分类不许被说成读不动，反之也不行: {msg2}"
    );
}

/// `[]` 是 `subs` 列的"没有子分类"哨兵：读侧会把它滤掉。入口不拦的话，
/// 添加会回「成功」、库里落一串看不见的值，之后改名/删除都说"不存在"。
#[test]
fn the_empty_sentinel_cannot_be_added_or_renamed_to() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_subs_sentinel");
    init_db().expect("建库失败");
    assert!(add_category("收藏", "both", &["充值".to_string()]) > 0);

    let (ok, msg) = add_subcategory("收藏", "[]");
    assert!(!ok, "哨兵名被当成真子分类写进去了");
    assert!(msg.contains("[]"), "要说清是哪个名字不能用: {msg}");
    assert!(
        !get_subcategories("收藏").iter().any(|s| s == "[]"),
        "被拒之后清单里不该多出任何东西"
    );

    let (ok, msg) = update_subcategory("收藏", "充值", " [] ");
    assert!(!ok, "改名成哨兵同样会让这一项从清单里消失");
    assert!(msg.contains("[]"), "要说清是哪个名字不能用: {msg}");
    assert_eq!(
        get_subcategories("收藏"),
        vec!["充值".to_string()],
        "被拒的改名不许动原名字"
    );
}

/// 「条数是真的、明细读不出来」时，返回值不许把条数一起归零。
///
/// 面板按 `total` 写「共 N 条」、还拿它算页码；把 N 变成 0 等于对用户说
/// "你一条记录都没有"，而记录全在库里 —— 那是比"这一页暂时列不出行"更坏的一句假话。
/// 这一支的矛盾交给日志说清楚。
#[test]
fn a_page_whose_rows_cannot_be_read_keeps_the_count_it_verified() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_page_no_column");
    {
        let conn = open().unwrap();
        // 一张少了 `delivery_date` 的旧表：COUNT 照样能跑，点名 11 列的明细查询准备不过
        conn.execute_batch(
            "CREATE TABLE expenses (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                type TEXT NOT NULL DEFAULT '支出',
                item_name TEXT NOT NULL,
                store TEXT,
                purchase_date TEXT NOT NULL,
                amount REAL NOT NULL,
                category TEXT,
                subcategory TEXT,
                record_time TEXT NOT NULL,
                note TEXT
             );
             INSERT INTO expenses (item_name, purchase_date, amount, record_time)
             VALUES ('一笔','2026-09-05',3.0,'2026-09-05 10:00:00');",
        )
        .unwrap();
    }
    let (records, total, gap) = get_expenses_page(1, 20, None, None, None, None, None);
    assert!(
        records.is_empty(),
        "这张表读不出明细（少一列），不该硬凑出行来"
    );
    assert_eq!(
        total, 1,
        "COUNT 查证过的条数不许被归零：那等于对用户说「你一条记录都没有」"
    );
    assert!(
        !gap.is_empty(),
        "明细这一页读不出来必须交回 gap，否则面板只会摆一张空表: {gap:?}"
    );
}

/// 库整个打不开时，分页读数必须把原因交出来（`gap`），而不是 `(空, 0)`。
///
/// 面板拿 `(空, 0)` 会画成「共 0 条」—— 与"真的没有记录"是同一句话，而库里一条没少。
#[test]
fn an_unopenable_accounting_db_is_a_gap_not_an_empty_page() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("acc_page_unopenable");
    // 在本该是库文件的位置放一个目录：SQLite 打不开它（盘满/占位文件同一档的确定造法）。
    let db = db_path();
    std::fs::create_dir_all(&db).unwrap();
    let (records, total, gap) = get_expenses_page(1, 20, None, None, None, None, None);
    assert!(records.is_empty());
    assert_eq!(total, 0);
    assert!(!gap.is_empty(), "读不出来必须说出来");
    assert!(gap.contains("打不开"), "要说清是库打不开: {gap}");
}

/// 接线腿：两条读路不许再把错误整个吞掉换成"没有记录"。
///
/// 空列表在面板上渲染成「（暂无数据）」，与"我把记录删光了"长得一样；
/// 库被握着 / 页坏了 / 临时目录读不动都会走成那句话，旧代码一个字都不留。
#[test]
fn the_read_paths_say_why_the_records_could_not_be_read() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    for head in [
        "pub fn get_all_expenses(",
        "pub fn get_expenses_page(",
        "pub fn get_expenses_page_q(",
    ] {
        let at = prod.find(head).unwrap_or_else(|| panic!("{head} 不见了"));
        let rest = &prod[at..];
        let end = rest.find("\n}\n").expect("函数切不出来");
        let code: String = rest[..end]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code.contains("Err(_)"),
            "{head} 里还有把错误整个吞掉的臂：读不出来与「没有记录」必须是两件事"
        );
    }
}

/// 回归（第 23 轮）：`add_category` 撞重名时 `INSERT OR IGNORE` 整条忽略，紧接着
/// 回读 id 却拿到**已存在那一条**的 id（> 0）⇒ 面板报"分类 [x] 已添加"，而这次传的
/// `ctype` / `subs` 一个字都没落库。与 `update_category` 的"已存在"同口径。
#[test]
fn add_category_does_not_claim_a_duplicate_was_added() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_dup_cat");
    init_db().expect("建库失败");
    assert!(add_category("食品", "expense", &[]) > 0);
    assert_eq!(
        add_category("食品", "income", &["早餐".to_string()]),
        -1,
        "重名不能回一个已存在记录的 id"
    );
    // 原来的那条不能被这次"添加"改掉
    assert_eq!(ctype_of("食品"), "expense", "重名那次传的 income 不该落库");
    assert!(
        get_subcategories("食品").is_empty(),
        "重名那次传的 subs 不该落库"
    );
    // 反向腿：换个名字照常建
    assert!(add_category("交通", "expense", &[]) > 0);
}

/// 概览：分单位合计、缺月补零、分类只留支出、最大一笔、已过天数。
///
/// 这一条钉的是统计子页那四样读数的算术：0.1+0.2+0.3 逐条 REAL 相加会漂成
/// 0.6000000000000001，而界面那三行数字用的是这里的结果。
#[test]
fn overview_sums_cents_fills_months_and_reports_the_biggest_record() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_overview");
    init_db().expect("建库失败");
    for (amount, cat) in [(0.1, "食品"), (0.2, "食品"), (0.4, "交通")] {
        assert!(
            add_expense(
                "支出",
                "小事",
                None,
                "2026-03-05",
                amount,
                Some(cat),
                None,
                None
            ) > 0
        );
    }
    assert!(
        add_expense(
            "收入",
            "工资",
            None,
            "2026-03-06",
            100.0,
            Some("工资收入"),
            None,
            None
        ) > 0
    );
    assert!(add_expense("支出", "一月", None, "2026-01-02", 5.0, None, None, None) > 0);

    let (ov, gap) = overview("2026-03", 4);
    let ov = ov.expect("概览该读得出来");
    assert_eq!(gap, "", "读全了不许留保留: {gap}");
    assert_eq!(ov.ym, "2026-03");
    assert!(
        (ov.expense - 0.7).abs() < 1e-9,
        "按分求和后应是 0.70，实得 {}",
        ov.expense
    );
    assert!((ov.income - 100.0).abs() < 1e-9, "实得 {}", ov.income);
    assert_eq!(ov.count, 4);

    // 近 4 个月：2025-12 … 2026-03，缺月补零、升序
    let ym: Vec<&str> = ov.months.iter().map(|m| m.ym.as_str()).collect();
    assert_eq!(ym, ["2025-12", "2026-01", "2026-02", "2026-03"]);
    assert_eq!(ov.months[0].expense, 0.0);
    assert!((ov.months[1].expense - 5.0).abs() < 1e-9);
    assert_eq!(ov.months[2].expense, 0.0);
    assert!((ov.months[3].expense - 0.7).abs() < 1e-9);

    // 分类排行只收支出 > 0 的；收入分类留在盈亏表里
    let cats: Vec<&str> = ov.cats.iter().map(|c| c.category.as_str()).collect();
    assert_eq!(cats, ["交通", "食品"], "按支出降序，收入分类不进榜");
    assert!((ov.cats[0].expense - 0.4).abs() < 1e-9);
    assert!((ov.cats[1].expense - 0.3).abs() < 1e-9);

    let max = ov.max_expense.expect("该有最大一笔");
    assert_eq!(max.item, "小事");
    assert!((max.amount - 0.4).abs() < 1e-9);
    assert_eq!(max.date, "2026-03-05");
    assert_eq!(ov.month_days, 31);
    assert_eq!(ov.days, 31, "历史月按整月算已过天数");
}

/// 当月按今天几号算"已过天数"，未来月是 0（日均不许除零）。
#[test]
fn overview_days_are_elapsed_this_month_and_zero_in_the_future() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_overview_days");
    init_db().expect("建库失败");
    let today = chrono::Local::now().date_naive();
    let cur = today.format("%Y-%m").to_string();
    let (ov, _) = overview(&cur, 1);
    let ov = ov.expect("本月");
    assert_eq!(ov.days, chrono::Datelike::day(&today));

    let next = today
        .checked_add_months(chrono::Months::new(1))
        .expect("下个月")
        .format("%Y-%m")
        .to_string();
    let (ov, gap) = overview(&next, 1);
    let ov = ov.expect("未来月也要给读数");
    assert_eq!(gap, "");
    assert_eq!(ov.days, 0, "未来月一天都没过");
    assert_eq!(ov.expense, 0.0);
    assert!(ov.max_expense.is_none(), "没有支出时不许编一笔");
}

/// 月份写法认不出来：整份不可用，只交原因，绝不交一份零报告。
#[test]
fn overview_rejects_an_unreadable_month() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_overview_month");
    init_db().expect("建库失败");
    let (ov, gap) = overview("上个月", 12);
    assert!(ov.is_none(), "认不出来的月份不许给数");
    assert!(gap.contains("认不出来"), "{gap}");
}

/// 分页查询：类型白名单、金额排序，且未知类型不静默。
#[test]
fn page_query_filters_by_type_and_sorts_by_amount() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_page_query");
    init_db().expect("建库失败");
    for (kind, item, amount) in [
        ("支出", "小的", 10.0),
        ("支出", "大的", 90.0),
        ("收入", "工资", 5.0),
    ] {
        assert!(add_expense(kind, item, None, "2026-03-05", amount, None, None, None) > 0);
    }

    let income = PageQuery {
        rtype: Some("收入".into()),
        ..PageQuery::default()
    };
    let (rows, total, gap) = get_expenses_page_q(&income);
    assert_eq!(total, 1);
    assert_eq!(gap, "");
    assert_eq!(rows[0].item_name, "工资");

    // 不认识的值：这一次不按类型筛，但必须说出来（不许假装筛过了）
    let bogus = PageQuery {
        rtype: Some("转账".into()),
        ..PageQuery::default()
    };
    let (_, total, gap) = get_expenses_page_q(&bogus);
    assert_eq!(total, 3);
    assert!(gap.contains("不在允许值里"), "{gap}");

    let desc = PageQuery {
        sort: Sort::AmountDesc,
        page_size: 10,
        ..PageQuery::default()
    };
    let (rows, _, _) = get_expenses_page_q(&desc);
    assert_eq!(rows[0].amount, 90.0, "金额降序第一行要是最大一笔");
    let asc = PageQuery {
        sort: Sort::AmountAsc,
        page_size: 10,
        ..PageQuery::default()
    };
    let (rows, _, _) = get_expenses_page_q(&asc);
    assert_eq!(rows[0].amount, 5.0);

    // 老形状与结构化那条等价（既有调用方一行都不用改）
    let (old_rows, old_total, _) = get_expenses_page(1, 10, None, None, None, None, None);
    assert_eq!(old_total, 3);
    assert_eq!(old_rows.len(), 3);
}

/// 合计与列表共用同一份 WHERE：条数与金额必须是同一次筛选的结果。
#[test]
fn filter_totals_uses_the_same_filters_as_the_page() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_totals");
    init_db().expect("建库失败");
    assert!(add_category("合计餐饮", "expense", &[]) > 0);
    for amount in [10.0, 20.0] {
        assert!(
            add_expense(
                "支出",
                "午饭",
                None,
                "2026-03-05",
                amount,
                Some("合计餐饮"),
                None,
                None
            ) > 0
        );
    }
    assert!(add_expense("支出", "别的", None, "2026-03-05", 70.0, None, None, None) > 0);
    assert!(add_expense("收入", "工资", None, "2026-03-05", 100.0, None, None, None) > 0);

    let q = PageQuery {
        category: Some("合计餐饮".into()),
        ..PageQuery::default()
    };
    let (expense, income, count, gap) = filter_totals(&q);
    assert_eq!(gap, "");
    assert_eq!(count, 2);
    assert!((expense - 30.0).abs() < 1e-9, "实得 {expense}");
    assert_eq!(income, 0.0);
    let (_, total, _) = get_expenses_page_q(&q);
    assert_eq!(total, count, "列表条数与合计条数必须是同一份筛选");

    // 类型也跟着筛：只看收入时，支出合计是 0
    let q = PageQuery {
        rtype: Some("收入".into()),
        ..PageQuery::default()
    };
    let (expense, income, count, _) = filter_totals(&q);
    assert_eq!(count, 1);
    assert_eq!(expense, 0.0);
    assert!((income - 100.0).abs() < 1e-9);
}

/// 「未分类」是筛选栏里的一等公民：与分组用的是同一个 COALESCE 表达式。
#[test]
fn the_unclassified_bucket_is_filterable_like_a_category() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_unclassified");
    init_db().expect("建库失败");
    assert!(add_expense("支出", "没分类", None, "2026-03-05", 3.0, None, None, None) > 0);
    assert!(
        add_expense(
            "支出",
            "有分类",
            None,
            "2026-03-05",
            4.0,
            Some("食品饮料"),
            None,
            None
        ) > 0
    );

    let q = PageQuery {
        category: Some("(未分类)".into()),
        ..PageQuery::default()
    };
    let (rows, total, gap) = get_expenses_page_q(&q);
    assert_eq!(gap, "");
    assert_eq!(total, 1, "只该命中没分类的那一条");
    assert_eq!(rows[0].item_name, "没分类");
    let (expense, _, count, _) = filter_totals(&q);
    assert_eq!(count, 1);
    assert!((expense - 3.0).abs() < 1e-9);
}

/// 盈亏表的时间范围：两端都含，分类表与细分表走同一把尺子。
///
/// 改造前这两张表只有"全时段"一档（面板里的文字报表），想问"这个月哪个分类在亏"
/// 只能自己心算。范围沿用列表筛选那一套字符串比较，于是"从 1 号到 31 号"必须把
/// 两端那两笔都算进去；细分表按**展示表达式**匹配分类，下钻「(未分类)」也成立。
#[test]
fn profit_range_includes_both_ends_and_filters_both_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_profit_range");
    init_db().expect("建库失败");
    assert!(
        add_category(
            "范围餐饮",
            "expense",
            &["午餐".to_string(), "晚餐".to_string()]
        ) > 0
    );
    let day = |d: &str, amount: f64, sub: &str, rtype: &str| {
        assert!(
            add_expense(
                rtype,
                "范围一笔",
                None,
                d,
                amount,
                Some("范围餐饮"),
                Some(sub),
                None
            ) > 0
        );
    };
    // 一月两端各一笔（含边界）、二月一笔当对照；一笔收入用来钉"赚取"那一列
    day("2026-01-01", 10.0, "午餐", "支出");
    day("2026-01-31", 20.0, "晚餐", "支出");
    day("2026-02-01", 100.0, "午餐", "支出");
    day("2026-01-15", 5.0, "午餐", "收入");

    let (all, gap) = category_profit_loss_range("", "");
    assert!(gap.is_empty(), "读全了不该带原因: {gap}");
    let row = all
        .iter()
        .find(|(n, ..)| n == "范围餐饮")
        .expect("全时段该有这一行");
    assert_eq!(
        (row.1, row.2, row.3),
        (130.0, 5.0, 4),
        "全时段要算四笔: {row:?}"
    );

    let (jan, gap) = category_profit_loss_range("2026-01-01", "2026-01-31");
    assert!(gap.is_empty(), "读全了不该带原因: {gap}");
    let row = jan
        .iter()
        .find(|(n, ..)| n == "范围餐饮")
        .expect("一月该有这一行");
    assert_eq!(
        (row.1, row.2, row.3),
        (30.0, 5.0, 3),
        "1 号与 31 号那两笔都要算进去: {row:?}"
    );

    // 手写日期不补零也认（尺子与列表筛选同一把）
    let (loose, _) = category_profit_loss_range("2026-1-1", "2026-1-31");
    assert_eq!(loose, jan, "不补零的写法该收成同一份数");

    // 细分表：同一个范围，两笔支出分别在午餐/晚餐，收入那笔进午餐
    let (subs, gap) = subcategory_profit_loss_range("范围餐饮", "2026-01-01", "2026-01-31");
    assert!(gap.is_empty(), "读全了不该带原因: {gap}");
    let lunch = subs
        .iter()
        .find(|(n, ..)| n == "午餐")
        .expect("该有午餐这一行");
    assert_eq!((lunch.1, lunch.2, lunch.3), (10.0, 5.0, 2), "{lunch:?}");
    let dinner = subs
        .iter()
        .find(|(n, ..)| n == "晚餐")
        .expect("该有晚餐这一行");
    assert_eq!((dinner.1, dinner.2, dinner.3), (20.0, 0.0, 1), "{dinner:?}");
    assert!(
        !subs.iter().any(|(n, ..)| n == "(未分细类)"),
        "两笔都写了子分类: {subs:?}"
    );

    // 空串 = 全时段：老的两参口与新口必须同一份数（改造前那份报表不许悄悄变）
    let legacy = category_profit_loss();
    assert_eq!(legacy.0, all, "零参调用要等于全时段");
}

/// 认不出来的日期不许折进"没读全"。
///
/// 面板拿到 gap 就把整张表藏起来（"这一次不给合计"），而一个写错的日期不该让
/// 读得出来的账从屏上消失 —— 这里钉的是"只留 warn、按不限处理"，与列表筛选
/// 那套"失效的那一条单独说"一致。
#[test]
fn a_junk_profit_date_does_not_become_a_read_gap() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_profit_junk_date");
    init_db().expect("建库失败");
    assert!(
        add_expense(
            "支出",
            "两笔之一",
            None,
            "2026-04-01",
            8.0,
            None,
            None,
            None
        ) > 0
    );
    assert!(
        add_expense(
            "支出",
            "两笔之二",
            None,
            "2026-04-02",
            2.0,
            None,
            None,
            None
        ) > 0
    );

    // 两端都认不出来 ⇒ 按"不限"算，且 gap 必须是空串（面板据此照常摆表）
    let (rows, gap) = category_profit_loss_range("昨天", "不是日期");
    assert!(gap.is_empty(), "坏日期不是读不动: {gap}");
    let row = rows
        .iter()
        .find(|(n, ..)| n == "(未分类)")
        .expect("两笔没分类的记录该并成一行");
    assert_eq!((row.1, row.3), (10.0, 2), "{row:?}");

    // 只认出来一端：那一端照常生效
    let (rows, gap) = category_profit_loss_range("昨天", "2026-04-01");
    assert!(gap.is_empty(), "{gap}");
    let row = rows
        .iter()
        .find(|(n, ..)| n == "(未分类)")
        .expect("该有 (未分类) 那一行");
    assert_eq!(
        (row.1, row.3),
        (8.0, 1),
        "上界那端的 4 月 1 日要生效: {row:?}"
    );
}

/// 删分类时历史记录的去向：保留旧名 / 改未分类 / 改到别的分类。
///
/// 改造前面板只有一条路（只删分类行）：被删的名字从下拉里消失，那批账再也改不回来。
/// 三种去向都得真的落到账上；分类行本来就不在时，迁移必须整笔回滚。
#[test]
fn deleting_a_category_can_keep_move_or_unclassify_its_records() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_delete_migrate");
    init_db().expect("建库失败");
    let mk = |cat: &str, sub: Option<&str>, item: &str| {
        assert!(add_expense("支出", item, None, "2026-01-05", 10.0, Some(cat), sub, None) > 0);
    };
    add_category("迁移甲", "expense", &["午餐".to_string()]);
    add_category("迁移乙", "expense", &[]);
    add_category("迁移丙", "expense", &[]);
    add_category("迁移丁", "expense", &[]);
    mk("迁移甲", Some("午餐"), "保留档一");
    mk("迁移甲", Some("午餐"), "保留档二");
    mk("迁移乙", None, "未分类档");
    mk("迁移丙", None, "迁移档");

    assert_eq!(
        category_record_count("迁移甲"),
        (2, String::new()),
        "删之前要数得清这类下面有几条"
    );
    assert_eq!(category_record_count("没有这个分类").0, 0);

    // ① 保留旧名：只删分类行，记录一个字不动（老行为）
    let (ok, why) = delete_category_with("迁移甲", CategoryDeleteMode::Keep);
    assert!(ok, "{why}");
    let (rows, total, _) = get_expenses_page(1, 50, Some("迁移甲"), None, None, None, None);
    assert_eq!(total, 2, "保留旧名时记录照旧在: {rows:?}");
    assert!(
        rows.iter().all(|r| r.category.as_deref() == Some("迁移甲")),
        "记录的分类名不该被改: {rows:?}"
    );

    // ② 改成未分类：category/subcategory 都置空，能按「(未分类)」筛出来
    let (ok, why) = delete_category_with("迁移乙", CategoryDeleteMode::Unclassified);
    assert!(ok, "{why}");
    let (rows, total, _) = get_expenses_page(1, 50, Some("(未分类)"), None, None, None, None);
    assert_eq!(total, 1, "该只剩迁移乙那一条变成未分类: {rows:?}");
    assert_eq!(rows[0].item_name, "未分类档");
    assert!(rows[0].category.is_none());

    // ③ 改到别的分类：分类换成目标、子分类清空
    let (ok, why) = delete_category_with("迁移丙", CategoryDeleteMode::Move("迁移丁".into()));
    assert!(ok, "{why}");
    let (rows, total, _) = get_expenses_page(1, 50, Some("迁移丁"), None, None, None, None);
    assert_eq!(total, 1, "迁移档该落在目标分类里: {rows:?}");
    assert_eq!(rows[0].item_name, "迁移档");
    assert!(rows[0].subcategory.is_none(), "子分类要清空");

    // 目标不存在 / 目标就是自己：拒绝，且一条记录都不许动
    add_category("迁移戊", "expense", &[]);
    mk("迁移戊", None, "戊档");
    let (ok, why) = delete_category_with("迁移戊", CategoryDeleteMode::Move("没这个分类".into()));
    assert!(!ok, "目标分类不存在要拒");
    assert!(why.contains("不存在"), "{why}");
    let (ok, _) = delete_category_with("迁移戊", CategoryDeleteMode::Move("迁移戊".into()));
    assert!(!ok, "目标不能是它自己");
    let (_, total, _) = get_expenses_page(1, 50, Some("迁移戊"), None, None, None, None);
    assert_eq!(total, 1, "被拒的删除一条记录都不许动");
    assert!(get_all_categories().0.iter().any(|c| c.name == "迁移戊"));

    // 分类行已经不在、账上还挂着这个名字：迁移要整笔回滚（绝不"账改了、分类没删"）
    {
        let conn = open().unwrap();
        conn.execute("DELETE FROM categories WHERE name='迁移戊'", [])
            .unwrap();
    }
    let (ok, why) = delete_category_with("迁移戊", CategoryDeleteMode::Unclassified);
    assert!(!ok, "分类行不在要如实说");
    assert!(why.contains("不存在"), "{why}");
    let (rows, total, _) = get_expenses_page(1, 50, Some("迁移戊"), None, None, None, None);
    assert_eq!(total, 1, "回滚之后记录还在原分类: {rows:?}");
    assert_eq!(rows[0].category.as_deref(), Some("迁移戊"));
}

/// 「全部」「(未分类)」是筛选/展示的保留值，不是普通名字：建出来会让筛选永远
/// 把它当“不限定/未分类”，子分类清单与下拉也查不到；写入入口必须在建/改名时就拒。
#[test]
fn reserved_filter_labels_cannot_become_categories_or_subcategories() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_reserved_names");
    init_db().expect("建库失败");
    assert!(add_category("食品", "expense", &["午餐".to_string()]) > 0);

    for name in ["全部", "(未分类)"] {
        let (id, why) = add_category_outcome(name, "expense", &[]);
        assert!(id < 0, "保留名 [{name}] 不能被建成分分类");
        assert!(why.contains("保留"), "拒绝要说明它是保留值: {why}");
        assert_eq!(add_category(name, "expense", &[]), -1);
        let (ok, why) = update_category("食品", name, None);
        assert!(!ok, "也不能把已有分类改名成保留名 [{name}]");
        assert!(why.contains("保留"), "改名校验要带原因: {why}");
        assert_eq!(
            category_type(name),
            CategoryType::Absent,
            "拒绝后库里不应多出保留名"
        );
    }
    assert!(!add_subcategory("食品", "全部").0, "子分类也不能叫「全部」");
    assert!(
        !add_subcategory("食品", "全部").1.is_empty(),
        "拒绝子分类保留名要给出可展示原因"
    );
    let (ok, why) = update_subcategory("食品", "午餐", "全部");
    assert!(!ok, "已有子分类也不能改名成「全部」: {why}");
    assert!(why.contains("保留"), "子分类改名拒绝也要说明原因: {why}");

    // 正常名字仍能建/改，证明不是把所有名字一刀切
    assert!(add_category("交通", "expense", &[]) > 0);
    let (ok, _) = update_category("交通", "出行", None);
    assert!(ok);
    assert!(add_subcategory("出行", "地铁").0);
    let (ok, _) = update_subcategory("出行", "地铁", "公交");
    assert!(ok);
}

/// 名称是必填：只打空格的 item_name 能骗过 `is_empty()`，落库后成为列表/导出里
/// 只剩金额的无名账。宿主写入口（插件可直接调）与更新入口都按 trim 后为空拒绝，
/// 存进去的名字去掉首尾空白。
#[test]
fn blank_item_names_are_refused_at_host_write_and_update() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_blank_names");
    init_db().expect("建库失败");
    let count = || -> i64 {
        open()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    for blank in ["", "   ", " \t "] {
        let why = add_expense_outcome("支出", blank, None, "2026-09-05", 12.5, None, None, None)
            .expect_err("空白名称不该写得进");
        assert!(
            why.contains("名称") && why.contains("不能为空"),
            "原因要说明名称不能为空: {why}"
        );
    }
    assert_eq!(count(), 0, "被拒的空白名不许留下无名账");

    let id = add_expense_outcome(
        "支出",
        "  午饭  ",
        None,
        "2026-09-05",
        12.5,
        None,
        None,
        None,
    )
    .expect("正常名称应当写得进");
    assert_eq!(
        get_expense_by_id(id).unwrap().item_name,
        "午饭",
        "首尾空白要去掉再存，界面/导出看到的名字与提示一致"
    );

    let mut e = get_expense_by_id(id).unwrap();
    e.item_name = "   ".to_string();
    let why = update_expense_outcome(id, &e).expect_err("编辑成空白名也要拒");
    assert!(why.contains("名称") && why.contains("不能为空"), "{why}");
    assert_eq!(
        get_expense_by_id(id).unwrap().item_name,
        "午饭",
        "被拒的更新不许把原名称改成空白"
    );
}

/// 巨大的有限金额（1e17）能过 `is_finite`/`> 0`，但按分 CAST 到 i64 会饱和、
/// 两条同额 SUM 还会整数溢出让整月合计读不出来。写入口直接按单条上限拒绝，
/// 上限内的金额照常可存且月度合计与明细一致。
#[test]
fn absurd_amounts_are_refused_so_cent_totals_cannot_overflow() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("acc_amount_cap");
    init_db().expect("建库失败");
    let count = || -> i64 {
        open()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM expenses", [], |r| r.get(0))
            .unwrap()
    };
    for huge in [1.0e17, 1.0e308] {
        let why = add_expense_outcome("支出", "大额", None, "2026-09-05", huge, None, None, None)
            .expect_err("超过单条上限的金额不该写得进");
        assert!(
            why.contains("超过单条上限"),
            "被拒原因要点明金额上限，不能只说写入失败: {why}"
        );
    }
    assert_eq!(count(), 0, "被拒的超大金额不许留下任何一行");

    // 上限本身允许：两条上限金额相加 20 亿元 = 2e11 分，远在 i64 内，月度合计精确。
    let a = add_expense_outcome(
        "支出",
        "大额一",
        None,
        "2026-09-05",
        MAX_EXPENSE_AMOUNT,
        None,
        None,
        None,
    )
    .expect("上限金额应当允许写入");
    let b = add_expense_outcome(
        "支出",
        "大额二",
        None,
        "2026-09-06",
        MAX_EXPENSE_AMOUNT,
        None,
        None,
        None,
    )
    .expect("第二条上限金额也应当允许");
    assert!(a > 0 && b > 0);
    let (expense, income) = monthly_summary("2026-09");
    assert_eq!(
        expense,
        2.0 * MAX_EXPENSE_AMOUNT,
        "两条上限金额的月度支出合计应为 20 亿元（按分整数相加，不饱和/不溢出）"
    );
    assert_eq!(income, 0.0);

    // 编辑成超大金额同样拒绝，原值保留。
    let mut e = get_expense_by_id(a).unwrap();
    e.amount = 1.0e17;
    let why = update_expense_outcome(a, &e).expect_err("改成超大金额也要拒");
    assert!(why.contains("超过单条上限"), "{why}");
    assert_eq!(
        get_expense_by_id(a).unwrap().amount,
        MAX_EXPENSE_AMOUNT,
        "被拒的更新不许改动原金额"
    );
}
