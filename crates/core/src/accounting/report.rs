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

/// 分类盈亏统计：`([(分类, 投入=支出合计, 赚取=收入合计, 条数)], 没读全的原因)`。
///
/// 原因空串 = 这一份可以当完整答案。原先库打不开、语句准备不了、遍历中断、
/// 单行读不出来四种结局全折成一个空 `Vec`，面板接着印「总投入：0.00 总赚取：0.00」
/// 加一句「（暂无数据）」—— 一份读不出来的账被写成一份确定的零报告。
pub fn category_profit_loss() -> (Vec<(String, f64, f64, i64)>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (Vec::new(), gaps.finish("分类盈亏"));
        }
    };
    let mut out = Vec::new();
    let sql = format!(
        "SELECT COALESCE(NULLIF(category, ''), '(未分类)') AS cat,
                {inv} AS inv,
                {earn} AS earn,
                COUNT(*) AS cnt
         FROM expenses GROUP BY cat ORDER BY inv - earn",
        inv = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        earn = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    read_profit_rows(&conn, &sql, "分类盈亏", None, &mut out, &mut gaps);
    (out, gaps.finish("分类盈亏"))
}

/// 指定分类下子分类盈亏：`([(子分类, 投入, 赚取, 条数)], 没读全的原因)`。
pub fn subcategory_profit_loss(category: &str) -> (Vec<(String, f64, f64, i64)>, String) {
    let mut gaps = ReadGaps::default();
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            gaps.push(format!("记账库打不开: {e}"));
            return (Vec::new(), gaps.finish("细分盈亏"));
        }
    };
    let mut out = Vec::new();
    let sql = format!(
        "SELECT COALESCE(NULLIF(subcategory, ''), '(未分细类)') AS sub,
                {inv} AS inv,
                {earn} AS earn,
                COUNT(*) AS cnt
         FROM expenses WHERE category=?1 GROUP BY sub ORDER BY inv - earn",
        inv = sum_amount_sql("CASE WHEN type='支出' THEN amount ELSE 0 END"),
        earn = sum_amount_sql("CASE WHEN type='收入' THEN amount ELSE 0 END"),
    );
    read_profit_rows(&conn, &sql, "细分盈亏", Some(category), &mut out, &mut gaps);
    (out, gaps.finish("细分盈亏"))
}

/// 两张盈亏表共用那一条读法（只有名字列与要不要 `WHERE category=?1` 不同）。
/// 每一处失败都记进 `gaps`：语句准备不了、查不动、读到一半断了、单行是坏值 ——
/// 四种结局原先在外头都是同一句「（暂无数据）」。
fn read_profit_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    what: &str,
    category: Option<&str>,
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
    let fetched = match category {
        Some(cat) => stmt.query([cat]),
        None => stmt.query([]),
    };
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
