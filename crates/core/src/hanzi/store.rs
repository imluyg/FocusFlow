//! 汉字上屏计数的持久化与查询（独立 SQLite 库 `data/focusflow_hanzi.db`）。
//!
//! **只存计数**：行是 `(day, hour, app) → count`，不含任何原文字段；采集侧在计数之前
//! 就把刚上屏的那段文字丢掉，本库只收到一个整数。
//!
//! 为什么单独一个辅助库而不是塞进年度主库：
//!   * 主库六张年度聚合表（键鼠/应用/设备）的 schema、迁移、导出口径都很大，汉字是
//!     独立指标，放旁边不会让 `DbWriter` 的主链路多一份要同步的状态；
//!   * `data/focusflow_<名字>.db` 会被备份/导入/恢复/迁移自动发现（`aux_db_name`），
//!     沿用记账本、剪贴板同一条辅助库通路。
//!
//! 写入策略：**每次上屏靠一次 UPSERT 立即提交**（`WAL + synchronous=NORMAL`）。
//! 不做进程内攒批：一次上屏最多几笔/秒，单条 UPSERT 的代价可以忽略，换来的是
//! 「在线备份 / 定时备份 / 退出备份 / 异常退出」都不会漏掉最后一批已上屏的字数，
//! 也不需要额外的写线程与退出刷盘时序。
//!
//! 连接复用走 `db::connection::aux_conn`（同一线程内复用；备份/导入前上游
//! `clear_aux_cache` 会通过代次让采集线程下一次借连接时自动重开，不会攥着被
//! 替换掉的旧文件句柄）。

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::db::connection::aux_conn;

/// 辅助库文件名（放在 `data/` 下；名字只含 ASCII 字母，满足 `aux_db_name` 规则）。
pub const DB_FILE_NAME: &str = "focusflow_hanzi.db";

/// 汉字统计库路径（跟随数据目录）。
pub fn db_path() -> PathBuf {
    crate::paths::data_dir().join(DB_FILE_NAME)
}

/// 采集与读取共用的建库语句。`hour` 用本地时 0–23。
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS hanzi_counts (
    day   TEXT    NOT NULL,
    hour  INTEGER NOT NULL,
    app   TEXT    NOT NULL,
    count INTEGER NOT NULL CHECK (count > 0),
    PRIMARY KEY (day, hour, app)
) WITHOUT ROWID;
";

/// 新连接上要带的口径（与其它辅助库同一套：WAL、NORMAL、15 秒忙等）。
fn configure(conn: &Connection) {
    let _ = conn.busy_timeout(Duration::from_secs(15));
    let _ = conn.execute_batch(
        "PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA busy_timeout=15000;",
    );
}

/// 建库/补表（幂等）。采集线程启动时调一次；库已存在但没表（如被手工清过）也能恢复。
pub fn ensure_schema(path: &Path) -> rusqlite::Result<()> {
    let conn = aux_conn(path, configure)?;
    conn.execute_batch(SCHEMA)
}

/// 把一行计数累加进调用方已经准备好的连接；表必须已经存在。
fn insert_count(
    conn: &Connection,
    day: &str,
    hour: u32,
    app: &str,
    count: u64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO hanzi_counts (day, hour, app, count) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(day, hour, app) DO UPDATE SET count = hanzi_counts.count + excluded.count",
        params![
            day,
            hour.min(23) as i64,
            app,
            count.min(i64::MAX as u64) as i64
        ],
    )?;
    Ok(())
}

/// 给一个 `(本地日期 YYYY-MM-DD, 小时 0–23)` 记 `count` 个上屏汉字，立即提交。
///
/// 同一天/同一小时/同一应用的多次计数是累加。调用方保证 `count > 0`。
/// 库文件在运行中被换成缺表的空壳时，这里会补建 `hanzi_counts` 后重试一次。
pub fn record_count(
    path: &Path,
    day: &str,
    hour: u32,
    app: &str,
    count: u64,
) -> rusqlite::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let conn = aux_conn(path, configure)?;
    match insert_count(&conn, day, hour, app, count) {
        Ok(()) => Ok(()),
        Err(first) => {
            // 采集线程会复用连接：库文件在运行中被换成一个缺表的空壳（或被手工清过）时，
            // 连接本身不会自己补表。只有确认缺表才补建并重试；约束/磁盘/只读等真实错误
            // 原样交回，不能靠重试把失败拖成成功。
            if crate::db::connection::table_presence(&conn, "hanzi_counts")
                == crate::db::connection::Presence::No
            {
                conn.execute_batch(SCHEMA)?;
                insert_count(&conn, day, hour, app, count)
            } else {
                Err(first)
            }
        }
    }
}

/// 清理接口共用的一步：库文件存在就借连接、补表（文件在但表被手工删过也能恢复），
/// 再按 `sql` 删行并交回真正删掉的行数。库文件不存在返回 `Ok(0)`，绝不为清理建库。
fn clear_rows(path: &Path, sql: &str, cutoff_day: Option<&str>) -> anyhow::Result<usize> {
    if missing_confirmed(path)? {
        return Ok(0);
    }
    let conn = aux_conn(path, configure)?;
    conn.execute_batch(SCHEMA)?;
    match cutoff_day {
        Some(day) => Ok(conn.execute(sql, params![day])?),
        None => Ok(conn.execute(sql, [])?),
    }
}

/// 删掉严格早于 `cutoff_day`（本地日期 `YYYY-MM-DD`，与入库格式一致）的全部汉字计数行。
///
/// 只动行、不删库文件：采集线程手里的连接保持可用，清理之后继续输入照常计数。
/// 返回真正删掉的行数；库文件尚未生成时是 0，也不会顺手建出一个空库。
pub fn clear_before(path: &Path, cutoff_day: &str) -> anyhow::Result<usize> {
    clear_rows(
        path,
        "DELETE FROM hanzi_counts WHERE day < ?1",
        Some(cutoff_day),
    )
}

/// 清空全部汉字计数行（"重置统计"用）。同样只删行、不删库文件；返回删掉的行数。
pub fn clear_all(path: &Path) -> anyhow::Result<usize> {
    clear_rows(path, "DELETE FROM hanzi_counts", None)
}

/// 库里有没有严格早于 `cutoff_day` 的行（决定清理前要不要拍快照）。
/// 库文件不存在或没有表都算没有；有表却查不动时把错误交回去，不静默当成没有。
pub fn has_rows_before(path: &Path, cutoff_day: &str) -> anyhow::Result<bool> {
    if missing_confirmed(path)? {
        return Ok(false);
    }
    let conn = aux_conn(path, configure)?;
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'hanzi_counts')",
        [],
        |r| r.get::<_, i64>(0),
    )? != 0;
    if !has_table {
        return Ok(false);
    }
    let stale: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hanzi_counts WHERE day < ?1)",
        params![cutoff_day],
        |r| r.get::<_, i64>(0),
    )? != 0;
    Ok(stale)
}

/// 一个周期（`[from_day, to_day]`，按本地日期字符串）的汉字统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeriodStats {
    /// 周期内总字数。
    pub total: u64,
    /// 周期内有记录的天数（当天字数 > 0 才计）。
    pub active_days: u32,
    /// 逐日合计（只含有记录的日子），按日期升序。
    pub daily: Vec<(String, u64)>,
    /// 按应用排行（字数降序，同字数按应用名升序），最多 `app_limit` 行。
    pub by_app: Vec<(String, u64)>,
    /// 24 小时分布（本地时）。
    pub by_hour: [u64; 24],
}

/// 只取总数与有记录天数（不需要应用/时段明细时用）。
pub fn query_totals(
    path: &Path,
    from_day: Option<&str>,
    to_day: &str,
) -> anyhow::Result<Option<(u64, u32)>> {
    if missing_confirmed(path)? {
        return Ok(None);
    }
    let conn = aux_conn(path, configure)?;
    if table_missing_confirmed(&conn)? {
        return Ok(None);
    }
    let from = from_day.unwrap_or("");
    let row = conn.query_row(
        "SELECT COALESCE(SUM(count), 0), COUNT(DISTINCT day) FROM hanzi_counts \
         WHERE day >= ?1 AND day <= ?2",
        params![from, to_day],
        |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u32)),
    )?;
    Ok(Some(row))
}

/// 查一个周期的完整统计。库文件尚未生成（采集从未写过）时返回 `Ok(None)`，
/// 不为了读而创建一个空库文件。
pub fn query_period(
    path: &Path,
    from_day: Option<&str>,
    to_day: &str,
    app_limit: usize,
) -> anyhow::Result<Option<PeriodStats>> {
    if missing_confirmed(path)? {
        return Ok(None);
    }
    let conn = aux_conn(path, configure)?;
    if table_missing_confirmed(&conn)? {
        return Ok(None);
    }
    let from = from_day.unwrap_or("");
    let (total, active_days) = conn.query_row(
        "SELECT COALESCE(SUM(count), 0), COUNT(DISTINCT day) FROM hanzi_counts \
         WHERE day >= ?1 AND day <= ?2",
        params![from, to_day],
        |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u32)),
    )?;

    let mut daily = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT day, SUM(count) FROM hanzi_counts WHERE day >= ?1 AND day <= ?2 \
             GROUP BY day ORDER BY day ASC",
        )?;
        let rows = stmt.query_map(params![from, to_day], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        for row in rows {
            daily.push(row?);
        }
    }

    let mut by_app = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT app, SUM(count) AS total FROM hanzi_counts \
             WHERE day >= ?1 AND day <= ?2 GROUP BY app \
             ORDER BY total DESC, app ASC LIMIT ?3",
        )?;
        let limit = app_limit.min(i64::MAX as usize) as i64;
        let rows = stmt.query_map(params![from, to_day, limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        for row in rows {
            by_app.push(row?);
        }
    }

    let mut by_hour = [0u64; 24];
    {
        let mut stmt = conn.prepare(
            "SELECT hour, SUM(count) FROM hanzi_counts WHERE day >= ?1 AND day <= ?2 \
             GROUP BY hour",
        )?;
        let rows = stmt.query_map(params![from, to_day], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        for row in rows {
            let (hour, count) = row?;
            if (0..24).contains(&hour) {
                by_hour[hour as usize] = count;
            }
        }
    }

    Ok(Some(PeriodStats {
        total,
        active_days,
        daily,
        by_app,
        by_hour,
    }))
}

/// 库文件在、但 `hanzi_counts` 这张表还没有（空壳库、恢复的零字节备份、建表中途失败、
/// 手工 DROP）：这不是读库失败，而是「还没有任何统计」。确认缺表返回 `true`；
/// 表在返回 `false`；查询本身读不出来则把原因交回，不能折成空统计。
fn table_missing_confirmed(conn: &Connection) -> anyhow::Result<bool> {
    match crate::db::connection::table_presence(conn, "hanzi_counts") {
        crate::db::connection::Presence::Yes => Ok(false),
        crate::db::connection::Presence::No => Ok(true),
        crate::db::connection::Presence::Unreadable(why) => Err(anyhow::anyhow!(why)),
    }
}

/// 汉字统计库是不是**确认不存在**。`Path::is_file()` 把权限/IO/路径错误全折成
/// `false`，调用方于是把「库这次读不动」当成「没建过/0 行」，清理还会报成功。
/// 只有 `NotFound` 算不存在；其它错误交回调用方点名。
/// 名字被非普通文件（目录等）占住时也不算「库还没生成」——`Ok(meta)` 只看
/// `is_file()` 会把目录当成不存在，读接口接着回「暂无统计」、清理回 0 行，
/// 而占着这个名字的目录本身又不该被替换或删掉，所以必须报错。
fn missing_confirmed(path: &Path) -> anyhow::Result<bool> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(false),
        Ok(_) => Err(anyhow::anyhow!(
            "{} 不是一个普通文件（占着这个名字的不是汉字统计数据库）",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(anyhow::anyhow!(
            "{} 的文件状态读不出来（{e}）",
            path.display()
        )),
    }
}
