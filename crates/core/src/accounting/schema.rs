//! 记账库的结构与初始化：建表 / 预置分类 / 旧库子分类合并 / purchase_date 格式补齐。
//!
//! O1.2 从 accounting/mod.rs 纯搬家拆出（不改逻辑）。初始化是"一次跑完就不再来"的形态，
//! 与日常 CRUD 分开放：改动初始化最容易伤到老库，单独一份文件也便于对照旧版 Python 行为。
use super::*;

/// 预置分类（首次初始化用，对标 Python 版 DEFAULT_CATEGORIES）。
/// 名称 -> (类型, 子分类列表)
pub(crate) const DEFAULT_CATEGORIES: &[(&str, &str, &[&str])] = &[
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

/// 往 `categories` 写一行，兼容 Python 旧库的 `created_at TEXT NOT NULL`。
///
/// 旧版结构里 `created_at` 没有默认值，迁移只补了 `subs` 而不改旧列；新库没有这一列。
/// 旧写法两条 INSERT（新增分类与默认分类预置）都只写 name/type/subs，于是在旧库上
/// 一条也写不进去：新增分类报 NOT NULL 失败，默认分类的 `INSERT OR IGNORE` 更会把
/// 失败静默吞掉。这里先问列在不在，在就带上 `datetime('now')`，不在就照旧只写三列；
/// 列清单读不出来时直接报错，不猜。
pub(crate) fn insert_category_row(
    conn: &Connection,
    name: &str,
    ctype: &str,
    subs_json: &str,
    or_ignore: bool,
) -> Result<(), String> {
    let has_created_at =
        match crate::db::connection::column_presence(conn, "categories", "created_at") {
            crate::db::connection::Presence::Yes => true,
            crate::db::connection::Presence::No => false,
            crate::db::connection::Presence::Unreadable(why) => return Err(why),
        };
    let verb = if or_ignore {
        "INSERT OR IGNORE"
    } else {
        "INSERT"
    };
    let sql = if has_created_at {
        format!(
            "{verb} INTO categories (name, type, subs, created_at) VALUES (?1, ?2, ?3, datetime('now'))"
        )
    } else {
        format!("{verb} INTO categories (name, type, subs) VALUES (?1, ?2, ?3)")
    };
    conn.execute(&sql, rusqlite::params![name, ctype, subs_json])
        .map(|_| ())
        .map_err(|e| format!("写入 categories 失败: {e}"))
}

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
        -- 记账自己的初始化标记。默认分类只在新库/旧库首次升级时预置一次，
        -- 用户删光分类后重启不能凭“表为空”把 13 个默认分类又种回来。
        CREATE TABLE IF NOT EXISTS accounting_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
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

    // 默认分类只在**第一次初始化**时预置：旧写法只看“分类表为空”，于是用户
    // 有意删光所有分类后，下一次启动又把 13 个默认分类种回来。标记写在
    // `accounting_meta` 里；升级前已有的库没有标记，但表非空，补上标记即可。
    let defaults_seeded = match conn.query_row(
        "SELECT value FROM accounting_meta WHERE key='defaults_seeded'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        Ok(v) => v == "1",
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(e) => return Err(e.into()),
    };
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))
        .unwrap_or(0);
    if count == 0 && !defaults_seeded {
        for (name, ctype, subs) in DEFAULT_CATEGORIES {
            insert_category_row(&conn, name, ctype, &subs.join(","), true)
                .map_err(anyhow::Error::msg)?;
        }
    }
    if !defaults_seeded {
        conn.execute(
            "INSERT INTO accounting_meta (key, value) VALUES ('defaults_seeded', '1') \
             ON CONFLICT(key) DO UPDATE SET value='1'",
            [],
        )?;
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
pub(crate) fn merge_legacy_subcategories(conn: &Connection) -> Result<usize, String> {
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
pub(crate) fn heal_purchase_date_format(conn: &Connection) -> Vec<String> {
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
