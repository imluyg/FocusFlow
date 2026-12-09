//! SQLite 连接管理。
//!
//! - WAL + synchronous=NORMAL + busy_timeout + cache_size + WAL 上限
//! - 聚合存储：`daily_counts` / `hourly_counts` / `key_counts` 三张按天聚合表
//!   （每条按键不再落明细行，体积约为原来的 1/170）
//! - 设备维度：`devices` 是整数 id 字典表，`device_counts` / `device_key_counts`
//!   只存 `device_id` —— 设备实例路径有 84~151 字符，逐行存它会让设备明细表
//!   年涨 4~7MB（是其余全部统计表的 4~7 倍），字典化后降到 ~0.5MB/年。
//!   旧库的 `device_key` TEXT 形态由 `migrate_device_tables` 自动转换。
//! - `key_log` 是**导入旧版库时的暂存表**，运行期不写：不再由 `ensure_schema`
//!   无条件创建（每年库白占 4 页），只在导入路径用 [`ensure_staging_table`] 建。
//! - `meta` 表记录元信息
//! - 提供读写连接与只读连接两种打开方式

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

// 线程本地只读连接缓存：同一线程内按文件路径复用，避免每次查询重开连接。
// 只读连接不参与写锁，WAL 模式下可安全并发；文件被替换/移动后通过
// [`clear_ro_cache`] 失效（归档/导入/压缩时调用）。
thread_local! {
    static RO_POOL: RefCell<HashMap<PathBuf, (Connection, std::time::Instant)>> =
        RefCell::new(HashMap::new());
    /// 本线程上次清池时对应的全局代次；与 `RO_GEN` 不一致就说明别的线程做过失效
    static RO_GEN_SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 本线程**确认过「这个库里有这张表」**的名单，键 = 库文件名（`Connection::path()`）。
    ///
    /// 归键用文件名而不是句柄本身，是因为它必须与只读池同生共死：池按代次整片作废，
    /// 这份名单也跟着整片作废（见 [`with_ro_conn_why`] 与 [`clear_ro_cache`]）。
    ///
    /// 大小有上界：条目数 ≤ 本线程查过的年度库数，每格 ≤ 那个库里被查过的表名数
    /// （schema 一共八张），所以它不会像"按字符串建一个全局池"那样无界长。连接被 LRU
    /// 挤掉时这一格不跟着掉 —— 多留的只是一个"这个文件里有这张表"的判断，而文件被
    /// 换掉时整片名单随代次作废，旧结论留不住。
    static PRESENCE_MEMO: RefCell<HashMap<String, std::collections::HashSet<String>>> =
        RefCell::new(HashMap::new());
}

/// 只读连接池的**全局**代次。
///
/// 池子是 thread_local 的，而失效动作（归档/导入/压缩/按日期删数据）发生在别的线程上
/// —— init 主线程、或 async 命令的 tokio worker。原先的 `clear_ro_cache()` 只清得掉
/// 调用者自己那一份，于是存活几个月的统计线程会继续拿着指向"已被换掉的同名文件"的句柄
/// 读旧内容；更绕的是 `available_years()` 走的是非池化的 `open_ro`，年份照样被列出来，
/// 表现就是"列出了这一年、查它却是 0"。改成惰性比对代次：每个线程下一次用到时自愈。
static RO_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 测试用：池子里真正**新打开**过多少次连接（用来判断"有没有复用陈旧句柄"）。
#[cfg(test)]
static RO_OPENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// 测试用：**本线程**跑过几次设备归组键的整表重建。
// 用 thread_local 而不是原子计数：并行跑的用例互不污染对方的数。
// （写成 `///` 会被 `unused_doc_comment` 拒：宏调用不接文档注释）
#[cfg(test)]
thread_local! {
    static IDENTITY_MIGRATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

// 连接缓存上限：超过则按 LRU 淘汰最久未用的条目，防止多年份库长期运行后无界增长。
//
// 上限必须容得下「一个用户的全部年度库」，否则每遍历一轮都要重开被挤掉的连接。
// 实测（bench_test::aggregation_cost_vs_year_db_count，每轮 = 6 个聚合查询）：
// 7 个年度库时上限 4 → 16.9ms，上限 12 → 10.0ms（−40%）；1/4 库场景不变。
// 代价是每条缓存连接约 1MB 页缓存（open_ro 里 cache_size=-1024）+ 一个文件句柄，
// 且只在真正查过这么多年库的线程上增长。
const RO_POOL_MAX: usize = 12;

/// 使用缓存中的只读连接执行 `f`。连接不存在或打开失败时返回 `None`。
pub fn with_ro_conn<T>(path: &Path, f: impl FnOnce(&Connection) -> T) -> Option<T> {
    with_ro_conn_why(path, f).ok()
}

/// 同 [`with_ro_conn`]，但把"这个库连打开都办不到"**为什么**交回调用方。
///
/// 立它的原因：`with_ro_conn` 只能给 `None`，而调用方普遍拿 `unwrap_or(0)` /
/// `unwrap_or_default()` 兜底 ⇒ "库被别的进程握着、损坏、移动盘没醒"与"这一年就是没数据"
/// 在界面上长成同一个 0 与一张空榜（见 `queries::RankTotals::unreadable`）。
/// 这一层仍然记一行 error：CLI 与宿主 API 走的是不带原因的旧口子，日志是它们唯一的痕迹。
pub fn with_ro_conn_why<T>(path: &Path, f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
    RO_POOL.with(|pool| {
        let gen = RO_GEN.load(std::sync::atomic::Ordering::Acquire);
        let mut pool = pool.borrow_mut();
        if RO_GEN_SEEN.get() != gen {
            // 别的线程调用过 clear_ro_cache()：本线程的陈旧句柄全部作废
            pool.clear();
            RO_GEN_SEEN.set(gen);
            // 存在性名单与句柄同一条命：文件可能被整个换掉，那句"这库里有这张表"
            // 也就不能再作数（不一起丢，读侧会永远以为表还在）
            PRESENCE_MEMO.with(|m| m.borrow_mut().clear());
        }
        if !pool.contains_key(path) {
            // LRU 淘汰最久未用条目（此前整体 clear 会造成缓存抖动）
            if pool.len() >= RO_POOL_MAX {
                let oldest = pool
                    .iter()
                    .min_by_key(|(_, (_, last_used))| *last_used)
                    .map(|(k, _)| k.clone());
                if let Some(oldest) = oldest {
                    pool.remove(&oldest);
                }
            }
            match open_ro(path) {
                Ok(conn) => {
                    #[cfg(test)]
                    RO_OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    pool.insert(path.to_path_buf(), (conn, std::time::Instant::now()));
                }
                Err(e) => {
                    // 不静默：调用方普遍用 unwrap_or(0) 兜底，若不记日志，
                    // "库损坏/被锁/不可读"会表现为"今日 0 次、排行榜为空"，
                    // 用户与排查者都无法区分"没有数据"和"读不出来"。
                    tracing::error!("只读连接打开失败 {}: {e}", path.display());
                    return Err(format!("{} 打不开: {e}", path.display()));
                }
            }
        }
        match pool.get_mut(path) {
            Some((conn, last_used)) => {
                *last_used = std::time::Instant::now();
                Ok(f(conn))
            }
            None => Err("只读连接缓存里没有这个库（并发失效）".to_string()),
        }
    })
}

/// 清空只读连接缓存（归档/导入/压缩/删除数据后调用，避免持有失效句柄）。
pub fn clear_ro_cache() {
    // 先推进全局代次（别的线程下次取连接时自愈），再清掉本线程这一份
    RO_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
    RO_POOL.with(|pool| pool.borrow_mut().clear());
    // 存在性名单跟着句柄一起作废（理由同 `with_ro_conn_why` 里那一句）
    PRESENCE_MEMO.with(|m| m.borrow_mut().clear());
    RO_GEN_SEEN.with(|g| g.set(RO_GEN.load(std::sync::atomic::Ordering::Acquire)));
}

/// 打开一个可写连接并应用标准 PRAGMA。
pub fn open_rw(path: &Path) -> anyhow::Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let conn = Connection::open(path)?;
    apply_rw_pragmas(&conn)?;
    Ok(conn)
}

/// 每拍语句计数（只在 `test-utils` 特征下编译，发布构建里这一整块不存在）。
///
/// 为什么要它：`desktop-native` 快照线程一拍到底跑多少条 SQL，此前只能按调用点手算，
/// 而手算那份清单（`crates/core/tests/perf_probe.rs` 的「一拍 load() 的查询面」）已经
/// 跟生产 `data::load()` 漂开四臂 —— 由它推出来的刷新档位因此站在一份过期副本上。
/// 这条腿数的是**执行条数**，不是估算。
///
/// ⚠ 这把尺子的边界写在这里，是为了不让「没数到」被读成「没执行」：
/// `rusqlite 0.41` 起改用 `Connection::trace_v2(SQLITE_TRACE_STMT)`：语句**开始执行**
/// 时出声（v1 的 `sqlite3_trace` 是跑完才出声；0.41 已删 v1 接口），钩子仍只挂在
/// [`open_ro`] 开出来的那些连接上 ⇒ 这里数的是「只读连接上开始执行的语句」。写连接（[`open_rw`]）与写线程每批那几组 UPSERT
/// 一律不在这一格里；`column_presence` 那种把 `pragma_table_info` 写进 `SELECT`
/// 里的形态落在「数据」档，不在「PRAGMA」档。
#[cfg(feature = "test-utils")]
pub mod stmt_meter {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// `sqlite_master` 那一类存在性探针（每库、每个聚合函数各问一次的那条）
    static PRESENCE: AtomicU64 = AtomicU64::new(0);
    /// `PRAGMA ...` 开头：一条 ≈ 一次**新打开**的只读连接（`open_ro` 里那句 cache_size）。
    /// 池子命中时不再开连接、也就不再出这一条 ⇒ 这一档就是「这一轮重开了几条连接」。
    static PRAGMA: AtomicU64 = AtomicU64::new(0);
    /// 其余：真正取数据的那批
    static DATA: AtomicU64 = AtomicU64::new(0);

    /// 挂上去的回调不许捕获环境（rusqlite 的签名要求 `Send + 'static`），所以计数只能写全局。
    pub(super) fn on_sql(sql: &str) {
        if sql.contains("sqlite_master") {
            PRESENCE.fetch_add(1, Ordering::Relaxed);
        } else if sql.starts_with("PRAGMA") || sql.starts_with("pragma") {
            PRAGMA.fetch_add(1, Ordering::Relaxed);
        } else {
            DATA.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 三档读数 `(存在性, PRAGMA, 数据)`。
    pub fn read() -> (u64, u64, u64) {
        (
            PRESENCE.load(Ordering::Relaxed),
            PRAGMA.load(Ordering::Relaxed),
            DATA.load(Ordering::Relaxed),
        )
    }

    /// 归零。⚠ 它是**进程级**的，不是线程级：复位到读之间若别的线程也在查只读库，
    /// 那些语句会一并数进来。探针的用法是「复位 → 单线程跑完一拍 → 读」，
    /// 别把它当并发量具用。（与 `logger::capture_logs` 那个进程级采集串台是同一族。）
    pub fn reset() {
        PRESENCE.store(0, Ordering::Relaxed);
        PRAGMA.store(0, Ordering::Relaxed);
        DATA.store(0, Ordering::Relaxed);
    }
}

/// 打开一个只读连接（并发读安全，不产生 WAL 副作用）。
pub fn open_ro(path: &Path) -> anyhow::Result<Connection> {
    // `mut` 只为 `test-utils` 下那一次挂钩；不开特征时这个连接全程只读。
    #[cfg_attr(not(feature = "test-utils"), allow(unused_mut))]
    let mut conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // 钩子必须**趁连接还是本地可变值**时挂：读侧从池里拿到的是 `&Connection`，事后挂不上。
    // 摆在 `cache_size` 那句之前 ⇒ 那条 PRAGMA 被数进来，「PRAGMA」这一档就成了
    // 「这一轮新开了几条只读连接」的读数（池命中时不开连接、不出 PRAGMA）。
    #[cfg(feature = "test-utils")]
    conn.trace_v2(
        rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
        Some(|ev: rusqlite::trace::TraceEvent<'_>| {
            if let rusqlite::trace::TraceEvent::Stmt(_, sql) = ev {
                stmt_meter::on_sql(sql);
            }
        }),
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(15))?;
    // 只读连接用较小的页缓存（默认约 2MB，聚合表查询无需大缓存）
    conn.pragma_update(None, "cache_size", -1024)?; // 1MB
    Ok(conn)
}

/// 应用与 Python 版一致的写入端 PRAGMA。
fn apply_rw_pragmas(conn: &Connection) -> anyhow::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(15))?;
    conn.pragma_update(None, "cache_size", -8000)?; // 8MB 缓存
                                                    // WAL 高水位：默认 wal_autocheckpoint=1000 页（4MB）且不设 journal_size_limit 时，
                                                    // WAL 一旦涨到 4MB 就永远停在那里（帧早已 checkpoint 回主库，纯粹是文件不缩，
                                                    // 实测主库 132KB / WAL 4.14MB）。收紧阈值 + 设上限后稳定在 1MB 内。
    conn.pragma_update(None, "wal_autocheckpoint", 256)?; // 256 页 = 1MB
    conn.pragma_update(None, "journal_size_limit", 1048576)?; // checkpoint 后收缩到 1MB
    Ok(())
}

/// 表是否存在。
pub(crate) fn table_exists(conn: &Connection, table: &str) -> bool {
    matches!(table_presence(conn, table), Presence::Yes)
}

/// 「有没有」的三种结局。
///
/// 立这条枚举的理由：`is_ok()` 与 `unwrap_or(false)` 都把"读不出来"折成"没有"，
/// 而对迁移来说这两件事的下一步**相反** —— "没有"要补列、要合并旧表，
/// "读不出来"则什么都不该写。折成一件事的症状是：库被别的连接握着的那一轮，
/// 迁移把"旧表还在"读成"旧表没了"，Python 时代的子分类进不了下拉，而整次初始化
/// 照样返回成功、日志零字。
#[derive(Debug, PartialEq, Eq)]
pub enum Presence {
    /// 确认有
    Yes,
    /// 确认没有（查询本身跑通了，只是没有那一行）
    No,
    /// 读不出来，原因带回去（调用方决定：既不按有、也不按没有）
    Unreadable(String),
}

/// 表在不在，分得清"没有这张表"与"读不出来"。
pub fn table_presence(conn: &Connection, table: &str) -> Presence {
    match conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    ) {
        Ok(()) => Presence::Yes,
        Err(rusqlite::Error::QueryReturnedNoRows) => Presence::No,
        Err(e) => Presence::Unreadable(format!("查 {table} 这张表时读不出来: {e}")),
    }
}

/// 同一把三态尺子，但把**确认有**记在本线程的名单上 —— 给只读连接那一片调用方用。
///
/// 为什么要这一句：`queries` 里每个聚合函数、每个年度库都先问一次"这张表在不在"，
/// 一拍就是约 9 个函数 × N 个库条 `sqlite_master` 查询。现量在
/// `crates/core/tests/perf_probe.rs` 的「每一臂自己几条语句」：今日档 10 条、
/// 总计档 13 条**全部**是这一问。聚合表不会在一拍之内凭空出现或消失，这一问每拍
/// 重复几十次是白问。
///
/// ⚠ 只记 `Yes`，`No` 与 `Unreadable` 每次都照问 —— 这不是保守，是判据：
/// 表会被**后来**建出来（导入补建 `key_log`、按日期删空后重建、归档换成别的文件），
/// 把「没有」记下来就等于让本线程再也看不见它，而那恰好是屏上"读不全要出声"要防的事。
/// 钉它的用例是 `a_table_created_after_the_first_asking_is_still_seen`。
///
/// 失效跟着只读池同一条链：`clear_ro_cache()` 推进 `RO_GEN` ⇒ 本线程下次取连接时
/// 连这份名单一起丢。内存库（`Connection::path()` 回 `None`）**不进名单**：
/// SQLite 对 `:memory:` 不报文件名，若按空串归键，两个各自独立的内存连接会互认
/// "这张表我有"，而本仓多条三态用例正是拿 `open_in_memory` 各开各的库在跑的。
pub fn table_presence_cached(conn: &Connection, table: &str) -> Presence {
    let db = conn.path();
    if let Some(db) = db {
        let seen = PRESENCE_MEMO.with(|m| {
            m.borrow()
                .get(db)
                .is_some_and(|tables| tables.contains(table))
        });
        if seen {
            return Presence::Yes;
        }
    }
    let verdict = table_presence(conn, table);
    if let (Some(db), Presence::Yes) = (db, &verdict) {
        let table = table.to_string();
        let db = db.to_string();
        PRESENCE_MEMO.with(|m| {
            m.borrow_mut().entry(db).or_default().insert(table);
        });
    }
    verdict
}

/// 表里有没有指定列，分得清"没有这一列"与"读不出来"。
///
/// 两处失败（prepare 与 stepping）刻意汇成**同一个出口**：分开写会留下一条用例走不到的臂 ——
/// 坏库那份在 prepare 就先失败，探针把 stepping 那一臂折成 `No` 时用例照样绿（假覆盖）。
pub fn column_presence(conn: &Connection, table: &str, column: &str) -> Presence {
    // 表名来自本模块与 `accounting` 里的字面量，无注入面；用 format 而非绑定参数
    // 是为了兼容 pragma_table_info 的参数绑定差异（沿用 `column_exists` 的理由）。
    let read = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1"
        ))
        .and_then(|mut stmt| stmt.exists([column]));
    match read {
        Ok(true) => Presence::Yes,
        Ok(false) => Presence::No,
        Err(e) => Presence::Unreadable(format!("读 {table} 的列清单失败: {e}")),
    }
}

/// 只读判断某个库里有没有某张表，三种结局分开（用完即关）。
///
/// 立它的原因：库打不开（被第二个实例握着、同步盘占用、移动盘休眠）与库里确实没有这张表
/// 是两件事，而调用方接下来要做的事**相反** —— "没有"可以跳过，"打不开"必须说出来并留着
/// 下次重试。`writer.rs` 里早就为这一问写过一句"不能用 `table_exists_readonly`"，
/// 但那条尺子本身一直没补，于是同一句警告在另一条链上又被用了一遍。
pub fn table_presence_readonly(path: &Path, table: &str) -> Presence {
    match open_ro(path) {
        Ok(conn) => table_presence(&conn, table),
        Err(e) => Presence::Unreadable(format!("库打不开: {}（{e}）", path.display())),
    }
}

/// 只读判断某个库里有没有某张表（库/表不存在都返回 false）。用完即关。
///
/// ⚠ 这是 [`table_presence_readonly`] 的"确认有才算有"窄视图：它把"打不开"与"读不出来"
/// 都折成 false。**生产代码里问"有没有"不要用这条** —— 折掉的正是需要出声的那一支；
/// 现在它只留给测试断言与"答案错了也不影响任何写入"的判断。
pub fn table_exists_readonly(path: &Path, table: &str) -> bool {
    matches!(table_presence_readonly(path, table), Presence::Yes)
}

/// 按设备实例路径取整数 id（统计表字典化后只存 id）。
pub fn device_id_of(conn: &Connection, device_key: &str) -> Option<i64> {
    conn.query_row(
        "SELECT id FROM devices WHERE device_key=?1",
        [device_key],
        |r| r.get(0),
    )
    .ok()
}

/// 确保「导入旧版库」用的暂存表 `key_log` 存在（幂等）。
///
/// 只在导入路径调用：运行期不写该表，无条件创建会让每个年度库白占
/// 表 + 索引 + `sqlite_sequence` 共 4 页（实测占库体积 12%，0 行）。
/// 兼容旧形态（rowid + AUTOINCREMENT + 两个单列索引）：用唯一索引兜住去重语义，
/// 导入侧才能安全地改用 `INSERT OR IGNORE`。
pub fn ensure_staging_table(conn: &Connection) -> anyhow::Result<()> {
    if !table_exists(conn, "key_log") {
        conn.execute_batch(
            "CREATE TABLE key_log (
                key_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                PRIMARY KEY (key_name, timestamp)
            ) WITHOUT ROWID;",
        )?;
    }
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_key_log_dedup ON key_log(key_name, timestamp)",
        [],
    )?;
    Ok(())
}

/// 确保指定连接的年度库 schema 存在（幂等）。
pub fn ensure_schema(conn: &Connection, year: i32) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS daily_counts (
            date_key INTEGER PRIMARY KEY,
            count INTEGER NOT NULL,
            seconds INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS hourly_counts (
            date_key INTEGER NOT NULL,
            hour INTEGER NOT NULL,
            count INTEGER NOT NULL,
            PRIMARY KEY (date_key, hour)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS key_counts (
            date_key INTEGER NOT NULL,
            key_name TEXT NOT NULL,
            count INTEGER NOT NULL,
            PRIMARY KEY (date_key, key_name)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS app_usage (
            date_key INTEGER NOT NULL,
            app_name TEXT NOT NULL,
            seconds INTEGER NOT NULL,
            PRIMARY KEY (date_key, app_name)
        ) WITHOUT ROWID;
        -- 设备维度统计：date_key + 设备整数 id 按天聚合
        -- （id 指向 devices 字典表，采集侧给的是 Raw Input 设备实例路径）
        CREATE TABLE IF NOT EXISTS device_counts (
            date_key INTEGER NOT NULL,
            device_id INTEGER NOT NULL,
            count INTEGER NOT NULL,
            PRIMARY KEY (date_key, device_id)
        ) WITHOUT ROWID;
        -- 设备 × 键名明细：供「设备详情」的键名排行（独立口径，不与 key_counts 混用）
        CREATE TABLE IF NOT EXISTS device_key_counts (
            date_key INTEGER NOT NULL,
            device_id INTEGER NOT NULL,
            key_name TEXT NOT NULL,
            count INTEGER NOT NULL,
            PRIMARY KEY (date_key, device_id, key_name)
        ) WITHOUT ROWID;
        -- 设备字典表：首个事件时登记一次，之后只读缓存。
        -- id 是库内自增（各年度库互不相干），device_key 是查询入口。
        CREATE TABLE IF NOT EXISTS devices (
            id INTEGER PRIMARY KEY,
            device_key TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            kind TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        ) WITHOUT ROWID;",
    )?;
    // 顺序有讲究：先把旧的 device_key 文本形态迁成整数 id（旧表没有 device_id 列，
    // 索引建在它上面会直接报 "no such column"），再统一补索引。
    migrate_device_tables(conn)?;
    merge_active_seconds_into_daily(conn)?;
    // 再把「完整实例路径」归组键迁成「硬件身份段」（B14-2）：必须在索引批次之前，
    // 它会整表重建两张统计表（索引随 DROP 消失，下面的 CREATE IF NOT EXISTS 会补回）。
    migrate_device_identity_keys(conn, year)?;
    // 复合主键前缀是 date_key，按设备单列过滤（设备详情）只能全表扫：
    // 这两条索引把「按设备取序列 / 取键名明细」变成索引区间扫描。
    //
    // daily_counts **不要**给 count 建索引：「历史最高一天」排的是
    // (count DESC, date_key ASC) 两个键，单列 count 索引免不掉排序，
    // EXPLAIN 实测是 SCAN 覆盖索引而非 SEARCH，有无索引差 0.025ms；
    // 而它一年才 365 行，全表扫比维护索引更划算（2026-09-21 实测，原索引已移除）。
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_device_counts_dev
            ON device_counts(device_id, date_key);
         CREATE INDEX IF NOT EXISTS idx_device_key_counts_dev
            ON device_key_counts(device_id, date_key);",
    )?;
    // 兼容清理：旧库遗留的 count DESC 索引（上面已论证无用），存在就删。
    conn.execute_batch("DROP INDEX IF EXISTS idx_daily_counts_count")?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('year', ?1)",
        [year.to_string()],
    )?;
    Ok(())
}

/// 把本库里历史形态的占位键 `device-id:<库内 id>` 改成带来源年份的
/// `device-id:<本年>:<库内 id>`。
///
/// 为什么必须带年份（C6）：`devices.id` 是**每个年度库各自自增**的，裸 id 当身份键
/// 的话，2025 库的 3 号设备与 2026 库的 3 号设备（两台毫无关系的设备）在跨年视图
/// 里会被并成一台 —— 次数相加、别名互串；按 device_key JOIN 的归档 id 映射还会把
/// 源库的计数映到目标库那台不相干的设备上。
///
/// 只改"前缀之后不再有冒号"的那一行 —— 也就是旧形态的裸 id。
/// 判据不能写成 `instr(device_key, ':') = 10`：那个冒号**永远**是前缀自己的，
/// 于是 `device-id:2026:3` 第二次跑还会再被叠一层年份（写成 `2026:2026:3`）。
/// 一个库里每个裸 id 最多一行（`device_key UNIQUE`），改完不会撞唯一键。
/// 已经在这之前被并起来的历史计数救不回来（那些行当初就是照同一串键搬的），
/// 这里只保证今后不再发生。
fn retag_archived_placeholders(conn: &Connection, year: i32) -> anyhow::Result<()> {
    use crate::db::queries::ARCHIVED_DEVICE_KEY_PREFIX as P;
    let changed = conn.execute(
        "UPDATE devices
            SET device_key = ?1 || substr(device_key, ?2)
          WHERE device_key LIKE ?3
            AND instr(substr(device_key, ?2), ':') = 0",
        rusqlite::params![
            format!("{P}{year}:"),
            // 跳过前缀那 10 个字符，只留库内 id（也用作"前缀之后"的起点）
            P.chars().count() as i64 + 1,
            format!("{P}%"),
        ],
    )?;
    if changed > 0 {
        tracing::info!(
            "设备占位键补来源年份：{changed} 条 `device-id:<id>` → `device-id:{year}:<id>`"
        );
    }
    Ok(())
}

/// 设备归组键重做（B14-2）：完整实例路径 → 硬件身份段（见
/// `device_alias::hardware_identity_key`），同身份的历史计数合并求和。
///
/// 幂等：守卫问的是"有没有键会在这次迁移里被改变"（不是"库里有没有 `#`" ——
/// 两段形态与中间段为空的键本来就改不动，拿它当触发条件会让守卫永远为真）。
/// 身份键经身份函数原样返回，重复执行是空操作。
/// 整段单事务，失败整体回滚 —— 骨架照 `migrate_device_tables` 的先例。
///
/// 硬取舍（见身份函数注释）：同型号 + 同接口的多台设备在此颗粒度必然并成一台，
/// 历史计数随之合并 —— 这是迁移的一部分，不是 bug。
fn migrate_device_identity_keys(conn: &Connection, year: i32) -> anyhow::Result<()> {
    // 先把历史形态的占位键 `device-id:<库内 id>` 补上来源年份（C6）。
    // 放在守卫之前、且独立一次 UPDATE：它改的是"键的写法"，不是"键的归组颗粒度"，
    // 拿它去触发下面那次整表重建是白干（重建的守卫只关心身份段）。
    retag_archived_placeholders(conn, year)?;
    // 守卫该问的是"这次迁移会不会改变任何键"，而不是"库里有没有 `#`"。
    // 原来写成 `device_key LIKE '%#%'`，而 `hardware_identity_key` 只在
    // `parts.len() >= 3 && 中间段非空` 时才剥 `#` ⇒ 两段形态（`HID#ORPHAN`）
    // 与中间段为空的键（`HID##MI_00`）**迁完仍然原样** ⇒ 守卫永远为真：
    // 每次 `ensure_schema`（启动/导入/归档都算）都把 devices 与两张统计表整表读进
    // 内存再 `DROP/CREATE/INSERT/RENAME` 一遍，写锁贯穿全程，那条 info 每次刷。
    // 不丢数据（身份函数幂等），是"每次启动白干一遍"的白账。
    let mut needs = false;
    {
        let mut stmt = conn.prepare("SELECT device_key FROM devices")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let key = row?;
            if crate::device_alias::hardware_identity_key(&key) != key {
                needs = true;
                break;
            }
        }
    }
    if !needs {
        return Ok(());
    }
    #[cfg(test)]
    IDENTITY_MIGRATIONS.with(|c| c.set(c.get() + 1));
    tracing::info!("设备归组键迁移：完整实例路径 → 硬件身份段（同身份合并计数）");
    conn.execute("BEGIN IMMEDIATE;", [])?;
    let migrate = (|| -> anyhow::Result<()> {
        // 旧登记行按 id 升序读：同一身份多行时，先登记的（换口前的老路径）
        // 名字/类型优先 —— 它更接近用户第一次见到这台设备时的样子
        let mut stmt =
            conn.prepare("SELECT id, device_key, name, kind FROM devices ORDER BY id")?;
        let mut old_rows: Vec<(i64, String, String, String)> = Vec::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            old_rows.push(row?);
        }
        drop(stmt);

        // 旧 id → 新 id；同一身份的旧行全部指到同一新行
        let mut new_id_of: HashMap<i64, i64> = HashMap::new();
        // (身份键, 名字, 类型)，按新 id 序
        let mut merged_meta: Vec<(String, String, String)> = Vec::new();
        let mut identity_new_id: HashMap<String, i64> = HashMap::new();
        for (id, key, name, kind) in &old_rows {
            let identity = crate::device_alias::hardware_identity_key(key);
            let new_id = match identity_new_id.get(&identity) {
                Some(nid) => *nid,
                None => {
                    let nid = merged_meta.len() as i64 + 1;
                    identity_new_id.insert(identity.clone(), nid);
                    merged_meta.push((identity, name.clone(), kind.clone()));
                    nid
                }
            };
            new_id_of.insert(*id, new_id);
        }
        // 孤儿 device_id（统计行有、登记行没有——迁移/归档历史遗留）：
        // 补占位登记行，键沿用查询侧 `device-id:N` 的既有约定（无 #，重复迁移稳定），
        // 不补的话下面的映射会静默丢行
        let mut orphan_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        for table in ["device_counts", "device_key_counts"] {
            let mut st = conn.prepare(&format!("SELECT DISTINCT device_id FROM {table}"))?;
            let rows = st.query_map([], |r| r.get::<_, i64>(0))?;
            for r in rows {
                let id = r?;
                if !new_id_of.contains_key(&id) {
                    orphan_ids.insert(id);
                }
            }
        }
        for oid in &orphan_ids {
            let key = crate::db::queries::archived_device_key(year, *oid);
            // 这个占位键可能**已经**在登记表里（上一轮迁移写下的那一行）：直接并进
            // 那一行。再 push 一份会撞 `devices_new.device_key UNIQUE` ⇒ 整次迁移
            // 回滚 ⇒ `ensure_schema` 失败 ⇒ 之后每次启动都起不来。
            let nid = match identity_new_id.get(&key) {
                Some(existing) => *existing,
                None => {
                    let nid = merged_meta.len() as i64 + 1;
                    identity_new_id.insert(key.clone(), nid);
                    merged_meta.push((key.clone(), key, "unknown".to_string()));
                    nid
                }
            };
            new_id_of.insert(*oid, nid);
        }

        // devices 按新键重建（新 id 连续下发）
        conn.execute_batch(
            "DROP TABLE IF EXISTS devices_new;
             CREATE TABLE devices_new (
                id INTEGER PRIMARY KEY,
                device_key TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                kind TEXT NOT NULL
             );",
        )?;
        {
            let mut ins = conn.prepare(
                "INSERT INTO devices_new (id, device_key, name, kind) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (i, (identity, name, kind)) in merged_meta.iter().enumerate() {
                ins.execute(rusqlite::params![i as i64 + 1, identity, name, kind])?;
            }
        }
        rebuild_device_counts_by_identity(conn, "device_counts", &new_id_of, false)?;
        rebuild_device_counts_by_identity(conn, "device_key_counts", &new_id_of, true)?;
        // 旧登记表整体换掉。这里**不再问一次"devices 在不在"**：上面那句
        // `prepare("SELECT device_key FROM devices")` 跑通就已经证明它在（而 `ensure_schema`
        // 更是先 `CREATE TABLE IF NOT EXISTS devices` 才走到这里）。旧写法多问一遍，
        // 那一刻问不出就被折成"不在"⇒ 跳过 DROP ⇒ 紧接着的 RENAME 撞车 ⇒ 整次
        // `ensure_schema` 失败 ⇒ 程序每个启动都起不来。多问一次只会多一个能失败的地方。
        conn.execute("DROP TABLE devices", [])?;
        conn.execute("ALTER TABLE devices_new RENAME TO devices", [])?;
        Ok(())
    })();

    match migrate {
        Ok(()) => {
            conn.execute("COMMIT;", [])?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK;", []);
            Err(e)
        }
    }
}

/// 按新归组 id 重建一张设备统计表：旧行读进内存、映射 + 求和、写进新表、换名。
/// （表都很小：device_counts 一年 365×设备数 行，明细表多一个键名维度。）
fn rebuild_device_counts_by_identity(
    conn: &Connection,
    table: &str,
    new_id_of: &HashMap<i64, i64>,
    with_key_name: bool,
) -> anyhow::Result<()> {
    let sql = if with_key_name {
        format!("SELECT date_key, device_id, key_name, count FROM {table}")
    } else {
        format!("SELECT date_key, device_id, NULL, count FROM {table}")
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut agg: std::collections::BTreeMap<(i64, i64, Option<String>), i64> = Default::default();
    for row in rows {
        let (date_key, old_id, key_name, count) = row?;
        let new_id = *new_id_of
            .get(&old_id)
            .ok_or_else(|| anyhow::anyhow!("{table} 引用了登记表里没有的 device_id {old_id}"))?;
        *agg.entry((date_key, new_id, key_name)).or_insert(0) += count;
    }
    drop(stmt);
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS {table}_new;
         CREATE TABLE {table}_new (
            {schema}
            , PRIMARY KEY ({pk})
         ) WITHOUT ROWID;",
        schema = if with_key_name {
            "date_key INTEGER NOT NULL, device_id INTEGER NOT NULL, key_name TEXT NOT NULL, count INTEGER NOT NULL"
        } else {
            "date_key INTEGER NOT NULL, device_id INTEGER NOT NULL, count INTEGER NOT NULL"
        },
        pk = if with_key_name {
            "date_key, device_id, key_name"
        } else {
            "date_key, device_id"
        },
    ))?;
    let ins_sql = if with_key_name {
        format!("INSERT INTO {table}_new (date_key, device_id, key_name, count) VALUES (?1, ?2, ?3, ?4)")
    } else {
        format!("INSERT INTO {table}_new (date_key, device_id, count) VALUES (?1, ?2, ?3)")
    };
    {
        let mut ins = conn.prepare(&ins_sql)?;
        for ((date_key, new_id, key_name), count) in &agg {
            if with_key_name {
                ins.execute(rusqlite::params![
                    date_key,
                    new_id,
                    key_name.as_deref().unwrap_or(""),
                    count
                ])?;
            } else {
                ins.execute(rusqlite::params![date_key, new_id, count])?;
            }
        }
    }
    conn.execute(&format!("DROP TABLE {table}"), [])?;
    conn.execute(&format!("ALTER TABLE {table}_new RENAME TO {table}"), [])?;
    Ok(())
}

/// 把历史独立表 `active_seconds` 并入 `daily_counts.seconds`（幂等）。
///
/// 两张表都是「date_key 主键、一天一行」，且**所有查询都是 `WHERE date_key=?` 点查**，
/// 拆开只是历史原因 —— 合并后少一棵 B-tree、少一条 UPSERT，
/// 「今日按键次数 + 今日活跃时长」也能一次读出来。
///
/// 新建的库在 `ensure_schema` 里直接带上 seconds 列，只有**老库**才走到这里：
/// 补列 → 把旧表的秒数 UPDATE 过来 → 删旧表。整段在单事务里完成，失败即回滚，
/// 下次打开会重试；已完成时只做一次 `column_exists` 检测（一次 pragma 查询）。
fn merge_active_seconds_into_daily(conn: &Connection) -> anyhow::Result<()> {
    match column_presence(conn, "daily_counts", "seconds") {
        // 连"合并做过没有"都问不出来时，这一轮什么都不写：`ALTER` 会撞出一条意义不明的
        // duplicate column，而下面那条孤岛清理会把唯一一份历史时长当成垃圾删掉。
        Presence::Unreadable(why) => {
            tracing::warn!(
                "daily_counts 的列清单读不出来，本轮不做活跃时长迁移（下次打开会重试）: {why}"
            );
            return Ok(());
        }
        Presence::Yes => return reconcile_island_active_seconds(conn),
        Presence::No => {}
    }

    tracing::info!("活跃时长迁移：active_seconds → daily_counts.seconds");
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let result = (|| -> anyhow::Result<()> {
        conn.execute_batch(
            "ALTER TABLE daily_counts ADD COLUMN seconds INTEGER NOT NULL DEFAULT 0",
        )?;
        match table_presence(conn, "active_seconds") {
            Presence::No => {}
            // 这一问之后紧跟着就是 `COMMIT`（建列落定、旧表原样留着），所以"问不出"
            // 绝不能折成"没有旧表"：那一轮会交出一个「列已建好、秒数一条没搬」的中间态,
            // 而下一次启动在这里看成"已完成合并" ⇒ 唯一那份历史活跃时长被删掉。
            Presence::Unreadable(why) => {
                anyhow::bail!("active_seconds 在不在问不出来，本轮不合并: {why}")
            }
            Presence::Yes => {
                // 两步走，**不允许丢任何一天的时长**：
                //   1) 先把「有活跃记录但 daily_counts 没有这一天」的行补进去（count=0）。
                //      正常采集下不会出现（时长由键鼠事件产生，同一事件也记 daily），
                //      但历史库的口径随版本变过，迁移逻辑宁可信其有。
                //   2) 再 UPDATE 其余各行 —— 反过来「有按键没时长」的早期日期保持默认 0，
                //      因为活跃统计本来就上线得更晚。
                conn.execute_batch(
                    "INSERT OR IGNORE INTO daily_counts (date_key, count, seconds)
                       SELECT a.date_key, 0, a.seconds FROM active_seconds a;
                     UPDATE daily_counts
                        SET seconds = (SELECT a.seconds FROM active_seconds a
                                        WHERE a.date_key = daily_counts.date_key)
                      WHERE EXISTS (SELECT 1 FROM active_seconds a
                                     WHERE a.date_key = daily_counts.date_key);
                     DROP TABLE active_seconds;",
                )?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT;")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(e)
        }
    }
}

/// 「已经合并完」那一支里的孤岛旧表：只有在**证明它不再被需要**之后才允许删。
///
/// 为什么不看见就删：`daily_counts.seconds` 已建、而旧表里的秒数一条没搬，是可以真实存在的
/// 中间态（上面那次合并的 `table_presence` 走到 `Unreadable` 之外的更早一轮、或者中途被
/// 强杀）。旧写法把 `table_exists(active_seconds)` 当成唯一判据，那一刻库里剩下的
/// 正是唯一一份历史活跃时长，而日志写的是「已完成合并」⇒ 界面上这段时长永久归零。
/// 所以这里先对账：缺的那几天**补并进来**，确认一天不剩才删；任何一步问不出就保留旧表、
/// 出声等下一次重试（留一张没人读的表，代价远小于删掉唯一一份数据）。
fn reconcile_island_active_seconds(conn: &Connection) -> anyhow::Result<()> {
    const ORPHANS_SQL: &str = "SELECT COUNT(*) FROM active_seconds a \
         WHERE a.seconds > COALESCE((SELECT d.seconds FROM daily_counts d \
                                     WHERE d.date_key = a.date_key), -1)";
    match table_presence(conn, "active_seconds") {
        Presence::No => return Ok(()),
        Presence::Unreadable(why) => {
            tracing::warn!("active_seconds 在不在问不出来，本轮不删这张表: {why}");
            return Ok(());
        }
        Presence::Yes => {}
    }
    let orphans: i64 = match conn.query_row(ORPHANS_SQL, [], |r| r.get(0)) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("孤岛 active_seconds 的对账读不出来，本轮不删这张表: {e}");
            return Ok(());
        }
    };
    if orphans == 0 {
        tracing::info!("清理残留的 active_seconds 表（已完成合并）");
        if let Err(e) = conn.execute_batch("DROP TABLE active_seconds") {
            tracing::warn!("残留的 active_seconds 没删掉（不影响数据，只是白占一页）: {e}");
        }
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let repair = (|| -> anyhow::Result<()> {
        conn.execute_batch(
            "INSERT INTO daily_counts (date_key, count, seconds)
               SELECT a.date_key, 0, a.seconds FROM active_seconds a
              WHERE NOT EXISTS (SELECT 1 FROM daily_counts d WHERE d.date_key = a.date_key);
             UPDATE daily_counts SET seconds =
               (SELECT a.seconds FROM active_seconds a WHERE a.date_key = daily_counts.date_key)
              WHERE EXISTS (SELECT 1 FROM active_seconds a
                             WHERE a.date_key = daily_counts.date_key
                               AND a.seconds > daily_counts.seconds);",
        )?;
        let left: i64 = conn.query_row(ORPHANS_SQL, [], |r| r.get(0))?;
        if left != 0 {
            anyhow::bail!("补并之后还剩 {left} 天没并进 daily_counts");
        }
        conn.execute_batch("DROP TABLE active_seconds;")?;
        Ok(())
    })();
    match repair {
        Ok(()) => {
            conn.execute_batch("COMMIT;")?;
            tracing::warn!(
                "上次活跃时长迁移漏了 {orphans} 天（列已建好而秒数没搬）：\
                 已补并进 daily_counts 并清掉孤岛表"
            );
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            tracing::warn!(
                "孤岛 active_seconds 的补并没做成，保留旧表等下次重试（删掉就是永久丢）: {e}"
            );
            Ok(())
        }
    }
}

/// 设备表迁移的三种结局。
#[derive(Debug, PartialEq, Eq)]
enum DeviceMigration {
    /// 有一个问题答不上来 ⇒ 本轮什么都不动（下一步就是 `DROP`/`RENAME`）
    Hold,
    /// 已经是新形态，无需迁移
    Skip,
    /// 有旧形态要迁
    Run,
}

/// 四个"有没有"的三种结局 → 「迁 / 不迁 / 不动」这张决策表。
///
/// 抽成纯函数的原因和 `classify_stamp`、`pick_active_seconds_source` 一样：健康库上的
/// `sqlite_master` 与 `pragma_table_info` 读不会失败，"问不出"那一臂**无头造不出来**，
/// 但它折错的代价不是"这一条没测到"，而是 `ALTER TABLE devices_new RENAME TO devices`
/// 撞上一条已存在的表 ⇒ 整次 `ensure_schema` 失败 ⇒ 程序每个启动都起不来。
/// 那就只能把判据钉在表上，而不是钉在行为用例上。
fn decide_device_migration(
    counts: &Presence,
    detail: &Presence,
    devices_table: &Presence,
    devices_id: &Presence,
) -> (DeviceMigration, Option<String>) {
    let mut unsure: Vec<String> = Vec::new();
    for (what, probe) in [
        ("device_counts 的 device_key 列", counts),
        ("device_key_counts 的 device_key 列", detail),
        ("devices 这张表", devices_table),
        ("devices 的 id 列", devices_id),
    ] {
        if let Presence::Unreadable(why) = probe {
            unsure.push(format!("{what}读不出来（{why}）"));
        }
    }
    if !unsure.is_empty() {
        return (DeviceMigration::Hold, Some(unsure.join("；")));
    }
    let legacy = matches!(counts, Presence::Yes)
        || matches!(detail, Presence::Yes)
        || (matches!(devices_table, Presence::Yes) && matches!(devices_id, Presence::No));
    if legacy {
        (DeviceMigration::Run, None)
    } else {
        (DeviceMigration::Skip, None)
    }
}

/// 把旧的「统计表直接存 device_key 文本」形态迁移成整数 id 形态（幂等）。
///
/// 旧形态每行都要带 84~151 字符的设备实例路径（实测 ≈200~300B/行），
/// 设备明细表一年涨 4~7MB。迁移只在首次遇到旧形态时执行，之后检测零成本
/// （一次 `pragma_table_info`）。整段在单事务里完成，失败即整体回滚。
fn migrate_device_tables(conn: &Connection) -> anyhow::Result<()> {
    // 这四问全部用三态尺子，且**只用这一次的答案**：旧写法用 bool 版的 `column_exists`，
    // "读不出来"被折成"没有 id 列" ⇒ 已经是新形态的库被判成旧形态，而守卫末尾那句
    // `if table_exists(conn, "devices")` 一旦同样读不出来就跳过 `DROP`，紧接着的
    // `ALTER ... RENAME TO devices` 撞车 ⇒ 回滚 ⇒ `Database::init` 失败 ⇒ 起不来。
    let counts = column_presence(conn, "device_counts", "device_key");
    let detail = column_presence(conn, "device_key_counts", "device_key");
    let devices_table = table_presence(conn, "devices");
    let devices_id = column_presence(conn, "devices", "id");
    let (intent, unsure) = decide_device_migration(&counts, &detail, &devices_table, &devices_id);
    if let Some(why) = unsure {
        tracing::warn!("设备统计表迁移本轮什么都不动，等这一问有答案（下次打开会重试）: {why}");
        return Ok(());
    }
    if intent == DeviceMigration::Skip {
        return Ok(());
    }
    let legacy_counts = matches!(counts, Presence::Yes);
    let legacy_detail = matches!(detail, Presence::Yes);
    let devices_there = matches!(devices_table, Presence::Yes);

    tracing::info!("设备统计表迁移：device_key 文本 → 整数 id 字典");
    conn.execute("BEGIN IMMEDIATE;", [])?;
    let migrate = (|| -> anyhow::Result<()> {
        conn.execute_batch(
            "DROP TABLE IF EXISTS devices_new;
             CREATE TABLE devices_new (
                id INTEGER PRIMARY KEY,
                device_key TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                kind TEXT NOT NULL
             );",
        )?;
        if devices_there {
            conn.execute(
                "INSERT OR IGNORE INTO devices_new (device_key, name, kind)
                 SELECT device_key, name, kind FROM devices",
                [],
            )?;
        }
        // 统计行出现、登记表缺失的设备（归档早于登记表落地的历史库）补一行，
        // 否则下面的 JOIN 会静默丢行。
        for (table, legacy) in [
            ("device_counts", legacy_counts),
            ("device_key_counts", legacy_detail),
        ] {
            if legacy {
                conn.execute(
                    &format!(
                        "INSERT OR IGNORE INTO devices_new (device_key, name, kind)
                         SELECT DISTINCT device_key, device_key, 'unknown' FROM {table}"
                    ),
                    [],
                )?;
            }
        }
        // 重建两张统计表：行数、数值不变，只把 device_key 换成 id
        for (table, pk, cols, legacy) in [
            (
                "device_counts",
                "date_key, device_id",
                "date_key, device_id, count",
                legacy_counts,
            ),
            (
                "device_key_counts",
                "date_key, device_id, key_name",
                "date_key, device_id, key_name, count",
                legacy_detail,
            ),
        ] {
            if !legacy {
                continue;
            }
            conn.execute_batch(&format!(
                "DROP TABLE IF EXISTS {table}_new;
                 CREATE TABLE {table}_new (
                    {cols_typed}
                    , PRIMARY KEY ({pk})
                 ) WITHOUT ROWID;",
                cols_typed = match table {
                    "device_counts" => {
                        "date_key INTEGER NOT NULL, device_id INTEGER NOT NULL, count INTEGER NOT NULL"
                    }
                    _ => "date_key INTEGER NOT NULL, device_id INTEGER NOT NULL, key_name TEXT NOT NULL, count INTEGER NOT NULL",
                }
            ))?;
            conn.execute(
                &format!(
                    "INSERT INTO {table}_new ({cols})
                     SELECT c.date_key, d.id{c_extra}, c.count FROM {table} c
                       JOIN devices_new d ON d.device_key = c.device_key",
                    c_extra = if table == "device_counts" {
                        ""
                    } else {
                        ", c.key_name"
                    }
                ),
                [],
            )?;
            conn.execute(&format!("DROP TABLE {table}"), [])?;
            conn.execute(&format!("ALTER TABLE {table}_new RENAME TO {table}"), [])?;
        }
        // 旧 devices 表整体换掉（WITHOUT ROWID + 文本主键 → 整数 id + 唯一键）
        if devices_there {
            conn.execute("DROP TABLE devices", [])?;
        }
        conn.execute("ALTER TABLE devices_new RENAME TO devices", [])?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_device_counts_dev
                ON device_counts(device_id, date_key);
             CREATE INDEX IF NOT EXISTS idx_device_key_counts_dev
                ON device_key_counts(device_id, date_key);",
        )?;
        Ok(())
    })();

    match migrate {
        Ok(()) => {
            conn.execute("COMMIT;", [])?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK;", []);
            Err(e)
        }
    }
}

// ===== 附属库的复用连接（方案 3.9.1 的 A 档）=====
//
// 症状：记账本每次 `get_view()` 至少调三个宿主 API，每个都 `Connection::open` + 三条 PRAGMA。
// 实测（生产库只读副本）单次 open+1 查询 p50 2.43 ms，3 次 open+3 查询 7.41 ms，
// 复用连接 + 3 查询 0.021 ms —— **连接开销占 99.7%**，17 ms 的记账本面板里 Lua 只占 1–2 ms。
//
// 两条纪律，缺一条就不该上这个东西：
// · **只在同一线程复用**（`Connection` 不是 `Send`，年度库那一份只读池同一条理由）；
// · 备份改名与"更改数据文件夹"之前必须先 [`clear_aux_cache`]：Windows 上句柄还握着的时候
//   `rename` 与删除都会失败 —— 那不是疏忽而是这套方案的取舍本身（方案 3.9.1 写的就是这一条）。
//   失效按**代次**走：别的线程调过 `clear_aux_cache` 之后，本线程下一次取连接时自愈。

thread_local! {
    static AUX_POOL: std::cell::RefCell<HashMap<PathBuf, Connection>> =
        std::cell::RefCell::new(HashMap::new());
    static AUX_GEN_SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

static AUX_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 开库次数（测试构建或 `test-utils` 才有）：A 档到底有没有生效，需要一个数得出来的判据。
#[cfg(any(test, feature = "test-utils"))]
static AUX_OPENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 一个"用完放回池里"的连接。`Deref` 到 `Connection`，所以调用方的写法与从前一样。
///
/// 为什么不返回 `&Connection`：那个引用得挂在池上，而池是 `RefCell` —— 借用检查会要求
/// 整个操作期间没人能碰池（正好是备份要清池的那一刻）。改成"取出来用、Drop 时放回"，
/// 池的锁只在取与放这两瞬持有。
pub struct AuxConn {
    path: PathBuf,
    conn: Option<Connection>,
}

impl std::ops::Deref for AuxConn {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        // `conn` 只在 Drop 里被取走，活着的时候恒为 `Some`
        self.conn.as_ref().expect("连接在 Drop 之前不会为空")
    }
}

impl Drop for AuxConn {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else { return };
        let path = self.path.clone();
        AUX_POOL.with(|pool| {
            // 别的线程已经清过池 ⇒ 这一份句柄是过期的（文件可能已被改名或删除），
            // 放回去就是让下一次查询拿着旧 inode 读数
            if AUX_GEN_SEEN.get() != AUX_GEN.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            pool.borrow_mut().insert(path, conn);
        });
    }
}

/// 取一份附属库的连接（同一线程内复用）。
///
/// `pragmas` 只在**新开**时跑一遍 —— 复用那条连接已经带着 WAL / busy_timeout 了，
/// 这正是省下 2.4 ms 的地方。
pub fn aux_conn(path: &Path, pragmas: impl FnOnce(&Connection)) -> rusqlite::Result<AuxConn> {
    let gen = AUX_GEN.load(std::sync::atomic::Ordering::Acquire);
    let pooled = AUX_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if AUX_GEN_SEEN.get() != gen {
            pool.clear();
            AUX_GEN_SEEN.set(gen);
        }
        pool.remove(path)
    });
    if let Some(conn) = pooled {
        return Ok(AuxConn {
            path: path.to_path_buf(),
            conn: Some(conn),
        });
    }
    std::fs::create_dir_all(path.parent().unwrap_or(path)).ok();
    let conn = Connection::open(path)?;
    #[cfg(any(test, feature = "test-utils"))]
    AUX_OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    pragmas(&conn);
    Ok(AuxConn {
        path: path.to_path_buf(),
        conn: Some(conn),
    })
}

/// 放掉本线程这一份、并让所有线程的下一次取用作废：备份改名与换数据目录之前必须叫一声。
///
/// 顺序也是判据的一半（写"这库读不动"那一族夹具时要知道）：先叫这一声、再改文件。
/// 反过来 —— 先把主库文件写成坏字节、再放句柄 —— 关闭那一下会把 WAL 检查点回主库，
/// 正好盖掉刚写进去的坏内容，于是重开照样读得出行，那一档从此测不到东西。
pub fn clear_aux_cache() {
    AUX_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
    AUX_POOL.with(|pool| pool.borrow_mut().clear());
}

/// 本线程此刻池里有几份连接（诊断与用例用）。
#[cfg(any(test, feature = "test-utils"))]
pub fn aux_pool_len_for_test() -> usize {
    AUX_POOL.with(|pool| pool.borrow().len())
}

/// 这个构建里一共真的开过几次库（A 档有没有生效就靠它数）。
#[cfg(any(test, feature = "test-utils"))]
pub fn aux_opens_for_test() -> u64 {
    AUX_OPENS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ro_pool_thread_tests;

#[cfg(test)]
mod presence_tests;
