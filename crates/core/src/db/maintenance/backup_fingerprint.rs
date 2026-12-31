//! 备份体量/来源指纹与“哪一份是最新”（从 `db/maintenance/backup.rs` 抽出，逻辑未改）。
//!
//! 指纹只用于“异常体检”：与上一份备份比总量与天数，骤降可能是丢数据、暴增可能是重复计数；
//! 来源指纹让“这一年自上次备份后没变过”能被判出来。排序尺子（文件名时间戳优先、
//! mtime 兜底）与轮转共用同一把。
use super::*;

/// 备份体量指纹（只对含统计表的年度库有意义）。
///
/// 用于「异常体检」：与上一份备份对比总量与天数，骤降说明可能丢数据、
/// 暴增说明可能重复计数（例如跨年归档重复执行导致的计数翻倍）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BackupFingerprint {
    /// daily_counts 的总次数
    pub(crate) total: i64,
    /// daily_counts 的天数（行数）
    pub(crate) days: i64,
}

/// 一份备份"能不能拿来比对体量"的三种结局。
///
/// 原先 `backup_fingerprint` 把三件事都折成同一个 `None`：本来就没有可比的那份
/// （首轮备份，或上一份已被轮转掉）、有一份却打不开（被杀软/同步盘握着、页坏了）、
/// 打得开但 `daily_counts` 读不出来。而调用方拿 `None` 就**整轮跳过异常体检**，
/// 同时照打"本轮全部通过校验" ⇒ 体检被静默关掉，真发生骤降那一轮没人看得出它没跑。
/// 方向仍按本文件已有的那条走：读不动不硬判成"可疑"（一次读盘抖动就冻结轮转代价太大），
/// 但要把"这一轮没体检成、为什么"说出来。
#[derive(Debug)]
pub(crate) enum BackupProbe {
    /// 读得出体量，可以拿来比对
    Read(BackupFingerprint),
    /// 没有可比的那一份（首轮备份）
    Absent,
    /// 有一份却读不动：原因
    Unreadable(String),
}

pub(crate) fn probe_backup_fingerprint(path: &Path) -> BackupProbe {
    // 与清扫共用那一把三态尺子：`Absent` 只在**确认没有**这一份时才允许安静跳过。
    // 原先的 `!path.exists()` 把"这一刻问不出"也交成 Absent ⇒ 调用方按"首轮备份"处理，
    // 异常体检整轮没跑而一个字不说（`Unreadable` 那一支本来就会 warn）。
    match crate::data_location::probe_open(path) {
        connection::Presence::No => return BackupProbe::Absent,
        connection::Presence::Unreadable(reason) => {
            return BackupProbe::Unreadable(format!("问不出这份备份在不在: {reason}"))
        }
        connection::Presence::Yes => {}
    }
    let conn = match Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => conn,
        Err(e) => return BackupProbe::Unreadable(format!("打开备份失败: {e}")),
    };
    // 与统计读取面同一把钳零尺子：负计数行不能抵小基线（例如 800+500-400 旧算法
    // 得 900，低于 MIN_SAMPLE ⇒ 下一份真掉到 600 时整轮体检静默），也不能算成
    // 有效统计日。
    let positive = queries::POSITIVE_COUNT;
    let total = match conn.query_row(
        &format!("SELECT COALESCE(SUM({positive}), 0) FROM daily_counts"),
        [],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(v) => v,
        Err(e) => return BackupProbe::Unreadable(format!("读 daily_counts 总量失败: {e}")),
    };
    let days = match conn.query_row(
        "SELECT COUNT(CASE WHEN count > 0 THEN 1 END) FROM daily_counts",
        [],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(v) => v,
        Err(e) => return BackupProbe::Unreadable(format!("读 daily_counts 天数失败: {e}")),
    };
    BackupProbe::Read(BackupFingerprint { total, days })
}

/// 新快照相对上一份是否「异常」。判定保守：**基线**太小（第一份备份、刚装好）时不判定。
pub(crate) fn is_suspicious_change(prev: BackupFingerprint, cur: BackupFingerprint) -> bool {
    /// 样本下限：基线总量低于此值时阈值没有统计意义
    const MIN_SAMPLE: i64 = 1_000;
    // 下限只该看基线：prev 很大、cur 只剩几百正是"几乎全丢"，拿 cur 再卡一遍会让
    // 最严重的那一档完全静默（同一次骤降只要还剩 1,000+ 反而会报）。
    if prev.total < MIN_SAMPLE {
        return false;
    }
    // 指纹来自库里的 SUM/COUNT：手改或损坏的库可以给出接近 i64 上限的值。
    // 旧实现直接做 i64 乘法，debug 下溢出 panic、release 下回绕成错误的小值，
    // 把正常备份误报成骤降/暴涨或反过来漏报。比较前先升到 i128：两个 i64 的
    // 乘积必在 i128 内；`* 4` 用 saturating_mul 兜住接近上限的三因子情形
    // （饱和方向与大小关系一致，不会改变比较结论）。
    let cur_total = i128::from(cur.total);
    let prev_total = i128::from(prev.total);
    let cur_days = i128::from(cur.days);
    let prev_days = i128::from(prev.days);
    let dropped = cur_total * 2 < prev_total; // 掉了一半以上：疑似丢数据
    let days_lost = cur_days + 1 < prev_days; // 天数明显减少（一天最多新增 1 天）
                                              // 暴涨要按**日均**比，不能按总量比：导旧库、恢复一份更大的备份、换机迁库
                                              // 都会让总量一夜翻几倍，而那同时也带进更多天 —— 那是预期行为不是故障。
                                              // （实测：他导入生产库后那份备份就是 181,056/22 天 → 1,162,562/55 天，
                                              //  按总量判会报"疑似重复计数"，而按日均只涨了 2.6 倍。）
                                              // 真正的重复计数（跨年归档重放把 `count = count + excluded.count` 跑两遍）
                                              // 天数一动不动、只有总量翻倍，日均才会异常抬高。
                                              // 天数 ≥1 由上面的样本下限兜住（一天都没有时总量必为 0）。
    let per_day_rose = cur_total * prev_days > (prev_total * cur_days).saturating_mul(4);
    dropped || per_day_rose || days_lost
}

/// 把异常体检结果写成 `backup/SUSPECT-<时间戳>.txt`：日志之外留一份可追溯的记录，
/// 设置页也会读它做提示。生命周期见 [`clear_suspect_notes`] 与 [`rotate_suspect_notes`]。
pub(crate) fn write_suspect_note(timestamp: &str, detail: &str) -> std::path::PathBuf {
    let path = paths::backup_dir().join(format!("SUSPECT-{timestamp}.txt"));
    let body = format!(
        "检测到备份数据异常，已冻结轮转（本次未删除任何旧备份）\n\
         时间: {timestamp}\n{detail}\n\
         建议：先别继续备份，确认统计是否异常（可与更早的备份对比）。\n\
         备份是单文件快照，可直接把更早的那份改名回 data/ 下的同名库来恢复。\n"
    );
    if let Err(e) = std::fs::write(&path, body) {
        tracing::error!("异常说明文件写入失败 {}: {e}", path.display());
    }
    path
}

/// 文件的修改时间（取不到返回 None）。
pub(crate) fn file_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// 备份「谁新谁旧」的键：**文件名里的定宽时间戳优先**，mtime 只在文件名解不出时兜底。
///
/// 不能拿 mtime 当主键：同步盘、复制、恢复都会改写它，时钟校正也会让后写的备份 mtime
/// 更早。mtime 一乱，旧备份会被当成最新那份占满 recent 名额，真正最新的恢复点反而被
/// 轮转删掉；`newest_backup_of_group` 也会拿旧文件做体检基线。文件名里的时间戳是生成
/// 那一刻写下的，不受这些影响。同一时间戳再按 mtime、文件名排，保证全序。
pub(crate) fn backup_order_key(
    path: &Path,
) -> (Option<String>, Option<std::time::SystemTime>, String) {
    (
        backup_stamp(path),
        file_mtime(path),
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
    )
}

/// 把同一组的备份排成**新 → 旧**（[`retain_newest_per_bucket`] 要求的输入序）。
pub(crate) fn sort_backups_newest_first(files: &mut [std::path::PathBuf]) {
    // sort_by_cached_key：键里带 stat 系统调用，sort_by_key 会按比较次数重复 stat
    files.sort_by_cached_key(|p| backup_order_key(p));
    files.reverse();
}

pub(crate) const SOURCE_SIZE_KEY: &str = "src_size";
pub(crate) const SOURCE_MTIME_KEY: &str = "src_mtime";

/// 源库指纹：大小 + 纳秒级 mtime。
///
/// 不能用「源库 mtime > 备份文件 mtime」判断是否需要备份 —— 备份过程本身会触碰
/// 源库（在线备份读取、兜底路径的 checkpoint 都会更新主库时间戳），源库 mtime
/// 永远晚于备份文件，判定恒为"需要备份"，优化直接失效。所以把"这份备份对应源库
/// 的什么状态"记进备份自己的 `meta` 表，下一轮据此比对。
pub(crate) fn source_fingerprint(path: &Path) -> Option<(i64, i128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((meta.len() as i64, mtime.as_nanos() as i128))
}

/// 读取备份自己记录的源库指纹（旧备份没有这两个键 → None）。
pub(crate) fn backup_source_fingerprint(backup: &Path) -> Option<(i64, i128)> {
    let conn = Connection::open_with_flags(
        backup,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let get = |key: &str| -> Option<String> {
        conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .ok()
    };
    let size: i64 = get(SOURCE_SIZE_KEY)?.parse().ok()?;
    let mtime: i128 = get(SOURCE_MTIME_KEY)?.parse().ok()?;
    Some((size, mtime))
}

/// 把源库指纹写进备份（必须在 [`finalize_backup`] **之前**调用）。
///
/// finalize 负责把备份收尾成"单个自包含文件"（切回 rollback journal 并清掉
/// -wal/-shm）；用 open_rw 写 meta 会重新产生 sidecar，放它后面等于白收尾。
/// 失败只记日志：备份本身已有效，只是下次会多备份一次，不能让整份备份作废。
pub(crate) fn write_source_fingerprint(backup: &Path, fp: Option<(i64, i128)>) {
    let Some((size, mtime)) = fp else {
        return;
    };
    let result = (|| -> anyhow::Result<()> {
        let conn = connection::open_rw(backup)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;",
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![SOURCE_SIZE_KEY, size.to_string()],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![SOURCE_MTIME_KEY, mtime.to_string()],
        )?;
        Ok(())
    })();
    if let Err(e) = result {
        tracing::warn!("备份指纹写入失败 {}: {e}", backup.display());
    }
}

pub(crate) fn source_wal_may_have_data(src: &Path) -> bool {
    let wal = sidecar_paths(src)[0].clone();
    match std::fs::metadata(&wal) {
        Ok(meta) => meta.len() > 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            tracing::warn!(
                "读不到源库 WAL 的状态（{}）：{e} —— 本轮保守备份，不跳过可能只在 WAL 里的改动",
                wal.display()
            );
            true
        }
    }
}

/// 该年度库是否还需要备份：与**本组最新备份记录的源库指纹**比对。
///
/// 指纹一致 → 这份备份就是当前源库状态的快照，跳过；任何读取失败/指纹缺失
/// （本组还没备份、或备份由更早版本产出）→ 保守备份。
pub(crate) fn year_db_needs_backup(year: i32, current: Option<(i64, i128)>) -> bool {
    let Some(current) = current else {
        // 源库状态读不到（刚被删/权限异常）：保守备份
        return true;
    };
    if source_wal_may_have_data(&paths::year_db_path(year)) {
        return true;
    }
    let newest = match newest_backup_of_group(&year.to_string()) {
        Ok(path) => path,
        // 问不出这一组有没有备份 ⇒ 保守再备份一次：多备份一份只是开销，跳过一年是损失。
        // （目录读不动时那一年的备份本身也会失败并出声，这里不重复喊）
        Err(_) => return true,
    };
    let Some(newest) = newest else {
        return true;
    };
    match backup_source_fingerprint(&newest) {
        Some(recorded) if recorded == current => {
            // 指纹只证明「这份文件的 meta 页记录过同一个源库状态」，不证明它还能用。
            // 上一轮确认损坏却删不掉/改不了名的那份会以 `.db` 原名留在目录里，
            // 只看指纹就会把这一年永久跳过，而本轮报告仍是一片成功。
            match verify_backup(&newest) {
                BackupVerify::Healthy => false,
                other => {
                    tracing::warn!(
                        "历史年度库 {} 的最新备份 {} 不能作为已备份凭证（{other:?}），本轮重新备份",
                        year,
                        newest.display()
                    );
                    true
                }
            }
        }
        _ => true,
    }
}

/// 某分组（年份 / 插件名）中最新的一份备份。
///
/// `Ok(None)` 与 `Err` 是两件事实，原先都折成同一个 `None`：这一组确实还没有备份
/// （首轮备份，该安静）／**备份目录这一问没答上来**（`backup` 那个位置被同步盘换成同名
/// 文件、移动盘刚休眠、目录被杀软握着）。后者被读成前者 ⇒ 异常体检整轮没有比对对象，
/// 而"已备份 N 个数据库"照打，骤降那道闸静默失效一轮又一轮。
pub(crate) fn newest_backup_of_group(group: &str) -> Result<Option<std::path::PathBuf>, String> {
    let dir = paths::backup_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => return Err(format!("备份目录读不出来（{}）: {e}", dir.display())),
    };
    // 枚举中途出错时这份名单不完整，`Ok(None)` 会被读成"这一组还没有备份"：
    // 与 `Err` 分开正是本函数存在的理由，条目错误也必须走 `Err` 那一支。
    let (paths, unreadable, first_err) = collect_dir_entries(entries.map(|e| e.map(|e| e.path())));
    if unreadable > 0 {
        return Err(format!(
            "备份目录 {} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        ));
    }
    let mut files: Vec<std::path::PathBuf> = paths
        .into_iter()
        .filter(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    // 不能只用 `starts_with("focusflow_{group}_")`：附属库 `focusflow_2026_notes`
                    // 的备份名同样以 `focusflow_2026_` 开头，会被当成年度库组 2026 的最新一份，
                    // 异常体检拿走错库的指纹、年度备份也拿它判断「已备份」。分组必须与轮转
                    // 同一把尺子：去掉首尾后的整段库名严格等于 group，尾部两段是时间戳。
                    n.strip_prefix("focusflow_")
                        .and_then(|s| s.strip_suffix(".db"))
                        .and_then(backup_retention::backup_group)
                        .as_deref()
                        == Some(group)
                })
                .unwrap_or(false)
        })
        .collect();
    // 与轮转共用一把尺子：文件名时间戳优先、mtime 兜底
    sort_backups_newest_first(&mut files);
    Ok(files.first().cloned())
}
