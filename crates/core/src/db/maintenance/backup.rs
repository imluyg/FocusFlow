//! 备份 / 轮转 / 指纹与 sidecar 清理（O1.2 从 maintenance/mod.rs 纯搬家拆出；校验/隔离另见 backup_verify.rs）。
use super::*;

/// 用 SQLite 在线备份 API 生成一致快照（源库只读打开，避免备份触发 WAL 副作用）。
pub(crate) fn backup_db_file(src: &Path, dst: &Path) -> bool {
    let result = (|| -> anyhow::Result<()> {
        let src_conn = Connection::open_with_flags(
            src,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src_conn.backup(
            rusqlite::MAIN_DB,
            dst,
            None::<fn(rusqlite::backup::Progress)>,
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(
                "SQLite 在线备份失败 {} -> {}: {e}",
                src.display(),
                dst.display()
            );
            false
        }
    }
}

/// `PRAGMA wal_checkpoint(TRUNCATE)` 是否**真的**把 WAL 全部并回了主库。
///
/// 不能看 `pragma_update(..).is_ok()`：它走 `execute_batch`，而 SQLite 把「被读写者
/// 挡住、没检查点完」当成结果行的第一列 `busy=1` 返回，语句本身仍是成功
/// （bundled `sqlite3.c` 的 `OP_Checkpoint`：`SQLITE_BUSY` 被折成 `SQLITE_OK`）。
/// 兜底复制路径若在 busy 时误判成功，就会把「只复制了旧主文件」的备份盖上源库指纹，
/// 历史年度从此被 `year_db_needs_backup` 一路跳过，缺的那截再也不会补。
pub(crate) fn wal_checkpoint_truncate(conn: &Connection) -> bool {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|busy| busy == 0)
    .unwrap_or(false)
}

/// 备份文件的 sidecar 路径（WAL 模式会生成 `-wal` / `-shm`）。
pub(crate) fn sidecar_paths(db: &Path) -> [std::path::PathBuf; 2] {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let mut shm = db.as_os_str().to_owned();
    shm.push("-shm");
    [std::path::PathBuf::from(wal), std::path::PathBuf::from(shm)]
}

/// 备份文件的日志模式是否**真的**切成了 rollback journal。
///
/// 不能看 `pragma_update(..).is_ok()`：`PRAGMA journal_mode=DELETE` 是"回一行结果模式"的语句，
/// 切不动时它回的是**当前那一种**（例如还停在 `wal`），而语句本身照样成功 ——
/// 与本文件上面那条 `wal_checkpoint_truncate` 记的是同一课（rusqlite 走 `execute_batch`
/// 时连 BUSY 都会折成结果行）。这一格误判的代价不是"多留一个 sidecar"，而是
/// **删掉一个非空 WAL**：那份备份就此丢掉只写在 WAL 里的那几笔，
/// 而紧接着盖上的源库指纹会让它以后都被 `year_db_needs_backup` 跳过。
/// 所以判据取"这条 PRAGMA 交回来的那个词"，不取"它没报错"。
pub(crate) fn journal_mode_switched_to_delete(conn: &Connection) -> bool {
    conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))
        .map(|mode| mode.eq_ignore_ascii_case("delete"))
        .unwrap_or(false)
}

/// 收尾备份文件，让它成为**单个自包含文件**。
///
/// 在线备份 API 会把源库的「WAL 模式」头一起复制过去，于是备份本身也是 WAL 库：
/// - 每次备份/校验都会在旁边留下 `-wal`（0 字节）与 `-shm`（32KB），轮转又只认
///   `.db`，这些 sidecar 永久堆积（实测 2 小时就攒了 66 个、1MB）
/// - 只读打开（校验逻辑、只读介质、网盘同步目录）需要目录写权限才建得出 `-shm`，
///   拿不到时会被误判为「坏备份」删掉
///
/// 所以备份完成后切回 rollback journal 并清掉 sidecar。
/// 备份收尾时这份 WAL 能不能删。
///
/// 只有三种情况算"可以删"：journal mode 已确认切回 rollback（WAL 已并回主库）、
/// WAL 不存在、WAL 确实是 0 字节。**metadata 读不出来不等于空**：把它当空删掉，
/// 只写在 WAL 里的那几笔就从这份备份里永久消失，而源库指纹已经写好，之后的备份
/// 都会跳过这个库。宁可留一个 sidecar，也不能赌它里面没有数据。
pub(crate) fn wal_can_be_dropped(switched: bool, wal: &Path) -> bool {
    if switched {
        return true;
    }
    match std::fs::metadata(wal) {
        Ok(m) => m.len() == 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::warn!(
                "读不到备份 WAL 的大小（{}）: {e} —— 当作非空保留，避免删掉还没并回主库的数据",
                wal.display()
            );
            false
        }
    }
}

pub(crate) fn finalize_backup(dst: &Path) {
    let switched = Connection::open(dst)
        .map(|conn| journal_mode_switched_to_delete(&conn))
        .unwrap_or(false);
    let [wal, shm] = sidecar_paths(dst);
    // 非空 WAL 里可能有还没并回主库的数据：只有确认切换成功、或 WAL 缺失/0 字节时才删
    if wal_can_be_dropped(switched, &wal) {
        let _ = std::fs::remove_file(&wal);
        let _ = std::fs::remove_file(&shm);
    }
}

/// 删除备份文件（连带它的 sidecar）。`Err` 说的是**主文件**删不掉的原因。
///
/// "删不掉"在本仓是常态而不是意外：别的进程握着句柄时 Windows 给 os error 32
/// （本文件就有一条用例钉着这个平台事实）。原先这里是三处 `let _ =`，于是
/// - 坏备份/半成品留在原地，下一轮 `newest_backup_of_group` 把它当成"最新那一份"
///   （异常体检的基线与指纹跳过判断都照着它走），
/// - 它还占着一个轮转名额，把真正好的旧那份挤出去，
/// - `backup/` 一直涨，而日志说的是"删除 N 份旧备份"。
///
/// sidecar 删不掉不算失败：`sweep_stale_sidecars` 每轮启动都会再清一遍。
pub(crate) fn remove_backup(db: &Path) -> Result<(), String> {
    match std::fs::remove_file(db) {
        Ok(()) => {
            for p in sidecar_paths(db) {
                if let Err(e) = std::fs::remove_file(&p) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::debug!(
                            "备份的 sidecar 没删掉（下一轮启动的清扫还会再试）: {} {e}",
                            p.display()
                        );
                    }
                }
            }
            Ok(())
        }
        // 主文件本来就不在 = 目标状态已经达成；sidecar 留给专门的孤儿清扫。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        // 主文件还在时绝不能先删 WAL：那里可能仍有唯一一份未 checkpoint 的数据。
        Err(e) => Err(format!("{}: {e}", db.display())),
    }
}

/// 清理备份目录里遗留的 sidecar（`-wal`/`-shm`）垃圾。
///
/// 旧版备份会把源库的 WAL 头复制进备份文件、并在旁边留下 sidecar，而轮转只认
/// `.db` —— 被轮转掉的备份留下孤儿 sidecar，保留下来的备份也一直挂着两个垃圾文件。
/// 这里的判据是安全的：**主库已确认不存在**（孤儿），或**对应 `-wal` 为空/缺失**
/// （内容已全部并回主库）。非空 WAL 绝不删（里面可能有未合并的数据）；主库那一格
/// **问不出**时整条跳过 —— 既不按孤儿处理也不按"还在"处理（尺子在 `data_location::probe_open`）。
pub fn sweep_stale_sidecars() -> usize {
    let dir = paths::backup_dir();
    // 目录**本身**列不出来时也得分"问得出是空的"与"问不出"：每一格的判据早就三态了
    // （主库问不出就跳过并 warn），剩下这一格还是 `else { return 0 }`，于是"根本没开始扫"
    // 与"扫过了、没有残留"交回同一个 0，而唯一的读者只在 >0 时出声 ⇒ 孤儿 sidecar 一年年
    // 堆在 backup/ 里，屏上与日志一个字都没有。首次备份之前目录还不存在，那是正常态。
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    "备份清扫没开始：读不出备份目录（{}）：{e} —— 这一轮一个残留都不删，下次再试",
                    dir.display()
                );
            }
            return 0;
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "备份清扫",
        &dir,
        unreadable,
        first_err,
        "这些条目没被检查，遗留的 -wal/-shm 这一轮不删",
    );
    let mut removed = 0;
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("focusflow_") {
            continue;
        }
        let Some(base) = name
            .strip_suffix("-wal")
            .or_else(|| name.strip_suffix("-shm"))
        else {
            continue;
        };
        let db_path = dir.join(base);
        let wal = dir.join(format!("{base}-wal"));
        // 主库**确认已不在**才算孤儿；这一次问不出就整条跳过，绝不折成"没有"
        let orphan = match crate::data_location::probe_open(&db_path) {
            connection::Presence::No => true,
            connection::Presence::Yes => false,
            connection::Presence::Unreadable(reason) => {
                tracing::warn!(
                    "备份清扫跳过 {name}：问不出主库在不在（{reason}）—— 它的 sidecar 这一轮一个都不删，下次再试"
                );
                continue;
            }
        };
        // 主库还在时，只有空/缺失的 WAL 才能动；非空或读不到大小都必须留着
        // （后者与 finalize_backup 共用同一把尺子，别在这里另抄一份）。
        let can_drop = orphan || wal_can_be_dropped(false, &wal);
        if can_drop && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 导入/换目录留下的整库副本（`<库名>.import-backup-*` / `.pre-switch-*`）原先只增不减：
/// 它们不以 `.db` 结尾，既不进轮转也不进任何清扫。这里按「库名 + 标记」分组保留最近
/// `keep` 份，其余连 `-wal/-shm` 一起删。
///
/// 返回 `(删除份数, 保留份数, 保留字节数)`；数据目录读不出来时交 `None` ——
/// 这一轮不删任何东西，也不把"没看过"念成"没有"。
pub fn prune_side_archives(keep: usize) -> Option<(usize, usize, u64)> {
    let keep = keep.max(1);
    let dir = paths::data_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some((0, 0, 0)),
        Err(e) => {
            tracing::warn!(
                "留档副本清理没开始：读不出数据目录（{}）：{e} —— 这一轮一个都不删，下次再试",
                dir.display()
            );
            return None;
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "留档副本清理",
        &dir,
        unreadable,
        first_err,
        "这些条目这一轮不检查，下次再试",
    );
    let mut groups: std::collections::BTreeMap<
        (String, String),
        Vec<(String, std::path::PathBuf)>,
    > = std::collections::BTreeMap::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some((base, marker, stamp)) = split_side_archive(&name) else {
            continue;
        };
        groups
            .entry((base.to_string(), marker.to_string()))
            .or_default()
            .push((stamp.to_string(), entry.path()));
    }
    let mut removed = 0usize;
    let mut kept = 0usize;
    let mut bytes = 0u64;
    for (_, mut items) in groups {
        // 时间戳格式是 `%Y%m%d_%H%M%S%3f`：字典序就是时间序，新的在前。
        items.sort_by(|a, b| b.0.cmp(&a.0));
        for (index, (_, path)) in items.into_iter().enumerate() {
            if index < keep {
                kept += 1;
                bytes =
                    bytes.saturating_add(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0));
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    removed += 1;
                    for suffix in ["-wal", "-shm"] {
                        let _ =
                            std::fs::remove_file(crate::data_location::with_suffix(&path, suffix));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("旧留档副本删不掉（{}）：{e}", path.display()),
            }
        }
    }
    if removed > 0 || kept > 0 {
        tracing::info!(
            "数据目录留档副本：清理 {removed} 份，保留最近 {keep} 份（共 {kept} 份 / {:.1} MB）",
            bytes as f64 / (1024.0 * 1024.0)
        );
    }
    Some((removed, kept, bytes))
}

/// `<库名>.<标记><时间戳>`；只认 `.db` 前缀与纯数字/下划线时间戳，别误删用户文件。
pub(crate) fn split_side_archive(name: &str) -> Option<(&str, &str, &str)> {
    for marker in [".import-backup-", ".pre-switch-"] {
        if let Some(at) = name.rfind(marker) {
            let base = &name[..at];
            let stamp = &name[at + marker.len()..];
            if base.ends_with(".db")
                && !stamp.is_empty()
                && stamp.bytes().all(|b| b.is_ascii_digit() || b == b'_')
            {
                return Some((base, marker, stamp));
            }
        }
    }
    None
}

/// 把**每个年度库**的设备归组键迁到硬件身份段（B14-2）。
///
/// `ensure_schema` 只在库被打开写入时跑：当前年度库启动必开，历史年度库通常
/// 只被只读查询 —— 不主动跑一遍，跨年视图里同一台设备就是「2025 完整路径键 +
/// 2026 身份键」两行。逐库 open_rw + ensure_schema（幂等，已迁过的库只剩一次
/// EXISTS 的成本）。单个库失败（被占用等）记日志跳过：查询侧的跨年合并按身份
/// 段认（`merge_device_rows`），显示不受影响，下次启动再试。
pub fn migrate_all_year_device_keys() {
    let dir = crate::paths::data_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => {
            // 同 `migrate_v2`：读不出来不是"没有库"，这一轮一台设备都不迁；
            // 不说的话下次启动前跨年视图里同一设备仍会分成两行。
            tracing::warn!(
                "设备归组键迁移跳过：数据目录读不出来（{}）: {e} —— 本轮没有迁移任何年度库，下次启动再试",
                dir.display()
            );
            return;
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "设备归组键迁移",
        &dir,
        unreadable,
        first_err,
        "这些文件这一轮不迁，跨年视图里可能仍是两行，下次启动再试",
    );
    for entry in entries {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // 年度库的判定只认 `paths::is_year_db_file` 这一把尺子（四位数字、1000..=9999）：
        // 旧的手写 strip/parse 会把 `focusflow_5.db`、`focusflow_+2026.db`、
        // `focusflow_0000.db` 这类无关 SQLite 文件当成年度库，open_rw + ensure_schema
        // 会给它们建出一整套统计 schema。
        let Some(year) = crate::paths::is_year_db_file(&path) else {
            continue;
        };
        let conn = match crate::db::connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("设备归组键迁移跳过 {name}（打不开，可能被占用）: {e}");
                continue;
            }
        };
        if let Err(e) = crate::db::connection::ensure_schema(&conn, year) {
            tracing::error!("设备归组键迁移失败 {name}: {e}");
        }
    }
}

/// 启动运行中定时在线备份线程。
///
/// 每 60 秒醒来重新读一次配置（`[database] online_backup_interval_hours`，0 = 关闭），
/// 所以设置页里改开关/间隔**不必重启**：关闭期间不计时，重新打开后从零开始重新计时。
/// 备份走 SQLite 在线备份 API，不阻塞读写（与写线程的短事务天然错开）。
///
/// spawn 失败不让启动失败（少的是自动备份，主功能不瘫），但结论要返回给
/// 启动自检 —— 原来吞进 `.ok()` 里，备份悄悄没了都没人知道。
pub fn start_periodic_backup() -> crate::startup::CheckResult {
    let step = "定时备份线程";
    match std::thread::Builder::new()
        .name("periodic-backup".into())
        .spawn(move || {
            tracing::info!(
                "定时在线备份线程已启动（间隔读 [database] online_backup_interval_hours，0 = 关闭）"
            );
            let tick = std::time::Duration::from_secs(60);
            let mut last = std::time::Instant::now();
            loop {
                std::thread::sleep(tick);
                let config = crate::config::instance();
                // 上限一年，避免异常配置（如 i64::MAX）在秒换算时溢出
                let hours = config
                    .get_int("database", "online_backup_interval_hours", 24)
                    .clamp(0, 24 * 365) as u64;
                if hours == 0 {
                    // 关闭期间不计时：重新打开后从零开始，不会立刻补一次备份
                    last = std::time::Instant::now();
                    continue;
                }
                if last.elapsed() >= std::time::Duration::from_secs(hours * 3600) {
                    let max_backups = config.get_int("database", "max_backups", 5);
                    let out = backup_database(max_backups);
                    match &out {
                        BackupOutcome::Failed { reason } => {
                            tracing::error!("定时备份失败: {reason}")
                        }
                        BackupOutcome::NothingToDo => {
                            tracing::debug!("定时备份：无可备份的年度库")
                        }
                        BackupOutcome::Done { .. } => {}
                    }
                    // 定时这一路没有人看屏，日志就是唯一的读者：拷贝少一批也得说一句
                    if out.missed_batch() {
                        tracing::warn!("定时备份：{}", batch_missed_note());
                    }
                    last = std::time::Instant::now();
                }
            }
        }) {
        Ok(_handle) => crate::startup::CheckResult::ok(
            step,
            "已启动（间隔读 [database] online_backup_interval_hours）",
        ),
        Err(e) => {
            tracing::error!("启动定时备份线程失败: {e}");
            crate::startup::CheckResult::fail(step, format!("{e}"))
        }
    }
}

/// 破坏性操作（清空/清理/删除按键）前的兜底快照。
/// 备份失败不阻断操作本身（用户在 UI 主动发起），但**结局要带回调用方**：
/// 以前这一句只进日志，于是 `--reset` 在"5 个库里只兜住 1 个"的那一轮里照样
/// 只说"所有统计记录已清空"并退 0 —— 用户看不到自己刚刚没有退路。
/// 返回 `Some(...)` = 这一句必须递给界面/终端；日志这边照喊，两遍都不嫌多。
pub(crate) fn snapshot_before_destructive(op: &str) -> Option<String> {
    let max_backups = crate::config::instance()
        .get_int("database", "max_backups", 5)
        .max(1);
    snapshot_before_destructive_inner(op, max_backups, None)
}

/// 与 [`snapshot_before_destructive`] 同一条路，但轮转时**不删** `protect_stamp` 那一组备份。
///
/// 恢复流程先拍恢复前快照、再逐份换库；若这份快照的轮转把用户正要恢复的那组旧备份挤掉，
/// 而随后某个库替换失败（目录占位、杀软/别的句柄挡住），失败路径又会清掉暂存副本——
/// 用户就再也拿不回同一份恢复点了。恢复期间必须把它钉住。
pub(crate) fn snapshot_before_destructive_protecting(
    op: &str,
    protect_stamp: &str,
) -> Option<String> {
    let max_backups = crate::config::instance()
        .get_int("database", "max_backups", 5)
        .max(1);
    snapshot_before_destructive_inner(op, max_backups, Some(protect_stamp))
}

fn snapshot_before_destructive_inner(
    op: &str,
    max_backups: i64,
    protect_stamp: Option<&str>,
) -> Option<String> {
    let outcome = backup_database_inner(max_backups, protect_stamp);
    let note = snapshot_note(op, &outcome);
    match &outcome {
        BackupOutcome::Done { count, failed, .. } => {
            if failed.is_empty() {
                tracing::info!("{op}: 已完成执行前快照（{count} 份）");
            } else {
                tracing::error!("{}", note.as_deref().unwrap_or("执行前快照不完整"));
            }
        }
        // 没东西可备份不是失败：刚装好/刚重置过的目录里本来就没有库。
        // 以前这一条走 `is_none()` → 打一条 error 说"快照失败"，是假警报。
        BackupOutcome::NothingToDo => {
            tracing::info!("{op}: 目录里没有需要快照的数据库，本次不备份");
        }
        BackupOutcome::Failed { reason } => {
            tracing::error!("{op}: 执行前快照失败，没有任何数据库被备份 —— {reason}");
        }
    }
    note
}

/// 快照结局 → 要不要给破坏性命令带一句"没有退路"。**纯函数**：真正的"部分失败"
/// 要在测试里造出一轮"列得出来、却备份不动"的库，那套夹具不是一行的事；
/// 而这句话会不会说出口全部经过这里，把它钉住就挡住了那个误读本身。
pub(crate) fn snapshot_note(op: &str, outcome: &BackupOutcome) -> Option<String> {
    match outcome {
        BackupOutcome::Done {
            count,
            failed,
            listing_gaps,
            ..
        } => {
            let mut holes: Vec<String> = Vec::new();
            if !failed.is_empty() {
                holes.push(format!("这些库没备份出去: {failed:?}"));
            }
            if !listing_gaps.is_empty() {
                holes.push(format!("有目录条目列不出来: {listing_gaps:?}"));
            }
            let mut note = if holes.is_empty() {
                None
            } else {
                Some(format!(
                    "{op}: 执行前快照只兜住了 {count} 份，{} —— 接下来那些没兜住的删除没有退路",
                    holes.join("；")
                ))
            };
            // 全兜住了也可能仍是"少了最近几秒的那一份"：拷贝前那批增量没等到（见 `batch`）。
            // 破坏性操作拿它当退路，这一档必须一起说出来。
            if outcome.missed_batch() {
                let short = batch_missed_note();
                note = Some(match note {
                    Some(s) => format!("{s}；而且{short}"),
                    None => format!("{op}: 执行前快照兜住了 {count} 份，{short}"),
                });
            }
            note
        }
        BackupOutcome::NothingToDo => None,
        BackupOutcome::Failed { reason } => Some(format!(
            "{op}: 执行前快照失败，没有任何数据库被备份 —— {reason}；接下来的删除没有退路"
        )),
    }
}

/// 主动缩减当前年度库（清理过期数据、把往年数据归档出去）留下的标记。
///
/// 异常体检拿"上一份备份"当基线：如果上一份产生于缩减之前，下一次备份必然看到总量
/// 骤降 —— 而那是用户刚删的（或本程序刚归档走的），不是丢数据。标记里写的是缩减
/// 完成的时刻（与备份文件名同一个毫秒时间戳格式），文件名里的时刻早于它的备份不再
/// 当基线。
///
/// 标记**不删**：等第一份缩减之后的备份成为最新，对比自然回到正常；中途删掉的话，
/// 下一次又会把那张旧快照拣回来当基线。
pub(crate) fn expected_shrink_marker() -> std::path::PathBuf {
    paths::backup_dir().join(".expected-year-shrink")
}

pub(crate) fn mark_expected_year_shrink() {
    let path = expected_shrink_marker();
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!("缩减标记的目录建不出来，下一次备份可能把主动清理误报成数据骤降: {e}");
            return;
        }
    }
    let stamp = Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
    if let Err(e) = std::fs::write(&path, stamp) {
        tracing::warn!("缩减标记写入失败，下一次备份可能把主动清理误报成数据骤降: {e}");
    }
}

/// 备份文件名里的时间戳（`focusflow_{组}_{YYYYMMDD}_{HHMMSS[mmm]}.db`）。
///
/// 不用文件 mtime：清理与下一次备份可能落在同一个 mtime 粒度里（FAT/同步盘是 2 秒），
/// 那样"清理后新生成的备份"会被误判成清理前。文件名是备份启动那一刻写死的定宽串，
/// 字典序即时间序。
pub(crate) fn backup_stamp(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let stem = name.strip_suffix(".db")?;
    let mut parts = stem.rsplit('_');
    let time = parts.next()?;
    let date = parts.next()?;
    let is_num = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if is_num(date, 8) && time.len() >= 6 && time.bytes().all(|b| b.is_ascii_digit()) {
        Some(format!("{date}_{time}"))
    } else {
        None
    }
}

/// 这份基线备份是否产生于最近一次主动缩减之前。
pub(crate) fn baseline_predates_expected_shrink(backup: &Path) -> bool {
    let Ok(marker) = std::fs::read_to_string(expected_shrink_marker()) else {
        return false;
    };
    let marker = marker.trim();
    let Some(stamp) = backup_stamp(backup) else {
        // 名字解不出时间：宁可照常体检，也不要把真异常吞掉
        return false;
    };
    stamp.as_str() <= marker
}

/// 备份串行化锁。
///
/// 备份有多个并发触发点（运行中定时备份线程、退出前备份、UI 手动备份、
/// 破坏性操作前的快照），而备份目标名原先只精确到秒：两个并发备份会写同一个
/// 文件，且校验对"打不开"那份会改名留档、对"确认损坏"那份会删除 —— Windows 下读取另一个
/// 线程正在写的文件必然失败，于是刚写好的备份被自己人搬走或删掉、轮转也可能误删。
/// 整个「备份 -> 校验 -> 轮转」过程持锁执行，保证同一时刻只有一次备份在跑。
pub(crate) static BACKUP_LOCK: Mutex<()> = Mutex::new(());

/// 一轮备份的结果。**三态必须分开**：
/// - `--backup` 挂在计划任务上，"无事可做"也退 1 会让人以为天天在失败；
/// - `snapshot_before_destructive` 以前拿 `None` 当"快照失败"，于是在刚重置过的
///   空目录上打出一条假警报（什么数据都没有，本来就没东西可备份）。
#[derive(Debug)]
pub enum BackupOutcome {
    /// 至少写出一份通过校验的备份 —— **但"至少一份"不等于"全都备份到了"**。
    ///
    /// `failed` 是这一轮里没能产出通过校验的备份的那些库（原先这个信息只进了
    /// `tracing::error!`，返回值里没带出来）。少了它，"5 个年度库里 1 个备份成功、
    /// 4 个失败"与"5 个全部成功"在调用方眼里是同一个结局，于是：
    /// - 破坏性操作前的兜底快照会打出「已完成执行前快照（1 份）」，而那 1 份是附属库，
    ///   **马上要被删掉的统计库一份覆盖都没有**，日志说的正好相反；
    /// - `--backup` 与设置页的「立即备份」报"备份完成"并退 0；
    /// - `clear_suspect_notes()` 会在那一轮把上一轮记下的异常说明删掉
    ///   （原先那行注释写的就是"本轮全部通过校验"）。
    ///
    /// 轮转参数（`freeze`）这次刻意没动 —— 把"部分失败"也改成冻结是一条保留策略
    /// （会让 backup/ 在长期备份失败时一直涨），该由维护者定。
    Done {
        first: std::path::PathBuf,
        count: usize,
        /// 这一轮**没**产出通过校验的备份的库（年度库/附属库名）。空 = 全都备份到了。
        failed: Vec<String>,
        /// 目录里列不出来的条目（数据目录 / 插件状态目录）。它们连名字都没有，进不了
        /// `failed`，但同样意味着这一轮可能少备份了文件 —— 回执与 `is_complete()`
        /// 都必须看它，否则"备份完成"又在替一次没看全的扫描说话。
        listing_gaps: Vec<String>,
        /// 开始拷贝之前，内存里那一批增量落没落成（见 `writer::BatchFlush`）。
        ///
        /// 少了这一栏，`Missed` 那一档在调用方眼里与 `Landed` 完全一样：屏上念「备份完成：5 份」，
        /// 而那份文件里其实缺最近几秒的按键（写线程正卡在 busy_timeout 里时 `flush(true)`
        /// 只等 3 秒就撒手，备份照样读得出库）。
        batch: crate::db::writer::BatchFlush,
    },
    /// 没有该备份的东西：一套年度库都没有、附属库都不在，或历史库都与上次指纹一致
    NothingToDo,
    /// 该备份的都失败了（或年度库根本没能列出来）
    Failed { reason: String },
}

/// 「这一份拷贝不含最近几秒」那句提醒的**唯一出处**：设置页那颗「执行」、CLI 的
/// `--backup`、破坏性操作前的兜底快照三处说同一件事，措辞不许各写一份
/// （本仓同一句话两处不同口径的账已经吃过几次）。
pub fn batch_missed_note() -> &'static str {
    "这份拷贝不含最近几秒还没落库的按键（写线程 3 秒内没回音，那一批还在内存里，下一次落库才进库）"
}

impl BackupOutcome {
    /// 这一轮交回的备份**少了最近一批还没落库的增量**。
    ///
    /// 走这个访问器而不是在各处 `match` 里比 `BatchFlush::Missed`：三处读者（屏上、终端、
    /// 执行前快照）都只问"要不要带那半句"，写成三份就能被漏掉一份而不被发现。
    pub fn missed_batch(&self) -> bool {
        matches!(
            self,
            BackupOutcome::Done {
                batch: crate::db::writer::BatchFlush::Missed,
                ..
            }
        )
    }
}

impl BackupOutcome {
    /// 这一轮是不是"该备份的都备份到了"（也就是：破坏性操作有没有兜住）。
    ///
    /// 收成函数是为了让上面那条判据有一个能断言的落点 —— 真正的"部分失败"要在测试里
    /// 造出一轮"列得出来、却备份不动"的库（`try_available_years` 会把读不出聚合行的
    /// 库整个排除掉，所以它压根不进 `failed`），那套夹具不是一行的事；
    /// 而"结局被读成什么"这一步全部走这个函数，把它钉住就够挡住那个误读。
    pub fn is_complete(&self) -> bool {
        match self {
            BackupOutcome::Done {
                failed,
                listing_gaps,
                ..
            } => failed.is_empty() && listing_gaps.is_empty(),
            // `NothingToDo` 也算"兜住了"：目录里本来就没有库，破坏性操作没有要保护的东西
            BackupOutcome::NothingToDo => true,
            BackupOutcome::Failed { .. } => false,
        }
    }

    /// 只关心"第一份备份路径"的调用方（含测试）用的取法。
    pub fn first_path(self) -> Option<std::path::PathBuf> {
        match self {
            BackupOutcome::Done { first, .. } => Some(first),
            _ => None,
        }
    }
}

/// 兜底整文件复制是否覆盖了源库的全部已提交数据：checkpoint 成功，或源库根本没有非空 WAL。
///
/// `wal_checkpoint(TRUNCATE)` 被别的读快照挡住时返回 false；此刻只复制主库会漏掉 WAL 里
/// 已提交的尾部。缺了尾部的备份哪怕 quick_check 通过也不是完整快照，不能报成功。
pub(crate) fn fallback_copy_covers_source(checkpointed: bool, wal: &Path) -> bool {
    if checkpointed {
        return true;
    }
    match std::fs::metadata(wal) {
        Ok(m) => m.len() == 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// 在线备份失败后的兜底：先 checkpoint，再整文件复制主库并校验。
/// 返回 `(是否完整成功, 验证不了而留下的路径)`。
fn fallback_copy_backup(
    src: &Path,
    dst: &Path,
    src_fp: Option<(i64, i128)>,
) -> (bool, Option<std::path::PathBuf>) {
    let mut checkpointed = false;
    if let Ok(conn) = connection::open_rw(src) {
        checkpointed = wal_checkpoint_truncate(&conn);
        drop(conn);
    }
    fallback_copy_with_checkpoint(src, dst, src_fp, checkpointed)
}

/// [`fallback_copy_backup`] 的判定核：把 checkpoint 结局作为入参，免去测试里
/// 必须真的制造首路在线备份失败的麻烦。
pub(crate) fn fallback_copy_with_checkpoint(
    src: &Path,
    dst: &Path,
    src_fp: Option<(i64, i128)>,
    checkpointed: bool,
) -> (bool, Option<std::path::PathBuf>) {
    let mut ok = false;
    let mut kept = None;
    let [wal, _shm] = sidecar_paths(src);
    if !fallback_copy_covers_source(checkpointed, &wal) {
        tracing::error!(
            "兜底备份放弃：WAL 未能并回主库（{} 仍非空），只复制主文件会缺 WAL 里已提交的数据",
            wal.display()
        );
        return (false, None);
    }
    if std::fs::copy(src, dst).is_ok() {
        // 只有 checkpoint 成功时 -wal 才算全部并回主文件，整文件复制才是完整快照。
        // 没盖源库指纹就保守地落到「下次重备份」，不会漏。
        if checkpointed {
            write_source_fingerprint(dst, src_fp);
        }
        finalize_backup(dst);
        match verify_backup_file(dst) {
            BackupCheck::Passed => ok = true,
            BackupCheck::Removed => ok = false,
            BackupCheck::StillThere(p) => {
                ok = false;
                kept = Some(p);
            }
        }
    }
    (ok, kept)
}

/// 备份所有年度数据库与附属数据库到 backup/ 目录，返回首个备份路径。
///
/// 每份备份都过一遍 quick_check：确认损坏的那份删掉（不占轮转名额），只是这一刻验不了的
/// 那份改名留档、仍留在 `backup/`，而报告与日志说的是它现在到底在哪儿（见 `verify_backup_file`）。
pub fn backup_database(max_backups: i64) -> BackupOutcome {
    backup_database_inner(max_backups, None)
}

fn backup_database_inner(max_backups: i64, protect_stamp: Option<&str>) -> BackupOutcome {
    let _guard = BACKUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // **先把内存里那一批增量逼出去再拷贝**：批是攒着每 ≤10 秒才落一次的，用户点下「立即备份」
    // 通常就发生在刚用过键盘之后，不 flush 的那一份拷贝天生少最近几秒。
    // 结局带在 `Done.batch` 里，四个调用方（设置页、CLI、定时线程、破坏性操作前的快照）
    // 都从这一份读数说话 —— 以前"备份前必须 flush"只写在 `flush_confirmed` 的注释里，
    // 而备份走的是 core 的自由函数，调用方拿不到 writer，谁都没执行过。
    let batch = crate::db::writer::flush_for_backup();
    if batch == crate::db::writer::BatchFlush::Missed {
        tracing::warn!("备份前的 flush 没等到回音（3 秒）：这一份拷贝不含最近那一批按键");
    }
    // 附属库那份复用连接池先放干净：备份要在这几份文件上做改名与轮转，而 Windows 上
    // 句柄还握着时 `rename` 与删除都会失败 —— 这是换"复用连接"必须配的代价（方案 3.9.1
    // 写死了这一条：切换数据目录与备份前必须主动 close）。按代次失效，别的线程下一次取自愈。
    crate::db::connection::clear_aux_cache();
    std::fs::create_dir_all(paths::backup_dir()).ok();
    // 顺手清掉遗留的 sidecar 垃圾（旧版只删 .db，`-wal`/`-shm` 会永久堆积）
    let swept = sweep_stale_sidecars();
    if swept > 0 {
        tracing::info!("已清理 {swept} 个遗留备份残留文件（-wal/-shm）");
    }
    // 毫秒精度：即使锁被绕过，同秒内的两次备份也不会撞同一个文件名
    let timestamp = Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
    // 异常体检基线：本轮之前最新的一份年度库备份（用于对比体量）
    let baseline_group = chrono::Local::now().year().to_string();
    let baseline_path = match newest_backup_of_group(&baseline_group) {
        Ok(path) => path,
        // 这不是"还没有上一份"，是这一问没答上来：体检这一轮不比总量，就得说出来
        Err(e) => {
            tracing::warn!("异常体检没有比对对象：{e} —— 本轮不做总量对比，下次备份再试");
            None
        }
    };
    let baseline_fp = match baseline_path.as_deref().map(probe_backup_fingerprint) {
        Some(BackupProbe::Read(fp)) => Some(fp),
        Some(BackupProbe::Unreadable(reason)) => {
            tracing::warn!(
                "上一份备份读不动（{reason}）：这一轮的异常体检没有比对对象，跳过总量对比"
            );
            None
        }
        // 首轮备份，或上一份已被轮转掉：本来就没有可比的那份，静默跳过
        Some(BackupProbe::Absent) => None,
        None => None,
    };
    let mut suspicious_detail: Option<String> = None;
    let mut backed_up: Vec<std::path::PathBuf> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    // 只盯数据库成员：插件状态/记账偏好没进包会让回执不完整，但它们不参与
    // `restore_set`，不该因此把整组数据库判成不可恢复。
    let mut db_incomplete = false;
    // 目录里"列不出来"的条目：它们连名字都没有，进不了 `failed`，但同样让这一轮
    // 不完整。只写日志的话 `--backup` 仍会念「完成」—— 这份清单会随 `Done` 带出去。
    let mut listing_gaps: Vec<String> = Vec::new();
    let years = match queries::try_available_years() {
        Ok(y) => y,
        Err(e) => {
            // 列不出年度库时以前会当成"没有要备份的"，静默什么都不做
            tracing::error!("备份：枚举年度库失败: {e}");
            return BackupOutcome::Failed {
                reason: format!("没能列出数据目录里的年度库: {e}"),
            };
        }
    };
    for year in years {
        let src = paths::year_db_path(year);
        if !src.exists() {
            // 列得出来、备份时却不在原位 —— 这不是"没有要备份的"。
            // `try_available_years` 是按"那个文件里还有聚合行"判有数据的，而且那份名单
            // 带 30 秒缓存：能进名单就说明它不久前还在。随后它没了（手工清理 `data/`、
            // 同步盘/杀软把它搬走、移动盘休眠），原先的写法只是一个 `continue` ⇒
            // `failed` 是空的 ⇒ `is_complete()` 说干净 ⇒ CLI 退 0 打「备份完成」，
            // 而那一整年的数据这一轮一个字都没进备份。
            // 附属库那一支同样要点名失败：它的名单也来自目录枚举，没建过库的根本不在名单里。
            tracing::error!(
                "年度库被列进备份名单却不在原位，这一年本轮没有备份: {year}（{}）",
                src.display()
            );
            failed.push(format!("{year} 年库（文件不在原位）"));
            db_incomplete = true;
            continue;
        }
        // 源库指纹必须在**任何备份动作之前**取：备份过程本身可能触碰源库
        // （兜底路径的 checkpoint 会改写主库文件），取晚了就会把"我改了源库"
        // 记成"源库变了"，下次又来一遍。
        let src_fp = source_fingerprint(&src);
        // 历史年度库归档后不再变化，没必要每轮备份都重快照一遍（全量复制 +
        // 切 journal_mode + quick_check 全读，而 backup_on_exit 默认开）。
        // 当年库始终备份（每天都在写）；历史库与本组最新备份记录的源库指纹比对，
        // 一致才跳过 —— 源库被外部改过 / 刚从归档补写 / 首次备份都会照常备份。
        if year != chrono::Local::now().year() && !year_db_needs_backup(year, src_fp) {
            tracing::debug!("跳过未变化的历史年度库备份: {year}");
            continue;
        }
        let dst = paths::backup_dir().join(format!("focusflow_{year}_{timestamp}.db"));
        let mut ok = backup_db_file(&src, &dst);
        // "这次验不了"的那份留在 backup/ 里时，把它的现名记在这儿：随后既不该再删它，
        // 报告里那句话也得换成"仍留在 X"（原先两支共用"已清理半成品"，说的是反话）
        let mut kept: Option<std::path::PathBuf> = None;
        if ok {
            // 指纹要在 finalize 之前写：finalize 负责把备份收尾成"单个自包含
            // 文件"（切回 rollback journal 并清掉 -wal/-shm）。用 open_rw 写
            // meta 会重新产生 sidecar，等于把 finalize 的成果作废。
            write_source_fingerprint(&dst, src_fp);
            finalize_backup(&dst);
            match verify_backup_file(&dst) {
                BackupCheck::Passed => {}
                BackupCheck::Removed => ok = false,
                BackupCheck::StillThere(p) => {
                    ok = false;
                    kept = Some(p);
                }
            }
        }
        if !ok && kept.is_none() {
            // 失败的半成品会占轮转名额、顶掉好备份：先清干净再走兜底。
            // `kept` 那一支不进这里 —— 那份文件只是这一刻验不了，可能完好。
            if let Err(e) = remove_backup(&dst) {
                tracing::warn!(
                    "备份半成品没能清掉（{e}）：兜底复制会就地覆盖它，删不动时请手动清理"
                );
            }
            // 兜底：checkpoint 后直接复制主文件（复制的是变化中的文件，可能撕裂，
            // 必须校验，避免坏备份顶掉轮转中的好备份）
            let (fallback_ok, fallback_kept) = fallback_copy_backup(&src, &dst, src_fp);
            ok = fallback_ok;
            kept = fallback_kept;
        }
        if ok {
            // 异常体检：与上一份备份比总量/天数（只对当前年份库有意义）
            if year == chrono::Local::now().year() {
                let cur_fp = match probe_backup_fingerprint(&dst) {
                    BackupProbe::Read(fp) => Some(fp),
                    BackupProbe::Unreadable(reason) => {
                        // 刚通过 quick_check 的备份却读不出体量：体检这一轮对它根本没跑，
                        // 而"通过校验"那句照打 ⇒ 这句话说出来，别让绿字盖住一次没做成的比对
                        tracing::warn!("本轮备份的体量读不出来（{reason}）：异常体检这一轮没跑");
                        None
                    }
                    BackupProbe::Absent => None,
                };
                if let (Some(prev), Some(cur)) = (baseline_fp, cur_fp) {
                    // 主动清理/归档之后，清理前的备份不能当基线：拿它比必然"骤降"，
                    // 而那批数据是用户自己删的（或本程序刚归档走的），不是丢数据。
                    let stale_baseline = baseline_path
                        .as_deref()
                        .is_some_and(baseline_predates_expected_shrink);
                    if stale_baseline {
                        tracing::debug!(
                            "跳过本轮备份异常体检：基线备份早于最近一次主动缩减（清理/归档）"
                        );
                    } else if is_suspicious_change(prev, cur) {
                        suspicious_detail = Some(format!(
                            "对比对象: {}（总次数 {}，天数 {}）\n本次备份: {}（总次数 {}，天数 {}）",
                            baseline_path
                                .as_deref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                            prev.total,
                            prev.days,
                            dst.display(),
                            cur.total,
                            cur.days
                        ));
                    }
                }
            }
            backed_up.push(dst);
        } else {
            if kept.is_none() {
                if let Err(e) = remove_backup(&dst) {
                    tracing::error!(
                        "年度库的坏备份没能删掉（{e}）：下一轮会把它当成最新那一份，请手动清理"
                    );
                }
            }
            failed.push(format!("{year} 年库"));
            db_incomplete = true;
            tracing::error!("年度库 {year}：{}", failed_backup_note(kept.as_deref()));
        }
    }
    // 附属库同样纳入备份与轮转（命名沿用 focusflow_{组名}_{时间戳}.db，
    // rotate_backups 按**整段库名**分组，"edge_history" 这种带下划线的名字各自成组）。
    //
    // **不再按旧 `[plugins] disabled` 跳过内置库**（R-05）：P5 之后没有插件运行时，
    // 页面无法再把一个被旧配置"停用"的内置库重新启用，而那些库仍照常在写 —— 跳过就是
    // 永久不备份，用户直到要恢复那天才发现包里没有那一份。旧 `[plugins] disabled` 与
    // `[database] backup_disabled_plugins` 因此都不再参与这一条路：盘上有几个
    // `focusflow_*.db` 就备份几个（该键与段落在 config.ini 里继续被容忍、不改不删）。
    let config = crate::config::instance();
    let (aux_paths, aux_gap) = auxiliary_db_paths();
    if aux_gap.is_some() {
        db_incomplete = true;
    }
    listing_gaps.extend(aux_gap);
    for (name, src) in aux_paths {
        if !src.exists() {
            // 名单来自目录枚举：进不了名单的才叫"没建过库"。列出来之后消失，这一轮
            // 就真的没备份到它，回执不能念「完成」。
            let note = aux_missing_note(&name);
            tracing::error!("{note}（{}）", src.display());
            failed.push(note);
            db_incomplete = true;
            continue;
        }
        let dst = paths::backup_dir().join(format!("focusflow_{name}_{timestamp}.db"));
        let mut kept: Option<std::path::PathBuf> = None;
        let checked = if backup_db_file(&src, &dst) {
            finalize_backup(&dst);
            verify_backup_file(&dst)
        } else {
            // 连"生成一份"都没做成：dst 里那位（要是有）就是半成品，照旧交给下面清理
            BackupCheck::Removed
        };
        let ok = match checked {
            BackupCheck::Passed => true,
            BackupCheck::Removed => false,
            BackupCheck::StillThere(p) => {
                kept = Some(p);
                false
            }
        };
        if ok {
            backed_up.push(dst);
        } else {
            if kept.is_none() {
                if let Err(e) = remove_backup(&dst) {
                    tracing::error!(
                        "附属库 {name} 的坏备份没能删掉（{e}）：下一轮会把它当成最新那一份，请手动清理"
                    );
                }
            }
            failed.push(name.clone());
            db_incomplete = true;
            tracing::error!("附属库 {name}：{}", failed_backup_note(kept.as_deref()));
        }
    }
    // 插件运行时数据（`data/plugins/state/**`）跟着这一轮一起快照与轮转（方案 3.8）。
    // 失败**并入 `failed`**：这一份与附属库同样是"用户的东西"，没进包却说"本轮全部成功"
    // 就是那句假公告。
    backup_plugin_state_snapshots(&timestamp, &mut failed, &mut backed_up, &mut listing_gaps);
    // 设备别名表跟着这一轮一起快照与轮转：它既不在年度库也不在附属库里，
    // 而失败不并入 `failed` —— 库已经备份好了，把"别名文件此刻读不出来"报成
    // 整轮备份失败会让设置页与破坏性快照一起发出假警报（该函数内部只记 error）。
    let alias_frozen = suspicious_detail.is_some();
    backup_alias_snapshot(&timestamp);
    rotate_alias_backups(max_backups.max(1) as usize, alias_frozen);
    // 应用归类（F-3）与别名同族：一条条点出来的用户数据，库里没有第二份。
    backup_categories_snapshot(&timestamp);
    rotate_categories_backups(max_backups.max(1) as usize, alias_frozen);
    // 记账偏好（R-04）：模板/预算/上次分类是库外唯一一份；迁移后旧 state.json 不再更新，
    // 不单独快照就等于这份用户数据没有任何副本。失败并入 `failed`（回执不许念「完成」）。
    let _ = backup_accounting_prefs_snapshot(&timestamp, &mut failed, &mut backed_up);
    rotate_accounting_prefs_backups(max_backups.max(1) as usize, alias_frozen);
    rotate_state_backups(max_backups.max(1) as usize, alias_frozen);
    // 一轮里只要有一个库没备份出来，同时间戳下那些成功成员就只是**不完整的一组**：
    // 按时间点整组恢复会把这几个库拉回旧时间点、失败那个仍停在新数据上。
    // 留一份不完整标记，让恢复清单整组跳过它（各文件仍留在 backup/ 供人工取用）。
    if db_incomplete
        && backed_up
            .iter()
            .any(|p| p.extension().is_some_and(|e| e == "db"))
    {
        write_incomplete_backup_marker(&timestamp, &failed, &listing_gaps);
    }
    if !backed_up.is_empty() {
        let mut policy = RetentionPolicy::from_config(config);
        // 调用方传入的 max_backups 覆盖「最近 N 份」（保持旧签名语义不变）
        policy.recent = max_backups.max(1) as usize;
        // 用户确认恢复某个旧备份后，真正执行要等下次启动；这中间退出备份、定时备份、
        // 其它破坏性操作前的快照都可能跑轮转。待恢复标记里的整组必须在重启前一直留住，
        // 否则用户刚选中的恢复点会先被本轮新备份挤出保留策略，重启时只能整组拒绝。
        // 恢复流程自己传进来的 protect_stamp 优先（直接调用 restore_set 时不一定经过标记）。
        let pending_stamp = super::pending_restore_stamp();
        let protected_stamp = protect_stamp.or(pending_stamp.as_deref());
        // 异常体检发现可疑 → 冻结本次轮转（不删任何旧备份）+ 留一份 SUSPECT 说明
        if let Some(detail) = suspicious_detail {
            tracing::error!(
                "备份数据异常：已冻结轮转，本次不删除任何旧备份。\n{detail}\n\
                 建议先排查统计异常，必要时用更早的备份恢复。"
            );
            write_suspect_note(&timestamp, &detail);
            rotate_backups(policy, true, protected_stamp);
        } else if failed.is_empty() && listing_gaps.is_empty() {
            // 本轮全部通过校验、目录也读得全 —— 上一轮那条异常说明到此为止（见 `clear_suspect_notes`）
            clear_suspect_notes();
            rotate_backups(policy, false, protected_stamp);
        } else {
            // 本轮有库没备份出去 ⇒ **不**清上一轮的异常说明：它记录的很可能就是同一只
            // 握着句柄的手（杀软实时扫描 / 同步盘），在这一轮把它删掉等于销毁线索，
            // 而删掉它的那行注释原先写的是"本轮全部通过校验"。
            // 轮转仍走非冻结那一路，与修前完全一致 —— 改成冻结是一条保留策略，
            // 见 `BackupOutcome::Done` 上那段。
            tracing::warn!(
                "本轮有 {} 个库没产出通过校验的备份、{} 处目录条目列不出来，上一轮的异常说明先留着",
                failed.len(),
                listing_gaps.len()
            );
            rotate_backups(policy, false, protected_stamp);
        }
        let count = backed_up.len();
        if failed.is_empty() && listing_gaps.is_empty() {
            tracing::info!(
                "已备份 {} 个数据库到 {}",
                count,
                paths::backup_dir().display()
            );
        } else {
            tracing::error!(
                "本轮只备份出 {} 个数据库到 {}，这些没成: {failed:?}；列不出来的目录条目: {listing_gaps:?} ——\
                 这一轮说「备份完成」是假的，破坏性操作别把它当兜底",
                count,
                paths::backup_dir().display()
            );
        }
        BackupOutcome::Done {
            first: backed_up.remove(0),
            count,
            failed,
            listing_gaps,
            batch,
        }
    } else if !failed.is_empty() || !listing_gaps.is_empty() {
        BackupOutcome::Failed {
            reason: format!(
                "这些库没能产出通过校验的备份: {failed:?}；列不出来的目录条目: {listing_gaps:?}"
            ),
        }
    } else {
        BackupOutcome::NothingToDo
    }
}

/// 一轮备份缺了数据库成员时，`backup/` 里留一份不完整标记的固定前缀。
/// 文件名 `INCOMPLETE-<时间戳>.txt`；恢复清单见到同时间戳标记就整组跳过。
pub(crate) const INCOMPLETE_BACKUP_PREFIX: &str = "INCOMPLETE-";

/// 不完整标记里的时间戳（不是这种形状返回 None）。
pub(crate) fn incomplete_marker_stamp(file_name: &str) -> Option<String> {
    let rest = file_name
        .strip_prefix(INCOMPLETE_BACKUP_PREFIX)?
        .strip_suffix(".txt")?;
    let (date, time) = rest.split_once('_')?;
    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (is_num(date) && date.len() == 8 && is_num(time) && time.len() >= 6).then(|| rest.to_string())
}

/// 把这一轮为何不完整写进 `backup/INCOMPLETE-<时间戳>.txt`。
///
/// 写失败不能静默：那会让不完整的一组仍出现在恢复清单里。日志明确点出后果与
/// 人工处理方式；备份本身的失败已由 `Done::failed` 报给调用方。
fn write_incomplete_backup_marker(timestamp: &str, failed: &[String], listing_gaps: &[String]) {
    let path = paths::backup_dir().join(format!("{INCOMPLETE_BACKUP_PREFIX}{timestamp}.txt"));
    let mut body = format!(
        "时间戳: {timestamp}\n这一轮没有把全部数据库备份出来，因此这一组不提供按时间点整组恢复。\n\n失败项:\n"
    );
    if failed.is_empty() {
        body.push_str("  （失败清单为空，原因见目录条目缺口）\n");
    } else {
        for item in failed {
            body.push_str(&format!("  - {item}\n"));
        }
    }
    if !listing_gaps.is_empty() {
        body.push_str("\n目录条目缺口:\n");
        for item in listing_gaps {
            body.push_str(&format!("  - {item}\n"));
        }
    }
    if let Err(e) = std::fs::write(&path, body) {
        tracing::error!(
            "不完整备份标记写不进去 {}: {e} —— 这一组可能仍被当成可整组恢复；请手动移走该时间戳的备份或修复后重试",
            path.display()
        );
    }
}

/// 别名快照集合（`backup/focusflow_aliases_*.json`），**旧 → 新** 排序。
///
/// 主键用 mtime，文件名做平手时的次键：文件名里的时间戳是定宽的
/// （`%Y%m%d_%H%M%S%3f`），字典序即时间序 —— 没有次键时同一毫秒内的两份
/// 谁先谁后不确定，轮转就可能删掉新的那份。
///
/// 只收文件名带**可解析定宽时间戳**的快照：手工改名/手工副本/别的组前缀撞进来
/// 时没有时间戳可排，旧实现把它们排在所有正常快照之前、轮转时最先删掉。
/// 既然认不出，就不该参与自动去重比对，也不该被轮转计数或删除。
///
/// 列表读不出来要交出去，不能折成空表：调用方靠"已有的是哪一份"决定
/// 这次要不要再留、以及旧的要不要删，空表在那两处都长成"backup/ 里一份都没有"
/// （见 [`prev_snapshot`]）。
pub(crate) fn snapshot_files(prefix: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let dir = paths::backup_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(it) => it,
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    // 枚举到一半的条目错误同样"问不出"，不许折成"这份快照不存在"：
    // 那会让 `prev_snapshot` 把"比不了"当成"还没有上一份"，静默多留一份。
    let (paths, unreadable, first_err) = collect_dir_entries(entries.map(|e| e.map(|e| e.path())));
    if unreadable > 0 {
        return Err(format!(
            "{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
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
                    n.starts_with(prefix) && json_snapshot_stamp(prefix, &n).is_some()
                })
                .unwrap_or(false)
        })
        .collect();
    // sort_by_cached_key：key 里带 stat 系统调用，sort_by_key 会按比较次数重复 stat。
    // 与 .db 同一条尺子（`backup_order_key`）：文件名里的定宽时间戳优先。同步盘、复制、
    // 恢复会改写 mtime，拿 mtime 当主键会让旧快照被当成最新那份：轮转误删真正最新的、
    // `prev_snapshot` 拿旧内容比出 `Same` 而跳过本次改动。
    files.sort_by_cached_key(|p| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        (
            json_snapshot_stamp(prefix, &name),
            file_mtime(p.as_path()),
            name,
        )
    });
    Ok(files)
}

/// JSON 快照文件名里的时间戳（`focusflow_aliases_20261201_120000000.json` →
/// `20261201_120000000`）。认不出（被手改过名/手工副本）返回 None，调用方据此
/// 把这一份排除在列表、去重比对与轮转之外。
///
/// 与 `backup_stamp` 同一口径：从尾部取定宽的日期与时间两段，字典序即时间序。
fn json_snapshot_stamp(prefix: &str, name: &str) -> Option<String> {
    let rest = name.strip_prefix(prefix)?.strip_suffix(".json")?;
    let (date, time) = rest.split_once('_')?;
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    // 历史文件带毫秒（9 位），早期测试/旧版可能只有秒（6 位）；两者字典序仍与时间一致。
    if digits(date, 8) && (digits(time, 6) || digits(time, 9)) {
        Some(format!("{date}_{time}"))
    } else {
        None
    }
}

/// 上一份别名快照与当前内容的比对结论。
///
/// 抽出来只为一件事：把"读不出来"从"一份都没有"里分出去。旧写法里
/// `alias_backups()` 把 `read_dir` 的失败折成空表、`read(newest)` 的失败折成
/// "内容不同"，两条都静默走到"再写一份"——于是备份目录被占用/同步盘占位的那几轮
/// 里 `backup/` 会堆一串逐字节相同的 json，而这个函数存在的理由（"改名是低频动作，
/// 不该按轮次无脑复制"）恰恰是不许它堆这个。结论本身仍然保守（多留一份胜过丢掉
/// 一次真改名），要修的只是**它得说一声**。
#[derive(Debug)]
pub(crate) enum PrevAlias {
    /// `backup/` 里还没有别名快照
    Absent,
    /// 内容与最新那份逐字节相同 ⇒ 这次不留
    Same,
    /// 内容变了 ⇒ 留一份
    Changed,
    /// 比不了（列表或最新那份读不出来），附原因
    Unreadable(String),
}

/// 当前 `bytes` 与该组最新一份快照的比对（列表旧→新，取末尾）。
pub(crate) fn prev_snapshot(bytes: &[u8], prefix: &str) -> PrevAlias {
    let files = match snapshot_files(prefix) {
        Ok(f) => f,
        Err(e) => return PrevAlias::Unreadable(format!("备份目录读不出来（{e}）")),
    };
    let Some(newest) = files.last() else {
        return PrevAlias::Absent;
    };
    match std::fs::read(newest) {
        Ok(old) if old == bytes => PrevAlias::Same,
        Ok(_) => PrevAlias::Changed,
        Err(e) => PrevAlias::Unreadable(format!("上一份快照读不出来（{}）: {e}", newest.display())),
    }
}

/// 给 `data/device_aliases.json` 留一份快照，**只在内容真的变了的时候**。
///
/// 它和库一样属于"丢了找不回来"的用户数据（库里只存自动名，型号回退键也在这个文件
/// 里），而整套备份原先只复制 `.db` —— 于是它是唯一一个用户手工录入、却没有任何
/// 自动副本的文件（`config.ini` 至少还有 `backup_original_once` 留的 `.bak`）。
/// 反过来按轮次无脑复制也不对：改名是低频动作，备份却每次退出都跑，
/// 那样 backup/ 里会堆一串逐字节相同的 json。
///
/// 三种"这次不留"要分开：从没改过名（文件不存在）是常态，静默；内容与最新那份相同
/// 是预期，静默；**文件被占用/权限读不出来**必须记 error —— 那正是需要人知道的一种，
/// 但它不改变本轮备份的结论（见 [`backup_database`] 里的调用点注释）。
///
/// 第四种在**另一头**：比不了上一份（`backup/` 列不出来、或最新那份读不动）。结论仍是
/// "留一份"（宁可重复，也不丢掉这次改名），但要记一句 warn —— 没有那句，`backup/` 里
/// 逐字节相同的一串 json 就查不出是哪几轮比不了（见 [`prev_alias_snapshot`]）。
pub(crate) fn backup_alias_snapshot(timestamp: &str) {
    backup_json_snapshot(
        &crate::device_alias::file_path(),
        "focusflow_aliases_",
        "设备别名",
        timestamp,
    );
}

/// 给 `data/app_categories.json` 留一份快照（F-3）：理由与别名表相同 —— 它是用户一条条
/// 点出来的归类，库里没有第二份；内容没变不重复留。
pub(crate) fn backup_categories_snapshot(timestamp: &str) {
    backup_json_snapshot(
        &crate::app_categories::file_path(),
        "focusflow_categories_",
        "应用归类",
        timestamp,
    );
}

/// `backup/` 里记账偏好快照的文件名前缀。
pub(crate) const ACCOUNTING_PREFS_PREFIX: &str = "focusflow_accounting_prefs_";

/// 给 `data/accounting_prefs.json` 留一份快照（R-04）：模板、预算、上次分类是库外唯一的一份。
///
/// 为什么要单独一条：偏好从 `data/plugins/state/accounting_plugin/state.json` 搬到了数据目录
/// 根上，原先那条「插件状态整目录逐文件快照」因此再也扫不到它 —— 迁移之后旧文件不再更新，
/// 备份里只剩迁移前那份旧值，而新文件一个备份都没有。
///
/// 四种结局分开（与别名/归类同口径）：新用户没有这份文件（静默）、内容与最新一份逐字节相同
/// （静默）、**读不出来 / 写不进去 / 校验不过**（error + 并入 `failed`，回执不许念「完成」）、
/// 内容不是合法 JSON（**照样留档** —— 那是现场，删了就没法对账 —— 但记一句 error）。
///
/// 返回值只给用例看「这一轮有没有缺口」；日志与 `failed` 都已经在里面写过了。
pub(crate) fn backup_accounting_prefs_snapshot(
    timestamp: &str,
    failed: &mut Vec<String>,
    backed_up: &mut Vec<std::path::PathBuf>,
) -> Option<String> {
    let src = crate::accounting::prefs::path();
    let bytes = match std::fs::read(&src) {
        Ok(b) => b,
        // 没用过记账就没有这份文件：这不是缺口。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            let note = format!(
                "记账偏好（{}）这次读不出来（{e}）—— 这一份没进本次备份",
                src.display()
            );
            tracing::error!("{note}");
            failed.push("记账偏好（accounting_prefs.json）".to_string());
            return Some(note);
        }
    };
    match prev_snapshot(&bytes, ACCOUNTING_PREFS_PREFIX) {
        PrevAlias::Same => return None,
        // 结论不变（照样留一份，宁可重复也不丢掉这次改动），要修的只是「它得说一声」。
        PrevAlias::Unreadable(why) => {
            tracing::warn!("记账偏好快照：{why}，这次按「内容变了」处理，可能多留一份相同的快照")
        }
        PrevAlias::Absent | PrevAlias::Changed => {}
    }
    let dst = paths::backup_dir().join(format!("{ACCOUNTING_PREFS_PREFIX}{timestamp}.json"));
    if let Err(e) = std::fs::write(&dst, &bytes) {
        let note = format!("记账偏好快照写入失败（{}）: {e}", dst.display());
        tracing::error!("{note}");
        failed.push("记账偏好（accounting_prefs.json）".to_string());
        return Some(note);
    }
    // 与插件状态那一族同一手：写出去的是半截时（盘满、同步盘插队），读回来比一次是唯一的发现途径。
    match std::fs::read(&dst) {
        Ok(back) if back == bytes => {
            backed_up.push(dst);
            if serde_json::from_slice::<serde_json::Value>(&bytes).is_err() {
                let note = format!(
                    "记账偏好内容不是合法 JSON（{}）：坏的那份仍原样留在备份包里，可人工对账",
                    src.display()
                );
                tracing::error!("{note}");
                return Some(note);
            }
            None
        }
        Ok(_) => {
            let _ = remove_backup(&dst);
            let note = format!(
                "记账偏好快照校验不过（{}）：读回来与源文件不一样，那份坏备份已删掉",
                dst.display()
            );
            tracing::error!("{note}");
            failed.push("记账偏好（accounting_prefs.json）".to_string());
            Some(note)
        }
        Err(e) => {
            let _ = remove_backup(&dst);
            let note = format!(
                "记账偏好快照校验没做成（{}）: {e}，那份没能验的备份已删掉",
                dst.display()
            );
            tracing::error!("{note}");
            failed.push("记账偏好（accounting_prefs.json）".to_string());
            Some(note)
        }
    }
}

fn backup_json_snapshot(src: &std::path::Path, prefix: &str, label: &str, timestamp: &str) {
    let bytes = match std::fs::read(src) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::error!(
                "{label}快照跳过：文件此刻读不出来（{}）: {e}",
                src.display()
            );
            return;
        }
    };
    match prev_snapshot(&bytes, prefix) {
        // 结论不变（照样留一份，宁可重复也不丢掉这次改动），修的是"没说"：
        // 没有这一句，backup/ 里逐字节相同的一串 json 就查不出是哪几轮比不了。
        PrevAlias::Unreadable(why) => {
            tracing::warn!("{label}快照：{why}，这次按「内容变了」处理，可能多留一份相同的快照")
        }
        PrevAlias::Same => return,
        PrevAlias::Absent | PrevAlias::Changed => {}
    }
    let dst = paths::backup_dir().join(format!("{prefix}{timestamp}.json"));
    if let Err(e) = std::fs::write(&dst, &bytes) {
        tracing::error!("{label}快照写入失败 {}: {e}", dst.display());
    }
}

/// 别名快照的轮转：只留最近 `keep` 份。
///
/// 不走 `.db` 那套 daily/weekly/monthly 分层 —— 那套是为了限制"每轮都产出一份、
/// 体积按天涨"的库快照；别名快照按内容去重，留最近 N 份就是"最近 N 次改名前的
/// 样子"，正是找回旧名字要的东西。异常体检冻结轮转时一份都不删，与库同口径。
pub(crate) fn rotate_alias_backups(keep: usize, freeze: bool) {
    rotate_json_backups("focusflow_aliases_", "别名", keep, freeze);
}

/// 应用归类快照的轮转：与别名同口径（按内容去重，留最近 N 份）。
pub(crate) fn rotate_categories_backups(keep: usize, freeze: bool) {
    rotate_json_backups("focusflow_categories_", "应用归类", keep, freeze);
}

/// 记账偏好快照的轮转：与别名/归类同口径（按内容去重、留最近 N 份；异常体检冻结时一份都不删）。
pub(crate) fn rotate_accounting_prefs_backups(keep: usize, freeze: bool) {
    rotate_json_backups(ACCOUNTING_PREFS_PREFIX, "记账偏好", keep, freeze);
}

fn rotate_json_backups(prefix: &str, label: &str, keep: usize, freeze: bool) {
    if freeze {
        return;
    }
    let files = match snapshot_files(prefix) {
        Ok(f) => f,
        // 轮转的前提是认得出哪几份是旧的；列表读不出来时它什么都删不到，
        // 而这句必须留下 —— 否则 `backup/` 一直涨，日志里却是"每次备份都成功"。
        Err(e) => {
            tracing::warn!("{label}快照轮转跳过：备份目录读不出来（{e}），旧快照一份都没删");
            return;
        }
    };
    if files.len() <= keep {
        return;
    }
    for old in files.iter().take(files.len() - keep) {
        if let Err(e) = remove_backup(old) {
            tracing::warn!(
                "{label}快照轮转：这一份该删的旧快照删不掉（{e}），它会继续占着「最近 N 份」的名额"
            );
        }
    }
}

/// 一份备份文件名的分组键：`focusflow_state_<插件名>_<字段>_<时间戳>.json` 去掉首尾那两段。
///
/// 尾部是 `%Y%m%d_%H%M%S%3f`（8 + _ + 9），所以按 `_` 切开后**最后两段是数字**。
/// 认不出这个形状（被人手工改过名）就交 `None`：宁可这一份不参与轮转，
/// 也不要把它认成别的插件的那一组而删掉。
pub(crate) fn state_backup_group(path: &std::path::Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let rest = name
        .strip_prefix("focusflow_state_")?
        .strip_suffix(".json")?;
    let parts: Vec<&str> = rest.split('_').collect();
    if parts.len() < 4 {
        return None;
    }
    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(is_num(parts[parts.len() - 2]) && is_num(parts[parts.len() - 1])) {
        return None;
    }
    Some(parts[..parts.len() - 2].join("_"))
}

/// 插件运行时数据的快照：把 `data/plugins/state/**` 里每个 `.json` 复制进备份目录。
///
/// 走的是**逐字节复制 + 读完再比**，不是 SQLite 那套 `backup_db_file`/`quick_check`：
/// 这一头是 JSON，没有引擎可问。复制后再读回来比一遍长度与内容，比不动就交回失败。
/// 停用插件不跳过（与附属库相反，理由见 [`plugin_state_backup_files`]）。
pub(crate) fn backup_plugin_state_snapshots(
    timestamp: &str,
    failed: &mut Vec<String>,
    backed_up: &mut Vec<std::path::PathBuf>,
    listing_gaps: &mut Vec<String>,
) {
    let (files, gaps) = plugin_state_backup_files();
    listing_gaps.extend(gaps);
    for (stem, field, src) in files {
        let bytes = match std::fs::read(&src) {
            Ok(b) => b,
            Err(e) => {
                failed.push(format!("state/{stem}/{field}"));
                tracing::error!(
                    "插件状态读不出来（{}）: {e} —— 这一份没进本次备份",
                    src.display()
                );
                continue;
            }
        };
        let dst =
            paths::backup_dir().join(format!("focusflow_state_{stem}_{field}_{timestamp}.json"));
        if let Err(e) = std::fs::write(&dst, &bytes) {
            failed.push(format!("state/{stem}/{field}"));
            tracing::error!("插件状态快照写入失败（{}）: {e}", dst.display());
            continue;
        }
        // 读回来比一次：写出去的是半截（盘满、同步盘插队）时，这一句是唯一的发现途径
        match std::fs::read(&dst) {
            Ok(back) if back == bytes => {
                backed_up.push(dst);
            }
            Ok(_) => {
                let _ = remove_backup(&dst);
                failed.push(format!("state/{stem}/{field}"));
                tracing::error!(
                    "插件状态快照校验不过（{}）：读回来与源文件不一样，那份坏备份已删掉",
                    dst.display()
                );
            }
            Err(e) => {
                let _ = remove_backup(&dst);
                failed.push(format!("state/{stem}/{field}"));
                tracing::error!(
                    "插件状态快照校验没做成（{}）: {e}，那份没能验的备份已删掉",
                    dst.display()
                );
            }
        }
    }
}

/// 插件状态快照的轮转：**每个插件的每一个字段**各留最近 `keep` 份。
///
/// 分组键见 [`state_backup_group`]。与别名快照同口径：不做日/周/月分层（那是给每天涨的
/// 库快照准备的），异常体检冻结时一份都不删。
/// 为什么按"插件 + 字段"分组而不是整族一份：否则装了三个插件的那一格会把只装了一个的
/// 那格的历史一起吃掉（每轮每格都要留名额）。
pub(crate) fn rotate_state_backups(keep: usize, freeze: bool) {
    if freeze {
        return;
    }
    let entries = match std::fs::read_dir(paths::backup_dir()) {
        Ok(it) => it,
        Err(e) => {
            tracing::warn!(
                "插件状态快照轮转跳过：备份目录读不出来（{}）: {e}，旧快照一份都没删",
                paths::backup_dir().display()
            );
            return;
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "插件状态快照轮转",
        &paths::backup_dir(),
        unreadable,
        first_err,
        "这些快照这一轮不参与轮转，旧的那几份可能多留一轮",
    );
    let mut groups: std::collections::HashMap<String, Vec<std::path::PathBuf>> =
        std::collections::HashMap::new();
    for entry in entries {
        let path = entry.path();
        let Some(group) = state_backup_group(&path) else {
            continue;
        };
        groups.entry(group).or_default().push(path);
    }
    for (group, mut files) in groups {
        if files.len() <= keep {
            continue;
        }
        // 文件名里那段 `%Y%m%d_%H%M%S%3f` 字典序即时间序（与本文件那把老尺子同一句）
        let name_of = |p: &std::path::Path| -> String {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        files.sort_by_key(|a| std::cmp::Reverse(name_of(a)));
        for old in files.iter().skip(keep) {
            if let Err(e) = remove_backup(old) {
                tracing::warn!(
                    "插件状态快照轮转：{group} 这一份该删的旧快照删不掉（{e}），\
                     它会继续占着「最近 {keep} 份」的名额"
                );
            }
        }
    }
}
