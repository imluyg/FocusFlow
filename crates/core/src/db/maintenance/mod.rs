//! 数据库维护：聚合迁移、年度归档、备份、VACUUM、清理。
//!
//! - `migrate_v2`：旧版逐条数据 → 按天聚合表（一次性迁移 + 组合键名修正 + 压缩）
//! - `_check_yearly_archive` / `_archive_year_data`：跨年数据归档
//! - 备份（SQLite 在线备份 API）+ 轮转
//! - VACUUM + PRAGMA optimize
//! - 清理旧数据

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use chrono::{Datelike, Local, NaiveDate};
use rusqlite::{Connection, OptionalExtension};

use crate::config::FocusFlowConfig;
use crate::db::connection;
use crate::db::queries;
use crate::paths;

mod backup;

// 对外仍是 `db::maintenance::*` 这一层路径（其它 crate 在用），公开项在这里转出去；
// 私有助手用 glob 引进来，供本文件余下的代码与 `tests.rs` 的 `use super::*` 使用。
pub use backup::{
    backup_database, batch_missed_note, migrate_all_year_device_keys, prune_side_archives,
    start_periodic_backup, sweep_stale_sidecars, BackupOutcome,
};
// 这两项本来就是 `pub(crate)`，`queries/migration/manager/edge_history` 按全路径在用。
use backup::*;
pub(crate) use backup::{aux_db_name, collect_dir_entries};

/// 年度库中的全部按天数据表（列名统一，date_key 均为本地天数序号）。
///
/// 归档、清理、清空必须使用同一份清单：此前只覆盖 daily/hourly/key_counts，
/// 导致 active_seconds 与 app_usage 永不归档、永不清理 —— 跨年后前台应用
/// 时长仍留在旧文件里，而 CLI 的 `--reset` 会报告"已清空"却留着这两张表。
/// （2026-09-21：`active_seconds` 已并入 `daily_counts.seconds`，不再单独成表。）
///
/// 注意 `devices`（设备字典）不在其中：它没有 date_key，不能按日期切分，
/// 归档/清空时单独处理（见 [`sync_device_dict`] 与 [`reset_all_data`]）；
/// 两张 device 明细表存的是 `devices.id`，跨库搬迁必须过 id 映射（见 [`move_device_rows`]）。
pub(crate) const DATA_TABLES: [&str; 6] = [
    "daily_counts",
    "hourly_counts",
    "key_counts",
    "app_usage",
    "device_counts",
    "device_key_counts",
];

/// `[dk_from, dk_to)` 区间内该连接上是否还有任何数据行（跨全部 DATA_TABLES）。
///
/// **读不出来必须与"没有行"分开**：原先把查询 Err 折成 false，于是当前年库损坏
/// （或表压根没建出来）时归档判定为"这一轮没数据要搬"，静默跳过且一条日志都不留。
fn range_has_rows(conn: &rusqlite::Connection, dk_from: i64, dk_to: i64) -> anyhow::Result<bool> {
    for table in DATA_TABLES.iter() {
        match conn.query_row(
            &format!("SELECT 1 FROM {table} WHERE date_key >= ?1 AND date_key < ?2 LIMIT 1"),
            rusqlite::params![dk_from, dk_to],
            |_| Ok::<i64, rusqlite::Error>(1),
        ) {
            Ok(_) => return Ok(true),
            // 空表是正常答案，不是错误
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}

/// 早于 `before_dk` 的数据里最早的那一天（跨全部 DATA_TABLES 取最小），无则 None。
///
/// 不能只探 `daily_counts`：`record_device` 从不写它。只看 daily_counts 时，
/// 「只有设备明细被误放进当前库」的往年数据永远判定成无需归档，而按日期的
/// 查询只会去对应年份的库里找 —— 那批数据就再也看不见。
///
/// 同样把读错误如实报出去（见 [`range_has_rows`]）。
fn min_stale_date_key(conn: &rusqlite::Connection, before_dk: i64) -> anyhow::Result<Option<i64>> {
    let mut earliest: Option<i64> = None;
    for table in DATA_TABLES.iter() {
        let min: Option<i64> = conn.query_row(
            &format!("SELECT MIN(date_key) FROM {table} WHERE date_key < ?1"),
            [before_dk],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        if let Some(v) = min {
            earliest = Some(earliest.map_or(v, |e| e.min(v)));
        }
    }
    Ok(earliest)
}

/// 非主键的数值列：归档时**累加**到目标库的同名列。
///
/// `daily_counts` 有两列（2026-09-21 起合并了活跃时长），所以这里返回切片
/// 而非单个列名 —— 归档 SQL 的 `DO UPDATE SET` 要逐列拼出 `a = a + excluded.a`。
fn value_cols(table: &str) -> &'static [&'static str] {
    match table {
        "daily_counts" => &["count", "seconds"],
        "hourly_counts" | "key_counts" => &["count"],
        "app_usage" => &["seconds"],
        "device_counts" | "device_key_counts" => &["count"],
        _ => unreachable!("DATA_TABLES 新增表时必须补计数列"),
    }
}

/// 存 `devices.id` 而不是文本路径的设备表（归档时要走 id 映射）。
fn is_device_id_table(table: &str) -> bool {
    matches!(table, "device_counts" | "device_key_counts")
}

/// 检查是否需要年度归档（当前年份库中存在往年数据时）。
///
/// 统计口径是「所有早于本年的数据」，归档也必须一次迁完全部往年数据：
/// 只迁上一年时，若当前库里存在两个以上更早年份（长期未运行后由恢复文件
/// 回放、或旧版单库迁移而来），旧数据永远迁不走，而每次启动都会重复判定
/// "有数据要归档"，空跑一次 ATTACH + 事务 + VACUUM。
pub fn check_yearly_archive(yearly_archive_enabled: bool) {
    // 先把上次「目标已提交、源库还没扣减」的归档收尾：标记落在目标库里，而常规归档
    // 只从当年库出发，跨年后再也走不到那个目标年。这一步与开关无关 —— 已经提交的
    // 那一半必须补完，否则源库和目标库各留一份、总计翻倍。
    finish_all_pending_archive_batches();
    if !yearly_archive_enabled {
        return;
    }
    let current_year = Local::now().year();
    let year_start_dk =
        queries::day_key_of_date(NaiveDate::from_ymd_opt(current_year, 1, 1).expect("date"));

    let path = paths::current_year_db_path();
    // 打不开与探不出来都不能静默 return：那意味着"往年数据就躺在当前库里，
    // 而按日期的查询只去对应年份的库里找"，界面上那些天永远看不见，日志里
    // 一个字都没有。
    let earliest = match connection::open_ro(&path)
        .map_err(|e| e.to_string())
        .and_then(|conn| min_stale_date_key(&conn, year_start_dk).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            // 不再整轮收手：其他年度库可能与当前年库无关地各有一批错位行。
            tracing::error!(
                "{current_year} 年库探测失败，当前年库这一轮不做年度归档（其他年度库仍会检查）: {e}"
            );
            None
        }
    };

    if let Some(earliest) = earliest {
        tracing::info!(
            "检测到早于 {current_year} 年的数据在当前库中（最早 date_key {earliest}），开始归档..."
        );
        if archive_stale_years(current_year) {
            queries::invalidate_years_cache();
        }
    }

    // 其他年度库里也可能躺着更早年份的行：导入按**源文件名**定目标库
    // （`migration.rs` 的 `focusflow_<年>.db`），旧版迁移也按文件分库 —— 一份
    // 「2025 命名、内含 2024 时间戳」的库就是这样来的。这些行按日期查询会去
    // 2024 库找（看不见），却照常进总计：两个面各说各的。每个库各自归位。
    for year in queries::available_years() {
        if year == current_year {
            continue;
        }
        if archive_stale_years(year) {
            queries::invalidate_years_cache();
        }
    }
}

/// 把 `source_year` 库中所有早于 `source_year` 的按天数据迁到各自年份库。
/// 返回是否真的迁移了数据。
pub fn archive_stale_years(source_year: i32) -> bool {
    let source_path = paths::year_db_path(source_year);
    // 这一问要答三件事，`Path::exists()` 只答得了两件：源库确实读得动、确认不在原位，
    // 以及**这一次问不出**（移动盘刚休眠、同步盘正握着、杀软首扫）。后两种原先都折成
    // 一句静默 `return false`，而调用方 `check_yearly_archive` 上面刚打过「开始归档…」——
    // 于是那批往年行整轮留在当前库里，下次启动重跑再一次、再静默一次，日志里只有"开始"。
    // 判据与读侧共用一把尺子（只有 `NotFound` 算确认没有）。
    match queries::year_db_presence(&source_path) {
        Ok(true) => {}
        Ok(false) => {
            tracing::error!(
                "{source_year} 年库不在原位（{}）：本轮归档没有做任何改动，那些早于本年的数据仍留在当前库里",
                source_path.display()
            );
            return false;
        }
        Err(e) => {
            tracing::error!(
                "说不出 {source_year} 年库在不在（{}）: {e} —— 本轮归档跳过，未做任何改动，下次启动再试",
                source_path.display()
            );
            return false;
        }
    }
    // 先查出需要迁移的年份及各年起始 date_key（用源库自己的连接查，不依赖猜测）
    let y0 = queries::day_key_of_date(NaiveDate::from_ymd_opt(source_year, 1, 1).expect("date"));
    let min_dk: Option<i64> = match connection::open_ro(&source_path)
        .map_err(|e| e.to_string())
        .and_then(|conn| min_stale_date_key(&conn, y0).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("{source_year} 年库探测失败，本轮归档跳过（未做任何改动）: {e}");
            return false;
        }
    };
    let first_stale_year = match min_dk {
        Some(dk) => match queries::day_key_to_date(dk) {
            Some(d) => {
                // 负序号 = 1970 年之前的时间戳（旧版 Python 库导入，或系统时钟被调到
                // 1970 之前）。现在按真实年份归库 —— 说一句，免得用户看见
                // `focusflow_1969.db` 这种文件名时不知道它是哪来的。
                if dk < 0 {
                    tracing::warn!(
                        "{source_year} 年库里有早于 1970-01-01 的记录（最早 date_key = {dk}，即 {}），\
                         它们会被归到各自真实的年份库",
                        d.format("%Y-%m-%d")
                    );
                }
                Some(d.year())
            }
            None => {
                // `day_key_to_date` 现在两头都解得开（见它的注释），走到这里只剩一种可能：
                // 序号超出 `NaiveDate` 能表示的范围（约公元前/公元后 26 万年）。
                // 原先这里是 `and_then` → None → `stale` 为空 → 静默 return false，刚打过
                // "开始归档…"就一个字不说（隔壁 `:155` 探测失败那支却会 error!）。
                //
                // 这一轮仍是不归档：宁可留着这批行，也不替它们猜一个年份。
                tracing::error!(
                    "{source_year} 年库里有早于本年的 date_key = {dk}，它超出可换算的日期范围，本轮归档跳过：那些行按日期视图看不见、却照常进总计，下次启动还会重跑再失败"
                );
                None
            }
        },
        None => None,
    };
    let stale: Vec<(i32, i64, i64)> = match first_stale_year {
        Some(first) => (first..source_year)
            .map(|year| {
                let a =
                    queries::day_key_of_date(NaiveDate::from_ymd_opt(year, 1, 1).expect("date"));
                let b = queries::day_key_of_date(
                    NaiveDate::from_ymd_opt(year + 1, 1, 1).expect("date"),
                );
                (year, a, b)
            })
            .collect(),
        None => Vec::new(),
    };

    let mut migrated_any = false;
    if !stale.is_empty() {
        // 归档前的兜底快照（不受备份开关影响）。
        //
        // 归档是**跨库搬数据**：ATTACH 源库，在同一个事务里 INSERT 进目标年库、
        // 再 DELETE 源库数据。而 SQLite 官方文档明确：WAL 模式下「多库事务只保证
        // 每个库各自原子，整体不原子」。所以崩溃可能留下「目标库已加、源库未删」，
        // 下次启动会再次归档同一段数据，而 UPSERT 是 `count = count + excluded.count`
        // → 历史计数翻倍且无法自动识别。
        // 只有在确实检测到往年数据时才快照（正常年份不进这里），代价可接受。
        // 这一处刻意不接返回值：`archive_stale_years` 的信号是 bool（有没有归档），
        // 而它跑在启动路径上、没有报告可挂；那句警告在 `snapshot_before_destructive`
        // 里面已经 error! 过一遍，日志这头不缺一句话。
        let _ = snapshot_before_destructive("yearly_archive");
    }
    for (year, a, b) in stale {
        if archive_year_range(year, source_year, a, b) {
            migrated_any = true;
        }
    }
    // 只在真的迁走了数据后才 VACUUM 源库：否则每次启动都要付一次全库重写的代价
    if migrated_any {
        vacuum_path(&source_path);
        // 往年数据搬走也是当前库的主动缩减：下一次备份不能拿归档前的快照比总量
        mark_expected_year_shrink();
    }
    migrated_any
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ArchiveBatch {
    version: u32,
    source_year: i32,
    dk_from: i64,
    dk_to: i64,
    daily: Vec<(i64, i64, i64)>,
    hourly: Vec<(i64, i64, i64)>,
    keys: Vec<(i64, String, i64)>,
    apps: Vec<(i64, String, i64)>,
    devices: Vec<(i64, i64, i64)>,
    device_keys: Vec<(i64, i64, String, i64)>,
}

impl ArchiveBatch {
    fn key(&self) -> String {
        format!(
            "archive_batch_v1:{}:{}:{}",
            self.source_year, self.dk_from, self.dk_to
        )
    }

    fn row_count(&self) -> usize {
        self.daily.len()
            + self.hourly.len()
            + self.keys.len()
            + self.apps.len()
            + self.devices.len()
            + self.device_keys.len()
    }
}

fn snapshot_archive_range(
    conn: &Connection,
    source_year: i32,
    dk_from: i64,
    dk_to: i64,
) -> anyhow::Result<ArchiveBatch> {
    conn.execute_batch("BEGIN;")?;
    let read = || -> rusqlite::Result<ArchiveBatch> {
        Ok(ArchiveBatch {
            version: 1,
            source_year,
            dk_from,
            dk_to,
            daily: conn
                .prepare("SELECT date_key, count, seconds FROM daily_counts WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            hourly: conn
                .prepare("SELECT date_key, hour, count FROM hourly_counts WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            keys: conn
                .prepare("SELECT date_key, key_name, count FROM key_counts WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            apps: conn
                .prepare("SELECT date_key, app_name, seconds FROM app_usage WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            devices: conn
                .prepare("SELECT date_key, device_id, count FROM device_counts WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            device_keys: conn
                .prepare("SELECT date_key, device_id, key_name, count FROM device_key_counts WHERE date_key >= ?1 AND date_key < ?2")?
                .query_map(rusqlite::params![dk_from, dk_to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        })
    };
    let result = read();
    let end = if result.is_ok() {
        "COMMIT;"
    } else {
        "ROLLBACK;"
    };
    conn.execute_batch(end)?;
    result.map_err(Into::into)
}

fn read_archive_batch(conn: &Connection, key: &str) -> anyhow::Result<Option<ArchiveBatch>> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?;
    value
        .map(|text| {
            serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("归档批次标记读不出来: {e}"))
        })
        .transpose()
}

fn write_archive_batch(conn: &Connection, batch: &ArchiveBatch) -> anyhow::Result<()> {
    let json = serde_json::to_string(batch)?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![batch.key(), json],
    )?;
    Ok(())
}

fn clear_archive_batch(conn: &Connection, batch: &ArchiveBatch) -> anyhow::Result<()> {
    conn.execute("DELETE FROM meta WHERE key=?1", [batch.key()])?;
    Ok(())
}

fn reconcile_archive_source(source_path: &Path, batch: &ArchiveBatch) -> anyhow::Result<usize> {
    let conn = connection::open_rw(source_path)?;
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let result = (|| -> anyhow::Result<()> {
        for (dk, count, seconds) in &batch.daily {
            conn.execute(
                "UPDATE daily_counts SET count=MAX(0, count-?1), seconds=MAX(0, seconds-?2) WHERE date_key=?3",
                rusqlite::params![count, seconds, dk],
            )?;
            conn.execute(
                "DELETE FROM daily_counts WHERE date_key=?1 AND count<=0",
                [dk],
            )?;
        }
        for (dk, hour, count) in &batch.hourly {
            conn.execute(
                "UPDATE hourly_counts SET count=MAX(0, count-?1) WHERE date_key=?2 AND hour=?3",
                rusqlite::params![count, dk, hour],
            )?;
            conn.execute(
                "DELETE FROM hourly_counts WHERE date_key=?1 AND hour=?2 AND count<=0",
                rusqlite::params![dk, hour],
            )?;
        }
        for (dk, key, count) in &batch.keys {
            conn.execute(
                "UPDATE key_counts SET count=MAX(0, count-?1) WHERE date_key=?2 AND key_name=?3",
                rusqlite::params![count, dk, key],
            )?;
            conn.execute(
                "DELETE FROM key_counts WHERE date_key=?1 AND key_name=?2 AND count<=0",
                rusqlite::params![dk, key],
            )?;
        }
        for (dk, app, seconds) in &batch.apps {
            conn.execute(
                "UPDATE app_usage SET seconds=MAX(0, seconds-?1) WHERE date_key=?2 AND app_name=?3",
                rusqlite::params![seconds, dk, app],
            )?;
            conn.execute(
                "DELETE FROM app_usage WHERE date_key=?1 AND app_name=?2 AND seconds<=0",
                rusqlite::params![dk, app],
            )?;
        }
        for (dk, device_id, count) in &batch.devices {
            conn.execute("UPDATE device_counts SET count=MAX(0, count-?1) WHERE date_key=?2 AND device_id=?3", rusqlite::params![count, dk, device_id])?;
            conn.execute(
                "DELETE FROM device_counts WHERE date_key=?1 AND device_id=?2 AND count<=0",
                rusqlite::params![dk, device_id],
            )?;
        }
        for (dk, device_id, key, count) in &batch.device_keys {
            conn.execute("UPDATE device_key_counts SET count=MAX(0, count-?1) WHERE date_key=?2 AND device_id=?3 AND key_name=?4", rusqlite::params![count, dk, device_id, key])?;
            conn.execute("DELETE FROM device_key_counts WHERE date_key=?1 AND device_id=?2 AND key_name=?3 AND count<=0", rusqlite::params![dk, device_id, key])?;
        }
        Ok(())
    })();
    if result.is_ok() {
        conn.execute_batch("COMMIT;")?;
    } else {
        let _ = conn.execute_batch("ROLLBACK;");
    }
    result?;
    Ok(batch.row_count())
}

/// 将 `source_year` 库中 `[dk_from, dk_to)` 的数据迁移到 `target_year` 库。
///
/// 目标库可能已存在同 date_key（历史遗留、跨年误写），因此用 UPSERT 合并计数，
/// 而不是裸 INSERT —— 后者会主键冲突导致整个归档事务回滚、归档永久失败。
/// 返回是否迁移了数据。
pub fn archive_year_range(target_year: i32, source_year: i32, dk_from: i64, dk_to: i64) -> bool {
    if target_year >= source_year {
        tracing::error!("年度归档参数非法：目标年 {target_year} 不早于源年 {source_year}");
        return false;
    }

    // 源库在这一年里没有数据就直接收工，且**必须在建目标库之前**判：
    // open_rw 会凭空造出一个空年度库，而归档区间是 first..source_year 的连续
    // 年份，于是 2026 年归档一份 2020 的数据会连带建出 focusflow_2021..2025.db
    // 四个空壳 —— 此后永久出现在 available_years() 里、白占备份轮转名额，
    // 每个还要各挨一次 VACUUM。
    let source_path = paths::year_db_path(source_year);
    let has_rows = match connection::open_ro(&source_path)
        .map_err(|e| e.to_string())
        .and_then(|conn| range_has_rows(&conn, dk_from, dk_to).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        // 判不了就不建：宁可这一轮不归档，也不要留下没有数据来源的空库
        Err(e) => {
            tracing::error!("年度归档中止：源库无法读取（{e}），未改动目标库");
            return false;
        }
    };
    if !has_rows {
        return false;
    }

    // 1. 确保 target_year 与 source_year 库都是最新表结构
    //    （源库也必须先迁移：附着上来的旧库仍是 device_key 文本形态时，
    //     下面的 id 映射 SQL 会整段失败）
    let target_path = paths::year_db_path(target_year);
    if let Err(e) = connection::open_rw(&target_path)
        .and_then(|conn| connection::ensure_schema(&conn, target_year))
    {
        tracing::error!("年度归档失败：目标库初始化失败: {e}");
        return false;
    }
    if let Err(e) = connection::open_rw(&source_path)
        .and_then(|conn| connection::ensure_schema(&conn, source_year))
    {
        tracing::error!("年度归档失败：源库初始化失败: {e}");
        return false;
    }

    // 2-4. ATTACH 迁移：任一步失败即回滚，杜绝"源库已删、目标库未写"
    let batch_key = format!("archive_batch_v1:{source_year}:{dk_from}:{dk_to}");
    let pending = match connection::open_rw(&target_path)
        .and_then(|conn| read_archive_batch(&conn, &batch_key))
    {
        Ok(pending) => pending,
        Err(e) => {
            tracing::error!("年度归档中止：读目标库批次标记失败: {e}");
            return false;
        }
    };
    let has_pending = pending.is_some();
    let batch = if let Some(batch) = pending {
        if batch.version != 1
            || batch.source_year != source_year
            || batch.dk_from != dk_from
            || batch.dk_to != dk_to
        {
            tracing::error!("年度归档中止：目标库里的批次标记与本次范围不一致");
            return false;
        }
        batch
    } else {
        let snapshot = connection::open_ro(&source_path)
            .and_then(|conn| snapshot_archive_range(&conn, source_year, dk_from, dk_to));
        match snapshot {
            Ok(batch) => batch,
            Err(e) => {
                tracing::error!("年度归档中止：源库范围快照失败: {e}");
                return false;
            }
        }
    };

    let result = (|| -> anyhow::Result<usize> {
        if has_pending {
            return Ok(batch.row_count());
        }
        let source_str = source_path.to_str().ok_or_else(|| {
            anyhow::anyhow!("源库路径包含非 UTF-8 字符: {}", source_path.display())
        })?;
        let conn = connection::open_rw(&target_path)?;
        conn.execute(
            "ATTACH DATABASE ?1 AS source",
            rusqlite::params![source_str],
        )?;
        // 这里必须用 `BEGIN IMMEDIATE`：ATTACH 已经拿到库，随后的写要把事务升级成
        // 写事务，而 deferred 事务的升级锁在第二个连接同时写时会中途 BUSY
        // —— 那时已经删了一半行，只能整体回滚（本文件 `:716` 那条规矩就是为此立的：
        // 探测/写要排在 `BEGIN IMMEDIATE` 之后）。启动路径上写线程还没起，
        // 所以这条目前只是"锁型不对"，不是已经在丢数据。
        conn.execute("BEGIN IMMEDIATE;", [])?;
        let migrate: anyhow::Result<usize> = (|| {
            // 设备字典先同步 + 建 id 映射（明细表跨库搬 id 必须换算）
            sync_device_dict(&conn, dk_from, dk_to, source_year)?;
            for table in DATA_TABLES {
                if is_device_id_table(table) {
                    continue; // 单独走 id 映射搬迁
                }
                let pk_cols = match table {
                    "daily_counts" => "date_key",
                    "hourly_counts" => "date_key, hour",
                    "key_counts" => "date_key, key_name",
                    "app_usage" => "date_key, app_name",
                    _ => unreachable!("DATA_TABLES 新增表时必须补主键列"),
                };
                let cols = value_cols(table);
                let col_list = cols.join(", ");
                let updates = cols
                    .iter()
                    .map(|c| format!("{c} = {table}.{c} + excluded.{c}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                // 只迁「本表确实有行」的年份：若某年只有 daily_counts 有数据，
                // 其余表插入 0 行也删除 0 行，行数校验天然成立。
                conn.execute(
                    &format!(
                        "INSERT INTO {table} ({pk_cols}, {col_list}) \
                         SELECT {pk_cols}, {col_list} FROM source.{table} \
                          WHERE date_key >= ?1 AND date_key < ?2 \
                         ON CONFLICT({pk_cols}) DO UPDATE SET {updates}"
                    ),
                    rusqlite::params![dk_from, dk_to],
                )?;
            }
            move_device_rows(&conn, dk_from, dk_to)?;
            write_archive_batch(&conn, &batch)?;
            Ok(batch.row_count())
        })();
        match migrate {
            Ok(moved) => {
                conn.execute("COMMIT;", [])?;
                // 目标数据与批次标记先一起提交；源库清理是独立的第二步。
                if let Err(e) = conn.execute("DETACH DATABASE source", []) {
                    tracing::warn!(
                        "年度归档已提交，只是没能脱离源库（{e}）：不重做归档，连接释放时自然会脱离"
                    );
                }
                Ok(moved)
            }
            Err(e) => {
                let _ = conn.execute("ROLLBACK;", []);
                let _ = conn.execute("DETACH DATABASE source", []);
                Err(e)
            }
        }
    })();

    if let Err(e) = result {
        tracing::error!("年度归档失败（{target_year} 年 <- {source_year} 年库）: {e}");
        return false;
    }
    let moved = match reconcile_archive_source(&source_path, &batch) {
        Ok(moved) => moved,
        Err(e) => {
            tracing::error!(
                "年度归档目标已提交，但源库清理失败（{target_year} 年 <- {source_year} 年库）: {e}；批次标记保留，下次只清理源库"
            );
            return false;
        }
    };
    if let Err(e) =
        connection::open_rw(&target_path).and_then(|conn| clear_archive_batch(&conn, &batch))
    {
        tracing::warn!("年度归档源库已清理，但目标库批次标记没删掉（{e}）：下次会幂等重试");
    }
    tracing::info!(
        "归档完成：{target_year} 年 {moved} 行已迁移到 {}（源 {source_year} 年库）",
        target_path.display()
    );
    true
}

/// 归档前把源库的设备字典同步进目标库，并建立「源 id → 目标 id」映射。
///
/// 两个库的自增 id 各不相干，明细行不能照搬 `device_id`。
/// 源库里只有统计行、没有登记行的历史数据（归档发生在设备登记表落地之前）
/// 先补一条占位登记，否则映射 JOIN 会静默丢掉这些行。
/// `src_year` 是**源库文件的年份**，只用于给那些占位键起名
/// （见 `queries::ARCHIVED_DEVICE_KEY_PREFIX` 的注释：裸 id 会让两个库里的同号
/// 设备在目标库里长成同一条登记）。
/// 调用方需保证已 ATTACH 源库为 `source` 且处于同一事务中。
fn sync_device_dict(
    conn: &Connection,
    dk_from: i64,
    dk_to: i64,
    src_year: i32,
) -> anyhow::Result<()> {
    // 1. 补齐源库的孤儿登记（占位名 device-id:<年>:<n>：路径已经丢了，救不回设备名，
    //    但计数必须保住）
    //
    // id 必须显式写 `c.device_id`，不能交给 SQLite 自增：映射表是按
    // `src_id = c.device_id` JOIN 出来的，而自增只会给到 max(id)+1。
    // 孤儿 id 一旦不是 max+1（多数情况），占位行就对不上明细里的 id，
    // 于是 INSERT 一行都搬不到、紧接着的 DELETE 却无条件把源库那些行删了
    // —— 静默丢数据。
    for table in ["device_counts", "device_key_counts"] {
        conn.execute(
            &format!(
                "INSERT OR IGNORE INTO source.devices (id, device_key, name, kind)
                 SELECT c.device_id, {prefix} || c.device_id, {prefix} || c.device_id, 'unknown'
                   FROM source.{table} c
                  WHERE c.date_key >= ?1 AND c.date_key < ?2
                    AND NOT EXISTS (SELECT 1 FROM source.devices d WHERE d.id = c.device_id)",
                // 与查询侧兜底、与 `retag_archived_placeholders` 同一份拼法
                prefix = queries::archived_device_key_sql_prefix(src_year),
            ),
            rusqlite::params![dk_from, dk_to],
        )?;
    }
    // 2. 登记整表搬（元数据没有 date_key，不能按日期切；已存在的行保留目标库的名字）
    conn.execute(
        "INSERT OR IGNORE INTO devices (device_key, name, kind)
         SELECT device_key, name, kind FROM source.devices",
        [],
    )?;
    // 3. id 映射（临时表，事务结束即失效）
    conn.execute("DROP TABLE IF EXISTS temp._dev_id_map", [])?;
    conn.execute(
        "CREATE TEMP TABLE _dev_id_map (src_id INTEGER PRIMARY KEY, dst_id INTEGER NOT NULL)",
        [],
    )?;
    conn.execute(
        "INSERT INTO _dev_id_map (src_id, dst_id)
         SELECT s.id, t.id FROM source.devices s
           JOIN devices t ON t.device_key = s.device_key",
        [],
    )?;
    Ok(())
}

/// 搬迁两张设备明细表（`device_id` 经 `_dev_id_map` 换算），返回搬迁行数。
fn move_device_rows(conn: &Connection, dk_from: i64, dk_to: i64) -> anyhow::Result<usize> {
    let mut moved = 0usize;
    for (table, pk_cols) in [
        ("device_counts", "date_key, device_id"),
        ("device_key_counts", "date_key, device_id, key_name"),
    ] {
        let key_expr = if table == "device_counts" {
            ""
        } else {
            ", c.key_name"
        };
        moved += conn.execute(
            &format!(
                "INSERT INTO {table} ({pk_cols}, count) \
                 SELECT c.date_key, m.dst_id{key_expr}, c.count FROM source.{table} c \
                   JOIN _dev_id_map m ON m.src_id = c.device_id \
                  WHERE c.date_key >= ?1 AND c.date_key < ?2 \
                 ON CONFLICT({pk_cols}) DO UPDATE SET count = \
                    {table}.count + excluded.count"
            ),
            rusqlite::params![dk_from, dk_to],
        )?;
    }
    conn.execute("DROP TABLE IF EXISTS temp._dev_id_map", [])?;
    Ok(moved)
}

/// 将 `source_year` 库中属于 `target_year` 的数据迁移到 `target_year` 库。
pub fn archive_year_data(target_year: i32, source_year: i32) {
    let y0 = queries::day_key_of_date(NaiveDate::from_ymd_opt(target_year, 1, 1).expect("date"));
    let y1 =
        queries::day_key_of_date(NaiveDate::from_ymd_opt(target_year + 1, 1, 1).expect("date"));
    if archive_year_range(target_year, source_year, y0, y1) {
        queries::invalidate_years_cache();
    }
}

/// 一次性迁移：把旧版逐条 `key_log` 数据聚合到三张聚合表，并压缩文件。
///
/// 幂等：迁移后 `key_log` 被清空，再次调用不重复聚合。
/// 所有年度库都会被检查（含跨年归档的旧文件与导入的旧格式文件）。
pub fn migrate_v2() {
    let dir = paths::data_dir();
    let mut years: Vec<i32> = Vec::new();
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            let (entries, unreadable, first_err) = collect_dir_entries(entries);
            warn_unreadable_entries(
                "旧数据迁移",
                &dir,
                unreadable,
                first_err,
                "这些文件这一轮不聚合 key_log，下次启动再试",
            );
            for entry in entries {
                if let Some(y) = paths::is_year_db_file(&entry.path()) {
                    years.push(y);
                }
            }
        }
        // 读不出来 ≠ 没有旧库：静默当空地跳过后，这一轮不会聚合任何 key_log，
        // 而启动照常报成功，只有等下一条输入/下次启动才可能重试。说清是哪一步没做成。
        Err(e) => tracing::warn!(
            "旧数据迁移跳过：数据目录读不出来（{}）: {e} —— 本轮不会聚合任何年度库的 key_log，下次启动再试",
            dir.display()
        ),
    }
    years.sort_unstable();
    for year in years {
        migrate_v2_file(&paths::year_db_path(year), year);
    }
    queries::invalidate_years_cache();
}

/// 迁移单个年度库，返回迁移的明细条数（无旧数据时为 0）。
fn migrate_v2_file(path: &Path, year: i32) -> i64 {
    let result = (|| -> anyhow::Result<i64> {
        // 廉价守卫放最前：绝大多数库没有旧版暂存表，连写连接都不该开。
        // 但"问不出"不等于"没有"：库正被别的进程握着、半截写入的那一轮，旧明细既不迁移
        // 也不出声，而 `Database::init` 照样报成功（同一族口径见 `connection::Presence`）。
        match connection::table_presence_readonly(path, "key_log") {
            connection::Presence::No => return Ok(0),
            connection::Presence::Unreadable(why) => {
                tracing::warn!(
                    "{year} 年库这一轮问不出有没有 key_log（{}），既不迁移也不删表：\
                     旧版逐条明细会继续占着库，直到这一问有答案",
                    why
                );
                return Ok(0);
            }
            connection::Presence::Yes => {}
        }
        let conn = connection::open_rw(path)?;
        connection::ensure_schema(&conn, year)?;
        // 「读不出来」与「空表」不是一件事实，而下面那条 if 紧接着就要 DROP TABLE：
        // 损坏/半截的导入库里 `COUNT(*)` 报错 ⇒ 当成 0 ⇒ 把用户仅存的一份旧明细连表
        // 删掉；表被删了，那道守卫下次也就再也问不出这里曾经有过什么。
        // 这就是"吞掉的失败 + 顺手做一个不可逆动作 = 从这次没读动升级成永远没了"。
        let row_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
            .map_err(|e| {
                anyhow::anyhow!("{year} 年库的 key_log 行数读不出来，本轮既不迁移也不删表: {e}")
            })?;
        if row_count == 0 {
            // 旧版 `ensure_schema` 无条件建的暂存表：空表直接丢弃，
            // 回收表 + 两个单列索引共 3 页（实测占库体积 9%）
            if let Err(e) = drop_staging_table(&conn) {
                tracing::error!("空暂存表没删掉（不影响数据，只是白占 3 页）: {e}");
            }
            return Ok(0);
        }

        // 日期/小时分桶交给 SQLite 按**那条时间戳当时**的本地时刻换算，
        // 不再用 `local_utc_offset_seconds()`（那是"此刻"的偏移）去套全部历史：
        // 有夏令时的地区里，被导入那一年的上半年会按夏天的偏移分桶、下半年按冬天的，
        // 于是大约一半的日数据在日界上偏一格。
        // 顺带修掉第二件事：`CAST(x / 86400 AS INTEGER)` 对**负数向零截断**，
        // 1970 年之前的时间戳会被塞进错的一天 —— 而且截出来的 0 是
        // "看起来合法"的 1970-01-01，事后根本查不出来。
        const LOCAL_DAY_KEY: &str = "CAST(julianday(date(timestamp,'unixepoch','localtime')) \
                                     - 2440587.5 AS INTEGER)";
        // 换算不出本地日期的明细（脏到超出 SQLite 的 0000..9999 年，或这个构建没带
        // date/`localtime` 支持）先数一遍再决定要不要动手。
        // 实测：即使没有这道守卫，紧随其后的 hourly_counts 也会因为
        // `(date_key, hour)` 主键不收 NULL 而整段回滚，所以"明细被当成聚合过而删掉"
        // 这条路其实走不通。守卫换来的是**一条说得清原因的错误**（"N 条里只有 M 条
        // 能换算出本地日期"）而不是一句 `NOT NULL constraint failed: hourly_counts.hour`，
        // 并且不依赖后面那三条语句的形状 —— 而 daily_counts 那一侧 NULL 是真的会被
        // SQLite 当"没给 rowid"补号的，只是靠回滚兜住。
        let bucketed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM key_log WHERE date(timestamp,'unixepoch','localtime') IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        if bucketed != row_count {
            return Err(anyhow::anyhow!(
                "{year} 年 {row_count} 条旧明细里只有 {bucketed} 条能换算出本地日期，\
                 聚合与清理全部中止（明细保持原样，未删除任何数据）"
            ));
        }
        conn.execute("BEGIN IMMEDIATE;", [])?;
        // 三条聚合都必须累加而不是直接插入：目标年库很可能早有当天的聚合行
        // （新版一直在跑，之后又导入同年的旧版明细），plain INSERT 会撞主键
        // 让整段迁移回滚 —— 旧明细既聚不上也清不掉，且每次启动重复失败，
        // 导入结果看起来「成功」但界面上什么都看不见。
        // 敢累加是因为同一事务末尾会 DELETE FROM key_log：明细与聚合同生同灭，
        // 不存在重放一遍就翻倍的路径。
        // daily_counts.seconds 不进冲突分支：旧版明细没有活跃时长，
        // 用 0 覆盖会抹掉该天已有的时长统计。
        conn.execute(
            &format!(
                "INSERT INTO daily_counts (date_key, count)
                 SELECT dk, COUNT(*) FROM (SELECT {LOCAL_DAY_KEY} AS dk FROM key_log)
                 GROUP BY dk
                 ON CONFLICT(date_key) DO UPDATE SET count = count + excluded.count"
            ),
            [],
        )?;
        conn.execute(
            &format!(
                "INSERT INTO hourly_counts (date_key, hour, count)
                 SELECT dk, hh, COUNT(*) FROM (
                   SELECT {LOCAL_DAY_KEY} AS dk,
                          CAST(strftime('%H', datetime(timestamp,'unixepoch','localtime')) AS INTEGER) AS hh
                   FROM key_log)
                 GROUP BY 1, 2
                 ON CONFLICT(date_key, hour) DO UPDATE SET count = count + excluded.count"
            ),
            [],
        )?;
        conn.execute(
            &format!(
                "INSERT INTO key_counts (date_key, key_name, count)
                 SELECT dk, key_name, COUNT(*) FROM (
                   SELECT {LOCAL_DAY_KEY} AS dk, key_name FROM key_log)
                 GROUP BY 1, 2
                 ON CONFLICT(date_key, key_name) DO UPDATE SET count = count + excluded.count"
            ),
            [],
        )?;
        // 旧版 Ctrl+X 组合键名修正。改名是「并入」而非「替换」：同一天往往
        // 已经存在修正后的键名，直接 UPDATE 会撞 key_counts 的
        // (date_key, key_name) 主键；而 UPDATE 是整条语句作废（不是逐行跳过），
        // 结果是一个键都没改、新旧两名长期分裂，且原先的 let _ = 把它吞了。
        {
            let mut stmt = conn
                .prepare("SELECT DISTINCT key_name FROM key_counts WHERE key_name GLOB 'Ctrl+*'")?;
            let names: Vec<String> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for old in names {
                let Some(new) = combo_key_mapping(&old) else {
                    continue;
                };
                if new == old {
                    continue;
                }
                let rows: Vec<(i64, i64)> = {
                    let mut q =
                        conn.prepare("SELECT date_key, count FROM key_counts WHERE key_name = ?1")?;
                    let list = q
                        .query_map(rusqlite::params![old], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?;
                    list
                };
                for (date_key, count) in rows {
                    conn.execute(
                        "INSERT INTO key_counts (date_key, key_name, count)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(date_key, key_name)
                         DO UPDATE SET count = count + excluded.count",
                        rusqlite::params![date_key, new, count],
                    )?;
                }
                conn.execute(
                    "DELETE FROM key_counts WHERE key_name = ?1",
                    rusqlite::params![old],
                )?;
            }
        }

        // 清空暂存表并标记
        conn.execute("DELETE FROM key_log", [])?;
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_v2', '1')",
            [],
        )?;
        conn.execute("COMMIT;", [])?;
        // 聚合完成后暂存表就没用了：连表一起丢掉（回收表 + 两个索引共 3 页）。
        // 这一步失败**不**能推翻"已经聚合好了"这个事实（数据已进三张聚合表），
        // 所以只记一条 error，不改成本函数的返回值。
        if let Err(e) = drop_staging_table(&conn) {
            tracing::error!("{year} 年库迁移已完成，但暂存表没删掉（白占 3 页）: {e}");
        }
        Ok(row_count)
    })();

    match &result {
        Ok(n) if *n > 0 => {
            tracing::info!("旧数据已聚合迁移: {year} 年 {n} 条");
            vacuum_path(path);
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("聚合迁移失败（{year} 年）: {e}"),
    }
    result.unwrap_or(0)
}

/// 丢弃运行期不再使用的 `key_log` 暂存表。
///
/// 它只在「导入旧版库」时按需创建（`connection::ensure_staging_table`）；
/// 旧版本无条件建表会让每个年度库白占 3 页（表 + 两个单列索引）。
/// 注意：旧表带的 AUTOINCREMENT 会留下 1 页 `sqlite_sequence` 空壳，**删不掉** ——
/// SQLite 直接拒绝 `DROP TABLE sqlite_sequence`（实测 "table sqlite_sequence
/// may not be dropped"），VACUUM 也不回收，所以这部分体积认了。
fn drop_staging_table(conn: &Connection) -> rusqlite::Result<()> {
    // 原来是一句 `let _ = conn.execute(...)`：这是全函数唯一**不可逆**的那一步，
    // 静默失败等于"删了"与"没删"只有 SQLite 自己知道。
    conn.execute("DROP TABLE IF EXISTS key_log", [])?;
    Ok(())
}

/// `Ctrl+X` -> 物理键名映射。
fn combo_key_mapping(old: &str) -> Option<String> {
    // Ctrl+A-Z / Ctrl+a-z -> 字母大写
    if let Some(rest) = old.strip_prefix("Ctrl+") {
        if rest.len() == 1 {
            let c = rest.chars().next()?;
            if c.is_ascii_alphabetic() {
                return Some(c.to_ascii_uppercase().to_string());
            }
            if c.is_ascii_digit() {
                return Some(c.to_string());
            }
        }
    }
    if old == "Ctrl+127" {
        return Some("Delete".to_string());
    }
    None
}

/// 清理「保留 keep_days 天（含今天）」之外的数据，返回删除的聚合行数。
///
/// 口径与 `get_daily_counts` 对齐：保留 N 天 = 含今天在内的 N 个自然日。
/// 不可逆操作：只在**确实有行要删**时才做一次全量备份（没删成东西就不该占备份名额）。
///
/// `keep_days < 1` 一律拒绝而不是钳制成 1：0 或负数会让 cutoff 落到今天甚至
/// 未来，一条 DELETE 就把全部历史（含今天）清空；而钳制同样会把误输入的 -1
/// 变成「只留今天」，两者都是不可逆的灾难，只能拒绝对方才有机会发现打错了字。
/// 一次按日期/清空型维护的结果。
///
/// 为什么要带 `failed_years`：以前这些路径上的失败是**从不说话**的 ——
/// `open_rw` 或 `BEGIN IMMEDIATE` 拿不到就 `continue`，于是 GUI 开着（写锁被占）时
/// 跑 `--cleanup 30` 会打印「已删除 0 条」并退出码 0，看起来像"确实没什么可删"，
/// 而实际上一条都没删成。计划任务尤其需要能区分这两种 0。
#[derive(Debug, Default, Clone)]
pub struct MaintenanceReport {
    /// 真正删掉的行数（提交成功的年份才计入）
    pub deleted: i64,
    /// 这一轮**真的删掉了东西**的年份（提交成功且删了 >0 行）。
    ///
    /// 读数要说"涉及哪几个年度库"：`deleted` 的单位是"每天每键一行"，只报一个数
    /// 让人判断不了后果（实测 2026-10-26：删掉 1,166,643 次活动只说"5,782 条"）。
    pub deleted_years: Vec<i32>,
    /// 这一轮 DELETE 实际用的日期边界（`day_key` 序号；0 = 这轮没算过）。
    ///
    /// 为什么要由删的那一处交出来、而不是读数自己按"今天减 N 天"再算一次：那是第二把尺子，
    /// 跨月/跨年时两句会说的是不同的那一天（`--cleanup` 天天挂在计划任务上，"删到哪天"
    /// 正是它每天要回答的问题）。
    pub cutoff_key: i64,
    /// 没能处理完的年份：空 = 全程顺利
    pub failed_years: Vec<i32>,
    /// 连"有哪些年份"都没问出来（数据目录读不出来）。
    ///
    /// 这一条与 `failed_years` 分开是有必要的：前者意味着**一套库都没碰过**，
    /// 后者意味着碰过且失败了若干个具体年份。混在一起的话，`--reset` 在目录
    /// 读不出来时会打印"所有统计记录已清空 (0 行)"并退 0 —— 用户以为数据抹了。
    pub dir_error: Option<String>,
    /// 这一轮**真的去压缩成**的年度库套数。
    ///
    /// 为什么要有这一格：`--vacuum` 与设置页的「立即压缩」原先只看 `incomplete()`，
    /// 而一套库都没扫到时 `failed_years` 与 `dir_error` 都是空的 ⇒ 终端与界面都说
    /// 「压缩完成」，实际什么都没碰。与 `--backup` 的 `NothingToDo`、`--reset` 的
    /// `NothingToClear` 同一个口径：无事可做**退 0 / 不算失败**（计划任务不该天天报红），
    /// 但那句话必须说实话。
    pub touched_years: usize,
    /// 执行前快照没有完全兜住时的那句话（`None` = 兜住了，或本来就没东西要兜）。
    ///
    /// 为什么单独一格、而且刻意**不进 `incomplete()`**：这一轮破坏性操作本身是做完了的，
    /// 退出码不该因为"退路没准备好"而变。但它绝不能只进日志 —— 用户批准「清空全部」
    /// 之前看到的那句话，必须同时说明这一次没有回滚用的快照。
    pub snapshot_warning: Option<String>,
}

impl MaintenanceReport {
    /// 是否有年份被跳过、或干脆没枚举到年份（CLI 据此决定退出码）。
    pub fn incomplete(&self) -> bool {
        !self.failed_years.is_empty() || self.dir_error.is_some()
    }

    /// 一句能直接给人看的话：哪儿没成、为什么。
    pub fn why_incomplete(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(e) = &self.dir_error {
            parts.push(format!("没能列出数据目录里的年度库（{e}）—— 一套库都没碰"));
        }
        if !self.failed_years.is_empty() {
            parts.push(format!("这些年份没做成: {:?}", self.failed_years));
        }
        parts.join("；")
    }
}

/// 破坏性命令开头的年度枚举：读不到目录就必须带着原因退回去。
///
/// 三个改写型命令（清理 / 压缩 / 重置）原先都直接 `for year in available_years()`，
/// 而那个函数把"read_dir 失败"折叠成空列表 —— 于是"什么都没做"和"确实没东西可做"
/// 在回报里长得一模一样。
fn years_or_record(report: &mut MaintenanceReport) -> Option<Vec<i32>> {
    match queries::try_available_years() {
        Ok(years) => Some(years),
        Err(e) => {
            tracing::error!("枚举年度库失败，本次什么都没做: {e}");
            report.dir_error = Some(e.to_string());
            None
        }
    }
}

/// 清理结果别名（保留旧名字，读代码时更直观）。
pub type CleanupReport = MaintenanceReport;

/// 按日期清理过期聚合数据；见 [`MaintenanceReport`] 关于失败如何被上报的说明。
pub fn cleanup_old_data(keep_days: i64) -> CleanupReport {
    let mut report = CleanupReport::default();
    if keep_days < 1 {
        tracing::error!("清理天数必须 >= 1（收到 {keep_days}），已拒绝");
        return report;
    }
    let cutoff_dk = queries::day_key_of_date(Local::now().date_naive()) - (keep_days - 1);
    // 读数要说"删到哪天"，那一天就是这里算出来的这一枚序号：把它交给报告，别让读的那处再算一遍
    report.cutoff_key = cutoff_dk;
    // 快照只在「确实有过期行要删」的那一年、且在本轮任何 DELETE 之前做一次：
    // backup_database 本来就覆盖全部年度库与附属库，所以这一次快照足以兜住
    // 之后所有年份的删除。反过来，先抢在循环外无条件备份会让「其实没什么可删」
    // 的清理白写一套快照，挤掉 max_backups 的近期名额。
    let mut snapshotted = false;
    let Some(years) = years_or_record(&mut report) else {
        return report;
    };
    for year in years {
        let path = paths::year_db_path(year);
        // 探测之前先补齐表结构：`min_stale_date_key` 要遍历 DATA_TABLES 全部六张表，
        // 而 2026-09-21 之前的年度库只有四张（`device_counts` / `device_key_counts`
        // 还没出生）。那条查询的 `?` 会把"没有这两张表"报成探测失败 ⇒ 这一年被记进
        // failed_years，CLI 退非 0，而**没有任何路径会去补建它们**（GUI 只在写入时才
        // ensure_schema）⇒ 一次清理命令变成永久失败。清理本来就是要写这个库的维护
        // 命令，顺手把结构补齐是它该做的事。
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库打不开，本年度未清理: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        if let Err(e) = connection::ensure_schema(&conn, year) {
            tracing::error!("{year} 年库补表结构失败，本年度未清理: {e}");
            report.failed_years.push(year);
            continue;
        }
        // 探测必须发生在 BEGIN IMMEDIATE 之后：事务外先查后删之间，写入线程仍可
        // 把过期增量落进库，那一行就会被「无快照删除」掉。拿到写锁后再探测，
        // 探测结果与随后的 DELETE 之间就不可能有别人插队。
        if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
            tracing::error!("{year} 年库拿不到写锁，本年度未清理: {e}");
            report.failed_years.push(year);
            continue;
        }
        let mut year_deleted = 0i64;
        let mut year_failed = false;
        let stale = match min_stale_date_key(&conn, cutoff_dk) {
            Ok(v) => v,
            Err(e) => {
                // 探不出来时两个选择都错：当成"有过期行"去删是盲删，当成"没有"
                // 是静默漏删。这里退到"本年度什么也没做"并计进 failed_years。
                tracing::error!("{year} 年库探测失败，本年度未清理: {e}");
                let _ = conn.execute_batch("ROLLBACK");
                report.failed_years.push(year);
                continue;
            }
        };
        if stale.is_some() {
            if !snapshotted {
                if let Some(w) = snapshot_before_destructive("cleanup_old_data") {
                    // 只记第一次：后面的年份共用这一轮快照，重复贴同一句只会淹没结论
                    if report.snapshot_warning.is_none() {
                        report.snapshot_warning = Some(w);
                    }
                }
                snapshotted = true;
            }
            for table in DATA_TABLES {
                match conn.execute(
                    &format!("DELETE FROM {table} WHERE date_key < ?1"),
                    [cutoff_dk],
                ) {
                    Ok(n) => year_deleted += n as i64,
                    Err(e) => {
                        // 原先是 `.unwrap_or(0)`：某张表删失败（盘满、库被占）就当它
                        // 本来没有过期行，最后报一个偏小的"已清理 N 条"，谁也看不出漏了。
                        tracing::error!("{year} 年 {table} 删除失败: {e}");
                        year_failed = true;
                        break;
                    }
                }
            }
        }
        // 设备字典按「还有没有引用」清理（它没有 date_key，不能按日期删）。
        // 与日期删除解耦：它删的是已经不被任何统计行引用的登记，且设备再出现时
        // 会按同一路径自动重新登记，因此不需要为它单独付一次全量快照。
        if !year_failed {
            if let Err(e) = prune_orphan_devices(&conn) {
                tracing::error!(
                    "{year} 年设备登记的孤儿清理没跑成（本轮日期删除照常提交，\
                     那些没人引用的登记会留到下次）: {e}"
                );
            }
        }
        // 提交失败 = 这一年的删除被回滚，不能把它算进「已清理」的回报里
        let committed = !year_failed && conn.execute_batch("COMMIT").is_ok();
        if !committed {
            let _ = conn.execute_batch("ROLLBACK");
            tracing::error!("{year} 年数据清理未完成，本年度改动已回滚");
            report.failed_years.push(year);
        } else if year_deleted > 0 {
            if year == chrono::Local::now().year() {
                // 当前年度库被主动删掉一截：下一次备份不能拿清理前的快照当基线，
                // 否则必然报「数据骤降」（见 `expected_shrink_marker`）。
                mark_expected_year_shrink();
            }
            tracing::info!("已清理 {year} 年 {cutoff_dk} 前的数据");
            report.deleted += year_deleted;
            report.deleted_years.push(year);
        }
    }
    if report.deleted > 0 {
        // 删空的年份文件还在磁盘上：让年份列表立刻重算（现在会把空壳过滤掉），
        // 而不是等 30 秒 TTL —— 否则清理之后仍然要替那些空壳各扫一遍。
        queries::invalidate_years_cache();
        tracing::info!("共清理 {} 行聚合数据", report.deleted);
    }
    report
}

/// 清掉已经没有任何统计行引用的设备登记（`devices` 没有 date_key，不能按日期删）。
///
/// 别名存在 `device_aliases.json`，不受影响；设备再出现时会按同一路径重新登记。
///
/// 删除失败必须与「确实没有孤儿可删」分开：原先写的是 `.unwrap_or(0)`，于是"表解不开、
/// 库读不动"也报成一个安静的 0，而这一轮的日期删除照常 COMMIT、照常打「已清理 N 年数据」
/// —— 那些没人引用的设备登记就永久留在库里，一次日志都没有。口径与
/// [`backup_alias_snapshot`] 一致：**出声，但不把已经做成的清理改判成失败**
/// （统计行是真删掉了，回滚它反而会把清理做丢）。
fn prune_orphan_devices(conn: &Connection) -> Result<usize, String> {
    conn.execute(
        "DELETE FROM devices WHERE id NOT IN (SELECT device_id FROM device_counts) \
                                   AND id NOT IN (SELECT device_id FROM device_key_counts)",
        [],
    )
    .map_err(|e| e.to_string())
}

/// VACUUM 指定数据库，返回是否成功（失败已记日志）。
pub fn vacuum_path(path: &Path) -> bool {
    let result = (|| -> anyhow::Result<()> {
        let conn = connection::open_rw(path)?;
        conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        conn.execute("VACUUM;", [])?;
        conn.execute("PRAGMA optimize;", [])?;
        // 顺手盖上"这套库上次压缩于何时"。原先只有 `maybe_auto_vacuum` 写这一格，
        // 于是设置页点"立即压缩"拿到绿色"压缩完成"，刷新维护区却仍写"尚未压缩" ——
        // 一句成功提示配一格过期事实。写点放在这里，自动与手动两条路共用。
        //
        // 时间戳没盖上**不算压缩失败**（库是真 VACUUM 过了）：所以只 warn，不 `?`。
        // 缺 meta 表的旧库也不该因此被报成"没压成"，进而被 `failed_years` 按住下一轮自动压缩。
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_vacuum', ?1)",
            [chrono::DateTime::to_rfc3339(&chrono::Utc::now())],
        ) {
            tracing::warn!("last_vacuum 时间戳没写进 {}: {e}", path.display());
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            tracing::info!("已压缩 {}", path.display());
            true
        }
        Err(e) => {
            tracing::error!("VACUUM {} 失败: {e}", path.display());
            false
        }
    }
}

/// 读「这套库上次压缩于何时」，并把**查不到**与**从没压缩过**分开返回：
/// `Ok(Some)` = 有时间；`Ok(None)` = 库打不开以外的原因里没有这一行（真的没压过）；
/// `Err` = 库打不开 / meta 表查不出来。
///
/// 分开的理由与维护页的备份目录同族：原先调用点用 `.ok()` 一路折成 `null`，
/// "当年库换成占位文件了"和"一次都没压缩"在界面上是同一句话。
pub fn last_vacuum_stamp(path: &Path) -> Result<Option<String>, String> {
    let conn = connection::open_ro(path)
        .map_err(|e| format!("当年库打不开（{}）: {e}", path.display()))?;
    match conn.query_row("SELECT value FROM meta WHERE key='last_vacuum'", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("meta 表查不出来（{}）: {e}", path.display())),
    }
}

/// 压缩所有年度数据库，返回 [`MaintenanceReport`]（`failed_years` = 没压成的年份，
/// `dir_error` = 连年度库都没列出来，一套都没碰）。
///
/// 返回值是给 CLI 与 GUI 用的：`focusflow-cli --vacuum` 此前无论发生什么都退 0，
/// 挂到计划任务上就是"每天准时什么都不做"，而日志在另一个地方。
pub fn vacuum_all() -> MaintenanceReport {
    let mut report = MaintenanceReport::default();
    let Some(years) = years_or_record(&mut report) else {
        return report;
    };
    for year in years {
        if vacuum_path(&paths::year_db_path(year)) {
            report.touched_years += 1;
        } else {
            report.failed_years.push(year);
        }
    }
    report
}

/// 「这轮压缩到底做成了什么」那句话说**一遍**：CLI 的 `--vacuum` 与设置页的「立即压缩」
/// 共用它。两侧原先各写了一句「压缩完成」，而 0 套库时两边都在说假话 ——
/// 这正是本文件里 `NothingToDo` / `NothingToClear` 已经避过的形状，漏下的第三个出口。
///
/// 调用方自己决定语气与去向：CLI 拿 `incomplete()` 决定退出码与 stdout/stderr，
/// 界面拿 `Err` 显示红字；这里只负责"事实是什么"。
pub fn vacuum_line(report: &MaintenanceReport) -> String {
    if report.incomplete() {
        format!("压缩未完成：{}", report.why_incomplete())
    } else if report.touched_years == 0 {
        "没有可压缩的年度库（新建/刚重置过，或年度库里没有统计行）".to_string()
    } else {
        format!("压缩完成（{} 套年度库）", report.touched_years)
    }
}

/// 「按日期清理」的保留天数：把一句手打的数字变成要么是一个可信的天数、要么是一句原因。
///
/// 原先这把尺子私有在 CLI 里，而 core 对非法天数只会返回 0 —— 直接打「已删除 0 条」
/// 看起来就像成功，用户不会发现自己把天数打成了 0 或负数（那会连今天一起删）。
/// 现在界面也要调清理，所以它必须在 core：**同一 destructive 参数有两把尺子**，
/// 就是"从命令行删是一种结果、从按钮删是另一种结果"的成因。
///
/// 上限是给打错字兜底的：旧代码接受任意 `>= 1`，于是 `--cleanup 3000` 与
/// `--cleanup 999999` 都合法，而它们的真实含义是"把历史全删了"；十年以上的保留期
/// 没有合理用途，超出就当笔误处理。
pub fn parse_keep_days(raw: &str) -> Result<i64, String> {
    let days = raw
        .parse::<i64>()
        .map_err(|_| format!("保留天数必须是整数（收到 {raw:?}）"))?;
    if days < 1 {
        return Err(format!(
            "保留天数必须 >= 1（收到 {days}）：0 或负数会连今天一起删掉"
        ));
    }
    if days > 3660 {
        return Err(format!(
            "保留天数 {days} 超出可理解的范围（上限 3660 天）：这个值等价于清空全部历史，\
             真要清空请用 --reset"
        ));
    }
    Ok(days)
}

/// 一次清理的结论那一句（**只说一次**，CLI 的退出码与设置页的红/绿都读同一个 `incomplete()`）。
///
/// 与 `vacuum_line` 同一族做法：话在 core 说一遍，两个入口各自只决定"怎么说、什么颜色"。
pub fn cleanup_line(days: i64, report: &MaintenanceReport) -> String {
    // 边界那一天由删的那一处交出来（report.cutoff_key），这里只负责说出来；
    // 没有（比如压根没枚举到年份）就退回"按保留天数描述"，不编一个日期。
    let cutoff = if report.cutoff_key == 0 {
        format!("{days} 天前")
    } else {
        queries::day_key_to_date(report.cutoff_key)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| format!("day_key {}", report.cutoff_key))
    };
    if report.incomplete() {
        // 「未完成」不是一个整体结论：清理是**逐年各自 COMMIT** 的，所以"有些年份已经删掉、
        // 只有失败那些年被回滚"是一个真存在的结局。只说"未完成"会被读成"什么都没动"，
        // 而用户接下来做的两件事正好依赖这件事：要不要去核对图表上的历史、要不要再点一次。
        // 两头都要说，且已删的那一半要说清是"已提交"，不许与回滚那些年混成一句。
        let done = if report.deleted > 0 {
            format!(
                "已经删掉 {} 行（那几年已提交，不会再来第二次）；",
                crate::format::fmt_thousands(report.deleted)
            )
        } else {
            "一个字节都没删；".to_string()
        };
        format!(
            "清理未完成（边界 {cutoff}）：{done}{}（已回滚的年份未删的行还在；原因见日志）",
            report.why_incomplete()
        )
    } else if report.deleted == 0 {
        // 这条命令天天挂在计划任务上：每天都看到「已删除 30 天前的记录 0 条」的人会以为
        // 清理坏了，而真实情况是"没有到期的东西可删"。两句得分开说。
        //
        // 边界那一天是**保留的起点**，不是"删到这一天"：DELETE 写的是 `date_key < cutoff`
        //（2026-10-30 在他真实数据的副本上量过：`--cleanup 30` 之后 10-01 那 23,157 次还在，
        // 而旧句子说「2026-10-01（含）之前」已删）。所以这里只说"之前"，并把起点写在保留天数里。
        format!("没有 {cutoff} 之前的记录可删（保留 {days} 天，从 {cutoff} 起）")
    } else {
        // 单位必须点破：`deleted` 数的是「每天每键/每应用/每设备」那一行的合计，
        // 不是活动次数。2026-10-26 实测删掉 1,166,643 次活动，旧句子只说"5,782 条"，
        // 用户没法据此判断后果（到底少了多少历史，看得见的数字差两个数量级）。
        let mut years = report.deleted_years.clone();
        years.sort_unstable();
        let years: Vec<String> = years.iter().map(|y| format!("{y}")).collect();
        // 没有具体年份时这一句干脆不提它（凑一个"未记到"只会让人以为丢了数据）
        let where_clause = if years.is_empty() {
            String::new()
        } else {
            format!("，涉及年度库 {}", years.join("、"))
        };
        format!(
            "已删除 {cutoff} 之前的记录 {} 行{where_clause}；一行是「某天某键」的合计，不等于活动次数（保留 {days} 天，从 {cutoff} 起）",
            crate::format::fmt_thousands(report.deleted)
        )
    }
}

/// 这套库到该压缩的时候了吗 —— **每库各算各的**。
///
/// 三种"拿不准"（没有这一格 / 戳解不开 / 库打不开）都按**到期**处理：
/// 判成"没到期"就是静默什么都不做，而判成到期会走到 `vacuum_path`，那里
/// 失败会响亮地 `error!` 并记进 `failed_years`。
fn vacuum_due(path: &Path, auto_vacuum_days: i64) -> bool {
    let stamp = match last_vacuum_stamp(path) {
        Ok(Some(stamp)) => stamp,
        Ok(None) => return true,
        Err(e) => {
            tracing::warn!(
                "读 {} 的压缩时间戳失败，本轮按到期处理: {e}",
                path.display()
            );
            return true;
        }
    };
    let Ok(last_dt) = chrono::DateTime::parse_from_rfc3339(&stamp) else {
        return true;
    };
    let diff = Local::now().signed_duration_since(last_dt.with_timezone(&Local));
    // 负数 = 戳在未来（改过系统时间、NTP 往回校正）：旧写法
    // `diff.num_days() < auto_vacuum_days` 在这种情况下永远成立，
    // 于是自动压缩**到此为止**、再也没有下一次 —— 而且不留一行日志。
    diff.num_days() < 0 || diff.num_days() >= auto_vacuum_days
}

/// 按配置自动 VACUUM：逐个年度库问**它自己**的 `last_vacuum`，只压到期那些。
///
/// 闸门原先只看当年库那一格，而当年库没有聚合行时会被 `try_available_years`
/// 整个排除（`--reset` 之后、或 1 月 1 日还没输入之前）—— 排除就压不到、
/// 压不到就盖不上戳、盖不上戳下一次判定又是"到期"，于是每次启动把全部历史库
/// 重 VACUUM 一遍，还会打一句「自动 VACUUM 完成」。改成每库各算各的之后，
/// 那个空壳当年库不在名单里也不影响历史库的节奏。
pub fn maybe_auto_vacuum(auto_vacuum_days: i64) {
    if auto_vacuum_days <= 0 {
        return;
    }
    let mut report = MaintenanceReport::default();
    let Some(years) = years_or_record(&mut report) else {
        tracing::warn!("自动 VACUUM 未做任何改动：连年度库都没列出来");
        return;
    };
    let due: Vec<i32> = years
        .into_iter()
        .filter(|year| vacuum_due(&paths::year_db_path(*year), auto_vacuum_days))
        .collect();
    if due.is_empty() {
        // 一套都不到期：正常节奏，不出声（与改造前"没到期就 return"一致）。
        return;
    }
    for year in due {
        if !vacuum_path(&paths::year_db_path(year)) {
            report.failed_years.push(year);
        }
    }
    if report.incomplete() {
        // 没做成的年份不盖 `last_vacuum`（`vacuum_path` 只在 VACUUM 成功后写）：
        // 盖了等于把这次失败又按住 auto_vacuum_days 天，而且维护页会显示一个没发生过的时间。
        tracing::warn!(
            "自动 VACUUM 未完成，没做成的年份不记录时间戳：{}",
            report.why_incomplete()
        );
        return;
    }
    // 时间戳由 `vacuum_path` 逐库盖好，这里不再单独写一次：原先自动与手动两条路
    // 只有一条会盖，而设置页的"上次压缩"读的就是这一格。
    tracing::info!("自动 VACUUM 完成");
}

fn finish_pending_archive_batches(target_year: i32) -> anyhow::Result<()> {
    let target_path = paths::year_db_path(target_year);
    let conn = connection::open_rw(&target_path)?;
    let has_meta: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta'",
            [],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if !has_meta {
        return Ok(());
    }
    let mut stmt = conn.prepare("SELECT value FROM meta WHERE key GLOB 'archive_batch_v1:*'")?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for text in rows {
        let batch: ArchiveBatch = serde_json::from_str(&text)
            .map_err(|e| anyhow::anyhow!("{target_year} 年库的归档批次标记读不出来: {e}"))?;
        if batch.version != 1 {
            anyhow::bail!(
                "{target_year} 年库里的归档批次标记是认不出的版本 {}：不动源库",
                batch.version
            );
        }
        let source_path = paths::year_db_path(batch.source_year);
        let mut reconciled = false;
        match crate::data_location::probe_open(&source_path) {
            connection::Presence::No => {}
            connection::Presence::Yes => {
                reconcile_archive_source(&source_path, &batch)?;
                reconciled = true;
            }
            connection::Presence::Unreadable(reason) => {
                anyhow::bail!("归档源库 {} 问不出在不在: {reason}", source_path.display());
            }
        }
        if reconciled && batch.source_year == Local::now().year() {
            // 这一减就是"当年库主动缩减"：即便上次崩溃前已经减过（那一轮没来得及走到
            // 缩减标记），下一次备份也不能拿缩减前的快照当基线，否则必然报一次假骤降。
            mark_expected_year_shrink();
        }
        clear_archive_batch(&conn, &batch)?;
    }
    Ok(())
}

/// 启动时把每个年度库里残留的归档批次标记载下并收尾。
///
/// 标记跟着**目标库**走，而常规归档只看当年库：崩溃若把源库留在了上一年的文件里，
/// 下一次启动时当年库里已经没有那批往年行，`archive_stale_years` 不会再去碰那个
/// 目标年 —— 那批数据就同时留在两个库里，总计翻倍且再也不会有一次日志提到它。
/// 所以这里不看年份关系，逐个年度库文件问一次。数据目录读不出来时不猜，出声跳过。
fn finish_all_pending_archive_batches() {
    let dir = paths::data_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::error!(
                "未完成的归档批次没收尾：数据目录读不出来（{}）: {e} —— 本轮没有清理任何源库",
                dir.display()
            );
            return;
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "未完成的归档批次",
        &dir,
        unreadable,
        first_err,
        "这些文件这一轮没法收尾，未完成的归档批次仍留在源库里，下次启动再试",
    );
    for entry in entries {
        let Some(year) = paths::is_year_db_file(&entry.path()) else {
            continue;
        };
        if let Err(e) = finish_pending_archive_batches(year) {
            tracing::error!("{year} 年库有未完成的归档批次，本轮没收尾: {e}");
        }
    }
}

/// 清空所有年度库的统计表（键鼠计数/小时分布/按键明细/活跃时长/前台应用）。
/// 不可逆操作：执行前先做一次全量备份。备份没兜住**不阻断**操作（口径不变：这是用户
/// 主动发起的），但结局会放进 `report.snapshot_warning` —— 只在日志里高亮过一次不算说过。
///
/// 每一年单独一个事务：原先是裸着一串 `DELETE ... .unwrap_or(0)`，中途一次
/// SQLITE_BUSY 就会留下一半删掉、一半没删的库，而调用方拿到的行数照报"已清空"
/// （`cleanup_old_data` 早就包了 BEGIN IMMEDIATE/COMMIT，这里是漏下的那一个）。
pub fn reset_all_data() -> MaintenanceReport {
    // 快照先做（这次调用本身就要写盘），结局跟着报告走：这一轮清空之后，
    // 没被兜住的那些库就再没有回滚的地方了。
    let warning = snapshot_before_destructive("reset_all_data");
    let mut report = MaintenanceReport {
        snapshot_warning: warning,
        ..MaintenanceReport::default()
    };
    let Some(years) = years_or_record(&mut report) else {
        return report;
    };
    for year in years {
        let path = paths::year_db_path(year);
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库打不开，本年度未清空: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        if let Err(e) = finish_pending_archive_batches(year) {
            tracing::error!("{year} 年库有未完成的归档批次，本年度未清空: {e}");
            report.failed_years.push(year);
            continue;
        }
        if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
            tracing::error!("{year} 年库拿不到写锁，本年度未清空: {e}");
            report.failed_years.push(year);
            continue;
        }
        let mut year_deleted = 0i64;
        let mut failed = false;
        for table in DATA_TABLES {
            match conn.execute(&format!("DELETE FROM {table}"), []) {
                Ok(n) => year_deleted += n as i64,
                Err(e) => {
                    tracing::error!("{year} 年 {table} 清空失败: {e}");
                    failed = true;
                    break;
                }
            }
        }
        // 设备字典也在「统计数据」范围内：统计行清空后留着旧登记名会让
        // 「已清空全部统计数据」名不副实（别名在 json 里，不受影响）
        if !failed {
            match conn.execute("DELETE FROM devices", []) {
                Ok(n) => year_deleted += n as i64,
                Err(e) => {
                    tracing::error!("{year} 年设备登记清空失败: {e}");
                    failed = true;
                }
            }
        }
        // 导入指纹也一起清：它记的是「这份旧源库已经导过」，而它描述的那批统计数据
        // 刚刚被删掉了。留着的话，用户清空之后想用导入把旧目录找回来，会被
        // 大小+mtime 指纹直接跳过（报 0 条）—— 「清空重导」正是这个命令最自然的
        // 恢复路径。`year` / `last_vacuum` 不动：它们描述的是库文件本身，不是统计内容。
        // GLOB 而不是 LIKE：`_` 在 LIKE 里是通配符，会把前缀匹配放宽。
        if !failed {
            match conn.execute("DELETE FROM meta WHERE key GLOB 'imported_src_*'", []) {
                Ok(_) => {}
                Err(e) => {
                    tracing::error!("{year} 年库的导入指纹清空失败: {e}");
                    failed = true;
                }
            }
        }
        if failed || conn.execute_batch("COMMIT").is_err() {
            let _ = conn.execute_batch("ROLLBACK");
            tracing::error!("{year} 年清空未完成，本年度改动已回滚");
            report.failed_years.push(year);
        } else {
            report.deleted += year_deleted;
        }
    }
    queries::invalidate_years_cache();
    if report.failed_years.is_empty() {
        tracing::info!(
            "已清空全部统计数据（键鼠/活跃时长/前台应用）{} 行",
            report.deleted
        );
    }
    report
}

/// 删除今日指定按键的聚合记录（含内存中未落库增量由调用方先 flush），返回删除的计数值。
///
/// key_counts 为每键每天一行；删除后同步修正 daily_counts 与 hourly_counts：
/// hourly_counts 只有全天各小时总量、不含按 key 拆分，故按 removed/daily_before
/// 比例整数分摊扣减（余数从最大小时补扣），保证 Σhourly == daily == Σkey_counts。
pub fn delete_key_today(key_name: &str) -> i64 {
    let key_name = key_name.trim();
    if key_name.is_empty() {
        return 0;
    }
    let today_dk = queries::day_key_of_date(Local::now().date_naive());
    let path = paths::current_year_db_path();
    let conn = match connection::open_rw(&path) {
        Ok(c) => c,
        // 本函数其余每一步都有 error 日志（删 key_counts / 改 daily / 改 hourly /
        // 提交失败都说了），唯独这一句把"库根本动不了"折成"今天没这个键"。
        // 返回值形状要等一个能表达失败的口径（账 36 同族），先至少让它出声。
        Err(e) => {
            tracing::error!(
                "删除按键「{key_name}」今日记录时库打不开，本次什么都没删（返回值 0 不代表没这个键）: {e}"
            );
            return 0;
        }
    };
    // 整个「探测有没有得删 → 快照 → 删 + 联动修正」放进一个写事务：
    // 探测若放在事务外，写入线程随时可能把该按键今天的增量落进来，删掉它的同时
    // 却没有任何快照兜着（探测时看到 0 行已经省掉了备份）。拿到写锁再探测，
    // 探测结果就和随后的删除一致了。顺带让 key_counts / daily_counts /
    // hourly_counts 的三方修正变成原子的 —— 中途失败不会留下 Σhourly ≠ daily。
    if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
        return 0;
    }

    let removed: i64 = conn
        .query_row(
            "SELECT count FROM key_counts WHERE key_name=?1 AND date_key=?2",
            rusqlite::params![key_name, today_dk],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if removed <= 0 {
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }
    // 到这一步才真的会删东西，快照也只在这种时候才值回它的轮转名额。
    // 本函数只回一个 i64（删掉的行数），没有地方挂警告；日志那层已经喊过。
    // 它目前没有生产调用方，等真有界面入口时要一并把这句递上去。
    let _ = snapshot_before_destructive("delete_key_today");
    let daily_before: i64 = conn
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key=?1",
            [today_dk],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let daily_after = (daily_before - removed).max(0);

    if let Err(e) = conn.execute(
        "DELETE FROM key_counts WHERE key_name=?1 AND date_key=?2",
        rusqlite::params![key_name, today_dk],
    ) {
        tracing::error!("delete_key_today 删除 key_counts 失败: {e}");
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }
    if let Err(e) = conn.execute(
        "UPDATE daily_counts SET count=?1 WHERE date_key=?2",
        rusqlite::params![daily_after, today_dk],
    ) {
        tracing::error!("delete_key_today 更新 daily_counts 失败: {e}");
    }

    // 各小时按占比分摊扣减
    if daily_before > 0 {
        let hours: Vec<(i64, i64)> = conn
            .prepare("SELECT hour, count FROM hourly_counts WHERE date_key=?1")
            .and_then(|mut s| {
                s.query_map([today_dk], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })
                .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        let mut taken: i64 = 0;
        let mut updates: Vec<(i64, i64)> = Vec::with_capacity(hours.len());
        for (h, cnt) in &hours {
            let take = cnt * removed / daily_before;
            taken += take;
            updates.push((*h, cnt - take));
        }
        // 整数分摊的余数从计数最大的小时补扣
        let residual = removed - taken;
        if residual > 0 {
            let max_hour = hours.iter().max_by_key(|(_, c)| *c).map(|(h, _)| *h);
            if let Some((_, c)) = updates.iter_mut().find(|(h, _)| Some(*h) == max_hour) {
                *c -= residual;
            }
        }
        for (h, new_count) in updates {
            if let Err(e) = conn.execute(
                "UPDATE hourly_counts SET count=?1 WHERE date_key=?2 AND hour=?3",
                rusqlite::params![new_count, today_dk, h],
            ) {
                tracing::error!("delete_key_today 更新 hourly_counts 失败: {e}");
            }
        }
        let _ = conn.execute(
            "DELETE FROM hourly_counts WHERE count <= 0 AND date_key = ?1",
            [today_dk],
        );
        let _ = conn.execute(
            "DELETE FROM daily_counts WHERE count <= 0 AND date_key = ?1",
            [today_dk],
        );
    }

    // 提交失败就等于什么都没删（连接析构会回滚），不能照报成功值
    if let Err(e) = conn.execute_batch("COMMIT") {
        tracing::error!("delete_key_today 提交失败，本次删除已回滚: {e}");
        return 0;
    }
    tracing::info!("已删除今日按键 [{key_name}] 的聚合记录（计数 {removed}）");
    removed
}

/// 启动时一次性聚合表一致性自愈：
/// 1. daily_counts.count 与 Σkey_counts 不符、且当天确有按键明细的天，以 key_counts 为准重算；
///    没有明细的天可能是只剩聚合表的旧库，不能据此当成残留清零；
/// 2. Σhourly_counts 与 daily_counts 不符的天，按比例把小时分布缩放到当日总数
///    （hourly 无按 key 拆分，只能整体缩放；余数补到最大小时）。
///
/// 幂等：启动时每次执行都安全，写入线程尚未开始，库为落盘后的权威状态。
pub fn heal_daily_consistency() {
    // 清单读不出来 ≠ "没有库需要修"。原先这一行用的是 `available_years()`（它把
    // `read_dir` 的失败折成 `[]`），于是数据目录出问题的那一轮自愈**静默停摆**、
    // 一行日志都没有 —— 而同一个函数里每一把库级失败都会 error!（"体检没做成不能
    // 当成健康"），口径自相矛盾：坏在枚举上时反而最安静。
    let years = match queries::try_available_years() {
        Ok(years) => years,
        Err(e) => {
            tracing::error!(
                "年度库列不出来，本轮一致性自愈什么都没做（不是都健康，是没读到）: {e}"
            );
            return;
        }
    };
    for year in years {
        let path = paths::year_db_path(year);
        // 先用只读连接体检：健康的库（绝大多数）连写连接都不开，不产生 WAL 副作用、
        // 不拿写锁。此前无条件 open_rw + 两条相关子查询 UPDATE，每次启动都在每个
        // 年度库上跑一遍全表扫描，纯属白干。
        let dirty = match connection::open_ro(&path) {
            Ok(conn) => daily_inconsistency(&conn),
            Err(e) => {
                tracing::error!("{year} 年库连只读连接都开不出来，一致性自愈本轮跳过它: {e}");
                continue;
            }
        };
        // 体检没做成 ≠ 健康。旧写法两条探测都是 `.is_ok()` / `.unwrap_or_default()`，
        // 坏库每轮都报"健康"，自愈从此不再经过它，而且一句错都不报。
        if !dirty.probe_errors.is_empty() {
            tracing::error!(
                "{year} 年库一致性体检没做成（不能当成健康），本轮跳过: {}",
                dirty.probe_errors.join("；")
            );
            continue;
        }
        if !dirty.has_daily_mismatch && dirty.hourly_mismatch_days.is_empty() {
            continue;
        }
        // 已经探到"确有偏差"却拿不到写连接：这一年的自愈没跑成，必须说出来
        //（旧写法是 `Err(_) => continue`，与"这个库本来就健康"同一个结局）
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库检出偏差但写连接开不出来，本轮没修成: {e}");
                continue;
            }
        };
        if dirty.has_daily_mismatch {
            // UPDATE 失败以前是 `.unwrap_or(0)` ⇒ 与"本来就没有偏差"同一个数，
            // 连下面那条 info 都不会印出来，看起来像"这个库不需要修"。
            // 只重算当天确有 key_counts 明细的日子：纯聚合旧库与混合库里的无明细日
            // 都可能是真实历史，不能因为没有明细就把它清零。
            let fixed_daily = match conn
                .execute(
                    "UPDATE daily_counts SET count = COALESCE(
                         (SELECT SUM(count) FROM key_counts WHERE key_counts.date_key = daily_counts.date_key), 0)
                     WHERE count != COALESCE(
                         (SELECT SUM(count) FROM key_counts WHERE key_counts.date_key = daily_counts.date_key), 0)
                     AND EXISTS (
                         SELECT 1 FROM key_counts WHERE key_counts.date_key = daily_counts.date_key)",
                    [],
                ) {
                Ok(n) => n,
                Err(e) => {
                    tracing::error!("一致性自愈：{year} 年库 daily_counts 对齐失败，本轮没修成: {e}");
                    0
                }
            };
            if fixed_daily > 0 {
                tracing::info!("一致性自愈：{year} 年库修正 {fixed_daily} 天 daily_counts");
            }
        }

        // Σhourly → daily 对齐（只处理确有偏差的天）
        if !dirty.hourly_mismatch_days.is_empty() {
            // 「重算了几天」要数**真的写完的那些天**：探测之后还会跳过两类天
            // （daily 读不出来、缩放写不进去），旧写法直接报名单长度，
            // 于是同一条日志既写"跳过这一天"又写"重算 N 天"，N 里就含那些没做成的天。
            let mut rescaled = 0usize;
            let mut not_rescaled = 0usize;
            for dk in &dirty.hourly_mismatch_days {
                let daily: i64 = match conn.query_row(
                    "SELECT count FROM daily_counts WHERE date_key=?1",
                    [dk],
                    |r| r.get(0),
                ) {
                    Ok(v) => v,
                    // 读不到 daily 就当 0 缩放 ⇒ 会把那一天的 hourly 全压成 0。
                    Err(e) => {
                        tracing::error!(
                            "一致性自愈：{year} 年库 date_key {dk} 的 daily 读不出来，跳过这一天（不缩放）: {e}"
                        );
                        not_rescaled += 1;
                        continue;
                    }
                };
                if let Err(e) = scale_hourly_to_total(&conn, *dk, daily) {
                    tracing::error!(
                        "一致性自愈：{year} 年库 date_key {dk} 的 hourly 没重算成: {e}"
                    );
                    not_rescaled += 1;
                    continue;
                }
                rescaled += 1;
            }
            if rescaled > 0 {
                tracing::info!("一致性自愈：{year} 年库重算 {rescaled} 天的 hourly_counts");
            }
            if not_rescaled > 0 {
                tracing::warn!(
                    "一致性自愈：{year} 年库另有 {not_rescaled} 天没能重算（原因见上面逐天的报错），\
                     下一轮启动会再来一次"
                );
            }
            queries::invalidate_years_cache();
        }
    }
}

/// 一致性体检结果（全部只在只读连接上得出）。
#[derive(Default)]
struct Inconsistency {
    /// daily_counts 与 Σkey_counts 存在偏差，且该天确有按键明细
    has_daily_mismatch: bool,
    /// Σhourly 与 daily 不一致的天
    hourly_mismatch_days: Vec<i64>,
    /// 体检**没做成**的原因（表读不出、页坏了、语句报错）
    ///
    /// 这一项原来不存在：两条探测都写成 `query_row(..).is_ok()` 与
    /// `.unwrap_or_default()`，于是"查询失败"与"没有偏差"是同一个答案 ——
    /// 坏库每轮体检都报"健康"，自愈从此不再经过它，而且一句错都不报。
    probe_errors: Vec<String>,
}

/// 只读体检：找出 daily/hourly 与明细表不一致的天。
fn daily_inconsistency(conn: &Connection) -> Inconsistency {
    let mut probe_errors: Vec<String> = Vec::new();
    // 1. 有没有哪天的 daily != Σkey_counts，且该天确有明细。
    //    没有 key_counts 行不等于当天真实计数为 0：只剩聚合表的旧库没有明细，
    //    把它当残留清零会直接删掉整年历史。
    //    只有 `QueryReturnedNoRows` 才是"没有偏差"；其余 Err 是"没探测成"。
    let has_daily_mismatch = match conn.query_row(
        "SELECT 1 FROM daily_counts d
          WHERE d.count != COALESCE((SELECT SUM(count) FROM key_counts k
                                      WHERE k.date_key = d.date_key), 0)
            AND EXISTS (SELECT 1 FROM key_counts k WHERE k.date_key = d.date_key)
          LIMIT 1",
        [],
        |_| Ok(()),
    ) {
        Ok(()) => true,
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(e) => {
            probe_errors.push(format!("daily vs Σkey_counts 探测失败: {e}"));
            false
        }
    };
    // 2. 有没有哪天的 Σhourly != daily
    let hourly_mismatch_days = match conn.prepare(
        "SELECT d.date_key FROM daily_counts d
          JOIN (SELECT date_key, SUM(count) s FROM hourly_counts GROUP BY date_key) h
            ON h.date_key = d.date_key
          WHERE h.s != d.count",
    ) {
        Ok(mut s) => match s.query_map([], |r| r.get::<_, i64>(0)) {
            // 逐行解码失败不许 `flatten()` 丢掉：那几天不进清单、probe_errors 仍是空，
            // 体检就把"读坏了几天"报成健康 —— 与上面 `probe_errors` 那段说的同一族。
            Ok(rows) => match rows.collect::<Result<Vec<_>, _>>() {
                Ok(days) => days,
                Err(e) => {
                    probe_errors.push(format!("Σhourly vs daily 逐行读失败: {e}"));
                    Vec::new()
                }
            },
            Err(e) => {
                probe_errors.push(format!("Σhourly vs daily 逐行读失败: {e}"));
                Vec::new()
            }
        },
        Err(e) => {
            probe_errors.push(format!("Σhourly vs daily 探测失败: {e}"));
            Vec::new()
        }
    };
    Inconsistency {
        has_daily_mismatch,
        hourly_mismatch_days,
        probe_errors,
    }
}

/// 把某天 hourly_counts 各小时按比例缩放，使 Σhourly == target_total。
/// 整数分摊：每小时扣减 floor(cnt * excess / cur_total)，余数从最大小时补扣。
///
/// 交回 `Err` 说的是"这一天没缩放成"。原先每条 UPDATE 都是 `let _ = conn.execute(..)`，
/// 而调用方无论写成没写都打一句「重算 N 天的 hourly_counts」⇒
/// 库被别的连接握着、页坏了、磁盘满的时候，这句话是假的；更糟的是**部分落地**：
/// 那些小时已经被改成一半新一半旧，Σhourly 与 daily 的偏差换了个形状，
/// 而自愈报告说它做完了。读分布那一支以前是 `.unwrap_or_default()` ——
/// "读不出来"与"这一天没有小时行"也是同一个答案。
fn scale_hourly_to_total(conn: &Connection, day_key: i64, target_total: i64) -> Result<(), String> {
    let hours: Vec<(i64, i64)> = conn
        .prepare("SELECT hour, count FROM hourly_counts WHERE date_key=?1")
        .and_then(|mut s| {
            s.query_map([day_key], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            // 逐行解码失败必须让这一步失败；`flatten()` 会把它丢掉，剩下的行照样算出一个
            // 比例、写回一半新一半旧的数，而上层报「重算成功」。
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        })
        .map_err(|e| format!("读出这一天的 hourly 分布失败: {e}"))?;
    let cur_total: i64 = hours.iter().map(|(_, c)| c).sum();
    if cur_total <= 0 || cur_total == target_total {
        // 本来就没有要重分的量（这一天没有小时行，或已经对齐）：算"没做成事"而不是失败
        return Ok(());
    }
    let excess = cur_total - target_total; // 可能为正（多记）也可能为负（少记）
    let mut applied: i64 = 0;
    let mut updates: Vec<(i64, i64)> = Vec::with_capacity(hours.len());
    for (h, cnt) in &hours {
        let take = cnt * excess / cur_total;
        applied += take;
        updates.push((*h, cnt - take));
    }
    let residual = excess - applied;
    if residual != 0 {
        let max_hour = hours.iter().max_by_key(|(_, c)| *c).map(|(h, _)| *h);
        if let Some((_, c)) = updates.iter_mut().find(|(h, _)| Some(*h) == max_hour) {
            *c -= residual;
        }
    }
    let mut stuck: Vec<String> = Vec::new();
    for (h, new_count) in updates {
        if let Err(e) = conn.execute(
            "UPDATE hourly_counts SET count=?1 WHERE date_key=?2 AND hour=?3",
            rusqlite::params![new_count, day_key, h],
        ) {
            stuck.push(format!("第 {h} 时写不进: {e}"));
        }
    }
    if let Err(e) = conn.execute(
        "DELETE FROM hourly_counts WHERE count <= 0 AND date_key = ?1",
        [day_key],
    ) {
        stuck.push(format!("清理零值小时失败: {e}"));
    }
    if stuck.is_empty() {
        Ok(())
    } else {
        Err(stuck.join("；"))
    }
}

#[cfg(test)]
mod tests;
