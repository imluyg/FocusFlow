//! 汇总读数：月度汇总、分类/细分盈亏、日期跨度与最近 N 天。
//! 从 `accounting/mod.rs` 抽出（O1.2 生产段按域拆，逻辑未改）。

use super::*;

/// 汇总类读数的「这份数能不能当完整答案」：空串 = 每一个数都读出来了。
///
/// 三个读数口（月度汇总、分类盈亏、细分盈亏）共用这一个通道，因为面板拿到零与空列表时
/// 说的是同一句话 —— 「这个月没花钱」「（暂无数据）」，而那一次可能什么都没读到。
/// 口径与上一轮的 `get_all_categories`、本文件的 `collect_expenses` 一致：读不出来的
/// 那一部分必须点名，不许折进一份格式完整的报告里。
#[derive(Default)]
struct ReadGaps(Vec<String>);

impl ReadGaps {
    fn push(&mut self, why: impl Into<String>) {
        self.0.push(why.into());
    }

    /// 收口：读全了交空串；没读全就留一条 error 并交出那句话，让调用方据此**不下结论**。
    fn finish(self, what: &str) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let gap = self.0.join("；");
        tracing::error!(
            "记账读数（{what}）没读全：{gap} —— 零与空列表这一次不是结论，界面不许把它们念成结论"
        );
        gap
    }
}

/// 某个月的 支出 / 收入 / 条数；读不出来的那几格把原因收进 `gaps`。
///
/// 月度汇总与统计概览共用这一条：两处各写一遍同义 SQL，就是"同一个数两本账"的入口。
/// 字段名（「支出合计」「收入合计」「条数」）是界面那句话的锚点 —— 面板按名字判断哪一格
/// 要写"读不出来"（`summary_field_failed`），改文案等于改界面。
fn month_totals(conn: &rusqlite::Connection, ym: &str, gaps: &mut ReadGaps) -> (f64, f64, i64) {
    let prefix = format!("{ym}%");
    let expense: f64 = match conn.query_row(
        &format!(
            "SELECT {} FROM expenses WHERE type='支出' AND purchase_date LIKE ?1",
            sum_amount_sql("amount")
        ),
        [&prefix],
        |r| r.get::<_, f64>(0),
    ) {
        Ok(v) => v,
        Err(e) => {
            gaps.push(format!("支出合计读不出来: {e}"));
            0.0
        }
    };
    let income: f64 = match conn.query_row(
        &format!(
            "SELECT {} FROM expenses WHERE type='收入' AND purchase_date LIKE ?1",
            sum_amount_sql("amount")
        ),
        [&prefix],
        |r| r.get::<_, f64>(0),
    ) {
        Ok(v) => v,
        Err(e) => {
            gaps.push(format!("收入合计读不出来: {e}"));
            0.0
        }
    };
    let count: i64 = match conn.query_row(
        "SELECT COUNT(*) FROM expenses WHERE purchase_date LIKE ?1",
        [&prefix],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(v) => v,
        Err(e) => {
            gaps.push(format!("条数读不出来: {e}"));
            0
        }
    };
    (expense, income, count)
}

/// 月度汇总明细：`(总支出, 总收入, 条数, [(分类, 净收入)], 没读全的原因)`。
///
/// 最后一个值是空串才许面板说「这个月就这样」。原先 `open()` 失败折成
/// `(0.0, 0.0, 0, [])`、三个合计各写一处 `unwrap_or`、分类明细那一圈
/// `if let Ok(..)` 没有 else 且行级失败整行丢掉 ⇒ 一次瞬时读不动就印出
/// 「总支出 0.00 / 记录数 0 / （本月暂无分类明细）」，而隔壁列表同一帧正写着「共 37 条」。
pub fn monthly_summary_detail(year_month: &str) -> (f64, f64, i64, Vec<(String, f64)>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (0.0, 0.0, 0, Vec::new(), gaps.finish("月度汇总"));
        }
    };
    let ym = match normalize_month(year_month) {
        Some(v) => v,
        None => {
            gaps.push(format!("月份写法「{year_month}」认不出来（需要 YYYY-MM）"));
            return (0.0, 0.0, 0, Vec::new(), gaps.finish("月度汇总"));
        }
    };
    let (expense, income, count) = month_totals(&conn, &ym, &mut gaps);
    // 分类明细那一条仍要 LIKE 前缀（它按展示表达式分组，不走 month_totals）。
    let prefix = format!("{ym}%");

    let mut cat_stats: Vec<(String, f64)> = Vec::new();
    // 净额在 SQL 里按分相减、只在最后除一次：分两次查出 inc/exp 再在 Rust 里
    // 相减，等于把浮点漂移又请回来一次
    let cat_sql = format!(
        "SELECT COALESCE(NULLIF(category, ''), '(未分类)') AS cat,
                ({inc} - {exp}) / 100.0 AS net
         FROM expenses WHERE purchase_date LIKE ?1 GROUP BY cat
         ORDER BY net DESC",
        inc = sum_cents("CASE WHEN type='收入' THEN amount ELSE 0 END"),
        exp = sum_cents("CASE WHEN type='支出' THEN amount ELSE 0 END"),
    );
    match conn.prepare(&cat_sql) {
        Ok(mut stmt) => match stmt.query([&prefix]) {
            Ok(mut rows) => loop {
                match rows.next() {
                    Ok(Some(row)) => match (row.get::<_, String>(0), row.get::<_, f64>(1)) {
                        (Ok(cat), Ok(net)) => cat_stats.push((cat, net)),
                        (Ok(_), Err(e)) | (Err(e), _) => {
                            gaps.push(format!("分类明细里有一行读不出来: {e}"))
                        }
                    },
                    Ok(None) => break,
                    Err(e) => {
                        gaps.push(format!("分类明细读到一半断了: {e}"));
                        break;
                    }
                }
            },
            Err(e) => gaps.push(format!("分类明细查不动: {e}")),
        },
        Err(e) => gaps.push(format!("分类明细的语句准备不了: {e}")),
    }
    (expense, income, count, cat_stats, gaps.finish("月度汇总"))
}

/// 两张盈亏表共用的 WHERE：日期两端都含，分类按**展示表达式**匹配
/// （与 GROUP BY 同一表达式 ⇒「(未分类)」这一行既能分组，也能点进去看它的细分）。
/// 位置参数按出现顺序编号，调用方按同一顺序交 `params`。
fn profit_filter(
    lo: &Option<String>,
    hi: &Option<String>,
    category: Option<&str>,
) -> (String, Vec<String>) {
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();
    if let Some(v) = lo {
        params.push(v.clone());
        conds.push(format!("purchase_date >= ?{}", params.len()));
    }
    if let Some(v) = hi {
        params.push(v.clone());
        conds.push(format!("purchase_date <= ?{}", params.len()));
    }
    if let Some(cat) = category {
        params.push(cat.to_string());
        conds.push(format!(
            "COALESCE(NULLIF(category, ''), '(未分类)') = ?{}",
            params.len()
        ));
    }
    if conds.is_empty() {
        (String::new(), params)
    } else {
        (format!(" WHERE {}", conds.join(" AND ")), params)
    }
}

/// 入参里的日期两端：空串（或认不出来的写法）= 这一端不限。
///
/// 认不出来只留一条 warn，**不折进 gap**：gap 的语义是"这一次没读全"，面板拿到它就
/// 整张表都不摆 —— 一个写错的日期不该让读得出来的账从屏上消失。面板的日期输入框
/// 另有"这一条没生效"的可见提示（与列表筛选同一套）。
fn profit_bounds(from: &str, to: &str) -> (Option<String>, Option<String>) {
    let norm = |raw: &str, label: &str| -> Option<String> {
        if raw.trim().is_empty() {
            return None;
        }
        match normalize_date_filter(raw) {
            Some(v) => Some(v),
            None => {
                tracing::warn!("盈亏表的{label}「{raw}」认不出来，这一端按不限处理");
                None
            }
        }
    };
    (norm(from, "开始日期"), norm(to, "结束日期"))
}

/// 分类盈亏统计（可带日期范围，两端都含）：`([(分类, 投入=支出合计, 赚取=收入合计, 条数)], 没读全的原因)`。
///
/// 原因空串 = 这一份可以当完整答案。原先库打不开、语句准备不了、遍历中断、
/// 单行读不出来四种结局全折成一个空 `Vec`，面板接着印「总投入：0.00 总赚取：0.00」
/// 加一句「（暂无数据）」—— 一份读不出来的账被写成一份确定的零报告。
pub fn category_profit_loss_range(from: &str, to: &str) -> (Vec<(String, f64, f64, i64)>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (Vec::new(), gaps.finish("分类盈亏"));
        }
    };
    let (lo, hi) = profit_bounds(from, to);
    let (filter, params) = profit_filter(&lo, &hi, None);
    let mut out = Vec::new();
    let sql = format!(
        "SELECT COALESCE(NULLIF(category, ''), '(未分类)') AS cat,
                {inv} AS inv,
                {earn} AS earn,
                COUNT(*) AS cnt
         FROM expenses{filter} GROUP BY cat ORDER BY inv - earn",
        inv = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        earn = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    read_profit_rows(&conn, &sql, "分类盈亏", &params, &mut out, &mut gaps);
    (out, gaps.finish("分类盈亏"))
}

/// 分类盈亏（全时段）：老的调用方与既有用例照旧，口径与 `_range("", "")` 完全一致。
pub fn category_profit_loss() -> (Vec<(String, f64, f64, i64)>, String) {
    category_profit_loss_range("", "")
}

/// 指定分类下子分类盈亏：`([(子分类, 投入, 赚取, 条数)], 没读全的原因)`。
pub fn subcategory_profit_loss_range(
    category: &str,
    from: &str,
    to: &str,
) -> (Vec<(String, f64, f64, i64)>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (Vec::new(), gaps.finish("细分盈亏"));
        }
    };
    let (lo, hi) = profit_bounds(from, to);
    let (filter, params) = profit_filter(&lo, &hi, Some(category));
    let mut out = Vec::new();
    let sql = format!(
        "SELECT COALESCE(NULLIF(subcategory, ''), '(未分细类)') AS sub,
                {inv} AS inv,
                {earn} AS earn,
                COUNT(*) AS cnt
         FROM expenses{filter} GROUP BY sub ORDER BY inv - earn",
        inv = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        earn = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    read_profit_rows(&conn, &sql, "细分盈亏", &params, &mut out, &mut gaps);
    (out, gaps.finish("细分盈亏"))
}

/// 细分盈亏（全时段）：同上，老调用方不动。
pub fn subcategory_profit_loss(category: &str) -> (Vec<(String, f64, f64, i64)>, String) {
    subcategory_profit_loss_range(category, "", "")
}

/// 两张盈亏表共用那一条读法（只有名字列与要不要 `WHERE category=?1` 不同）。
/// 每一处失败都记进 `gaps`：语句准备不了、查不动、读到一半断了、单行是坏值 ——
/// 四种结局原先在外头都是同一句「（暂无数据）」。
fn read_profit_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    what: &str,
    params: &[String],
    out: &mut Vec<(String, f64, f64, i64)>,
    gaps: &mut ReadGaps,
) {
    let mut stmt = match conn.prepare(sql) {
        Ok(s) => s,
        Err(e) => {
            gaps.push(format!("{what}的语句准备不了: {e}"));
            return;
        }
    };
    let fetched = stmt.query(rusqlite::params_from_iter(params.iter()));
    let mut rows = match fetched {
        Ok(r) => r,
        Err(e) => {
            gaps.push(format!("{what}查不动: {e}"));
            return;
        }
    };
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                match (
                    row.get::<_, String>(0),
                    row.get::<_, f64>(1),
                    row.get::<_, f64>(2),
                    row.get::<_, i64>(3),
                ) {
                    (Ok(name), Ok(inv), Ok(earn), Ok(cnt)) => out.push((name, inv, earn, cnt)),
                    _ => gaps.push(format!("{what}里有一行读不出来")),
                }
            }
            Ok(None) => break,
            Err(e) => {
                gaps.push(format!("{what}读到一半断了: {e}"));
                break;
            }
        }
    }
}

/// 两个日期之间的「整年 + 余下天数」，按日历周年数。
///
/// 不能拿 `总天数 / 365` 当整年：闰年混进来之后余数会漂移，差一天满三年的
/// 记录会被算成"已经 3 年"（2021-03-16 → 2024-03-15 恰好是 1095 天，
/// 除下来是 (3, 0)）。界面上这就是一句读起来怪、又没人会去核对的话。
pub fn years_and_days(from: chrono::NaiveDate, today: chrono::NaiveDate) -> (i64, i64) {
    if from >= today {
        return (0, 0);
    }
    let mut years: u32 = 0;
    while from
        .checked_add_months(chrono::Months::new((years + 1) * 12))
        .is_some_and(|d| d <= today)
    {
        years += 1;
    }
    let anniversary = from
        .checked_add_months(chrono::Months::new(years * 12))
        .unwrap_or(from);
    (years as i64, (today - anniversary).num_days().max(0))
}

/// 距今多久：`交回 [(id, 年, 天)], 与「哪一条没答上、为什么」`（天是去掉整年后的余数；
/// 未来日期的 `天` 是负数，表示"还有 N 天"）。
///
/// 第二个值不是装饰。面板原先只把命中的几条拼成行，`result_text` 为空时**连结果弹窗都不开**
/// ⇒ 「选中一条按『距今多久』毫无反应」这一个症状，由四种结局共用：库正被别处占着、
/// 语句准备不了、这一条的日期是认不出来的写法、这一条已经被别处删掉。按钮看着像坏了，
/// 而那几条里通常只是没填日期。口径与本文件的 `ReadGaps`、`get_all_categories` 一致：
/// 答不上来要说是哪一条、为什么。
pub fn days_ago(ids: &[i64]) -> (Vec<(i64, i64, i64)>, Vec<String>) {
    let mut misses: Vec<String> = Vec::new();
    if ids.is_empty() {
        return (Vec::new(), misses);
    }
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            misses.push(format!("记账库打不开: {e}（这次一条都没查）"));
            return (Vec::new(), misses);
        }
    };
    let today = chrono::Local::now().date_naive();
    let mut out = Vec::new();
    let mut stmt = match conn.prepare("SELECT id, purchase_date FROM expenses WHERE id=?1") {
        Ok(s) => s,
        Err(e) => {
            misses.push(format!("距今多久的语句准备不了: {e}（这次一条都没查）"));
            return (Vec::new(), misses);
        }
    };
    for id in ids {
        let mut rows = match stmt.query([id]) {
            Ok(rows) => rows,
            Err(e) => {
                misses.push(format!("id={id} 这一条查不动: {e}"));
                continue;
            }
        };
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => {
                misses.push(format!("库里没有 id={id} 这一条（可能已被删掉）"));
                continue;
            }
            Err(e) => {
                misses.push(format!("id={id} 这一行读不出来: {e}"));
                continue;
            }
        };
        let rid = match row.get::<_, i64>(0) {
            Ok(v) => v,
            Err(e) => {
                misses.push(format!("id={id} 这一行读不出来: {e}"));
                continue;
            }
        };
        let date_str = match row.get::<_, String>(1) {
            Ok(v) => v,
            Err(e) => {
                misses.push(format!("id={id} 这一行的日期列读不出来: {e}"));
                continue;
            }
        };
        // 尺子用本列声明的那把（`normalize_date_filter`）：原先这里用严格 `%Y-%m-%d`，
        // 实测 chrono 的数字位宽是弹性的（能解 `2026-9-1`），但它只认破折号分隔 ——
        // `2026/9/1`、`2026.9.1`、`20260901` 这些本列承认的写法在它眼里等于"没有日期"，
        // 那一行就在"距今多久"里隐身。
        let parsed = normalize_date_filter(&date_str)
            .and_then(|norm| chrono::NaiveDate::parse_from_str(&norm, "%Y-%m-%d").ok());
        match parsed {
            Some(date) if date > today => {
                // 未来日期（「记一笔明天的账」是支持的）：负数天数表示还没到，
                // 面板念「还有 N 天」。折成 `(0, 0)` 会与"就是今天"共用一句话。
                out.push((rid, 0, -(date - today).num_days()));
            }
            Some(date) => {
                let (years, rest) = years_and_days(date, today);
                out.push((rid, years, rest));
            }
            None if date_str.trim().is_empty() => {
                misses.push(format!("id={rid} 没填日期，算不出距今多久"));
            }
            None => {
                misses.push(format!(
                    "id={rid} 的日期「{date_str}」不是能认的写法，算不出距今多久"
                ));
            }
        }
    }
    (out, misses)
}

/// 月度汇总：`(总支出, 总收入)`，与面板那份月报**同一个读数口**。
///
/// 原先这里自己抄了两条 `SELECT … WHERE type='支出'/'收入' AND purchase_date LIKE ?1`，
/// 各写一处 `unwrap_or(0.0)`，而 `open()` 失败只把 `(0.0, 0.0)` 交出去、一个字都不记：
/// 插件拿这两个零画报表，看不出手上那份其实是读不动的账。改成走 [`monthly_summary_detail`]
/// —— 同一把尺子、同一条留痕（没读全时它自己会记「记账读数（月度汇总）没读全：…」），
/// 两个数从此不会各读一套 SQL。
pub fn monthly_summary(year_month: &str) -> (f64, f64) {
    let (expense, income, _, _, _) = monthly_summary_detail(year_month);
    (expense, income)
}

/// 一个月的合计（概览里的趋势序列一项）。
#[derive(Debug, Clone)]
pub struct MonthTotal {
    pub ym: String,
    pub expense: f64,
    pub income: f64,
}

/// 一个分类在统计月里的合计。
#[derive(Debug, Clone)]
pub struct CatTotal {
    pub category: String,
    pub expense: f64,
    pub income: f64,
    pub count: i64,
}

/// 统计月里最大的一笔支出。
#[derive(Debug, Clone)]
pub struct TopExpense {
    pub item: String,
    pub amount: f64,
    pub date: String,
}

/// 统计子页一次要的全部读数。
#[derive(Debug, Clone)]
pub struct Overview {
    pub ym: String,
    pub expense: f64,
    pub income: f64,
    pub count: i64,
    /// 该月已过天数：当月 = 今天几号；历史月 = 当月天数；未来月 = 0。
    pub days: u32,
    /// 该月总天数。
    pub month_days: u32,
    pub max_expense: Option<TopExpense>,
    /// 近 N 个月（升序，末尾是 `ym`，缺月补零）。
    pub months: Vec<MonthTotal>,
    /// 统计月支出 > 0 的分类，按支出降序。
    pub cats: Vec<CatTotal>,
}

/// 统计月横切面的读数：`(概览, 没读全的原因)`。
///
/// 面板的统计子页一次要四样：本月合计、本月分类排行、近 N 个月的支出序列、本月最大一笔。
/// 四趟分开问会让面板每次重建挖四个坑，而且"这个月花了多少"会与月度汇总各读一套 SQL ——
/// 所以合成一个读数口；失败按段点名（`近 N 个月没读全：…`），面板据此只藏那一段，
/// 其余照常给数。
///
/// `None` = 整份读不出来（月份写法认不出 / 库打不开）：面板只许印原因、不许印零。
pub fn overview(ym: &str, months: i64) -> (Option<Overview>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (None, gaps.finish("统计概览"));
        }
    };
    let Some(ym) = normalize_month(ym) else {
        gaps.push(format!("月份写法「{ym}」认不出来（需要 YYYY-MM）"));
        return (None, gaps.finish("统计概览"));
    };
    let months = months.clamp(1, 24);

    // 本月合计与月度汇总同一口：两个页面上的"这个月花了多少"不会各读一套 SQL。
    let mut totals_gaps = ReadGaps::default();
    let (expense, income, count) = month_totals(&conn, &ym, &mut totals_gaps);
    if !totals_gaps.0.is_empty() {
        gaps.push(format!("本月合计没读全：{}", totals_gaps.0.join("；")));
    }

    let Some(end_idx) = ym_index(&ym) else {
        gaps.push(format!("月份「{ym}」换算不出来"));
        return (None, gaps.finish("统计概览"));
    };
    let start_idx = (end_idx - (months - 1)).max(YM_MIN);
    let month_days = month_days_of(&ym).unwrap_or(30);
    let today = chrono::Local::now().date_naive();
    let cur_idx = ym_index(&today.format("%Y-%m").to_string()).unwrap_or(end_idx);
    let days = if end_idx > cur_idx {
        0
    } else if end_idx == cur_idx {
        chrono::Datelike::day(&today)
    } else {
        month_days
    };

    // 近 N 个月的支出/收入：一条 GROUP BY，缺的月在 Rust 侧补零 ——
    // 不让面板去循环几千行（那是 get_view 的 p95 预算里最贵的一种做法）。
    let mut months_out: Vec<MonthTotal> = Vec::new();
    let mut series_gaps: Vec<String> = Vec::new();
    let lower = format!("{}-01", ym_from_index(start_idx));
    let series_sql = format!(
        "SELECT substr(purchase_date, 1, 7) AS ym,
                {exp}, {inc}
         FROM expenses WHERE purchase_date >= ?1
         GROUP BY ym ORDER BY ym",
        exp = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        inc = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    match conn.prepare(&series_sql) {
        Ok(mut stmt) => match stmt.query([lower.as_str()]) {
            Ok(mut rows) => {
                let mut found: Vec<(String, f64, f64)> = Vec::new();
                loop {
                    match rows.next() {
                        Ok(Some(row)) => match (
                            row.get::<_, String>(0),
                            row.get::<_, f64>(1),
                            row.get::<_, f64>(2),
                        ) {
                            (Ok(k), Ok(ex), Ok(inc)) => found.push((k, ex, inc)),
                            _ => series_gaps.push("有一行读不出来".to_string()),
                        },
                        Ok(None) => break,
                        Err(e) => {
                            series_gaps.push(format!("读到一半断了: {e}"));
                            break;
                        }
                    }
                }
                for idx in start_idx..=end_idx {
                    let key = ym_from_index(idx);
                    match found.iter().find(|(k, _, _)| *k == key) {
                        Some((_, ex, inc)) => months_out.push(MonthTotal {
                            ym: key,
                            expense: *ex,
                            income: *inc,
                        }),
                        None => months_out.push(MonthTotal {
                            ym: key,
                            expense: 0.0,
                            income: 0.0,
                        }),
                    }
                }
            }
            Err(e) => series_gaps.push(format!("查不动: {e}")),
        },
        Err(e) => series_gaps.push(format!("语句准备不了: {e}")),
    }
    if !series_gaps.is_empty() {
        gaps.push(format!(
            "近 {months} 个月没读全：{}",
            series_gaps.join("；")
        ));
    }

    // 分类排行：只列支出 > 0 的分类（收入分类留在盈亏表里看），排序在 SQL 里定。
    let mut cats: Vec<CatTotal> = Vec::new();
    let mut cat_gaps: Vec<String> = Vec::new();
    let cat_sql = format!(
        "SELECT COALESCE(NULLIF(category, ''), '(未分类)') AS cat,
                {exp} AS exp, {inc} AS inc, COUNT(*) AS cnt
         FROM expenses WHERE purchase_date LIKE ?1
         GROUP BY cat ORDER BY exp DESC, cat",
        exp = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        inc = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    match conn.prepare(&cat_sql) {
        Ok(mut stmt) => match stmt.query([format!("{ym}%").as_str()]) {
            Ok(mut rows) => loop {
                match rows.next() {
                    Ok(Some(row)) => match (
                        row.get::<_, String>(0),
                        row.get::<_, f64>(1),
                        row.get::<_, f64>(2),
                        row.get::<_, i64>(3),
                    ) {
                        (Ok(c), Ok(ex), Ok(inc), Ok(cnt)) => {
                            if ex > 0.0 {
                                cats.push(CatTotal {
                                    category: c,
                                    expense: ex,
                                    income: inc,
                                    count: cnt,
                                });
                            }
                        }
                        _ => cat_gaps.push("有一行读不出来".to_string()),
                    },
                    Ok(None) => break,
                    Err(e) => {
                        cat_gaps.push(format!("读到一半断了: {e}"));
                        break;
                    }
                }
            },
            Err(e) => cat_gaps.push(format!("查不动: {e}")),
        },
        Err(e) => cat_gaps.push(format!("语句准备不了: {e}")),
    }
    if !cat_gaps.is_empty() {
        gaps.push(format!("分类排行没读全：{}", cat_gaps.join("；")));
    }

    // 本月最大一笔支出（同额取 id 小的那条：补记的两笔谁先记下就是谁）。
    let mut max_expense: Option<TopExpense> = None;
    let mut max_gap: Option<String> = None;
    match conn.query_row(
        "SELECT item_name, CAST(ROUND(amount * 100) AS INTEGER) / 100.0, purchase_date
         FROM expenses WHERE type='支出' AND purchase_date LIKE ?1
         ORDER BY CAST(ROUND(amount * 100) AS INTEGER) DESC, id ASC LIMIT 1",
        [format!("{ym}%").as_str()],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
            ))
        },
    ) {
        Ok((item, amount, date)) => {
            max_expense = Some(TopExpense { item, amount, date });
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => {}
        Err(e) => max_gap = Some(format!("最大一笔没读全：{e}")),
    }
    if let Some(g) = max_gap {
        gaps.push(g);
    }

    (
        Some(Overview {
            ym,
            expense,
            income,
            count,
            days,
            month_days,
            max_expense,
            months: months_out,
            cats,
        }),
        gaps.finish("统计概览"),
    )
}

/// 1970-01 的月序号（`y * 12 + (m - 1)`），序列窗口的下界。
const YM_MIN: i64 = 1970 * 12;

/// `YYYY-MM` → 月序号；写法不对交 None。
fn ym_index(ym: &str) -> Option<i64> {
    let (ys, ms) = ym.split_once('-')?;
    let y: i64 = ys.parse().ok()?;
    let m: i64 = ms.parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    Some(y * 12 + (m - 1))
}

/// 月序号 → `YYYY-MM`（越界夹到 1970-01 / 9999-12）。
fn ym_from_index(idx: i64) -> String {
    let idx = idx.max(YM_MIN);
    format!("{:04}-{:02}", idx / 12, idx % 12 + 1)
}

/// `YYYY-MM` 的当月天数。
fn month_days_of(ym: &str) -> Option<u32> {
    let (ys, ms) = ym.split_once('-')?;
    let y: i32 = ys.parse().ok()?;
    let m: u32 = ms.parse().ok()?;
    if !(1..=12).contains(&m) {
        return None;
    }
    Some(month_days(y, m))
}

/// 某年某月的天数。12 月直接给 31（9999-12 再加一个月就越界了）。
fn month_days(y: i32, m: u32) -> u32 {
    if m == 12 {
        return 31;
    }
    match (
        chrono::NaiveDate::from_ymd_opt(y, m, 1),
        chrono::NaiveDate::from_ymd_opt(y, m + 1, 1),
    ) {
        (Some(a), Some(b)) => (b - a).num_days().max(1) as u32,
        _ => 30,
    }
}
