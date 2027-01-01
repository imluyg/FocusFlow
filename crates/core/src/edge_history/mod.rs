//! Edge 浏览器历史记录模块。
//!
//! 镜像 Python 版 `edge_history.py`：
//! - 直读 Edge History SQLite（%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\History）
//! - Chrome 时间戳（1601-01-01 起微秒）转换
//! - 只读连接优先，被锁时复制 WAL 兜底
//! - 本地存储每日计数（focusflow_edge_history.db）供趋势图

use std::path::PathBuf;

use chrono::{Local, NaiveDate, TimeZone, Utc};
use rusqlite::Connection;

use crate::paths;

/// Edge History 数据库路径。
pub fn edge_history_path() -> PathBuf {
    // 单测把"Edge 的库"指向自己造的夹具：真机上的 History 既不确定（他随时在浏览），
    // 也不该被测试读走一份副本。
    #[cfg(test)]
    if let Some(p) = EDGE_PATH_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return p;
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local_app).join(r"Microsoft\Edge\User Data\Default\History")
    } else {
        PathBuf::from(r"C:\Users\Default\AppData\Local\Microsoft\Edge\User Data\Default\History")
    }
}

/// 测试夹具路径（进程级，靠 `test_app_dir_lock` 串行化）。
#[cfg(test)]
static EDGE_PATH_OVERRIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 测试夹具的临时副本路径（进程级，靠 `test_app_dir_lock` 串行化）。
#[cfg(test)]
static TEMP_COPY_OVERRIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 本进程进过 `with_edge_snapshot` 几次 —— 补档那条路要求"一批查询只走一轮"，
/// 光看代码结构断言不住，只能数。
#[cfg(test)]
static SNAPSHOT_ROUNDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Chrome 时间戳（1601-01-01 起微秒）转 datetime。
#[allow(dead_code)]
fn chrome_to_datetime(chrome_time: i64) -> chrono::DateTime<Utc> {
    let epoch = Utc.with_ymd_and_hms(1601, 1, 1, 0, 0, 0).unwrap();
    epoch + chrono::Duration::microseconds(chrome_time)
}

/// datetime 转 Chrome 时间戳。
fn datetime_to_chrome(dt: &chrono::DateTime<Local>) -> i64 {
    let epoch = Utc.with_ymd_and_hms(1601, 1, 1, 0, 0, 0).unwrap();
    (dt.with_timezone(&Utc) - epoch)
        .num_microseconds()
        .unwrap_or(0)
}

/// 该不该跳过复制，以及要念给人听的那句话。
///
/// `None`（大小问不出来）**按超大处理**：这道护栏存在的唯一目的就是"复制几百 MB 会卡顿"，
/// 而旧写法是 `metadata(...).unwrap_or(0)` —— 问不出大小被读成"0 字节 ⇒ 很小 ⇒ 尽管复制"，
/// 正好在最没把握的那一刻做它禁止做的事，最后念给调用方的还是「三轮复制快照都没读到」
/// 那句错的原因。
fn copy_should_skip(size: Option<u64>) -> Option<String> {
    match size {
        Some(n) if n > EDGE_COPY_MAX_BYTES => Some(format!(
            "Edge 历史库过大（{}MB），这次不复制快照去读",
            n / (1024 * 1024)
        )),
        None => Some(
            "问不出 Edge 历史库的大小，这次不复制快照去读（这道护栏防的就是复制超大库卡顿）"
                .to_string(),
        ),
        _ => None,
    }
}

/// 打开 Edge History（只读优先，锁定则复制）。
/// 复制前大小保护阈值：Edge 历史库超过该大小（字节）时不再复制
/// （复制几百 MB 会卡顿，直接返回错误提示）。
const EDGE_COPY_MAX_BYTES: u64 = 100 * 1024 * 1024; // 100MB

/// 直连 busy 等待上限：Edge 运行时会频繁短事务持排他锁，
/// 等待过短会让查询在锁窗口内失败并静默返回 0；过长则批量查询时逐个干等。
/// 被锁时 300ms 后自动转复制兜底（毫秒级），整体感知最快。
const EDGE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);

mod temp_copy;

use temp_copy::*;

/// 一次快照读取的三种结局。
#[derive(Debug, PartialEq, Eq)]
enum Snapshot<T> {
    /// 查到了
    Value(T),
    /// **没找到** Edge 的历史库（带路径）：没装 Edge、别的 Profile、便携版
    Absent(String),
    /// 找到了但这一轮读不出来（被独占、库过大不敢复制、副本三轮都失败）
    Unreadable(String),
}

/// 在一份 Edge History 快照上执行一批查询，交出**这一轮到底是哪一种结局**。
///
/// 原先回 `Option`：`None` 同时表示"没找到这个文件"（那条早退连一行日志都不写）与
/// "找到了但读不动"（各有一行 warn），调用方只能把两者并成一句
/// 「Edge 历史库被占用或不可读，请稍后重试」。那句话对"没装 Edge / 用的是 Profile 1"
/// 的用户是错的建议 —— 关浏览器、重启、再点刷新，一百次也不会好。
///
/// 策略：
/// 1) 只读直连（busy_timeout 300ms）：Edge 未运行或锁间隙时最快。
/// 2) 查询失败（被锁）→ 复制主文件兜底重试；复制是整文件快照，
///    可能撞上 Edge 写事务产生撕裂快照，用少量重试覆盖。
///    主文件在回滚日志模式下含全部已提交数据；WAL 模式下附带复制 -wal/-shm。
///
/// 之所以是「一批查询」而不是「每个查询各走一遍」：刷新一次要同时取今日数与
/// 总数，若各自兜底，被锁时最坏要走两轮 300ms busy 等 + 两轮各 3 次 ≤100MB 复制。
/// 共用快照后只剩一轮，且两个数取自同一时点，不会出现「总数比昨天小」。
fn with_edge_snapshot<T>(f: impl Fn(&Connection) -> Option<T>) -> Snapshot<T> {
    #[cfg(test)]
    SNAPSHOT_ROUNDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    cleanup_stale_copies_once();
    let path = edge_history_path();
    // 「在不在」问成三态（判据同 `data_location::is_confirmed_absent`）：确认没有 ⇒
    // 没装/别的 Profile；stat 自己失败 ⇒ 不许冒充"没装"，走读不出来那一句。
    match std::fs::metadata(&path) {
        Ok(_) => {}
        Err(e) if crate::data_location::is_confirmed_absent(&e) => {
            tracing::warn!(
                "没找到 Edge 的历史库（{}）—— 没装 Edge、用的是别的 Profile（如 Profile 1）\
                 或便携版时就是这个形状；这不是「Edge 正开着把库占住了」",
                path.display()
            );
            return Snapshot::Absent(format!("{}", path.display()));
        }
        Err(e) => {
            let why = format!("说不出 Edge 历史库在不在（{}）: {e}", path.display());
            tracing::error!("{why}");
            return Snapshot::Unreadable(why);
        }
    }

    // 1) 只读直连：rusqlite 打开不一定失败（锁在首个查询才报 SQLITE_BUSY），
    //    必须实际验证查询可用才采用，否则 Edge 运行时直连会静默返回 0。
    if let Ok(conn) = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        let _ = conn.busy_timeout(EDGE_BUSY_TIMEOUT);
        if let Some(v) = f(&conn) {
            return Snapshot::Value(v);
        }
    }

    // 2) 复制兜底：先问大小 —— 超大库，以及**问不出大小**的那一次，都跳过复制（见
    // `copy_should_skip`：这道护栏防的就是"复制几百 MB 卡顿"）。
    let size = std::fs::metadata(&path).map(|m| m.len()).ok();
    if let Some(why) = copy_should_skip(size) {
        tracing::warn!("{why}（只读直连没能拿到可用快照）");
        return Snapshot::Unreadable(why);
    }
    let temp = temp_copy_path();
    for attempt in 0..3 {
        // 缺 -wal 的副本不拿去做查询：那份历史会比真实值小，而补档写进本地缓存后
        // 历史日不会被再挑出来重查（见 `try_snapshot_copy` 的注释）。
        if let Err(e) = try_snapshot_copy(&path, &temp) {
            discard_temp_copy(&temp);
            tracing::warn!(
                "Edge 历史库快照不完整（第{}次）：{e} —— 不拿缺 WAL 的副本去查",
                attempt + 1
            );
            std::thread::sleep(std::time::Duration::from_millis(150));
            continue;
        }
        if let Ok(conn) = Connection::open(&temp) {
            if let Some(v) = f(&conn) {
                drop(conn);
                discard_temp_copy(&temp);
                return Snapshot::Value(v);
            }
        }
        discard_temp_copy(&temp);
        tracing::debug!("Edge 历史库复制查询失败（第{}次），重试", attempt + 1);
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    tracing::warn!("Edge 历史库无法读取（直连被锁且复制失败）");
    Snapshot::Unreadable("直连被锁，且三轮复制快照都没读到".to_string())
}

/// 边车文件（`-wal` / `-shm`）在不在：**只有确实没有才算没有**。
#[derive(Debug, PartialEq, Eq)]
enum Sidecar {
    Absent,
    Present,
    Unreadable(String),
}

fn sidecar_state(path: &std::path::Path) -> Sidecar {
    match std::fs::metadata(path) {
        Ok(_) => Sidecar::Present,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Sidecar::Absent,
        Err(e) => Sidecar::Unreadable(format!("{} 问不出来: {e}", path.display())),
    }
}

/// 把 Edge 历史库连同 sidecar 复制成一份可查询的快照。
///
/// `-wal` 必须搬成功：Edge 运行时刚写入的记录还在 WAL 里，缺了它这份副本就是一份
/// **偏小**的历史。旧写法 `let _ = copy(…)` 吞掉失败后照查不误，补档那些历史日会把
/// 偏小的数写进本地缓存，而 `stale_days_before` 之后不再重查 —— 永久少算。
/// `-shm` 拿不到无所谓：SQLite 会照着 WAL 自己重建。
///
/// 判「在不在」走 [`sidecar_state`] 而不是 `Path::exists()`：后者把 stat 的任何错误
/// 都折成「没有」，于是缺 WAL 的副本会被拿去查（同文件 `copy_should_skip` 那条纪律）。
fn try_snapshot_copy(src: &std::path::Path, temp: &std::path::Path) -> Result<(), String> {
    std::fs::copy(src, temp).map_err(|e| {
        format!(
            "复制主库失败（{} → {}）: {e}",
            src.display(),
            temp.display()
        )
    })?;
    for suffix in ["-wal", "-shm"] {
        let from = crate::data_location::with_suffix(src, suffix);
        // 只有「确实没有」才跳过：`Path::exists()` 会把 stat 的任何错误折成 false，
        // 而缺 -wal 的副本是一份偏小的历史（见 `sidecar_state` 与 `copy_should_skip`）。
        match sidecar_state(&from) {
            Sidecar::Absent => continue,
            Sidecar::Present => {}
            Sidecar::Unreadable(why) if suffix == "-wal" => return Err(why),
            Sidecar::Unreadable(why) => {
                tracing::debug!("跳过 Edge 快照的 -shm 副本: {why}");
                continue;
            }
        }
        let to = crate::data_location::with_suffix(temp, suffix);
        match std::fs::copy(&from, &to) {
            Ok(_) => {}
            Err(e) if suffix == "-wal" => {
                return Err(format!(
                    "复制 -wal 失败（{} → {}）: {e}",
                    from.display(),
                    to.display()
                ));
            }
            Err(e) => tracing::debug!("跳过 Edge 快照的 -shm 副本: {e}"),
        }
    }
    Ok(())
}

/// 在**一份**快照上逐日取计数（`days` 通常是一批缺失的历史日期）。
///
/// 返回 `None` 表示这条快照根本不可用（被锁 / 没有 `urls` 表），调用方
/// （`with_edge_snapshot`）据此走复制兜底；已经开始有结果后中途失败则返回
/// 已取到的那部分 —— 半批也比全弃强，剩下的日期下一轮还会被挑出来。
///
/// 替代了原来的 `query_edge_history_count(day)`：那个形状让每个缺失日各走一遍
/// 快照（各一次 300ms busy 等待 + 最多 3 份 ≤100MB 整文件复制）。
fn counts_on_snapshot(conn: &Connection, days: &[NaiveDate]) -> Option<Vec<(NaiveDate, i64)>> {
    let mut out = Vec::with_capacity(days.len());
    for day in days {
        let Some((chrome_start, chrome_end)) = chrome_day_range(*day) else {
            continue;
        };
        match conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE last_visit_time >= ?1 AND last_visit_time < ?2",
            rusqlite::params![chrome_start, chrome_end],
            |r| r.get::<_, i64>(0),
        ) {
            Ok(count) => out.push((*day, count)),
            Err(e) => {
                if out.is_empty() {
                    tracing::debug!("Edge 历史批量补档查询失败，转复制兜底: {e}");
                    return None;
                }
                tracing::debug!(
                    "Edge 历史批量补档中途失败，先收下已取到的 {} 天: {e}",
                    out.len()
                );
                break;
            }
        }
    }
    Some(out)
}

/// 某天 [00:00, 次日 00:00) 对应的 Chrome 微秒区间。
///
/// 右端点取**次日的本地零点**，不是"本日零点 + 24 小时"：有夏令时的日子真实长度是
/// 23 或 25 小时，固定加 24 小时会让相邻两天的区间互相重叠（同一条记录计进两天）或
/// 留出空洞（某天最后一小时谁都不算）。
fn chrome_day_range(target_date: NaiveDate) -> Option<(i64, i64)> {
    let day_start = local_midnight(target_date)?;
    let day_end = local_midnight(target_date.succ_opt()?)?;
    Some((datetime_to_chrome(&day_start), datetime_to_chrome(&day_end)))
}

/// 某日本地零点。DST 跳变的空档里该时刻不存在，回退取该日最早可用映射
/// （见 `crate::local_time::local_day_start_in`：旧写法 `.earliest()` 对 `None` 仍是 None）。
fn local_midnight(day: NaiveDate) -> Option<chrono::DateTime<Local>> {
    crate::local_time::local_day_start_in(&Local, day)
}

pub fn edge_db_path() -> PathBuf {
    paths::data_dir().join("focusflow_edge_history.db")
}

/// 打开本地 Edge 计数库：同一线程内复用（方案 3.9.1 的 A 档，理由同 `accounting::open`）。
///
/// `busy_timeout` 防并发短锁导致读写直接失败；这一份没有 WAL（与从前一致，不趁机改性质）。
fn open_local() -> rusqlite::Result<crate::db::connection::AuxConn> {
    crate::db::connection::aux_conn(&edge_db_path(), |conn| {
        conn.busy_timeout(std::time::Duration::from_secs(15)).ok();
    })
}

/// 本地 Edge 缓存库**在不在**：`Ok(true)` 在、`Ok(false)` 确认没有、`Err` 这一问问不出来。
///
/// 这一问必须先有，因为 [`open_local`] 会把文件创建出来，读侧不能拿"库里有没有行"
/// 当"有没有刷过"。但 `Path::exists()` 只答得了三件事里的两件（真没有／读得动／
/// **这一次 stat 自己失败了**），第三种被它折成"没有" ⇒ 挂件上就只剩那个 "—"
/// （从没刷过），而真正的原因一个字都没留下。判据与 `get_edge_history_counts`
/// 共用这一份（原先各处自己 `match std::fs::metadata`）。
fn local_cache_present() -> Result<bool, String> {
    let path = edge_db_path();
    match std::fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(e) if crate::data_location::is_confirmed_absent(&e) => Ok(false),
        Err(e) => Err(format!(
            "说不出本地 Edge 缓存库在不在（{}）: {e}",
            path.display()
        )),
    }
}

/// 保存指定日期的计数到本地。失败原因交回调用方 —— 本轮刷新要据此改口，
/// 不许把"写不进去"吞成"刷新成功"（见 [`update_today_edge_history`]）。
pub fn save_edge_history_count(target_date: NaiveDate, count: i64) -> Result<(), String> {
    let day = target_date.format("%Y-%m-%d").to_string();
    let conn = open_local().map_err(|e| format!("打开本地缓存库失败: {e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS edge_history (
            date TEXT PRIMARY KEY,
            count INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )
    .map_err(|e| format!("{day} 建表失败: {e}"))?;
    conn.execute(
        "INSERT OR REPLACE INTO edge_history (date, count, updated_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![day, count.max(0), Utc::now().timestamp()],
    )
    .map_err(|e| format!("{day} 写入失败: {e}"))?;
    Ok(())
}

/// 获取近 N 天 Edge 历史计数，**按天补零**：返回的要么正好是 `days` 项、按日期升序，
/// 要么是空表（这个窗口内一次都没刷新过）。
///
/// 窗口是 `[今天-days+1, 今天]`，两头都夹：晚于今天的行既不进表，也不算"刷过"
/// （见查询处那条注释 —— 它能从时钟超前的机器上随 `data/` 一起复制进来）。
///
/// 以前只回数据库里存在的那几行：面板标题写着「近 30 天」，表格里却常只躺两三行，
/// 而且没人说得清"这天没记录"和"这天没刷过"差在哪。补零之后"没有行"这个信号只剩
/// 一种含义（从没刷新过），插件据此把峰值也显示成 "—"，与今日/总数同一口径。
///
/// 从没刷新过时**刻意不补零**：`open_local()` 会把文件创建出来，所以不能靠"文件在不在"
/// 判，只能看窗口内到底有没有行 —— 补成一整列 0 就等于把"没刷过"伪装成"每天都是 0"。
/// 天数上限 366 只是防御性的：真正决定 `with_capacity` 的数值不能来自外部（release 是
/// `panic = "abort"`，`i64::MAX` 那种值会直接在分配处崩掉整个程序）。
///
/// `Err` 只表示**读不出可信内容**（本地缓存库打不开、查询失败），与"读到了、库里就是
/// 没有行"是两件事：旧写法把两种都回成空表，于是"刷新成功、数据为空"与"本地缓存根本
/// 读不动"在界面上长得一模一样（与上一场修掉的落盘假成功同族）。
pub fn get_edge_history_counts(days: i64) -> Result<Vec<(String, i64)>, String> {
    // 上面自己写着"不能靠文件在不在判"，所以这一问保留，只把它问成三态
    // （见 [`local_cache_present`]）：确认没有 ⇒ 空表；stat 自己失败 ⇒ `Err`，
    // 不许冒充"这个窗口一次都没刷过"。
    if !local_cache_present()? {
        return Ok(Vec::new());
    }
    let conn = open_local().map_err(|e| format!("打开本地缓存库失败: {e}"))?;
    // 「表还没建过」与「表在但这一窗没有行」都是真的没刷过，不是读不动 ——
    // 首次刷新之前 `open_local()` 刚创建出来的就是这份空库。
    if !history_table_exists(&conn)? {
        return Ok(Vec::new());
    }
    let days = days.clamp(1, 366);
    let today = Local::now().date_naive();
    let Some(start) = today.checked_sub_days(chrono::Days::new((days - 1) as u64)) else {
        return Ok(Vec::new());
    };
    let start_str = start.format("%Y-%m-%d").to_string();
    let today_str = today.format("%Y-%m-%d").to_string();
    // 上界必须有：库里可能存在**晚于今天**的行（在时钟超前的机器上刷新一轮后，把
    // `data/` 按搬家那条路口径复制过来；或本机对过表 —— 先往前调、刷了一轮、又调回来，
    // 与 `writer.rs` 为时钟回拨重锚今日计数防的是同一件事）。只夹下界时那行会挤进
    // `saved`，于是下面"窗口内没有行 = 从没刷过"这个哨兵被顶开，一列 0 的假历史就
    // 发出去了，而插件的峰值会显示 0 而不是 "—"。
    let mut stmt = conn
        .prepare(
            "SELECT date, count FROM edge_history WHERE date >= ?1 AND date <= ?2 ORDER BY date",
        )
        .map_err(|e| format!("准备趋势查询失败: {e}"))?;
    let saved: Vec<(String, i64)> = stmt
        .query_map(rusqlite::params![start_str, today_str], |r| {
            // 这张表没有非负 CHECK 约束，手改/坏导入可能留下负计数：
            // 与各聚合读数同一口径，负数行只当 0 看，不许原样进趋势表
            // 或把峰值算成 0 以外的怪数。
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0)))
        })
        .map_err(|e| format!("查询趋势失败: {e}"))?
        // 行本身读不出（被外部改过类型、库结构对不上）不能 `.flatten()` 丢掉：
        // 那天会补成 0，整窗都坏时还退化成「从没刷过」—— 正是上面说的两种结局被折成一种。
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("趋势行里有读不出的值: {e}"))?;
    if saved.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_date: std::collections::HashMap<String, i64> = saved.into_iter().collect();
    let mut out = Vec::with_capacity(days as usize);
    let mut day = start;
    while day <= today {
        let key = day.format("%Y-%m-%d").to_string();
        let count = by_date.remove(&key).unwrap_or(0);
        out.push((key, count));
        match day.succ_opt() {
            Some(next) => day = next,
            None => break,
        }
    }
    Ok(out)
}

/// 刷新状态（`RefreshSlot::state` 的取值）。
const ST_IDLE: u8 = 0;
const ST_RUNNING: u8 = 1;
const ST_OK: u8 = 2;
const ST_FAIL: u8 = 3;
/// 读到了 Edge 的数，但**没写进自己的本地缓存**。
///
/// 与 `ST_FAIL` 分开是因为给用户的那句话完全不同：读不到是"Edge 还开着、去关掉再试"，
/// 写不进是"FocusFlow 自己的 `data/` 目录不让写"—— 后者重试一百次也没用，
/// 得先让那个目录可写（同步盘、杀软、只读移动盘）。过去两者折成一个 `fail`，
/// 挂件照着后一句提示，用户就一直在关 Edge。
const ST_WRITE_FAIL: u8 = 4;
/// 压根**没找到** Edge 的历史库（不是它被占用）。
///
/// 与 `ST_FAIL` 分开的原因和上面那条一样：给用户的话完全不同。路径是写死的
/// `%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\History`，所以"没装 Edge"、
/// "用的是 `Profile 1` 之类的其它 Profile"、"便携版把 User Data 放在别处"这三种
/// 常见形态都落在这里 —— 原先它们和"Edge 正开着、锁着库"共用一句
/// 「被占用或不可读…请稍后重试」，于是用户反复关 Edge、重启浏览器，重试一百次
/// 也不会好，而日志一个字都没有（那条早退既没 warn 也没 error）。
const ST_NO_SOURCE: u8 = 5;

/// 一次刷新失败在哪一步。
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum RefreshFail {
    /// Edge 的历史库读不出来（被独占、快照副本也失败）
    Read,
    /// Edge 读到了，本地缓存写不进去
    Write,
    /// 没找到 Edge 的历史库（没装 Edge、别的 Profile、便携版）—— 重试不解决问题
    NoSource,
}

/// RUNNING 超过这个时长就认定为卡死。
///
/// 阈值刻意放宽到 120 秒：一轮正常刷新最坏也只是 300ms busy 等待 + 3 轮 ≤100MB
/// 整文件复制，慢盘上十几秒也走得完，这里留了一个数量级的余量。取短了会招来
/// 更糟的后果 —— 接管会与仍在正常跑的轮次并发，两个线程各复制一份 100MB。
const RUNNING_STALE: std::time::Duration = std::time::Duration::from_secs(120);

/// 刷新槽位：状态 + 本轮世代号 + 进入 RUNNING 的时刻。
///
/// 世代号是给「被接管的那一轮」准备的：卡死的线程哪天真的从 `fs::copy` 里回来，
/// 也不该由它把新一轮的状态改写成 ok/fail。
///
/// 计时用 `Instant` 而不是墙上时钟：本机对过表（NTP 校正、手动改系统时间、
/// 从休眠回来同步）会让一个**正在正常跑**的轮次被算成"跑了 2 分钟"，于是再起一轮
/// —— 那正是 120 秒阈值想防的"两个线程各复制一份 100MB"。反过来时钟后跳会让
/// `now - started` 变成负数（饱和成 0），按钮卡在「正在后台读取」几个小时点不动。
/// `Instant` 走的是单调计时器，不受时钟调整影响；本仓别处（`maintenance.rs`）也是这个口径。
#[derive(Default)]
struct RefreshSlot {
    state: u8,
    gen: u64,
    started_at: Option<std::time::Instant>,
}

static REFRESH_SLOT: std::sync::Mutex<RefreshSlot> = std::sync::Mutex::new(RefreshSlot {
    state: ST_IDLE,
    gen: 0,
    started_at: None,
});

fn lock_slot() -> std::sync::MutexGuard<'static, RefreshSlot> {
    REFRESH_SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 一轮刷新是否已经拖过了头。
fn is_wedged(slot: &RefreshSlot, now: std::time::Instant) -> bool {
    slot.state == ST_RUNNING
        && slot
            .started_at
            .is_some_and(|s| now.saturating_duration_since(s) >= RUNNING_STALE)
}

/// 点一次「刷新数据」的结局：三态，不能并成一个 bool。
///
/// `Busy` 是「上一轮还在正常跑，稍后再试」；`ThreadFailed` 是「根本没有在跑的轮次，
/// 槽位已回滚为 idle，线程创建失败」—— 两者并成 `false` 会让面板把后一种也说成
/// 「上一次读取还没结束」，用户一直等一个不存在的轮次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshStart {
    Started,
    Busy,
    ThreadFailed(String),
}

/// 非阻塞启动一次「今日 + 总数」刷新，交回这一次启动的结局。
///
/// 为什么必须异步：宿主 Lua 插件跑在**主线程**（Lua 状态机不是 `Send`，只能在主线程操作 ——
/// 旧桌面端如此，原生端也一样，插件由 `desktop-native/src/main.rs` 在 GUI 线程里跑），
/// 而一次同步刷新最坏要等 300ms busy
/// 超时、再走三轮 ≤100MB 的整文件复制 —— 用户点「刷新数据」会把整个界面冻住。
///
/// 已有一轮在跑时不再排队（重复点击不该放大复制开销），直接交回 [`RefreshStart::Busy`]；
/// 数值写进本地缓存库，插件下次渲染用 `get_edge_history_saved_*` 取。
pub fn spawn_update_today() -> RefreshStart {
    spawn_update_with(std::time::Instant::now(), |job| {
        std::thread::Builder::new()
            .name("edge-refresh".into())
            .spawn(job)
            .map(|_| ())
    })
}

/// [`spawn_update_today`] 的本体：把「起线程」做成可注入的一步。
///
/// 测试要钉的是「线程创建失败 ⇒ 槽位回滚为 idle，且结局不是 Busy」这条分支 ——
/// 真去把 OS 的线程配额耗光不现实，只能把 spawn 换成一个必然失败的闭包。
pub(crate) fn spawn_update_with<F>(now: std::time::Instant, spawn: F) -> RefreshStart
where
    F: FnOnce(Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
{
    let Some(gen) = claim_round(now) else {
        return RefreshStart::Busy;
    };
    let job: Box<dyn FnOnce() + Send + 'static> = Box::new(move || {
        let (res, _today, _total) = update_today_edge_history();
        finish_round(gen, res);
    });
    match spawn(job) {
        Ok(()) => RefreshStart::Started,
        Err(e) => {
            tracing::error!("启动 Edge 历史刷新线程失败: {e}");
            release_round(gen);
            RefreshStart::ThreadFailed(e.to_string())
        }
    }
}

/// 尝试占用「本轮刷新」这个槽位：成功返回本轮世代号，`None` 表示应当拒绝。
///
/// 拒绝的唯一理由是上一轮还在正常跑；它一旦超过 [`RUNNING_STALE`] 仍没收尾就
/// 按卡死处理并接管 —— 不然线程回不来时，用户点到重启为止都不会再有任何反应。
/// 世代号用来让被接管掉的那一轮之后再返回也改不动新一轮的状态。
fn claim_round(now: std::time::Instant) -> Option<u64> {
    let mut slot = lock_slot();
    let wedged = is_wedged(&slot, now);
    if slot.state == ST_RUNNING && !wedged {
        return None;
    }
    if wedged {
        tracing::warn!(
            "Edge 刷新线程超过 {} 秒未收尾，按卡死接管并启动新一轮",
            RUNNING_STALE.as_secs()
        );
    }
    slot.state = ST_RUNNING;
    slot.started_at = Some(now);
    slot.gen += 1;
    Some(slot.gen)
}

/// 收尾：只有「本轮仍是当前这一轮」时才允许写回结果。
fn finish_round(gen: u64, res: Result<(), RefreshFail>) {
    let mut slot = lock_slot();
    if slot.gen != gen {
        return;
    }
    slot.state = match res {
        Ok(()) => ST_OK,
        Err(RefreshFail::Read) => ST_FAIL,
        Err(RefreshFail::Write) => ST_WRITE_FAIL,
        Err(RefreshFail::NoSource) => ST_NO_SOURCE,
    };
    slot.started_at = None;
}

/// 线程根本没起来时的回滚：本轮没人在跑，别把状态留在 RUNNING 卡住用户。
fn release_round(gen: u64) {
    let mut slot = lock_slot();
    if slot.gen != gen {
        return;
    }
    slot.state = ST_IDLE;
    slot.started_at = None;
}

/// 一次后台刷新的状态：`idle` / `running` / `ok` / `fail` / `write_fail` / `no_source`。
///
/// 三种失败各说一句：读不到 Edge（`fail`，去关 Edge 有用）、写不进自己的缓存
/// （`write_fail`，要让 `data/` 可写）、压根没找到 Edge 的历史库（`no_source`，
/// 关浏览器与重试都不解决问题，要指的是 Profile 路径）。
/// 第三方脚本把三者都当"不是 ok"处理仍然正确，所以这些是**加值**、没有改旧值的含义。
//////
/// 读的时候顺手自愈：光靠 `spawn_update_today` 里的接管救不了刷新按钮 ——
/// 线程卡死后插件会一直显示「正在后台读取」，用户连再点一次的入口都没有。
pub fn refresh_state() -> &'static str {
    refresh_state_at(std::time::Instant::now())
}

/// [`refresh_state`] 的可注入时刻版：卡死判定要能测，就得能把"现在"当参数传进来。
fn refresh_state_at(now: std::time::Instant) -> &'static str {
    let mut slot = lock_slot();
    if is_wedged(&slot, now) {
        tracing::error!(
            "Edge 刷新线程已卡死（超过 {} 秒未收尾），状态已复位，可重新点刷新",
            RUNNING_STALE.as_secs()
        );
        slot.state = ST_FAIL;
        slot.started_at = None;
        // 推进世代号，让那个再也不会收尾的线程之后没有改写的余地
        slot.gen += 1;
    }
    match slot.state {
        ST_RUNNING => "running",
        ST_OK => "ok",
        ST_FAIL => "fail",
        ST_WRITE_FAIL => "write_fail",
        ST_NO_SOURCE => "no_source",
        _ => "idle",
    }
}

/// 补档往回看多少天（与趋势表的口径一致）。
const BACKFILL_DAYS: i64 = 30;

/// 更新今天并返回 (结果, 今日数, 总数)。
///
/// 三种失败要分得开（见 [`RefreshFail`]）：Edge 库被锁/副本失败是 `Err(Read)` 且两个数都是 0；
/// 压根**没找到** Edge 的历史库是 `Err(NoSource)`（没装、别的 Profile、便携版 —— 关浏览器
/// 与重试都不解决问题）；读到数但**没写进本地缓存**是 `Err(Write)`，数值照样交回
/// —— 把后两者也说成"读失败"会让用户去关 Edge，而他的 `data/` 目录或路径假设才是问题所在。
/// 调用方据此提示用户，避免把失败静默当成"0 条记录"。同一次快照顺手把近 30 天里
/// 不可信的历史计数重查一遍。
///
/// 调用方应当用 [`spawn_update_today`] 而不是直接调本函数（本函数会阻塞调用线程）。
pub fn update_today_edge_history() -> (Result<(), RefreshFail>, i64, i64) {
    let today = Local::now().date_naive();
    let Some((chrome_start, chrome_end)) = chrome_day_range(today) else {
        // 换算不出当天的时间区间 = 这一轮根本没去读 ⇒ 归到读失败那一类（不是写不进）
        return (Err(RefreshFail::Read), 0, 0);
    };
    // 要补哪些天必须在开快照**之前**定好：这样今日数、总数和整批补档共用同一轮
    // 快照，被锁时也只兜底复制一份副本，且所有数字取自同一时点。
    let stale = stale_days_before(today, BACKFILL_DAYS);
    let pending = stale.len();
    let batch = with_edge_snapshot(move |conn| {
        let day = conn
            .query_row(
                "SELECT COUNT(*) FROM urls WHERE last_visit_time >= ?1 AND last_visit_time < ?2",
                rusqlite::params![chrome_start, chrome_end],
                |r| r.get::<_, i64>(0),
            )
            .ok()?;
        let total = conn
            .query_row("SELECT COUNT(*) FROM urls", [], |r| r.get::<_, i64>(0))
            .ok()?;
        // 补档一条查不动时不该把已经到手的今日数/总数一起丢掉：退化成"这轮不补"
        let filled = counts_on_snapshot(conn, &stale).unwrap_or_default();
        Some((day, total, filled))
    });
    match batch {
        Snapshot::Value((today_count, total, filled)) => {
            let persisted = save_edge_history_count(today, today_count)
                .and_then(|_| save_edge_history_meta("total", total));
            let mut backfill_failed = 0usize;
            if !filled.is_empty() {
                for (day, count) in &filled {
                    if let Err(e) = save_edge_history_count(*day, *count) {
                        backfill_failed += 1;
                        tracing::debug!("Edge 补档 {day} 未落库: {e}");
                    }
                }
                if backfill_failed == 0 {
                    tracing::info!(
                        "Edge 历史已重查 {}/{} 天（缺行的日子 + 当天就写下、还没盖完整的日子）",
                        filled.len(),
                        pending
                    );
                } else {
                    // 补档失败不翻本轮状态：那些是**历史行**，下一轮 `stale_days_before`
                    // 仍会把它们挑出来重查（写的是 `INSERT OR REPLACE`，无双计风险）。
                    tracing::warn!(
                        "Edge 补档有 {}/{} 天没写进本地缓存，下一轮重试",
                        backfill_failed,
                        filled.len()
                    );
                }
            }
            match persisted {
                Ok(()) => (Ok(()), today_count, total),
                Err(e) => {
                    // 面板读的是本地库（`get_edge_history_saved_*`）：今日数没落库时
                    // 它显示 "—"，而状态位还报 ok —— "刷新成功、数据为空"于是与
                    // "真的没数据"无法区分。数值仍交回调用方（本轮确实读到了）。
                    tracing::error!(
                        "Edge 计数没写进本地缓存（今日 {today_count}／总数 {total} 只在内存里）: {e}"
                    );
                    (Err(RefreshFail::Write), today_count, total)
                }
            }
        }
        // 「没找到 Edge 的历史库」与「找到了但读不动」分开：前者叫用户去关 Edge 是错的建议，
        // 具体路径已经由 `with_edge_snapshot` 写进日志（面板这一头只有状态字符串，
        // 带不动路径 —— 挂件那句要指的是 Profile 路径这件事）。
        Snapshot::Absent(_) => (Err(RefreshFail::NoSource), 0, 0),
        Snapshot::Unreadable(_) => (Err(RefreshFail::Read), 0, 0),
    }
}

/// 近 `days` 天里本地缓存**还不可信**的日子（不含 `today`，那条由刷新主路写）。
///
/// 不可信有两种，旧实现只认第一种：
/// ① 缓存里压根没有这一行；
/// ② 有行，但那一行是在**该日结束之前**写的 —— 于是它只覆盖到当天最后一次刷新为止，
///    当天剩下的几个小时永久丢失（早上刷一次，那一天就少算一整天里余下的部分）。
///
/// 为什么第②种能靠重查救回来：Edge 的 `urls.last_visit_time` 是"这条 URL 最后一次
/// 访问的时刻"，第二天再按同一天的区间查，仍停在那一天的 URL 都还在区间内，整天就
/// 捞齐了。代价是那之后又访问过的 URL 会从这一天挪走 —— 但"挪走"只在 URL 被再次
/// 访问时发生，比"整个下午加晚上都没有"小一个量级。
///
/// 判据刻意做成"只在还没盖完时重查"：重查过一次之后 `updated_at` 就落在该日之后了，
/// 每个历史日因此**恰好**被重查一次（下一次刷新时），不会天天回头改写更老的日子。
fn stale_days_before(today: NaiveDate, days: i64) -> Vec<NaiveDate> {
    let start = today - chrono::Days::new((days - 1).max(0) as u64);
    let saved = match saved_rows_since(start) {
        Ok(rows) => rows,
        Err(e) => {
            // 读不出判据 ≠ 判据说"这些天都没有行"。旧写法 `unwrap_or_default()` 把两件事
            // 并成一件，于是整窗 29 天全被判成陈旧：每轮刷新都为这 29 天重查 Edge、并在
            // 库里被别的连接占住时走 ≤100MB×3 的整文件复制兜底 —— 白烧一整轮 IO，
            // 而且永远不收敛（因为下一次照样读不动）。跳过本轮补档，下一轮再挑。
            tracing::warn!("Edge 补档判据读不出来，本轮跳过补档（下一轮重试）: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    let mut day = start;
    while day < today {
        let complete = match saved.get(&day.format("%Y-%m-%d").to_string()) {
            None => false,
            Some(&updated_at) => day_end(updated_at, day),
        };
        if !complete {
            out.push(day);
        }
        day = day + chrono::Days::new(1);
    }
    out
}

/// 那一天结束之前是否已经不再改写了（`updated_at` 不早于该日本地零点之后的界）。
/// 界算不出来（日期越界）就当已完整，宁可少重查也不要每天都重查。
fn day_end(updated_at: i64, day: NaiveDate) -> bool {
    let Some(next) = day.succ_opt() else {
        return true;
    };
    match local_midnight(next) {
        Some(end) => updated_at >= end.timestamp(),
        None => true,
    }
}

/// `edge_history` 表在不在。`Err` = 这份库根本读不动（不是数据库、被别的连接占着、
/// 模式损坏），`Ok(false)` 才是"从没建过表"。
///
/// 拆出来是因为两条读路都把"表还没建"当成判据：首刷之前 `open_local()` 刚创建的
/// 空库就是这种状态，直接查 `edge_history` 会报 `no such table`，那不该混进"读不动"。
fn table_exists(conn: &Connection, name: &str) -> Result<bool, String> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1")
        .map_err(|e| format!("检查 {name} 表失败: {e}"))?;
    let rows = stmt
        .query_map([name], |r| r.get::<_, i64>(0))
        .map_err(|e| format!("读取表清单失败: {e}"))?;
    table_presence_from_rows(rows)
}

/// `sqlite_master` 那一问的取行裁决：**读过但没有这一行**才是 `false`。
///
/// 旧写法 `.flatten().next().is_some()` 把"第一行读不出来"（坏页、库结构对不上）
/// 折成"没有这张表"——注释写着 `Err` 才是读不动，实际却安静地走了 `Ok(false)`。
/// 后果在 `saved_rows_since` 那一路是每天都重新补档（界面看着"一直在刷新"），
/// 在计数那一路是把缓存劫持成"从没刷过"。
fn table_presence_from_rows<R>(mut rows: R) -> Result<bool, String>
where
    R: Iterator<Item = rusqlite::Result<i64>>,
{
    match rows.next() {
        Some(Ok(_)) => Ok(true),
        Some(Err(e)) => Err(format!("读取表清单失败: {e}")),
        None => Ok(false),
    }
}

fn history_table_exists(conn: &Connection) -> Result<bool, String> {
    table_exists(conn, "edge_history")
}

/// 本地缓存库里 `start` 之后（含）已有记录的日子 → 该行的写入时刻。
///
/// `Err` = 这份判据**读不出来**；调用方不许把它当成"读到了、库里没有行"（见
/// [`stale_days_before`]）。
fn saved_rows_since(start: NaiveDate) -> Result<std::collections::HashMap<String, i64>, String> {
    let conn = open_local().map_err(|e| format!("打开本地缓存库失败: {e}"))?;
    if !history_table_exists(&conn)? {
        return Ok(std::collections::HashMap::new());
    }
    let mut stmt = conn
        .prepare("SELECT date, updated_at FROM edge_history WHERE date >= ?1")
        .map_err(|e| format!("准备补档判据查询失败: {e}"))?;
    let rows = stmt
        .query_map([start.format("%Y-%m-%d").to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(|e| format!("查询补档判据失败: {e}"))?
        // 同 `get_edge_history_counts`：读不出的行不许被当成"这天没刷过"，否则
        // `stale_days_before` 会永远重补那一天，而界面上只看得到"一直在刷新"。
        .collect::<Result<std::collections::HashMap<String, i64>, _>>()
        .map_err(|e| format!("补档判据里有读不出的值: {e}"))?;
    Ok(rows)
}

/// 保存上次刷新的数值（meta 表），插件重启后恢复显示，避免出现误导性的 "—" / 0。
/// 失败原因同样交回调用方。
fn save_edge_history_meta(key: &str, value: i64) -> Result<(), String> {
    let conn = open_local().map_err(|e| format!("打开本地缓存库失败: {e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .map_err(|e| format!("{key} 建表失败: {e}"))?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![key, value.to_string()],
    )
    .map_err(|e| format!("{key} 写入失败: {e}"))?;
    Ok(())
}

/// 读取本地缓存库中某一天已保存的计数：`Ok(Some(n))` 读到了、`Ok(None)` **确认**那天
/// 没刷过、`Err` 这一问问不出来（带原因）。
///
/// 原先三种结局全折成 `None`：`edge_db_path().exists()` 把"这一次 stat 失败了"读成
/// "没有"，`open_local().ok()?` 把"缓存库打不开"读成"没刷过"，`query_row(..).ok()` 把
/// "这一行查不动"也读成"没刷过"。挂件那侧 `today and tostring(today) or "—"` ⇒
/// 用户看到的是"这个功能你还没用过"，而真实原因是它的缓存库此刻读不动。
/// 「还没建过 `edge_history` 这张表」仍归 `Ok(None)`（还没建 ≠ 坏了），与
/// `accounting::CategoryType`、本文件 `Snapshot` 同一把尺子。
fn saved_count_on(target_date: NaiveDate) -> Result<Option<i64>, String> {
    use rusqlite::OptionalExtension;
    if !local_cache_present()? {
        return Ok(None);
    }
    let conn = open_local().map_err(|e| format!("打开本地 Edge 缓存库失败: {e}"))?;
    if !history_table_exists(&conn)? {
        return Ok(None);
    }
    let day = target_date.format("%Y-%m-%d").to_string();
    conn.query_row(
        "SELECT count FROM edge_history WHERE date = ?1",
        [&day],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map_err(|e| format!("{day} 那一天的 Edge 计数读不出来: {e}"))
    .map(|v| v.map(|n| n.max(0)))
}

/// 读取今天的 Edge 记录数（本地缓存）。
///
/// 按日期查 `edge_history` 表，而不是读 meta 里那个"上次刷新时当作今天"的值：
/// meta 不会自己跨零点更新，应用通宵开着的话，第二天早上就会把昨天的数当成
/// "今日记录数"显示给用户。
///
/// 结局三态见 `saved_count_on`；`Err` 时调用方不许把它印成"从没刷过"。
pub fn get_edge_history_saved_today() -> Result<Option<i64>, String> {
    saved_count_on(Local::now().date_naive())
}

/// 读取上次保存的总记录数（本地缓存），结局三态同 `saved_count_on`。
///
/// 这条原先没有"在不在"那一问，直接 `open_local()` —— 而 `open_local()` 会建目录、
/// `Connection::open` 会把库文件创建出来。挂件每渲染一次就调它一次（`get_view`），
/// 于是**从没用过 Edge 功能的机器上也会躺着一个空缓存库**：与"插件停用了但数据目录里
/// 却躺着它的空库"同族，只是这次是渲染路径干的。
pub fn get_edge_history_saved_total() -> Result<Option<i64>, String> {
    use rusqlite::OptionalExtension;
    if !local_cache_present()? {
        return Ok(None);
    }
    let conn = open_local().map_err(|e| format!("打开本地 Edge 缓存库失败: {e}"))?;
    // 库里还没有 meta 这张表 = 一次都没刷过，不是读不动
    if !table_exists(&conn, "meta")? {
        return Ok(None);
    }
    let raw = conn
        .query_row("SELECT value FROM meta WHERE key='total'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(|e| format!("上次保存的 Edge 总数读不出来: {e}"))?;
    let Some(raw) = raw else { return Ok(None) };
    raw.parse::<i64>()
        .map(|n| Some(n.max(0)))
        .map_err(|e| format!("本地缓存里 total 那格写的是「{raw}」，不是数字: {e}"))
}

/// 本地趋势（近 N 天），供插件展示。
pub fn trend_counts(days: i64) -> Result<Vec<(String, i64)>, String> {
    get_edge_history_counts(days)
}

#[cfg(test)]
mod tests;
