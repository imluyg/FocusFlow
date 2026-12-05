//! 记账模块。
//!
//! 镜像 Python 版 `accounting.py`：
//! - 收入/支出记录 CRUD
//! - 分类/子分类
//! - 按日期/类型/分类筛选
//! - 持久化到 `data/focusflow_accounting.db`

use rusqlite::Connection;

use crate::paths;

/// 记账记录。
#[derive(Debug, Clone)]
pub struct Expense {
    pub id: i64,
    pub rtype: String,
    pub item_name: String,
    pub store: Option<String>,
    pub purchase_date: String,
    pub amount: f64,
    pub category: Option<String>,
    pub subcategory: Option<String>,
    pub delivery_date: Option<String>,
    pub record_time: String,
    pub note: Option<String>,
}

/// 分类。
#[derive(Debug, Clone)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub ctype: String,
    pub subs: Vec<String>,
}

pub fn db_path() -> std::path::PathBuf {
    paths::data_dir().join("focusflow_accounting.db")
}

/// 打开记账库：**同一线程内复用这一份连接**（方案 3.9.1 的 A 档）。
///
/// 从前这里每次调用都 `Connection::open` + 四条 PRAGMA，而记账面板一次 `get_view()` 要走
/// 三个这样的 API —— 实测 3 次 open+3 查询 p50 7.41 ms、复用连接 + 3 查询 0.021 ms，
/// 也就是说那 17 ms 里 99.7% 是开库，不是 Lua 也不是查询。
/// 交回的 `AuxConn` 靠 `Deref` 当 `Connection` 用，Drop 时放回池里；备份改名与
/// 「更改数据文件夹」之前必须先 `connection::clear_aux_cache()` 把句柄放掉。
fn open() -> rusqlite::Result<crate::db::connection::AuxConn> {
    crate::db::connection::aux_conn(&db_path(), |conn| {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "synchronous", "NORMAL").ok();
        conn.pragma_update(None, "foreign_keys", "ON").ok();
        conn.busy_timeout(std::time::Duration::from_secs(15)).ok();
    })
}

/// 空白值按"没有分类"处理：落库存 NULL。
///
/// 插件侧的下拉框用 `""` 表示"（无）/（请选择）"，直接原样写库的话：
/// - 分类盈亏/月度分类明细里出现一个**名字为空**的行（`(未分类)` 只兜住了 NULL），
///   插件把它拼成 `"  : 12.00"` 这样一行看不出是谁的数；
/// - 与旧版 Python 导入的 NULL 分成两组，同一个"没分类"被拆成两行、各自的数都不对。
///
/// 顺带 trim：`"餐饮"` 与 `" 餐饮"` 在 GROUP BY 里也是两个分类。
fn blank_to_none(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    Some(trimmed.to_string())
}

/// 预置分类（首次初始化用，对标 Python 版 DEFAULT_CATEGORIES）。
/// 名称 -> (类型, 子分类列表)
const DEFAULT_CATEGORIES: &[(&str, &str, &[&str])] = &[
    (
        "食品饮料",
        "expense",
        &[
            "早餐", "午餐", "晚餐", "零食", "饮料", "水果", "外卖", "其他",
        ],
    ),
    (
        "日用百货",
        "expense",
        &["清洁用品", "纸品", "厨房用品", "卫浴用品", "其他"],
    ),
    (
        "数码电子",
        "expense",
        &["电脑配件", "手机配件", "耳机", "充电器", "存储设备", "其他"],
    ),
    (
        "服饰鞋包",
        "expense",
        &["上衣", "裤子", "鞋子", "包", "配饰", "其他"],
    ),
    (
        "家居家电",
        "expense",
        &["家具", "小家电", "灯具", "装饰", "其他"],
    ),
    ("图书文具", "expense", &["书籍", "文具", "办公用品", "其他"]),
    (
        "交通出行",
        "expense",
        &["公交", "地铁", "打车", "加油", "停车", "其他"],
    ),
    (
        "医疗健康",
        "expense",
        &["药品", "保健品", "医疗器械", "其他"],
    ),
    ("娱乐休闲", "expense", &["电影", "音乐", "运动", "其他"]),
    (
        "游戏",
        "both",
        &["梦幻西游", "充值", "道具", "账号", "装备", "其他"],
    ),
    ("工资收入", "income", &["月薪", "奖金", "兼职", "其他"]),
    ("其他收入", "income", &["退款", "红包", "投资收益", "其他"]),
    ("其他", "both", &["其他"]),
];

/// 初始化表结构（幂等），分类表为空时预置默认分类。
/// 兼容旧版（Python 版）结构：旧库 categories 表无 subs 列、子分类在
/// 独立的 subcategories 表中，此处自动迁移合并。
pub fn init_db() -> anyhow::Result<()> {
    let conn = open()?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS expenses (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            type TEXT NOT NULL DEFAULT '支出',
            item_name TEXT NOT NULL,
            store TEXT,
            purchase_date TEXT NOT NULL,
            amount REAL NOT NULL,
            category TEXT,
            subcategory TEXT,
            delivery_date TEXT,
            record_time TEXT NOT NULL,
            note TEXT
        );
        CREATE TABLE IF NOT EXISTS categories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            type TEXT NOT NULL DEFAULT 'both',
            subs TEXT NOT NULL DEFAULT '[]'
        );
        -- 排序/按日期筛选走索引（幂等，旧库启动时自动补建）
        CREATE INDEX IF NOT EXISTS idx_expenses_purchase_date ON expenses(purchase_date);",
    )?;

    // 迁移第一步：这一列有没有 —— **只补列**，而且读不出来时不乱写。
    // `ALTER TABLE … ADD COLUMN` 自带提交，所以补完之后"旧表要不要合并"就不能再参考
    // 这一步做过没有：旧写法把合并整段套在 `if !has_subs` 里，一旦 ALTER 成功而后面
    // 任何一步失败（合并查询报错、UPDATE 写不动、DROP 被别的连接握着），
    // 下一次进来 `has_subs` 已为真 ⇒ 整段合并**从此不再执行**：
    // Python 时代的子分类永远进不了下拉，而旧表还躺在库里，日志只剩一行报错。
    //
    // 判据原来是自己从 `sqlite_master.sql` 里数子串（`sql.contains("subs")`），
    // 且那次读包着 `unwrap_or_default()` ⇒ 读不出来＝"这一列不存在"：于是拿着一个
    // 本来就有这列的库去 `ADD COLUMN`，撞出一条意义不明的 duplicate column 报错，
    // 然后**整段跳过下面的合并**。现在与别的迁移共用同一把尺子（`column_presence`）。
    match crate::db::connection::column_presence(&conn, "categories", "subs") {
        crate::db::connection::Presence::Yes => {}
        crate::db::connection::Presence::No => {
            if let Err(e) = conn.execute(
                "ALTER TABLE categories ADD COLUMN subs TEXT NOT NULL DEFAULT '[]'",
                [],
            ) {
                tracing::error!(
                    "记账迁移：subs 列补不上（{e}），旧子分类这一轮没法合并，下次启动再试"
                );
                return Ok(());
            }
        }
        crate::db::connection::Presence::Unreadable(why) => {
            // 这一轮既不补列（补错就是 duplicate column）也不判"没得合并"：
            // 真缺列的话下面那步会带着原因报错、旧表原样留着，下次启动重来。
            tracing::warn!(
                "记账迁移：读不出 categories 有没有 subs 这一列（{why}）—— 这一轮不补列，\
                 合并照旧尝试，缺列会带着原因报错而不是静默跳过"
            );
        }
    }
    // 第二步：旧表**还在**就合并（与第一步是不是刚跑过无关 ⇒ 半截迁移会被重试）。
    // 这一问原先也是折好的布尔值（`COUNT(*)` 那次读包着 `unwrap_or(0)`）：读不动就
    // 等于"旧表没了"⇒ 整段合并被跳过，而 `init_db` 照样回 Ok ⇒ 记账的闩落下，
    // 这一整次运行都不会再并一次，日志一个字没有。
    match crate::db::connection::table_presence(&conn, "subcategories") {
        crate::db::connection::Presence::Yes => match merge_legacy_subcategories(&conn) {
            Ok(orphans) => {
                if orphans > 0 {
                    tracing::warn!(
                        "记账迁移：旧 subcategories 表里有 {orphans} 行的 category_id 找不到对应分类，\
                         它们没有归属、这一轮之后不再保留旧表（其余子分类已并入 subs）"
                    );
                }
                // 只有合并真的走完才收掉旧表；收不掉不算失败：下一次还会重并一次，
                // 而合并走的是"并进去"（见 `merge_legacy_subcategories`）⇒ 重并既不会
                // 多出重复项，也不会盖掉两次之间用户自己加的那几个子分类。
                if let Err(e) = conn.execute("DROP TABLE IF EXISTS subcategories", []) {
                    tracing::warn!("旧 subcategories 表没能删掉（{e}）：下一次启动会再并一次");
                }
            }
            Err(e) => tracing::error!(
                "记账迁移：旧子分类这一轮没合并成（{e}）；旧表原样留着，下次启动再试，\
                 这一列先按没有子分类处理"
            ),
        },
        crate::db::connection::Presence::No => {}
        crate::db::connection::Presence::Unreadable(why) => tracing::warn!(
            "记账迁移：读不出旧的 subcategories 表还在不在（{why}）：这一轮不合并，\
             Python 时代的子分类暂时进不了下拉，下次启动会再问一次"
        ),
    }

    // 分类表为空时预置默认分类
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))
        .unwrap_or(0);
    if count == 0 {
        for (name, ctype, subs) in DEFAULT_CATEGORIES {
            conn.execute(
                "INSERT OR IGNORE INTO categories (name, type, subs) VALUES (?1, ?2, ?3)",
                rusqlite::params![name, ctype, subs.join(",")],
            )?;
        }
    }
    // 把历史行里没补零的 purchase_date 补齐成这一列的尺子（见函数注释）。
    //
    // 这一步**不许把整次初始化判成失败**：schema 与默认分类在上面已经做完并落库，
    // 而记账 API 每次调用都惰性走这条（`host.rs` 的闩只在成功时才落下）⇒
    // 一次写不进去（盘满、库被别的连接长期握着）就会让闩永不落下、
    // 每一次 `accounting_add` 都回「记账库没打开或写入失败」，
    // 而那个库其实开得好好的、数据也完整 —— 少的只是"某些旧行能被月度合计查到"。
    let stuck = heal_purchase_date_format(&conn);
    if !stuck.is_empty() {
        tracing::warn!(
            "purchase_date 格式有 {} 行没补齐（记账照常可用，这些行在月度合计与日期区间里仍查不到）：{}",
            stuck.len(),
            stuck.join("；")
        );
    }
    Ok(())
}

/// 把 Python 时代那张 `subcategories` 表并进 `categories.subs`。
///
/// 交回"孤儿行数"（`category_id` 找不到对应分类的那些）。旧写法是 INNER JOIN 配
/// `rows.flatten()`：孤儿与任何一行读不出来的都被静默丢掉，而那句迁移照打不误。
/// 读不动/写不动一律交回 Err —— 调用方**保留旧表**，下一次启动再并一次，
/// 而不是像旧写法那样 `?` 抛出后靠 `has_subs` 已经把整段跳过（=永久放弃）。
///
/// `sort_order` 按本仓夹具里的旧表结构是存在的；真遇到没有它的库，带它的 ORDER BY
/// 会让 prepare 直接失败。子分类的先后是用户当年排出来的，不是小事，
/// 所以先按 `sort_order` 排，排不动才退回按 id 排。
fn merge_legacy_subcategories(conn: &Connection) -> Result<usize, String> {
    let read = |sql: &str| -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(sql)?;
        let mut out = Vec::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    };
    let merged = match read(
        "SELECT c.name, s.name FROM subcategories s
         JOIN categories c ON s.category_id = c.id
         ORDER BY c.id, s.sort_order, s.id",
    ) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                "旧 subcategories 表按 sort_order 排不出来（{e}）：改按 id 顺序合并，\
                 子分类的先后可能与你当年排的不一样"
            );
            read(
                "SELECT c.name, s.name FROM subcategories s
                 JOIN categories c ON s.category_id = c.id
                 ORDER BY c.id, s.id",
            )
            .map_err(|e2| format!("读旧子分类失败: {e2}"))?
        }
    };
    let orphans: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM subcategories s
             WHERE NOT EXISTS (SELECT 1 FROM categories c WHERE c.id = s.category_id)",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    // 用 Vec 而不是 HashMap：并进来的顺序跟着查询结果走，`UPDATE` 的先后也就不再
    // 每进程随机（HashMap 的迭代序是随机的，同一份旧表两次迁移会写出不同的 UPDATE 序）
    //
    // 带逗号的名字先挑出来：`subs` 这一列本身用逗号分隔，`add_subcategory` /
    // `update_subcategory` 两处入口都拿这条当契约，唯独这一支直接把旧表的原串接进
    // `all.join(",")` —— 旧表那一列是可空的 TEXT、没有任何东西拦过逗号。硬并进去不是
    // 报错而是**换个意思**：「点卡,充值卡」会变成两条谁也没建过的子分类，真那条从此
    // 改不掉也删不掉（清单里已经没有它了），而用户在新冒出来的两条下面记账，
    // 记的是一条根本不存在的名字。这一支交不回"哪一行没并"，所以跳过 + 点名，
    // 不整轮失败：为一个名字把别的子分类也扣在旧表里，代价不对等。
    let mut skipped: Vec<(String, String)> = Vec::new();
    let mut cat_subs: Vec<(String, Vec<String>)> = Vec::new();
    for (cat, sub) in merged {
        if sub.contains(',') {
            skipped.push((cat, sub));
            continue;
        }
        match cat_subs.iter_mut().find(|(n, _)| *n == cat) {
            Some((_, list)) => list.push(sub),
            None => cat_subs.push((cat, vec![sub])),
        }
    }
    if !skipped.is_empty() {
        let listing = skipped
            .iter()
            .map(|(cat, sub)| format!("[{cat}] 下的「{sub}」"))
            .collect::<Vec<_>>()
            .join("；");
        tracing::warn!(
            "记账迁移：旧 subcategories 表里有 {} 个名字带逗号，subs 那一列拿逗号当分隔符、\
             装不下这种名字（硬并进去会被读成几条不相干的子分类），这一轮没并：{listing}。\
             已经记下的账不受影响（记录里的子分类整串存），要在清单里重新用上它，\
             请在分类管理里建一个不带逗号的名字",
            skipped.len()
        );
    }
    for (cat, subs) in &cat_subs {
        // **并**，不覆盖。重并不是罕见边角：旧表收不掉（别的连接握着它）就是下一次启动
        // 再来一次，而两次之间用户完全可以自己加过子分类 —— 整串覆盖会把那些抹掉，
        // 还回一句"合并完成"。读不动时更不能拿旧表那一串去盖：与 `add_subcategory`
        // 同一把尺子（`read_subs` 的三态），这一轮失败、旧表原样留着，下次重来。
        let mut all: Vec<String> = match read_subs(conn, cat) {
            SubsRead::Present(v) => v,
            SubsRead::MissingCategory => continue,
            SubsRead::Unreadable(why) => return Err(why),
        };
        for s in subs {
            if !all.iter().any(|x| x == s) {
                all.push(s.clone());
            }
        }
        conn.execute(
            "UPDATE categories SET subs=?1 WHERE name=?2",
            rusqlite::params![all.join(","), cat],
        )
        .map_err(|e| format!("分类 [{cat}] 的 subs 写不进去: {e}"))?;
    }
    Ok(orphans as usize)
}

/// 一次性把库里**格式不对**的 `purchase_date` 写成这一列声明的尺子（补零形态）。
///
/// 为什么要在 `init_db` 里做：这一列的所有读侧都是**字符串**比较（`LIKE 'YYYY-MM%'`、
/// `>=`/`<=`、`ORDER BY`），少一个零的那一行在月度合计与日期区间里永久隐身，却照常
/// 进分类盈亏（那条 SQL 不看日期）—— 同一个数两本账。写入侧从 2026-09-27 起才规范化，
/// 所以旧库、以及"整份导入 Python 时代的账本"里那种行是真实存在过的。
///
/// 认不出来的值（含空串）**原样留着**：这是补齐格式，不是替用户猜一个日期。
///
/// 交回"没补成的原因"清单（空 = 全部补齐，或本来就没有要补的行）。原先它回 `Result`
/// 并由 `init_db` 用 `?` 往外抛 ⇒ 一条 UPDATE 写不动就整次初始化失败（后果见调用点那段）；
/// 而那句"补齐了 N 行"报的是**打算**改写的行数，不是写成功的那些。
fn heal_purchase_date_format(conn: &Connection) -> Vec<String> {
    let pending = (|| -> rusqlite::Result<Vec<(i64, String)>> {
        let mut stmt = conn.prepare("SELECT id, purchase_date FROM expenses")?;
        // 日期按**值**取，不按 `String` 取：SQLite 是动态类型，Python 时代或外部工具
        // 写进来的 NULL/BLOB 会让 `get::<String>` 整批返回 Err ⇒ 别的该补零的行也一条
        // 都补不上，而每一轮启动都白试一遍。这种行本来就不是日期，跳过即可。
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, rusqlite::types::Value>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, raw) = row?;
            let rusqlite::types::Value::Text(raw) = raw else {
                continue;
            };
            if let Some(norm) = normalize_date_filter(&raw) {
                if norm != raw {
                    out.push((id, norm));
                }
            }
        }
        Ok(out)
    })();
    let pending = match pending {
        Ok(rows) => rows,
        Err(e) => return vec![format!("读 expenses 失败: {e}")],
    };
    let mut fixed = 0usize;
    let mut stuck: Vec<String> = Vec::new();
    for (id, norm) in &pending {
        if let Err(e) = conn.execute(
            "UPDATE expenses SET purchase_date=?1 WHERE id=?2",
            rusqlite::params![norm, id],
        ) {
            stuck.push(format!("第 {id} 行没写成: {e}"));
            continue;
        }
        fixed += 1;
    }
    if fixed > 0 {
        tracing::warn!(
            "补齐了 {fixed} 行 purchase_date 的格式（它们此前在月度合计与日期区间里查不到）"
        );
    }
    stuck
}

fn row_to_expense(r: &rusqlite::Row<'_>) -> rusqlite::Result<Expense> {
    Ok(Expense {
        id: r.get(0)?,
        rtype: r.get(1)?,
        item_name: r.get(2)?,
        store: r.get(3)?,
        purchase_date: r.get(4)?,
        amount: r.get(5)?,
        category: r.get(6)?,
        subcategory: r.get(7)?,
        delivery_date: r.get(8)?,
        record_time: r.get(9)?,
        note: r.get(10)?,
    })
}

/// 读侧点名的列，**顺序必须与 [`row_to_expense`] 的位置一一对应**。
///
/// 原先四处都写 `SELECT *`，而 `row_to_expense` 按 0..10 的位置取列 ⇒ 列序由库决定。
/// 旧版（Python 时代）整份导入的账本里 `expenses` 用的可以是同一批列名、不同的列序
/// （`init_db` 只补 `categories` 那一侧，`expenses` 是 `CREATE TABLE IF NOT EXISTS`，
/// 老表原样留着）：那种库里"店铺"会被读成"金额"，类型对不上的整行被静默丢掉，
/// 类型碰巧能读的则变成一条数字与文字互换的记录。
/// 点名之后列序不再参与；写侧本来就点名这十一列（少哪一列 `add_expense` 会直接失败），
/// 所以这个改法不引入新的失败形态。
const EXPENSE_COLS: &str = "id, type, item_name, store, purchase_date, amount, \
                            category, subcategory, delivery_date, record_time, note";

/// 把读出来的行收起来，顺手数出"整行读不出来"的那些。
///
/// 原先三处都是 `rows.flatten().collect()`：某一行转换失败就凭空消失。
/// 分页那一头的条数取的是 `COUNT(*)`，于是界面写着「共 37 条」却只列得出 30 条，
/// 日志一个字都没有 —— 少了列序这个错因之后这条路仍可能触发（外部工具往 `amount`
/// 里写过文字就是），所以要说出来。
///
/// 逐行收账；第二个值是**整行读不出来**的条数（读侧的决定要不要把它说出去）。
fn collect_expenses<I>(rows: I, which: &str) -> (Vec<Expense>, usize)
where
    I: Iterator<Item = rusqlite::Result<Expense>>,
{
    let mut out = Vec::new();
    let mut dropped = 0usize;
    for row in rows {
        match row {
            Ok(e) => out.push(e),
            Err(e) => {
                dropped += 1;
                tracing::debug!("记账有一行读不出来: {e}");
            }
        }
    }
    if dropped > 0 {
        tracing::error!(
            "记账读取（{which}）有 {dropped} 行整行读不出来：它们不会出现在列表里，\
             却仍被算进那一头的条数"
        );
    }
    (out, dropped)
}

/// 记账允许的类型值。
///
/// 合计 SQL 用的是**字面量**比较（`type='支出'` / `type='收入'`，见
/// `monthly_summary_detail`），所以一个拼错的值不会报错，只会在所有月度合计里
/// 静默算 0 —— 记录在列表里看得见、钱却怎么也对不上。挡在写入口比在读侧猜意图便宜。
const EXPENSE_TYPES: [&str; 2] = ["支出", "收入"];

/// 分类的「适用方向」合法值 —— **不是** [`EXPENSE_TYPES`] 那一组。
///
/// 两串中文是**流水**的收支（写进 `expenses.type`，被合计 SQL 按字面量比较）；
/// 这三个英文串是**分类**的取值，来源是面板的三个选项
/// （`accounting_plugin.lua` 的 expense/income/both）与预置分类 `DEFAULT_CATEGORIES`。
/// 原先这一列收任意字符串：打错的值既不会报错，也不会生效 —— 它只在插件的标签
/// 兜底里被显示成「双向」（`t == "income" and 收入 or (t == "expense" and 支出 or 双向")`），
/// 于是用户以为改了类型，实际那行永远是"双向"。
const CATEGORY_TYPES: [&str; 3] = ["expense", "income", "both"];

/// 添加记账记录，返回 id。
#[allow(clippy::too_many_arguments)]
pub fn add_expense(
    rtype: &str,
    item_name: &str,
    store: Option<&str>,
    purchase_date: &str,
    amount: f64,
    category: Option<&str>,
    subcategory: Option<&str>,
    note: Option<&str>,
) -> i64 {
    add_expense_outcome(
        rtype,
        item_name,
        store,
        purchase_date,
        amount,
        category,
        subcategory,
        note,
    )
    .unwrap_or(-1)
}

/// 与 [`add_expense`] 同一条写入路，但把**为什么没写进去**原样交回调用方。
///
/// `-1` 以前有四个来源（库打不开 / 类型不在允许值 / 日期不认 / INSERT 失败），而面板对
/// 它只会念「记账库写入失败（库正被占用或打不开）」——用户填了 `2026-13-01` 被告知去查
/// 数据库，是把人往错的方向支使。宿主内部本来就分开记日志，只是没交给调用方。
#[allow(clippy::too_many_arguments)]
pub fn add_expense_outcome(
    rtype: &str,
    item_name: &str,
    store: Option<&str>,
    purchase_date: &str,
    amount: f64,
    category: Option<&str>,
    subcategory: Option<&str>,
    note: Option<&str>,
) -> Result<i64, String> {
    let conn = match open() {
        Ok(c) => c,
        // 面板那一头对 -1 说的是「记账库没打开或写入失败」，而宿主对"为什么不写"
        // 原先一个字都不留（与 `add_category` 那处同形）
        Err(e) => {
            tracing::error!("添加记账记录「{item_name}」失败：记账库打不开: {e}");
            return Err(format!("记账库打不开：{e}"));
        }
    };
    let rtype = rtype.trim();
    if !EXPENSE_TYPES.contains(&rtype) {
        tracing::warn!("记账类型「{rtype}」不在允许值里（支出/收入），这条没写进去");
        return Err(format!("记账类型「{rtype}」不在允许值里（支出/收入）"));
    }
    // 金额必须是有限数：面板那格是自由文本，`tonumber("1e999")` 在 Lua 里就是 `inf`，
    // 它能过面板那句"金额要大于 0"。写进库之后 inf 跟着进月度合计，一次手滑就让总额
    // 再也对不上；NaN 则被 SQLite 存成 NULL —— 那一行读取侧整行丢掉，条数却照算。
    if !amount.is_finite() {
        tracing::warn!("记账金额「{amount}」不是有限数，这条没写进去");
        return Err(format!("金额「{amount}」不是有限数（写 12.50 这种普通数）"));
    }
    // 非正数同样挡在这里：面板那句"金额要大于 0"是**面板的**校验，不是宿主的契约。
    // 宿主是插件可直接调用的入口（`focusflow.accounting_add`），收下一笔 -50 会让
    // 「本月总支出」倒着走、分类净额翻号；收下 0 则是一行看得见却不进任何合计的账。
    if amount <= 0.0 {
        tracing::warn!("记账金额「{amount}」不是正数，这条没写进去");
        return Err(format!("金额「{amount}」必须大于 0（记账不收负数与零）"));
    }
    // 日期尺子与读侧同一把（见 `normalize_date_filter`）。**空串也拒**：原先空值
    // 原样落库（`purchase_date TEXT NOT NULL` 容得下 `""`），因为**面板**自己会在
    // 提交前填今天 —— 那是面板的私有知识，不是宿主的契约。宿主收下空值就等于允许
    // 任何调用方写出一行"对月度合计与日期区间隐身、却照常进分类盈亏"的账。
    // 要"今天"就自己算好传进来。
    let date = match normalize_date_filter(purchase_date) {
        Some(d) => d,
        None => {
            tracing::warn!(
                "记账日期「{purchase_date}」不是可识别的日期（空值也算不可识别），这条没写进去"
            );
            return Err(format!(
                "日期「{purchase_date}」不是可识别的日期（要 2026-09-01 这种，或 20260901）"
            ));
        }
    };
    let record_time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let r = conn.execute(
        "INSERT INTO expenses
         (type, item_name, store, purchase_date, amount, category, subcategory, record_time, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            rtype,
            item_name,
            store,
            date,
            amount,
            blank_to_none(category),
            blank_to_none(subcategory),
            record_time,
            note
        ],
    );
    match r {
        Ok(_) => Ok(conn.last_insert_rowid()),
        Err(e) => {
            tracing::error!("添加记账失败: {e}");
            Err(format!("写入记账库失败：{e}"))
        }
    }
}

/// 更新记账记录，失败时交出**可直接显示的原因**。
///
/// 与 [`add_expense_outcome`] 同一口径：四个败法（库打不开／类型不在允许值／日期不可
/// 识别／那句写没写成）加上「这一条已经不在了」各自一句话。原来这里只回 `bool`，
/// 原因一律只进日志，而面板把五种情况念成同一句「没改成」——用户改的是日期里的一个
/// 字，屏上却让他去查谁占着库。
pub fn update_expense_outcome(id: i64, e: &Expense) -> Result<(), String> {
    let conn = match open() {
        Ok(c) => c,
        // 原先是 `Err(_) => return false`，一行日志都不留：面板显示"更新失败"，
        // 而到底是那句 UPDATE 没写成、还是库压根没打开，事后无从查证
        Err(err) => {
            tracing::error!("更新记账记录 #{id} 失败：记账库打不开: {err}");
            return Err(format!("记账库打不开：{err}"));
        }
    };
    let rtype = e.rtype.trim();
    if !EXPENSE_TYPES.contains(&rtype) {
        tracing::warn!("记账类型「{rtype}」不在允许值里（支出/收入），#{id} 没改");
        return Err(format!("记账类型「{rtype}」不在允许值里（支出/收入）"));
    }
    // 与 `add_expense_outcome` 同一道闸：改一笔同样能把 inf/NaN 写进库。
    if !e.amount.is_finite() {
        tracing::warn!("记账金额「{}」不是有限数，#{id} 没改", e.amount);
        return Err(format!(
            "金额「{}」不是有限数（写 12.50 这种普通数）",
            e.amount
        ));
    }
    if e.amount <= 0.0 {
        tracing::warn!("记账金额「{}」不是正数，#{id} 没改", e.amount);
        return Err(format!(
            "金额「{}」必须大于 0（记账不收负数与零）",
            e.amount
        ));
    }
    // 老库里一条日期没补零的记录，用户改个名字顺手就被修成补零形态（而不是被拒）；
    // 认不出来或空值才报错（空值被拒的理由见 `add_expense`）。
    let date = match normalize_date_filter(&e.purchase_date) {
        Some(d) => d,
        None => {
            tracing::warn!(
                "记账日期「{}」不是可识别的日期，#{id} 没改",
                e.purchase_date
            );
            return Err(format!(
                "日期「{}」不是可识别的日期（要 2026-09-01 这种，或 20260901）",
                e.purchase_date
            ));
        }
    };
    // 三种结局分开：这一条本来就不在（别的窗口删过 / 传进来的 id 是旧的）与
    // "这次写没写成"是两件事。旧写法 `.map(|n| n > 0).unwrap_or(false)` 把它们
    // 与"库打不开"折成同一个 false，而且这一条链上一行日志都没有。
    match conn.execute(
        "UPDATE expenses SET type=?1, item_name=?2, store=?3, purchase_date=?4,
         amount=?5, category=?6, subcategory=?7, note=?8 WHERE id=?9",
        rusqlite::params![
            rtype,
            e.item_name,
            e.store,
            date,
            e.amount,
            blank_to_none(e.category.as_deref()),
            blank_to_none(e.subcategory.as_deref()),
            e.note,
            id
        ],
    ) {
        Ok(n) if n > 0 => Ok(()),
        Ok(_) => {
            tracing::warn!(
                "更新记账记录 #{id}：这一条已经不在了（大概另一个窗口刚删掉），没有任何改动"
            );
            Err(format!(
                "记录 #{id} 已经不在了（大概另一个窗口刚删过），这次没有任何改动"
            ))
        }
        Err(err) => {
            tracing::error!("更新记账记录 #{id} 没写成: {err}");
            Err(format!("写入记账库失败：{err}"))
        }
    }
}

/// 只要"改成了没有"的那层包装（老调用方的形状不变）。
pub fn update_expense(id: i64, e: &Expense) -> bool {
    update_expense_outcome(id, e).is_ok()
}

/// 删除记账记录。
///
/// 对外的 bool 口径不变（宿主与面板都读它），但把"这件事没得到答案"
/// 与"这一条本来就不在"分开放进 `Result`：旧写法是一条
/// `open().and_then(execute).map(n| n>0).unwrap_or(false)`，库打不开、语句失败、
/// 行不存在三种结局全是同一个 false，而整条链上一行日志都没有 ——
/// 面板那句「有 N 条没删成」因此既查不到原因，也没法告诉用户
/// 该刷新一下还是该去看磁盘。
pub fn delete_expense(id: i64) -> bool {
    match try_delete_expense(id) {
        Ok(deleted) => deleted,
        Err(e) => {
            tracing::error!("删除记账记录 #{id} 没做成: {e}");
            false
        }
    }
}

/// `Ok(true)` 删掉了这一条；`Ok(false)` 执行成功但那一行本来就不在；
/// `Err(原因)` 是**没机会知道结果**（库打不开、语句失败）。
fn try_delete_expense(id: i64) -> Result<bool, String> {
    let conn = open().map_err(|e| format!("记账库打不开: {e}"))?;
    conn.execute("DELETE FROM expenses WHERE id=?1", [id])
        .map(|n| n > 0)
        .map_err(|e| format!("DELETE 失败: {e}"))
}

/// 获取全部记账记录（按 id 降序）。
///
/// 读不出来与"一条记录都没有"必须分开说话：这里的调用方（`host.rs` 的 `accounting_list`）
/// 把返回的数组直接交给面板，空数组会被渲染成「（暂无数据）」——
/// 库被别的连接握着、页坏了、临时目录读不动都会走成那句话，而日志里一个字都没有，
/// 用户看到的和"我把记录删光了"完全一样。
pub fn get_all_expenses(limit: i64) -> Vec<Expense> {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("读记账记录列表失败：记账库打不开: {e}");
            return Vec::new();
        }
    };
    let mut stmt = match conn.prepare(&format!(
        "SELECT {EXPENSE_COLS} FROM expenses ORDER BY id DESC LIMIT ?1"
    )) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("读记账记录列表失败：准备查询就没过（{e}）");
            return Vec::new();
        }
    };
    let result = stmt.query_map([limit], row_to_expense);
    match result {
        Ok(rows) => collect_expenses(rows, "全部记录").0,
        Err(e) => {
            tracing::error!("读记账记录列表失败：查询开始就失败（{e}）");
            Vec::new()
        }
    }
}

/// 按日期筛选。
pub fn get_expenses_by_date(date: &str) -> Vec<Expense> {
    let conn = match open() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let mut stmt = match conn.prepare(&format!(
        "SELECT {EXPENSE_COLS} FROM expenses WHERE purchase_date=?1 ORDER BY id DESC"
    )) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let result = stmt.query_map([date], row_to_expense);
    match result {
        Ok(rows) => collect_expenses(rows, "按日期筛选").0,
        Err(_) => Vec::new(),
    }
}

/// 分类类型的写入侧闸：trim 后必须落在 [`CATEGORY_TYPES`] 里，否则 None。
fn normalize_category_type(raw: &str) -> Option<String> {
    let t = raw.trim();
    CATEGORY_TYPES.contains(&t).then(|| t.to_string())
}

/// 添加分类。
pub fn add_category(name: &str, ctype: &str, subs: &[String]) -> i64 {
    // trim + 拒空。空名以前真能建出来（`categories` 只有 NOT NULL + UNIQUE），
    // 而它的行 id 就是 `""` —— 记账面板里 `""` 同时是"未选中"的哨兵
    // （`m_del_cat_sel` / `m_edit_cat_sel` 开头都是 `if name == "" then return`），
    // 于是**这个分类建得出来却永远删不掉、改不了、挂不上子分类**。
    // 带首尾空格的名字同样危险：记录侧写分类时走 `blank_to_none`（本文件里会 trim），
    // 存成"餐饮"而分类表里是" 餐饮"，按它筛选恒为 0 条。
    let name = name.trim();
    if name.is_empty() {
        tracing::warn!("分类名为空，已拒绝创建（空名会成为一个在界面上删不掉的分类）");
        return -1;
    }
    // 类型也走白名单（见 `CATEGORY_TYPES`）：原先任意字符串都能落库，而它唯一的
    // 症状是"这个分类在界面上永远显示双向"—— 插件的标签兜底臂把不认识的值都念成双向。
    let ctype = match normalize_category_type(ctype) {
        Some(t) => t,
        None => {
            tracing::warn!(
                "分类类型「{ctype}」不在允许值里（expense/income/both），分类 [{name}] 没建"
            );
            return -1;
        }
    };
    let conn = match open() {
        Ok(c) => c,
        // 原先这里是 `Err(_) => return -1`，一行日志都不留 —— 而面板那一头
        // （`host.rs` 的 `accounting_category_add`）对 -1 说的是
        // 「记账库没打开或写入失败（详见日志）」，那句话把人指向日志里一条根本不存在的记录。
        Err(e) => {
            tracing::error!("添加分类 [{name}] 失败：记账库打不开: {e}");
            return -1;
        }
    };
    // 查重用**同一个连接**，并把"读不出来"与"没有这个分类"分开。
    // 原先调的是 `category_type(name)`，它自己又 `open().ok()?` 一次：库被别的连接握着时
    // 它回 `None`，也就是"没有这个分类" ⇒ 于是往下走 INSERT OR IGNORE，被 UNIQUE 挡下
    // （一条都没插），最后再按名字回读拿到**已存在那一条**的 id（> 0）⇒
    // 面板报「分类 [x] 已添加」，而这次传的类型与子分类一个字都没落库。
    let exists = conn.query_row(
        "SELECT 1 FROM categories WHERE name=?1",
        [name],
        |_r| -> rusqlite::Result<()> { Ok(()) },
    );
    match exists {
        Ok(()) => {
            tracing::warn!(
                "分类 [{name}] 已经存在：这次传的类型「{ctype}」与子分类都没有落库（要改请用「修改分类」）"
            );
            return -1;
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => {}
        Err(e) => {
            tracing::error!(
                "添加分类 [{name}] 失败：查重这一步读不出来（{e}），不按「没有这个分类」继续往下写"
            );
            return -1;
        }
    }
    let subs_json = subs.join(",");
    // 不再用 `INSERT OR IGNORE` + 事后按名字回读猜 id：
    // `execute` 的返回值说的就是"这一条是不是我插进去的"，`last_insert_rowid()` 免掉
    // 第二次查询 —— 那次回读原先 `unwrap_or(-1)`，读不动时会把**已经建好的分类**报成失败。
    match conn.execute(
        "INSERT INTO categories (name, type, subs) VALUES (?1, ?2, ?3)",
        rusqlite::params![name, ctype, subs_json],
    ) {
        Ok(_) => conn.last_insert_rowid(),
        Err(e) => {
            tracing::error!("添加分类失败: {e}");
            -1
        }
    }
}

/// 重命名分类（同步更新已记账记录的分类名），返回 (成功, 错误信息)。
pub fn update_category(old_name: &str, new_name: &str, ctype: Option<&str>) -> (bool, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => return (false, format!("打开数据库失败: {e}")),
    };
    if old_name == new_name && ctype.is_none() {
        return (false, "没有需要修改的内容".into());
    }
    // 先 trim 再判空：`"   ".is_empty()` 是 false，所以一个纯空格的分类名以前能改成功，
    // 而它此后再也匹配不上任何记录（见 `add_category` 里那段）。
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return (false, "分类名不能为空".into());
    }
    // 重名检查
    let dup: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM categories WHERE name=?1 AND name!=?2",
            rusqlite::params![new_name, old_name],
            |r| r.get(0),
        )
        .unwrap_or(0)
        > 0;
    if dup {
        return (false, format!("分类 [{new_name}] 已存在"));
    }
    // 类型传了就校验（同 `add_category`）：原先打错的值会照样落库，而它的症状只是
    // 界面上那个分类永远显示「双向」。
    let ctype = match ctype {
        Some(t) => match normalize_category_type(t) {
            Some(norm) => Some(norm),
            None => {
                return (
                    false,
                    format!(
                        "分类类型「{t}」不在允许值里（expense/income/both），[{old_name}] 没改"
                    ),
                )
            }
        },
        None => None,
    };
    // 两条 UPDATE 必须同事务：分类表改了名而 expenses 没跟上时，
    // 按分类筛选会一条都查不出来，而界面已经提示"更新成功"。
    // 显式 BEGIN IMMEDIATE：立刻拿写锁，失败就明确报错，绝不部分更新。
    if let Err(e) = conn.execute("BEGIN IMMEDIATE;", []) {
        return (false, format!("更新失败: {e}"));
    }
    let apply = (|| -> rusqlite::Result<usize> {
        let n = match ctype {
            Some(t) => conn.execute(
                "UPDATE categories SET name=?1, type=?2 WHERE name=?3",
                rusqlite::params![new_name, t, old_name],
            )?,
            None => conn.execute(
                "UPDATE categories SET name=?1 WHERE name=?2",
                rusqlite::params![new_name, old_name],
            )?,
        };
        if n > 0 {
            // 分类表已改名，历史记录必须同步，否则按分类筛选查不到任何记录
            conn.execute(
                "UPDATE expenses SET category=?1 WHERE category=?2",
                rusqlite::params![new_name, old_name],
            )?;
        }
        Ok(n)
    })();
    match apply {
        Ok(0) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("分类 [{old_name}] 不存在"))
        }
        Ok(_) => match conn.execute("COMMIT;", []) {
            Ok(_) => (true, "更新成功".into()),
            Err(e) => {
                let _ = conn.execute("ROLLBACK;", []);
                (false, format!("更新失败: {e}"))
            }
        },
        Err(e) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("更新失败: {e}"))
        }
    }
}

/// 删除分类（不影响已记账记录，其 category 字段保留原字符串），返回 (成功, 错误信息)。
pub fn delete_category(name: &str) -> (bool, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => return (false, format!("打开数据库失败: {e}")),
    };
    match conn.execute("DELETE FROM categories WHERE name=?1", [name]) {
        Ok(n) if n > 0 => (true, "删除成功".into()),
        Ok(_) => (false, format!("分类 [{name}] 不存在")),
        Err(e) => (false, format!("删除失败: {e}")),
    }
}

/// 修改分类类型（expense/income/both）。
pub fn update_category_type(name: &str, ctype: &str) -> bool {
    let Some(norm) = normalize_category_type(ctype) else {
        tracing::warn!(
            "分类类型「{ctype}」不在允许值里（expense/income/both），分类 [{name}] 没改"
        );
        return false;
    };
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("改分类 [{name}] 的类型失败：记账库打不开: {e}");
            return false;
        }
    };
    match conn.execute(
        "UPDATE categories SET type=?1 WHERE name=?2",
        rusqlite::params![norm, name],
    ) {
        Ok(n) if n > 0 => true,
        // 「这个分类不在库里」与「那句 UPDATE 没写成」以前都是同一个 false，
        // 而面板对两者说的都是"改类型失败" —— 前者刷新一下就好，后者要去查盘
        Ok(_) => {
            tracing::warn!("改分类 [{name}] 的类型：库里没有这个分类，没有任何改动");
            false
        }
        Err(e) => {
            tracing::error!("改分类 [{name}] 的类型没写成: {e}");
            false
        }
    }
}

/// 一个分类现有的子分类清单，三种结局分开交回来。
///
/// 三个调用点接下来写的都是 `UPDATE categories SET subs=<整列>` —— **覆盖**，不是追加。
/// 所以"读不出来"绝不能被折成"里面是空的"：`add_subcategory` 正是那条路 ——
/// 一次读失败（值类型不对、页面坏了、库被握着）之后它照样往下写，
/// 结果是把用户已有的整列子分类换成刚加的那一个，还回一句「添加成功」。
enum SubsRead {
    Present(Vec<String>),
    MissingCategory,
    Unreadable(String),
}

fn read_subs(conn: &Connection, category: &str) -> SubsRead {
    match conn.query_row(
        "SELECT subs FROM categories WHERE name=?1",
        [category],
        |r| r.get::<_, Option<String>>(0),
    ) {
        // NULL = 这一栏没声明（旧库可空列 / 手改），按"没有子分类"处理；只有真正的
        // 非文本坏值（BLOB 之类）才算 Unreadable —— 后者整列覆盖会丢数据，必须拒绝。
        Ok(raw) => SubsRead::Present(parse_subs(raw.as_deref().unwrap_or(""))),
        Err(rusqlite::Error::QueryReturnedNoRows) => SubsRead::MissingCategory,
        Err(e) => SubsRead::Unreadable(format!(
            "读分类 [{category}] 的子分类清单失败: {e} —— 这一列要被整列覆盖，读不动时不能接着写"
        )),
    }
}

/// 为分类添加子分类，返回 (成功, 错误信息)。
pub fn add_subcategory(category: &str, sub_name: &str) -> (bool, String) {
    let sub_name = sub_name.trim();
    if sub_name.is_empty() {
        return (false, "子分类名不能为空".into());
    }
    if sub_name == "[]" {
        return (
            false,
            "子分类名不能写成 []：[] 是 subs 列里表示「没有子分类」的占位值，\
             存进去之后任何清单都不会显示它，也删不掉"
                .into(),
        );
    }
    if sub_name.contains(',') {
        return (
            false,
            "子分类名里不能带逗号：逗号是 subs 列的内部分隔符，\"a,b\" 会被存成两个子分类".into(),
        );
    }
    let conn = match open() {
        Ok(c) => c,
        Err(e) => return (false, format!("打开数据库失败: {e}")),
    };
    let subs_raw: Vec<String> = match read_subs(&conn, category) {
        SubsRead::Present(v) => v,
        SubsRead::MissingCategory => return (false, format!("分类 [{category}] 不存在")),
        SubsRead::Unreadable(e) => return (false, e),
    };
    let mut subs = subs_raw;
    if subs.iter().any(|s| s == sub_name) {
        return (
            false,
            format!("子分类 [{sub_name}] 在 [{category}] 下已存在"),
        );
    }
    subs.push(sub_name.to_string());
    match conn.execute(
        "UPDATE categories SET subs=?1 WHERE name=?2",
        rusqlite::params![subs.join(","), category],
    ) {
        Ok(n) if n > 0 => (true, "添加成功".into()),
        Ok(_) => (false, format!("分类 [{category}] 不存在")),
        Err(e) => (false, format!("添加失败: {e}")),
    }
}

/// 重命名子分类（同步更新已记账记录），返回 (成功, 错误信息)。
pub fn update_subcategory(category: &str, old_sub: &str, new_sub: &str) -> (bool, String) {
    let new_sub = new_sub.trim();
    if new_sub.is_empty() {
        return (false, "子分类名不能为空".into());
    }
    if new_sub == "[]" {
        return (
            false,
            "子分类名不能改成 []：[] 是 subs 列里表示「没有子分类」的占位值，\
             改完之后这一项会从所有清单里消失，也删不掉"
                .into(),
        );
    }
    if old_sub == new_sub {
        return (false, "没有需要修改的内容".into());
    }
    let conn = match open() {
        Ok(c) => c,
        Err(e) => return (false, format!("打开数据库失败: {e}")),
    };
    let mut subs: Vec<String> = match read_subs(&conn, category) {
        SubsRead::Present(v) => v,
        SubsRead::MissingCategory => return (false, format!("分类 [{category}] 不存在")),
        SubsRead::Unreadable(e) => return (false, e),
    };
    if new_sub.contains(',') {
        return (
            false,
            "子分类名里不能带逗号：逗号是 subs 列的内部分隔符".into(),
        );
    }
    if subs.iter().any(|s| s == new_sub) {
        return (
            false,
            format!("子分类 [{new_sub}] 在 [{category}] 下已存在"),
        );
    }
    let idx = subs.iter().position(|s| s == old_sub);
    // 「分类管理」右侧那张表把**记录里出现过**的子分类也并进来了（见
    // `subcategories_readout`），而声明清单里没有它。只认声明那一栏的话，这类行
    // 看得见、改名/删除却永远答"不存在"（删过分类再加回来、或导入的老数据就是这样）。
    if idx.is_none() {
        match subs_in_records(&conn, category) {
            Ok(seen) if seen.iter().any(|s| s == old_sub) => {}
            Ok(_) => return (false, format!("子分类 [{old_sub}] 不存在")),
            Err(e) => return (false, format!("读记录里的子分类失败: {e}")),
        }
    }
    let declared_has = idx.is_some();
    if let Some(i) = idx {
        subs[i] = new_sub.to_string();
    }
    // 与 update_category 同理：分类表的 subs 与 expenses.subcategory
    // 必须一起改，否则按子分类筛选查不到记录却提示"更新成功"。
    if let Err(e) = conn.execute("BEGIN IMMEDIATE;", []) {
        return (false, format!("更新失败: {e}"));
    }
    let apply = (|| -> rusqlite::Result<usize> {
        // 只在声明清单里有它时才改 subs 列；记录里独有的那一条改名后仍由记录侧
        // 出现在列表里，不该顺手把它写进声明清单（那会让它删光记录后还留着）。
        let n = if declared_has {
            conn.execute(
                "UPDATE categories SET subs=?1 WHERE name=?2",
                rusqlite::params![subs.join(","), category],
            )?
        } else {
            1
        };
        if n > 0 {
            conn.execute(
                "UPDATE expenses SET subcategory=?1 WHERE category=?2 AND subcategory=?3",
                rusqlite::params![new_sub, category, old_sub],
            )?;
        }
        Ok(n)
    })();
    match apply {
        Ok(0) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("分类 [{category}] 不存在"))
        }
        Ok(_) => match conn.execute("COMMIT;", []) {
            Ok(_) => (true, "更新成功".into()),
            Err(e) => {
                let _ = conn.execute("ROLLBACK;", []);
                (false, format!("更新失败: {e}"))
            }
        },
        Err(e) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("更新失败: {e}"))
        }
    }
}

/// 删除子分类，返回 (成功, 错误信息)。
pub fn delete_subcategory(category: &str, sub_name: &str) -> (bool, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => return (false, format!("打开数据库失败: {e}")),
    };
    let all: Vec<String> = match read_subs(&conn, category) {
        SubsRead::Present(v) => v,
        SubsRead::MissingCategory => return (false, format!("分类 [{category}] 不存在")),
        SubsRead::Unreadable(e) => return (false, e),
    };
    let declared_has = all.iter().any(|s| s == sub_name);
    if !declared_has {
        // 同 `update_subcategory`：记录里出现过、声明清单里没有的子分类也在界面上，
        // 删它必须清掉记录那一侧，不能答"不存在"。
        match subs_in_records(&conn, category) {
            Ok(seen) if seen.iter().any(|s| s == sub_name) => {}
            Ok(_) => return (false, format!("子分类 [{sub_name}] 不存在")),
            Err(e) => return (false, format!("读记录里的子分类失败: {e}")),
        }
    }
    let subs: Vec<String> = all
        .iter()
        .filter(|s| s.as_str() != sub_name)
        .cloned()
        .collect();
    // 两条 UPDATE 必须同事务，且必须**一起**做：`get_subcategories` 会把"记录里出现过
    // 的子分类"并回列表（见它那段注释），所以只改 categories.subs 的话，删掉的子分类
    // 立刻又出现在下拉里 —— 插件页刚说完"子分类 […] 已删除"，细分盈亏里它也还在。
    // 与 update_subcategory / update_category 同一口径。
    if let Err(e) = conn.execute("BEGIN IMMEDIATE;", []) {
        return (false, format!("删除失败: {e}"));
    }
    let apply = (|| -> rusqlite::Result<usize> {
        let n = conn.execute(
            "UPDATE categories SET subs=?1 WHERE name=?2",
            rusqlite::params![subs.join(","), category],
        )?;
        if n > 0 {
            conn.execute(
                "UPDATE expenses SET subcategory=NULL WHERE category=?1 AND subcategory=?2",
                rusqlite::params![category, sub_name],
            )?;
        }
        Ok(n)
    })();
    match apply {
        Ok(0) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("分类 [{category}] 不存在"))
        }
        Ok(_) => match conn.execute("COMMIT;", []) {
            Ok(_) => (true, "删除成功".into()),
            Err(e) => {
                let _ = conn.execute("ROLLBACK;", []);
                (false, format!("删除失败: {e}"))
            }
        },
        Err(e) => {
            let _ = conn.execute("ROLLBACK;", []);
            (false, format!("删除失败: {e}"))
        }
    }
}

/// 「这个分类是什么类型」的三种结局。
///
/// 形状与理由同 `db::connection::Presence`（那边钉的是"有没有这张表/这一列"）：
/// 旧写法是 `open().ok()?` 再 `.ok()`，三个臂全折成同一个 `None`，而它们的下一步**相反** ——
/// "真没有这条分类"该照旧走写入，"这一轮读不出来"什么都不该决定。
/// 折成一件事的症状在插件那一头最刺眼：`accounting_category_type` 把 `None` 印成空串，
/// 分类表里那一格被画成「双向」，而「修改分类」弹窗拿不到类型时**留着上一个分类的类型**
/// 显示，用户按保存就把那个旧值写进了这个分类。
#[derive(Debug, PartialEq, Eq)]
pub enum CategoryType {
    /// 读出来了：库里那一格的内容（旧数据里可能是空串 —— 那是"没设类型"，仍算读全了）
    Value(String),
    /// 读全了，但没有这么一条分类（连 `categories` 这张表都还没有，也算这一支）
    Absent,
    /// 这一轮答不上来：库打不开、被别的连接握着、或这一行读不动；原因带回去
    Unreadable(String),
}

/// 查询分类类型（expense/income/both），并说清**这一轮到底答没答上**。
pub fn category_type(name: &str) -> CategoryType {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("记账库打不开: {e}");
            tracing::error!("分类 [{name}] 的类型读不出来（{why}）—— 这不是「没有这个分类」");
            return CategoryType::Unreadable(why);
        }
    };
    match conn.query_row("SELECT type FROM categories WHERE name=?1", [name], |r| {
        r.get::<_, Option<String>>(0)
    }) {
        Ok(Some(v)) => CategoryType::Value(v),
        // 库里这格是 NULL：读全了，只是没设类型。与"读不出来"要分开（前者画「双向」是对的）
        Ok(None) => CategoryType::Value(String::new()),
        Err(rusqlite::Error::QueryReturnedNoRows) => CategoryType::Absent,
        Err(e) => {
            // 「没有 categories 这张表」是真没有数据（全新库、或还没跑过建表），
            // 与"这张表读不动"是两种结局 —— 口径同全历史「最高单日」那条（读不出来的那一年
            // 不许当成"那一年没纪录"，见 `db::queries::year_max_day_in_conn` 的三臂）。
            if e.to_string().contains("no such table") {
                return CategoryType::Absent;
            }
            let why = format!("分类 [{name}] 的类型读不出来: {e}");
            tracing::error!("{why} —— 这不是「没有这个分类」");
            CategoryType::Unreadable(why)
        }
    }
}

/// 获取所有分类，并说清这份清单**能不能当完整答案用**：`(清单, 没读全的原因)`，
/// 原因空串 = 每一行都读出来了。
///
/// 第二个值不是装饰：界面调用方拿这份清单去判「用户筛的那个分类还在不在」
/// （`accounting_plugin.lua` 的 `reset_stale_filters`）。原先三个失败臂一律
/// `return Vec::new()` 且一条日志不写，「这一行读不动 / 库被别的连接握着 / 库打不开」
/// 与「用户把分类删光了」是同一个答案 —— 于是面板替用户把筛选条件与弹窗草稿里的分类
/// 一起清零，看起来就像用户自己删掉的。口径与本文件里的 `collect_expenses` 一致：
/// 读不出来的那些必须点名，且不许被当成「没有」。
pub fn get_all_categories() -> (Vec<Category>, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("记账库打不开: {e}");
            tracing::error!(
                "读取分类清单失败：{why}（分类不是被删了，是这一次读不出来，界面不会据此改掉筛选条件）"
            );
            return (Vec::new(), why);
        }
    };
    let mut stmt = match conn.prepare("SELECT id, name, type, subs FROM categories ORDER BY id") {
        Ok(s) => s,
        Err(e) => {
            let why = format!("分类表读不出来（语句准备不了）: {e}");
            tracing::error!("读取分类清单失败：{why}");
            return (Vec::new(), why);
        }
    };
    let result = stmt.query_map([], |r| {
        // `subs` 在旧库/手改里可能是 NULL：那是"这一栏没声明"，不是"整行读不出来"。
        // 按非 Option 的 String 读会让这一行解码失败、整个分类从清单里消失（连增删改都拒绝它）。
        let subs_raw: Option<String> = r.get(3)?;
        let subs: Vec<String> = parse_subs(subs_raw.as_deref().unwrap_or(""));
        Ok(Category {
            id: r.get(0)?,
            name: r.get(1)?,
            ctype: r.get(2)?,
            subs,
        })
    });
    let rows = match result {
        Ok(rows) => rows,
        Err(e) => {
            let why = format!("分类一条都没读出来: {e}");
            tracing::error!("读取分类清单失败：{why}");
            return (Vec::new(), why);
        }
    };

    let mut cats: Vec<Category> = Vec::new();
    let mut dropped = 0usize;
    let mut first_err: Option<String> = None;
    for row in rows {
        match row {
            Ok(c) => cats.push(c),
            Err(e) => {
                dropped += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    if dropped > 0 {
        let why = format!(
            "有 {dropped} 行分类整行读不出来（第一个原因：{}）",
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        );
        tracing::error!(
            "读取分类清单：{why}：它们不会出现在列表里，\
             所以这份清单不能用来断定某个分类已经没了"
        );
        return (cats, why);
    }
    (cats, String::new())
}

/// `categories.subs` 的解析口径（逗号分隔），全模块共用。
///
/// 刻意把字面量 `[]` 也当作"没有子分类"：建表语句给这列的默认值是 `'[]'`，
/// `ALTER TABLE ... ADD COLUMN subs TEXT NOT NULL DEFAULT '[]'` 补列时同样如此，
/// 于是**从旧版库迁移过来、原本一条子分类都没有**的分类，列里躺着的就是 `[]`。
/// 只按 `split(',')` 过滤空串的话，界面上会凭空多出一个名叫 `[]` 的子分类（还能被
/// 选中写进记录），而给它"添加子分类"会把 `[],新名字` 真的写回库里。
fn parse_subs(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "[]")
        .map(str::to_string)
        .collect()
}

/// 按 id 取记录，并交回"这一条为什么没答上"（空串 = 答上了，或确实没有这一条）。
///
/// 「没有这一条」与「读不出来」必须分得开：面板的编辑按钮拿不到记录就什么都不做，
/// 两种结局在用户眼里都是"按了没反应"。而读不出来时它还会把**上一条**的草稿留在
/// 面板上（`editing_id` 没设），下一次保存改的是别的东西。
pub fn get_expense_readout(id: i64) -> (Option<Expense>, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("读取记账记录 #{id} 失败：记账库打不开: {e}");
            return (None, format!("记账库打不开：{e}"));
        }
    };
    match conn.query_row(
        &format!("SELECT {EXPENSE_COLS} FROM expenses WHERE id=?1"),
        [id],
        row_to_expense,
    ) {
        Ok(e) => (Some(e), String::new()),
        Err(rusqlite::Error::QueryReturnedNoRows) => (None, String::new()),
        Err(e) => {
            tracing::error!("读取记账记录 #{id} 失败: {e}");
            (None, format!("这一条读不出来：{e}"))
        }
    }
}

/// 按 id 获取记录。
pub fn get_expense_by_id(id: i64) -> Option<Expense> {
    get_expense_readout(id).0
}

/// 分类下的子分类列表（分类表中声明的 + 记录中出现过的，去重合并）。
///
/// 只要清单的调用方用它；面板那一条走 [`subcategories_readout`]（多交回"这次哪一栏
/// 没答上来"）。这里把读不全折成空清单是可以的：读的人只拿它去并集/校验，
/// 而**屏上把"没读到"印成"没有"**才是这族缺陷的形状。
pub fn get_subcategories(category: &str) -> Vec<String> {
    subcategories_readout(category).0
}

/// 同一份清单，另交回"这一轮哪一栏没答上来"（空串 = 两栏都答上了）。
///
/// 为什么要有这一条：记账面板的下拉框与「分类管理」右侧那张表只有这一份清单可看，
/// 从前两处查询读不动都直接折进"这个分类没有子分类" —— 与真的没有长得一模一样，
/// 而用户会照着这个假读数以为自己没存过、或者去删那条其实还好好的筛选条件。
/// 口径与 `get_all_categories` 一致（清单 + 原因两个值），界面那边已有先例
/// （`accounting_plugin.lua` 的「分类清单这次没读全：…」那一行）。
pub fn subcategories_readout(category: &str) -> (Vec<String>, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            let why = format!("记账库打不开: {e}");
            tracing::error!("读取子分类失败（分类「{category}」）：{why}");
            return (Vec::new(), why);
        }
    };
    let mut out: Vec<String> = Vec::new();
    let mut misses: Vec<String> = Vec::new();
    // 分类表中声明的子分类
    match declared_subs(&conn, category) {
        Ok(declared) => merge_subs(&mut out, declared),
        Err(e) => misses.push(format!("声明的那一栏读不出来: {e}")),
    }
    // 记录中出现过的子分类
    match subs_in_records(&conn, category) {
        Ok(seen) => merge_subs(&mut out, seen),
        Err(e) => misses.push(format!("记录里出现过的那一栏读不出来: {e}")),
    }
    if misses.is_empty() {
        return (out, String::new());
    }
    let why = format!(
        "只读回一部分（{}）—— 少了的项是没读到，不是这个分类没有",
        misses.join("；")
    );
    tracing::error!("读取子分类失败（分类「{category}」）：{why}");
    (out, why)
}

/// 并进来去重，顺序按"声明的在前"（与这两问原本的先后一致）。
fn merge_subs(into: &mut Vec<String>, items: Vec<String>) {
    for s in items {
        if !into.contains(&s) {
            into.push(s);
        }
    }
}

/// 第一问：这个分类在 `categories` 里声明了哪几个子分类。
/// 一个分类名最多一行（`name` 上有 UNIQUE），但这里按行读，多出来的行也并进来。
fn declared_subs(conn: &Connection, category: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT subs FROM categories WHERE name=?1")?;
    let mut rows = stmt.query([category])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        // NULL 按"这一栏没声明"处理，不判成整栏读不出来：schema 是
        // `NOT NULL DEFAULT '[]'`，手改出来的 NULL 不该让这一问连"没有"都说不上。
        let raw: Option<String> = row.get(0)?;
        merge_subs(&mut out, parse_subs(raw.as_deref().unwrap_or("")));
    }
    Ok(out)
}

/// 第二问：这个分类的记录里出现过哪些子分类（删了声明但留着的旧数据也算）。
fn subs_in_records(conn: &Connection, category: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT subcategory FROM expenses WHERE category=?1 AND subcategory IS NOT NULL AND subcategory != '' ORDER BY subcategory",
    )?;
    let mut out = Vec::new();
    for s in stmt.query_map([category], |r| r.get::<_, String>(0))? {
        let s = s?;
        if !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

/// 把"人手写出来的日期"规范成 `YYYY-MM-DD`：`2026-9-1`、`2026/09/01`、`2026.9.1`、
/// `20260901` 都收到同一个值；根本不是日期就返回 `None`。
///
/// 为什么要有它：`expenses.purchase_date` 存的是补零形态，而日期筛选是**字符串比较**
/// （`purchase_date >= ?`）。少一个零就漏：`"2026-9-1" > "2026-09-05"` 在字节序里成立
/// （`'9' > '0'`），于是"从 2026-9-1 起"恰好把整个九月上旬筛掉，而且一句错都不报。
/// 同一个弹窗里的日期控件给的却是补零形态（`kind="date"`）—— 同一个列两套口径。
pub fn normalize_date_filter(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split(['-', '/', '.']).collect();
    let (ys, ms, ds) = match parts.len() {
        3 => (parts[0], parts[1], parts[2]),
        // 紧凑写法 20260901：八位数字
        1 if parts[0].len() == 8 && parts[0].bytes().all(|b| b.is_ascii_digit()) => {
            let p = parts[0];
            (p.get(..4)?, p.get(4..6)?, p.get(6..8)?)
        }
        _ => return None,
    };
    let num = |seg: &str| -> Option<i64> {
        let t = seg.trim();
        if t.is_empty() || t.len() > 8 || !t.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        t.parse::<i64>().ok()
    };
    let (y, m, d) = (num(ys)?, num(ms)?, num(ds)?);
    if !(1970..=9999).contains(&y) {
        return None;
    }
    // from_ymd_opt 顺带管掉 2 月 30 日、13 月这类"数字都对但日子不存在"的输入
    chrono::NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

/// 分页 + 筛选查询：返回 `(records, total, gap)`。
/// category/subcategory/keyword/date_from/date_to 为空时不过滤。
///
/// `gap` 空串 = 这一页**读全了**；非空 = 这一份读数不完整（库打不开、条数或明细读不出来、
/// 有整行解码失败），句子里已带上能确定的那部分事实。调用方不许把 `(空, 0)` 念成
/// "一条记录都没有" —— 那正是这一栏原先的形状（读失败与真的没有共用同一句话）。
#[allow(clippy::too_many_arguments)]
pub fn get_expenses_page(
    page: i64,
    page_size: i64,
    category: Option<&str>,
    subcategory: Option<&str>,
    keyword: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
) -> (Vec<Expense>, i64, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("读记账分页失败：记账库打不开: {e}");
            return (
                Vec::new(),
                0,
                format!("记账库打不开，这一页一条都没读（{e}）"),
            );
        }
    };
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(c) = category.filter(|c| !c.is_empty()) {
        conds.push("category=?".to_string());
        params.push(rusqlite::types::Value::Text(c.to_string()));
    }
    if let Some(s) = subcategory.filter(|s| !s.is_empty()) {
        conds.push("subcategory=?".to_string());
        params.push(rusqlite::types::Value::Text(s.to_string()));
    }
    if let Some(k) = keyword.filter(|k| !k.is_empty()) {
        // 转义 LIKE 通配符，用户输入按字面匹配
        let escaped = k
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        conds.push(
            "(item_name LIKE ? ESCAPE '\\' OR category LIKE ? ESCAPE '\\'
             OR subcategory LIKE ? ESCAPE '\\' OR store LIKE ? ESCAPE '\\'
             OR note LIKE ? ESCAPE '\\')"
                .to_string(),
        );
        let like = format!("%{}%", escaped);
        for _ in 0..5 {
            params.push(rusqlite::types::Value::Text(like.clone()));
        }
    }
    // 日期两端先规范成库里那套补零形态，再进字符串比较（见 `normalize_date_filter`）。
    // 规范不出来的（"上个月"）按"这一条筛选不生效"处理：与其悄悄少筛一半，
    // 不如把全部列出来 —— 面板那一头会在筛选栏下面把"哪一条没认出来"说清楚。
    let from_norm = date_from
        .filter(|f| !f.is_empty())
        .and_then(normalize_date_filter);
    if let Some(f) = from_norm.as_deref() {
        conds.push("purchase_date>=?".to_string());
        params.push(rusqlite::types::Value::Text(f.to_string()));
    }
    let to_norm = date_to
        .filter(|t| !t.is_empty())
        .and_then(normalize_date_filter);
    if let Some(t) = to_norm.as_deref() {
        conds.push("purchase_date<=?".to_string());
        params.push(rusqlite::types::Value::Text(t.to_string()));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    };
    let page = page.clamp(1, 1_000_000);
    let page_size = page_size.clamp(1, 200);
    let offset = (page - 1) * page_size;

    let total: i64 = {
        let sql = format!("SELECT COUNT(*) FROM expenses{where_sql}");
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("读记账分页的条数失败（{e}）");
                return (Vec::new(), 0, format!("读条数的语句准备不了（{e}）"));
            }
        };
        let mut rows = match stmt.query(rusqlite::params_from_iter(params.iter())) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("读记账分页的条数失败：查询没跑起来（{e}）");
                return (Vec::new(), 0, format!("读条数的查询没跑起来（{e}）"));
            }
        };
        match rows.next() {
            Ok(Some(row)) => row.get(0).unwrap_or(0),
            Ok(None) => 0,
            Err(e) => {
                tracing::error!("读记账分页的条数失败：结果读不出来（{e}）");
                return (
                    Vec::new(),
                    0,
                    format!("条数读不出来（{e}）：这一页连『共几条』都没有答案"),
                );
            }
        }
    };

    // 按日期倒序（最新在前），同日期按 id 倒序。
    // 注意：占位符必须用位置 ?（不能用 ?1/?2 编号），否则带筛选时 LIMIT 会绑到筛选参数上
    let sql = format!(
        "SELECT {EXPENSE_COLS} FROM expenses{where_sql}
         ORDER BY purchase_date DESC, id DESC LIMIT ? OFFSET ?"
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(e) => {
            // 条数是刚刚才查证过的真数，不许在这里被改成 0：面板会因此显示
            // 「共 0 条」，而用户的记录一条都没少 —— 那是比"列不出来"更坏的一句假话。
            // 这一支的矛盾（有 N 条却列不出行）交给 gap 说清，不由条数撒谎来遮。
            tracing::error!(
                "读记账分页的明细失败（{e}）：条数 {total} 仍然有效，但这一页没有行可读"
            );
            return (
                Vec::new(),
                total,
                format!("这一页的明细没读出来（{e}）：共 {total} 条的计数仍然有效"),
            );
        }
    };
    let mut all_params: Vec<rusqlite::types::Value> = params;
    all_params.push(page_size.into());
    all_params.push(offset.into());
    let result = stmt.query_map(
        rusqlite::params_from_iter(all_params.iter()),
        row_to_expense,
    );
    let mut gap = String::new();
    let records = match result {
        Ok(rows) => {
            let (kept, dropped) = collect_expenses(rows, "分页列表");
            if dropped > 0 {
                gap = format!(
                    "这一页有 {dropped} 行整行读不出来：它们不会出现在列表里，\
                     却仍被算进共 {total} 条"
                );
            }
            kept
        }
        Err(e) => {
            tracing::error!("读记账分页的明细失败：查询没跑起来（{e}）：条数 {total} 仍然有效");
            gap = format!("这一页的明细没读出来（{e}）：共 {total} 条的计数仍然有效");
            Vec::new()
        }
    };
    (records, total, gap)
}

/// 月度汇总（含分类明细）：返回 (总支出, 总收入, 条数, [(分类, 净额=收入-支出)]，按净额降序)。
/// 金额按「分」求和的 SQL 片段（整数相加，精确）。
///
/// `amount` 是 REAL：逐条相加会累积二进制浮点误差（`0.1 + 0.2 =
/// 0.30000000000000004`），于是分类/月份汇总偶尔比明细逐条加起来多一分、
/// 少一分。整数加法没有这个问题，而 `ROUND(x * 100)` 对按两位小数录入的金额
/// 稳定收敛（REAL 里的 12.34 是 12.3400000000000002，×100 后 ROUND 回 1234）。
///
/// 刻意不改 schema、不改 Lua 侧的 f64 口径，只在聚合这一步归一：单条金额读出来
/// 仍是原样的 REAL，只有「合计」变成先化分、整数相加、最后除回 100。
fn sum_cents(inner: &str) -> String {
    format!("COALESCE(SUM(CAST(ROUND(({inner}) * 100) AS INTEGER)), 0)")
}

/// 上者的金额（元）形式：分维度求和后做一次除法，避免两端各自除完再相减又引入漂移
fn sum_amount_sql(inner: &str) -> String {
    format!("({}) / 100.0", sum_cents(inner))
}

/// 把用户或脚本给的月份写法归一成 `YYYY-MM`；认不出来返回 `None`。
///
/// 为什么要有它：月度汇总是拿 `purchase_date LIKE '<ym>%'` 做**字符串前缀**匹配，
/// 前缀本身直接决定统计范围，而 `ym` 是原样开放给第三方脚本的 `String`
/// （`plugins/host.rs` 的 `accounting_monthly*`）。不守这个口有三类静默错法：
/// - `"2026-1"`（人手写一月）：前缀命中 2026-10/11/12 三个月，而**真正的一月一条不算**；
/// - `""`：前缀成 `%` ⇒ 全时段总额被当成一个月报出去（Lua 表头还照原样印那个空 ym）；
/// - 含 `%` / `_`：LIKE 的通配符，等于让调用方自己拼窗口。
///   归一之后进 `LIKE` 的串只剩数字与 `-`，通配符没有入口。
pub fn normalize_month(raw: &str) -> Option<String> {
    let s = raw.trim();
    let parts: Vec<&str> = s.split(['-', '/', '.']).collect();
    let (ys, ms) = match parts[..] {
        [y, m] => (y, m),
        // 紧凑写法 202601
        [one] if one.len() == 6 && one.bytes().all(|b| b.is_ascii_digit()) => {
            (one.get(..4)?, one.get(4..)?)
        }
        _ => return None,
    };
    let num = |seg: &str| -> Option<i64> {
        if seg.is_empty() || seg.len() > 4 || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        seg.parse().ok()
    };
    let (y, m) = (num(ys)?, num(ms)?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    Some(format!("{y:04}-{m:02}"))
}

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

#[cfg(test)]
mod tests;
