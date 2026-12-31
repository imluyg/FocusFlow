//! 年度归档 / 旧库迁移（O1.2 从 `maintenance/mod.rs` 纯搬家拆出）。
use super::*;

/// `[dk_from, dk_to)` 区间内该连接上是否还有任何数据行（跨全部 DATA_TABLES）。
///
/// **读不出来必须与"没有行"分开**：原先把查询 Err 折成 false，于是当前年库损坏
/// （或表压根没建出来）时归档判定为"这一轮没数据要搬"，静默跳过且一条日志都不留。
pub(crate) fn range_has_rows(
    conn: &rusqlite::Connection,
    dk_from: i64,
    dk_to: i64,
) -> anyhow::Result<bool> {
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
pub(crate) fn min_stale_date_key(
    conn: &rusqlite::Connection,
    before_dk: i64,
) -> anyhow::Result<Option<i64>> {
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
pub(crate) fn value_cols(table: &str) -> &'static [&'static str] {
    match table {
        "daily_counts" => &["count", "seconds"],
        "hourly_counts" | "key_counts" => &["count"],
        "app_usage" => &["seconds"],
        "device_counts" | "device_key_counts" => &["count"],
        _ => unreachable!("DATA_TABLES 新增表时必须补计数列"),
    }
}

/// 存 `devices.id` 而不是文本路径的设备表（归档时要走 id 映射）。
pub(crate) fn is_device_id_table(table: &str) -> bool {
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
    // 旧版年度库可能只有四张数据表（2026-09-21 之前没有设备两张表）。归档探测
    // `min_stale_date_key` 会遍历全部 DATA_TABLES，缺表就整轮报「探测失败」并跳过；
    // 清理路径早已在探测前补表，归档这里也要先补齐（幂等；失败仍按本轮跳过并出声）。
    // 不补的话，这批往年数据会一直留在错误年份的库里，按日期查询找不到，
    // 而启动稍后的设备键迁移虽然会补表，归档检查已经结束，必须再重启一次。
    if let Err(e) = connection::open_rw(&source_path)
        .and_then(|conn| connection::ensure_schema(&conn, source_year))
    {
        tracing::error!(
            "{source_year} 年库初始化失败，本轮归档跳过（未做任何改动，下次启动再试）: {e}"
        );
        return false;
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
                // 年度库文件名只认四位年份 1000..=9999（`paths::is_year_db_file`）。SQLite 的
                // 日期换算却认得到 0001 年：若照搬，会造出 `focusflow_999.db` 这种所有读取方
                // （available_years、清理、重置、备份年度枚举、CLI）都不认的库，源库这批行
                // 还会被扣掉 —— 数据从每个统计视图里消失。和上一支「超出可换算范围」一样，
                // 整轮不归档、原样保留并出声；否则只要这行还在，每次启动都会为它拍一次整库
                // 快照、再把 1000..source_year 全部年份空跑一遍。
                if d.year() < paths::MIN_YEAR_DB_YEAR {
                    tracing::error!(
                        "{source_year} 年库里有早于 {} 年的记录（最早 {}，date_key = {dk}）：年度库文件名只认四位年份 {}..=9999，这批行无法归档，本轮归档跳过、所有往年行原样留在源库",
                        paths::MIN_YEAR_DB_YEAR,
                        d.format("%Y-%m-%d"),
                        paths::MIN_YEAR_DB_YEAR
                    );
                    None
                } else {
                    Some(d.year())
                }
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
pub(crate) struct ArchiveBatch {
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
    pub(crate) fn key(&self) -> String {
        format!(
            "archive_batch_v1:{}:{}:{}",
            self.source_year, self.dk_from, self.dk_to
        )
    }

    pub(crate) fn row_count(&self) -> usize {
        self.daily.len()
            + self.hourly.len()
            + self.keys.len()
            + self.apps.len()
            + self.devices.len()
            + self.device_keys.len()
    }
}

pub(crate) fn snapshot_archive_range(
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

pub(crate) fn read_archive_batch(
    conn: &Connection,
    key: &str,
) -> anyhow::Result<Option<ArchiveBatch>> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?;
    value
        .map(|text| {
            serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("归档批次标记读不出来: {e}"))
        })
        .transpose()
}

pub(crate) fn write_archive_batch(conn: &Connection, batch: &ArchiveBatch) -> anyhow::Result<()> {
    let json = serde_json::to_string(batch)?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![batch.key(), json],
    )?;
    Ok(())
}

pub(crate) fn clear_archive_batch(conn: &Connection, batch: &ArchiveBatch) -> anyhow::Result<()> {
    conn.execute("DELETE FROM meta WHERE key=?1", [batch.key()])?;
    Ok(())
}

/// 源库对账标记的键：一批数据有没有真的从源库扣过，只认这一把尺子。
///
/// 标记与扣减写在同一个源库事务里，所以不会出现「扣了但没记住」或「记住了但没扣」。
/// 键里带目标年份，同一区间即便被归档去不同目标库也互不冒充。
fn source_reconciled_key(target_year: i32, batch: &ArchiveBatch) -> String {
    format!(
        "archive_source_reconciled_v1:{target_year}:{}:{}:{}",
        batch.source_year, batch.dk_from, batch.dk_to
    )
}

/// 批次内容的指纹：同区间清完标记后还会有下一批（剩下的新数据），不能只按区间判重。
fn archive_batch_fingerprint(batch: &ArchiveBatch) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    let json = serde_json::to_vec(batch)?;
    Ok(Sha256::digest(&json)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// 目标库批次标记删掉后，顺手把源库的对账标记也删掉。
///
/// 这是尽力而为的清理：删不掉只留下一条小记录，下一批数据指纹不同仍会正常扣减；
/// 不能因为这一步失败就把已经完成的归档报成失败。
fn clear_source_reconciled_marker(
    source_path: &Path,
    target_year: i32,
    batch: &ArchiveBatch,
) -> anyhow::Result<()> {
    match crate::data_location::probe_open(source_path) {
        connection::Presence::No => return Ok(()),
        connection::Presence::Unreadable(reason) => {
            anyhow::bail!("源库问不出在不在: {reason}");
        }
        connection::Presence::Yes => {}
    }
    let conn = connection::open_rw(source_path)?;
    let fingerprint = archive_batch_fingerprint(batch)?;
    conn.execute(
        "DELETE FROM meta WHERE key=?1 AND value=?2",
        rusqlite::params![source_reconciled_key(target_year, batch), fingerprint],
    )?;
    Ok(())
}

pub(crate) fn reconcile_archive_source(
    source_path: &Path,
    batch: &ArchiveBatch,
    target_year: i32,
) -> anyhow::Result<usize> {
    let marker_key = source_reconciled_key(target_year, batch);
    let fingerprint = archive_batch_fingerprint(batch)?;
    let conn = connection::open_rw(source_path)?;
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let result = (|| -> anyhow::Result<usize> {
        // 标记要跟扣减同生共死：老源库可能还没建 meta 表，先补上。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;",
        )?;
        let applied: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key=?1", [&marker_key], |r| {
                r.get(0)
            })
            .optional()?;
        if applied.as_deref() == Some(fingerprint.as_str()) {
            // 上一次已经把这一批从源库扣掉了，只是目标库里的批次标记还没删掉。
            // 不能再扣一遍：快照之后新写进源库的数据会被一并扣光。
            return Ok(0);
        }
        for (dk, count, seconds) in &batch.daily {
            conn.execute(
                "UPDATE daily_counts SET count=MAX(0, count-?1), seconds=MAX(0, seconds-?2) WHERE date_key=?3",
                rusqlite::params![count, seconds, dk],
            )?;
            // count 归零不等于这一行没用了：快照之后可能只新增了活跃时长（没有新按键），
            // seconds 是当天时长的唯一来源。与 `delete_key_today` 同一判据：两格都归零才删。
            conn.execute(
                "DELETE FROM daily_counts WHERE date_key=?1 AND count<=0 AND seconds<=0",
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
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![marker_key, fingerprint],
        )?;
        Ok(batch.row_count())
    })();
    match result {
        Ok(n) => {
            conn.execute_batch("COMMIT;")?;
            Ok(n)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(e)
        }
    }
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
    let moved = match reconcile_archive_source(&source_path, &batch, target_year) {
        Ok(moved) => moved,
        Err(e) => {
            tracing::error!(
                "年度归档目标已提交，但源库清理失败（{target_year} 年 <- {source_year} 年库）: {e}；批次标记保留，下次只清理源库"
            );
            return false;
        }
    };
    match connection::open_rw(&target_path).and_then(|conn| clear_archive_batch(&conn, &batch)) {
        Ok(()) => {
            if let Err(e) = clear_source_reconciled_marker(&source_path, target_year, &batch) {
                tracing::warn!(
                    "年度归档已完成，但源库对账标记没删掉（{e}）：下次同批重试仍会跳过扣减"
                );
            }
        }
        Err(e) => {
            tracing::warn!("年度归档源库已清理，但目标库批次标记没删掉（{e}）：下次会幂等重试");
        }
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
pub(crate) fn sync_device_dict(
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
pub(crate) fn move_device_rows(
    conn: &Connection,
    dk_from: i64,
    dk_to: i64,
) -> anyhow::Result<usize> {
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
pub(crate) fn migrate_v2_file(path: &Path, year: i32) -> i64 {
    match migrate_v2_file_result(path, year) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("聚合迁移失败（{year} 年）: {e}");
            0
        }
    }
}

/// 与 [`migrate_v2_file`] 同一次迁移，但把失败原因交回调用方。
///
/// 导入旧库的路径不能只看“返回 0 条”就报成功：坏时间戳会让整段聚合失败，
/// 而调用方必须据 Err 回滚新库或清掉导入标记，否则重导会被标记挡住。
pub(crate) fn migrate_v2_file_result(path: &Path, year: i32) -> anyhow::Result<i64> {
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
        const LOCAL_DAY_KEY: &str = KEY_LOG_LOCAL_DAY_KEY;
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

    if let Ok(n) = &result {
        if *n > 0 {
            tracing::info!("旧数据已聚合迁移: {year} 年 {n} 条");
            vacuum_path(path);
        }
    }
    result
}

/// 丢弃运行期不再使用的 `key_log` 暂存表。
///
/// 它只在「导入旧版库」时按需创建（`connection::ensure_staging_table`）；
/// 旧版本无条件建表会让每个年度库白占 3 页（表 + 两个单列索引）。
/// 注意：旧表带的 AUTOINCREMENT 会留下 1 页 `sqlite_sequence` 空壳，**删不掉** ——
/// SQLite 直接拒绝 `DROP TABLE sqlite_sequence`（实测 "table sqlite_sequence
/// may not be dropped"），VACUUM 也不回收，所以这部分体积认了。
pub(crate) fn drop_staging_table(conn: &Connection) -> rusqlite::Result<()> {
    // 原来是一句 `let _ = conn.execute(...)`：这是全函数唯一**不可逆**的那一步，
    // 静默失败等于"删了"与"没删"只有 SQLite 自己知道。
    conn.execute("DROP TABLE IF EXISTS key_log", [])?;
    Ok(())
}

/// `Ctrl+X` -> 物理键名映射。
pub(crate) fn combo_key_mapping(old: &str) -> Option<String> {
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

pub(crate) fn finish_pending_archive_batches(target_year: i32) -> anyhow::Result<()> {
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
                reconcile_archive_source(&source_path, &batch, target_year)?;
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
        if let Err(e) = clear_source_reconciled_marker(&source_path, target_year, &batch) {
            tracing::warn!("归档批次已收尾，但源库对账标记没删掉（{e}）：同批重试仍会跳过扣减");
        }
    }
    Ok(())
}

/// 启动时把每个年度库里残留的归档批次标记载下并收尾。
///
/// 标记跟着**目标库**走，而常规归档只看当年库：崩溃若把源库留在了上一年的文件里，
/// 下一次启动时当年库里已经没有那批往年行，`archive_stale_years` 不会再去碰那个
/// 目标年 —— 那批数据就同时留在两个库里，总计翻倍且再也不会有一次日志提到它。
/// 所以这里不看年份关系，逐个年度库文件问一次。数据目录读不出来时不猜，出声跳过。
pub(crate) fn finish_all_pending_archive_batches() {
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
