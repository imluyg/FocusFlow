//! 从 `backup/` 的一组备份恢复数据库（F-1 core 那一半）。
//!
//! **V1 口径：按时间点整组恢复。** 备份文件名里的时间戳把同一轮写出的库串成一组
//! （年度库 + clipboard/accounting 等附属库）；`state/*.json`（别名、插件状态）与
//! 截图、剪贴板原图**不在备份范围内**（见 `backup.rs` 的备份范围注释），恢复报告里点名。
//!
//! 三条纪律：
//! 1. **先验后动**：整组每一份都先 `verify_backup`（只读三态判定），任何一份不过 ⇒
//!    整组拒绝、当前库一份不动。这里刻意不用会删坏文件的 `verify_backup_file` ——
//!    恢复场景里"用户点开的那份备份"不能因为一次校验失败就被自己删掉。
//! 2. **先留退路**：替换前 `snapshot_before_destructive("restore")`。
//! 3. **失败说清楚**：换到一半失败就停下，报告里带着"已换了哪几份、哪一份没换、
//!    恢复前快照在哪"，不许只回一句"失败"。

use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 待恢复标记的文件名（落在 `data/` 下）：`stamp=...` 加每份库一行。
///
/// 与「更改数据文件夹」的 `[paths] data_migrate_from` 同一套口径 —— 破坏性操作不热切
/// 正在被写线程打开的库，只留标记，下次启动早期执行。
pub const PENDING_RESTORE_FILE: &str = "restore.pending";

/// 同目录临时文件 → 目标的原子替换（恢复备份用；原先与插件安装共用一份）。
///
/// 目标在 ⇒ `ReplaceFileW`（目标那一份要么原样、要么整个换成新的，没有中间态）；
/// 目标不在 ⇒ `rename`。Windows 上 rename 到已存在的文件会失败，所以两条都要。
fn replace_file(tmp: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};

        let wide = |path: &Path| -> Vec<u16> {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        if target.exists() {
            let target_wide = wide(target);
            let tmp_wide = wide(tmp);
            unsafe {
                ReplaceFileW(
                    PCWSTR(target_wide.as_ptr()),
                    PCWSTR(tmp_wide.as_ptr()),
                    PCWSTR(std::ptr::null()),
                    REPLACE_FILE_FLAGS(0),
                    None,
                    None,
                )
            }
            .map_err(|e| format!("{} 原子替换失败：{e}", target.display()))
        } else {
            std::fs::rename(tmp, target).map_err(|e| format!("{} 换名失败：{e}", target.display()))
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, target).map_err(|e| format!("{} 换名失败：{e}", target.display()))
    }
}

/// 备份目录里的一份库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    /// 文件名（`focusflow_<组>_<日期>_<时刻>.db`），报告与点名都用它。
    pub name: String,
    /// 组名：四位年份（年度库）或附属库名字（`clipboard` / `accounting` / …）。
    pub unit: String,
    pub path: PathBuf,
    pub len: u64,
}

/// 同一个时间戳的一整组备份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSet {
    /// `YYYYMMDD_HHMMSS[mmm]`，字典序即时间序。
    pub stamp: String,
    pub dbs: Vec<BackupFile>,
    /// 同一轮写出的 `.json`（别名 / 插件状态）有几份 —— V1 不恢复，报告里点名。
    pub skipped: usize,
}

/// 一次恢复的结局。失败时 `error` 有值、`restored` 里是**已经换掉**的那几份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored: Vec<String>,
    pub skipped: Vec<String>,
    /// `Some(...)` = 恢复前的兜底快照没兜全（那句话必须递给用户），`None` = 快照成功。
    pub snapshot: Option<String>,
    /// 失败原因。启动时执行待恢复标记失败也靠它把话带回首屏。
    pub error: Option<String>,
}

/// 从备份文件名拆出 `(时间戳, 组名)`；不是备份库的形状交 `None`。
///
/// 与 `backup.rs::backup_stamp` 同一把尺子：**从尾部**取两段（组名自带下划线，
/// `focusflow_edge_history_20260101_000000.db` 从头部数会拿到 `history`）。
pub fn parse_backup_db_name(file_name: &str) -> Option<(String, String)> {
    let stem = file_name.strip_prefix("focusflow_")?.strip_suffix(".db")?;
    let mut parts = stem.rsplitn(3, '_');
    let time = parts.next()?;
    let date = parts.next()?;
    let unit = parts.next()?;
    let is_num = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if unit.is_empty()
        || !is_num(date, 8)
        || time.len() < 6
        || !time.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((format!("{date}_{time}"), unit.to_string()))
}

/// 任意一份备份旁证文件（`.json` 状态、`SUSPECT` 说明…）的时间戳。
///
/// 只用来数"这一组里还有几份没恢复的东西"，认不出就 `None`（不猜）。
fn stamp_of_any_backup_file(file_name: &str) -> Option<String> {
    let stem = file_name.rsplit_once('.')?.0;
    let mut parts = stem.rsplitn(3, '_');
    let time = parts.next()?;
    let date = parts.next()?;
    let unit = parts.next()?;
    let is_num = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if unit.is_empty()
        || !is_num(date, 8)
        || time.len() < 6
        || !time.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{date}_{time}"))
}

/// 一份备份文件的路径 → 时间戳（CLI 的 `--restore <文件>` 用它）。
pub fn stamp_of_backup_file(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(parse_backup_db_name)
        .map(|(stamp, _)| stamp)
}

/// 列 `backup/` 里所有能整组恢复的备份，按时间倒序。
///
/// 目录不存在 ⇒ 空清单（新装没有备份不是错误）；目录读不出来、枚举中途有条目出错、
/// 或某个条目的 metadata 读不出来 ⇒ `Err`：清单不完整时绝不能把看得见的成员当成
/// 一整组去恢复（那会得到跨时间点的混合数据，还以为「已整组恢复到同一时间点」）。
pub fn list_backup_sets() -> std::result::Result<Vec<BackupSet>, String> {
    let dir = paths::backup_dir();
    let rd =
        std::fs::read_dir(&dir).map_err(|e| format!("读不了备份目录 {}: {e}", dir.display()))?;
    // 目录迭代到一半的条目错误不能 continue 跳过：那一条若是某组的一个 .db，返回的
    // BackupSet 就少一份，restore_set 只校验/替换看得见的成员并报成功，用户以为整组
    // 恢复到同一时间点，实际是跨时间点的混合数据。
    let (entries, unreadable, first_err) = collect_dir_entries(rd);
    if unreadable > 0 {
        let why = format!(
            "备份目录 {} 里有 {unreadable} 个条目读不出来（{}）—— 备份组清单不完整，\
             为免把不完整的组当成整组恢复，本次不列出也不恢复任何备份",
            dir.display(),
            first_err.unwrap_or_default()
        );
        tracing::error!("{why}");
        return Err(why);
    }
    let mut db_by_stamp: BTreeMap<String, Vec<BackupFile>> = BTreeMap::new();
    let mut skipped_by_stamp: BTreeMap<String, usize> = BTreeMap::new();
    let mut incomplete_stamps: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    for entry in entries {
        // metadata 一次取类型与大小：读不出来（同步盘占位/ACL 拒绝/磁盘错误）必须
        // 上抛，不能把长度折成 0 或把类型当成「不是文件」静默漏掉这一份。
        let meta = entry.metadata().map_err(|e| {
            format!(
                "读不了备份条目 {} 的信息（备份组清单不完整，本次不列出也不恢复任何备份）: {e}",
                entry.path().display()
            )
        })?;
        if !meta.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // 本轮有数据库没备份出来：同时间戳的成功成员也只是一组缺件，不能当
        // 整组恢复点。标记本身不参与"另有 N 份状态文件"的计数。
        if let Some(stamp) = incomplete_marker_stamp(&name) {
            incomplete_stamps.insert(stamp);
            continue;
        }
        if name.ends_with(".db") {
            let Some((stamp, unit)) = parse_backup_db_name(&name) else {
                continue;
            };
            db_by_stamp.entry(stamp).or_default().push(BackupFile {
                name,
                unit,
                path: entry.path(),
                len: meta.len(),
            });
        } else if let Some(stamp) = stamp_of_any_backup_file(&name) {
            // WAL/SHM 是残留不是"没恢复的一项"。
            if !name.ends_with("-wal") && !name.ends_with("-shm") {
                *skipped_by_stamp.entry(stamp).or_insert(0) += 1;
            }
        }
    }
    let mut sets: Vec<BackupSet> = db_by_stamp
        .into_iter()
        .filter(|(stamp, _)| !incomplete_stamps.contains(stamp))
        .map(|(stamp, mut dbs)| {
            dbs.sort_by(|a, b| a.unit.cmp(&b.unit));
            let skipped = skipped_by_stamp.get(&stamp).copied().unwrap_or(0);
            BackupSet {
                stamp,
                dbs,
                skipped,
            }
        })
        .collect();
    sets.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    Ok(sets)
}

/// 组名是不是年度库单元（四位数字且落在 `MIN_YEAR_DB_YEAR..=9999`）。
///
/// 与 `paths::is_year_db_file`、`aux_db_name` 同一把尺子：`0001` 这类四位数字
/// 不是年份库，而是合法附属库；只按“四位数字”断言会把备份侧认作附属库的文件
/// 在恢复侧当成年份库拒绝，进而挡住整组恢复。
fn year_of_unit(unit: &str) -> Option<i32> {
    if unit.len() != 4 || !unit.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    unit.parse::<i32>()
        .ok()
        .filter(|y| (paths::MIN_YEAR_DB_YEAR..=9999).contains(y))
}

/// 组名 → 恢复目标路径。认不出就 `None`（整组拒绝，不许恢复一半）。
fn target_for_unit(unit: &str) -> Option<PathBuf> {
    if let Some(year) = year_of_unit(unit) {
        return Some(paths::year_db_path(year));
    }
    let target = paths::data_dir().join(format!("focusflow_{unit}.db"));
    // 与备份/导入同一把尺子复核：认不出的组名不许拼成一个没人认的库。
    if aux_db_name(&target).as_deref() == Some(unit) {
        Some(target)
    } else {
        None
    }
}

/// 给将被替换的旧边车挑一个同目录回滚名：带进程号，重名就加序号，绝不覆盖遗留文件。
fn sidecar_rollback_path(target: &Path, suffix: &str) -> PathBuf {
    let pid = std::process::id();
    let mut n = 0u32;
    loop {
        let tag = if n == 0 {
            format!("{suffix}.restore-old-{pid}")
        } else {
            format!("{suffix}.restore-old-{pid}-{n}")
        };
        let candidate = crate::data_location::with_suffix(target, &tag);
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// 把挪开的旧 `-wal/-shm` 放回原位；返回放不回去的清单。
fn restore_moved_sidecars(moved: &[(PathBuf, PathBuf)]) -> Vec<String> {
    let mut leftover = Vec::new();
    for (orig, rollback) in moved.iter().rev() {
        if let Err(e) = std::fs::rename(rollback, orig) {
            leftover.push(format!(
                "{} 没能从 {} 放回（{e}）",
                orig.display(),
                rollback.display()
            ));
        }
    }
    leftover
}

/// 撤掉已经复制好但还没换上去的临时文件（已换上去的那个 rename 后本来就不在了）。
fn cleanup_staged(staged: &[(String, PathBuf, PathBuf)]) {
    for (_, tmp, _) in staged {
        let _ = std::fs::remove_file(tmp);
    }
}

/// 把一份备份复制到暂存位置，且不丢备份旁非空 `-wal` 里的数据。
///
/// 备份侧会尽量把文件收尾成单个自包含 `.db`，但旧版备份、收尾时被占用而保守留下
/// WAL 的备份都可能还带着非空 `-wal`（见 `backup::finalize_backup`）。只复制 `.db`
/// 会把只存在于 WAL 里的已提交数据静默丢掉。这里把 `.db` 与非空 `-wal` 成对复制到
/// 暂存位，再打开暂存副本切回 rollback journal，让 SQLite 把 WAL 并回主文件；
/// 并回失败就拒绝恢复，绝不拿一份少了数据的副本去替换当前库。
fn stage_backup_copy(src: &Path, tmp: &Path) -> Result<(), String> {
    let tmp_wal = crate::data_location::with_suffix(tmp, "-wal");
    let tmp_shm = crate::data_location::with_suffix(tmp, "-shm");
    // 上次异常退出可能留下同名暂存边车（pid 复用）；它们不属于这一次的副本。
    let _ = std::fs::remove_file(&tmp_wal);
    let _ = std::fs::remove_file(&tmp_shm);

    let src_wal = crate::data_location::with_suffix(src, "-wal");
    let has_nonempty_wal = match std::fs::metadata(&src_wal) {
        Ok(meta) => meta.len() > 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(format!(
                "读不到备份 {} 的 -wal 大小（{e}）：无法确认是否还有只写在 -wal 里的数据",
                src_wal.display()
            ));
        }
    };
    std::fs::copy(src, tmp).map_err(|e| format!("复制主库失败：{e}"))?;
    if !has_nonempty_wal {
        return Ok(());
    }
    if let Err(e) = std::fs::copy(&src_wal, &tmp_wal) {
        let _ = std::fs::remove_file(tmp);
        let _ = std::fs::remove_file(&tmp_wal);
        let _ = std::fs::remove_file(&tmp_shm);
        return Err(format!(
            "备份旁有非空 -wal，但复制 {} 到暂存位失败（{e}）",
            src_wal.display()
        ));
    }
    // 切成 DELETE 成功 = SQLite 已把 WAL 全部 checkpoint 并并入主库，返回的词
    // 不是 `delete` 就不算成功（BUSY 时语句本身仍可能返回 Ok，见 backup 模块注释）。
    let merged = Connection::open(tmp)
        .map_err(|e| format!("打开暂存副本以并入 -wal 失败：{e}"))
        .and_then(|conn| {
            conn.busy_timeout(std::time::Duration::ZERO)
                .map_err(|e| format!("设置暂存副本超时失败：{e}"))?;
            Ok(super::backup::journal_mode_switched_to_delete(&conn))
        });
    let merged = match merged {
        Ok(true) => true,
        Ok(false) => false,
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            let _ = std::fs::remove_file(&tmp_wal);
            let _ = std::fs::remove_file(&tmp_shm);
            return Err(e);
        }
    };
    let _ = std::fs::remove_file(&tmp_wal);
    let _ = std::fs::remove_file(&tmp_shm);
    if !merged {
        let _ = std::fs::remove_file(tmp);
        return Err("备份旁有非空 -wal，但没能在暂存副本里并回主库；为避免丢掉只在 -wal 里的已提交数据，拒绝恢复"
            .to_string());
    }
    Ok(())
}

/// 同一时间戳里没被恢复的那几份（`.json` 状态等），按文件名排出。
fn skipped_names_for(stamp: &str) -> Vec<String> {
    let dir = paths::backup_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|name| !name.ends_with(".db"))
        .filter(|name| stamp_of_any_backup_file(name).as_deref() == Some(stamp))
        .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .collect();
    out.sort();
    out
}

fn snapshot_state(snapshot: &Option<String>) -> String {
    match snapshot {
        Some(w) => format!("恢复前快照有洞：{w}"),
        None => "恢复前快照已完成".to_string(),
    }
}

/// 恢复前再核对备份内容像不像那个库，不只信 quick_check：
/// 0 字节已被 `verify_backup` 拒绝；这里挡住「有合法 SQLite 头却没有业务表」的空壳库，
/// 以及年度备份里缺 `daily_counts` 的情况 —— 否则恢复成功只是把当前库换成空库。
fn verify_restore_payload(db: &BackupFile) -> Result<(), String> {
    let conn = rusqlite::Connection::open_with_flags(
        &db.path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("打不开：{e}"))?;
    conn.busy_timeout(std::time::Duration::ZERO)
        .map_err(|e| format!("设置超时失败：{e}"))?;
    let user_tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("读不出表清单：{e}"))?;
    if user_tables == 0 {
        return Err("备份里没有任何数据表（空壳库）".to_string());
    }
    if year_of_unit(&db.unit).is_some() {
        let has_daily: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='daily_counts'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("读年度表清单：{e}"))?;
        if has_daily == 0 {
            return Err("年度备份缺少 daily_counts 表（不是有效的年度库）".to_string());
        }
    }
    Ok(())
}

/// 按时间点整组恢复。
///
/// 顺序：列组 → 整组校验（只读）→ 算目标 → 暂存整组临时文件 → 快照 → 逐份把旧
/// `-wal/-shm` 挪到回滚位 + 原子替换主库；替换失败要把旧边车放回（旧主库没换时
/// 删掉它的已提交 WAL 就是丢数据），成功后删除回滚边车。任何一步失败都停在那里，
/// 错误信息里带"已换了哪几份、快照在哪"。
pub fn restore_set(stamp: &str) -> std::result::Result<RestoreReport, String> {
    restore_set_expected(stamp, None)
}

/// 核对当前备份组成员与用户确认那一刻的清单是否完全一致。
///
/// 待恢复标记在 `write_pending_restore` 时逐行记下了整组的 `.db` 文件；恢复时若这组
/// 被备份轮转/手工移动弄丢了一份，只恢复剩下的成员会让年度库停在旧时间点、附属库
/// 停在恢复后的时间点，而回执照旧念「恢复成功」。少一份或多一份都必须整组拒绝。
fn check_pending_members(
    stamp: &str,
    expected: &[String],
    actual: &[BackupFile],
) -> Result<(), String> {
    use std::collections::BTreeSet;
    let want: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    let have: BTreeSet<&str> = actual.iter().map(|d| d.name.as_str()).collect();
    let missing: Vec<&str> = want.difference(&have).copied().collect();
    let extra: Vec<&str> = have.difference(&want).copied().collect();
    if missing.is_empty() && extra.is_empty() {
        return Ok(());
    }
    let mut parts: Vec<String> = Vec::new();
    if !missing.is_empty() {
        parts.push(format!(
            "少了我确认时有的 {} 份：{}",
            missing.len(),
            missing.join("、")
        ));
    }
    if !extra.is_empty() {
        parts.push(format!(
            "多了确认时没有的 {} 份：{}",
            extra.len(),
            extra.join("、")
        ));
    }
    Err(format!(
        "待恢复标记记录的备份组 {stamp} 与当前备份目录不一致（{}）；\
         为免各库恢复到不同时间点，整组拒绝恢复，当前库一份未动",
        parts.join("；")
    ))
}

fn restore_set_expected(
    stamp: &str,
    expected: Option<&[String]>,
) -> std::result::Result<RestoreReport, String> {
    let sets = list_backup_sets()?;
    let set = sets
        .into_iter()
        .find(|s| s.stamp == stamp)
        .ok_or_else(|| format!("备份目录里没有时间戳为 {stamp} 的备份组"))?;
    if let Some(expected) = expected {
        check_pending_members(stamp, expected, &set.dbs)?;
    }

    // 1) 整组先全部验一遍：任何一份不过 ⇒ 一份都不动。
    for db in &set.dbs {
        match verify_backup(&db.path) {
            BackupVerify::Healthy => {
                if let Err(why) = verify_restore_payload(db) {
                    return Err(format!(
                        "备份 {} 不能用来恢复（{why}）；整组拒绝恢复，当前库一份未动",
                        db.name
                    ));
                }
            }
            BackupVerify::Corrupt(why) => {
                return Err(format!(
                    "备份 {} 已损坏（{why}）；整组拒绝恢复，当前库一份未动",
                    db.name
                ))
            }
            BackupVerify::Unreadable(why) => {
                return Err(format!(
                    "备份 {} 这次验不了（{why}）；整组拒绝恢复，当前库一份未动",
                    db.name
                ))
            }
        }
    }

    // 2) 目标路径先全算出来、全查一遍：认不出目标也是整组拒绝。
    let mut planned: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for db in &set.dbs {
        let target = target_for_unit(&db.unit).ok_or_else(|| {
            format!(
                "备份 {} 的组名 {} 对不上任何目标库；整组拒绝恢复，当前库一份未动",
                db.name, db.unit
            )
        })?;
        planned.push((db.name.clone(), db.path.clone(), target));
    }

    // 3) 先把整组源复制到各自目标目录的临时文件。这一相位只新建临时文件，不动现有库、
    //    也不动它们的 -wal/-shm；放在拍快照之前还顺手兜住「快照轮转把正要恢复的旧备份组
    //    删掉」——快照开始时我们手里已经有一份完整源，后续只从临时文件换库。
    let mut staged: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for (name, src, target) in planned {
        let dir = target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(paths::data_dir);
        let tmp = dir.join(format!(".{name}.restoring-{}", std::process::id()));
        if let Err(e) = stage_backup_copy(&src, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(crate::data_location::with_suffix(&tmp, "-wal"));
            let _ = std::fs::remove_file(crate::data_location::with_suffix(&tmp, "-shm"));
            cleanup_staged(&staged);
            return Err(format!("{name} 拷到临时文件失败（{e}）；当前库一份未动"));
        }
        staged.push((name, tmp, target));
    }

    // 4) 恢复前快照。破坏性操作没有退路不可接受；兜不住时把话说回来。
    // 保护正在恢复的这一组：这次快照的轮转不能把它删掉，否则后续哪一份替换失败，
    // 失败路径清掉暂存副本后就无法用同一份恢复点重试了。
    let snapshot = snapshot_before_destructive_protecting("restore", stamp);
    tracing::info!(
        "从备份 {stamp} 恢复：{} 份库；{}",
        staged.len(),
        snapshot_state(&snapshot)
    );

    let mut restored: Vec<String> = Vec::new();
    for (name, tmp, target) in &staged {
        // 旧库的 -wal/-shm 必须离开原位：留着的话新库一打开会把旧 WAL 套上去。
        // 但不能直接删：替换失败时旧主库还在，它未合并的 WAL 里是最新已提交数据。
        // 先原子改名到回滚位，替换成功再删，失败则放回。非普通文件/挪不开就拒换。
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut sidecar_error: Option<String> = None;
        for suffix in ["-wal", "-shm"] {
            let orig = crate::data_location::with_suffix(target, suffix);
            match std::fs::symlink_metadata(&orig) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    sidecar_error = Some(format!("{} 查不到状态（{e}）", orig.display()));
                    break;
                }
                Ok(meta) if !meta.file_type().is_file() => {
                    sidecar_error = Some(format!("旧 {} 不是普通文件", orig.display()));
                    break;
                }
                Ok(_) => {
                    let rollback = sidecar_rollback_path(target, suffix);
                    if let Err(e) = std::fs::rename(&orig, &rollback) {
                        sidecar_error = Some(format!("{} 挪不开（{e}）", orig.display()));
                        break;
                    }
                    moved.push((orig, rollback));
                }
            }
        }
        if let Some(why) = sidecar_error {
            let leftover = restore_moved_sidecars(&moved);
            cleanup_staged(&staged);
            let mut msg = format!(
                "{name} 的旧 -wal/-shm 没清掉（{why}）；这一份没有换，已换了 {restored:?}；{}",
                snapshot_state(&snapshot)
            );
            if !leftover.is_empty() {
                msg.push_str(&format!("；旧边车回滚失败：{}", leftover.join("；")));
            }
            return Err(msg);
        }
        if let Err(e) = replace_file(tmp, target) {
            let leftover = restore_moved_sidecars(&moved);
            cleanup_staged(&staged);
            let mut msg = format!(
                "{name} 没换成（{e}）；已换了 {restored:?}；{}",
                snapshot_state(&snapshot)
            );
            if leftover.is_empty() {
                msg.push_str("；当前这一份的旧 -wal/-shm 已放回");
            } else {
                msg.push_str(&format!("；旧 -wal/-shm 回滚失败：{}", leftover.join("；")));
            }
            return Err(msg);
        }
        // 新主库已经稳定替换，旧边车不再属于任何当前库；个别删不掉只留一条告警，
        // 不回滚已经成功的恢复，也不让它们冒充主库/WAL 后缀。
        for (_, rollback) in moved {
            if let Err(e) = std::fs::remove_file(&rollback) {
                tracing::warn!(
                    "恢复 {} 成功，但旧边车备份 {} 没删掉（不影响恢复，可手动清理）：{e}",
                    target.display(),
                    rollback.display()
                );
            }
        }
        restored.push(name.clone());
    }

    Ok(RestoreReport {
        restored,
        skipped: skipped_names_for(&set.stamp),
        snapshot,
        error: None,
    })
}

/// 待恢复标记的路径。
pub fn pending_restore_path() -> PathBuf {
    paths::data_dir().join(PENDING_RESTORE_FILE)
}

/// 写待恢复标记：**不热切**正在被写线程打开的库，只记下"下次启动执行"。
///
/// 写之前先确认这个时间戳真的有可恢复的组 —— 标记写下去之后用户会去关程序，
/// 到那时才发现时间戳是手打错的就已经太晚了。
pub fn write_pending_restore(stamp: &str) -> std::result::Result<(), String> {
    // 与备份轮转互斥：备份那一头会先读这份标记再决定保护哪一组。若这里不拿同一把锁，
    // 可能在“列清单确认这组还在”之后、写标记之前被一轮备份轮转删掉，于是用户明明
    // 收到了“已记录”，下次启动却只能整组拒绝。等备份结束后再确认清单，删了就报错。
    let _backup_guard = super::backup::BACKUP_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let sets = list_backup_sets()?;
    let set = sets
        .iter()
        .find(|s| s.stamp == stamp)
        .ok_or_else(|| format!("备份目录里没有时间戳为 {stamp} 的备份组"))?;
    let mut body = format!(
        "stamp={}
",
        set.stamp
    );
    for db in &set.dbs {
        body.push_str(&format!(
            "file={}
",
            db.name
        ));
    }
    let path = pending_restore_path();
    std::fs::write(&path, body).map_err(|e| format!("{} 写不进去：{e}", path.display()))
}

/// 标记里记的那个时间戳（设置页/首屏显示"待恢复：…，重启后执行"）。
pub fn pending_restore_stamp() -> Option<String> {
    let text = std::fs::read_to_string(pending_restore_path()).ok()?;
    text.lines()
        .find_map(|line| line.trim().strip_prefix("stamp="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 待恢复标记被成功消费后的原位内容（改名归档失败时的兜底终态）。
const PENDING_CONSUMED_BODY: &str = "consumed=1\n";

/// 启动早期执行待恢复标记。`None` = 没有标记（或只有一份已消费的终态标记）。
///
/// 成功 ⇒ 把标记改名成 `restore.pending.done-…` 归档（不再匹配待恢复文件），交回报告；
/// 改名失败则退化为原位改写为 `PENDING_CONSUMED_BODY`，绝不留着原样让下次启动
/// 再恢复同一份旧备份、覆盖首次恢复之后新写入的数据。连终态都写不进去 ⇒ 报告仍带
/// 已恢复列表，但 `error` 明说标记没消费、重启会重放，请手动删除。
/// 失败 ⇒ 标记改名 `restore.pending.failed-<时刻>`（**不无限重试**），`error` 带原因。
/// 存在性用 metadata 三态：只有 NotFound 算没有；读不出来时报可见错误，不静默当空。
pub fn run_pending_restore() -> Option<RestoreReport> {
    let path = pending_restore_path();
    match std::fs::metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            let why = format!(
                "待恢复标记 {} 此刻读不出来（{e}）：本次启动没有执行恢复，标记保持原样；\
                 请排除占用/权限问题后重启再试",
                path.display()
            );
            tracing::error!("{why}");
            return Some(RestoreReport {
                restored: Vec::new(),
                skipped: Vec::new(),
                snapshot: None,
                error: Some(why),
            });
        }
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        // stat 之后被外部删掉：没有标记，不是故障。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(fail_pending(
                &path,
                format!("{} 读不出来：{e}", path.display()),
            ))
        }
    };
    // 改名归档失败时原位写下的已消费终态：不再触发恢复，顺手清掉残留。
    if text.lines().any(|l| l.trim() == "consumed=1") {
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    "已消费的待恢复标记 {} 清理失败（不影响：不会再恢复）: {e}",
                    path.display()
                );
            }
        }
        return None;
    }
    let stamp = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("stamp="))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if stamp.is_empty() {
        return Some(fail_pending(
            &path,
            format!("{} 里没有 stamp 行，认不出要恢复哪一组", path.display()),
        ));
    }
    // 标记里写着的 `file=` 行就是用户确认那一刻整组的成员清单；非空时逐份核对
    // （老格式标记没带清单，仍按时间戳整组恢复，保持兼容）。
    let expected: Vec<String> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("file="))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let expected = (!expected.is_empty()).then_some(expected);
    match restore_set_expected(&stamp, expected.as_deref()) {
        Ok(mut report) => {
            match consume_pending_marker(&path) {
                Ok(done) => {
                    tracing::info!("待恢复标记已消费：{}", done.display());
                }
                Err(e) => {
                    let why = format!("备份已恢复，但{e}");
                    tracing::error!("{why}");
                    report.error = Some(why);
                }
            }
            tracing::info!(
                "启动时已从备份 {stamp} 恢复 {} 份库；跳过 {} 份",
                report.restored.len(),
                report.skipped.len()
            );
            Some(report)
        }
        Err(e) => {
            tracing::error!("启动时执行待恢复标记失败（{stamp}）：{e}");
            Some(fail_pending(&path, e))
        }
    }
}

/// 成功恢复后把标记置为不再触发恢复的终态：
/// 先改名成唯一的 `.done-…` 归档；改名不成（只读/被占/同步盘）就原位改写为
/// [`PENDING_CONSUMED_BODY`]。两者都失败才交回 Err（调用方把原因挂到报告上）。
pub(super) fn consume_pending_marker_with(
    path: &Path,
    done: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    overwrite: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>,
) -> std::result::Result<PathBuf, String> {
    let rename_err = match rename(path, done) {
        Ok(()) => return Ok(done.to_path_buf()),
        Err(e) => e,
    };
    match overwrite(path, PENDING_CONSUMED_BODY.as_bytes()) {
        Ok(()) => Ok(path.to_path_buf()),
        Err(e) => Err(format!(
            "待恢复标记无法置为已消费：改名为 {} 失败（{rename_err}），原位改写为 consumed=1 也失败（{e}）；\
             标记仍留在 {}，下次启动可能用同一份旧备份再次恢复、覆盖首次恢复后新写入的数据，\
             请手动删除这份 restore.pending",
            done.display(),
            path.display()
        )),
    }
}

fn pending_done_path(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(
        "{PENDING_RESTORE_FILE}.done-{}-{stamp}",
        std::process::id()
    ))
}

fn consume_pending_marker(path: &Path) -> std::result::Result<PathBuf, String> {
    let done = pending_done_path(path);
    consume_pending_marker_with(
        path,
        &done,
        |from, to| std::fs::rename(from, to),
        |at, body| std::fs::write(at, body),
    )
}

/// 失败时把标记改名留档（不删：下次要查"当时想恢复哪一组"就靠它）。
fn fail_pending(path: &Path, why: String) -> RestoreReport {
    let stamp = format!("{}", chrono::Local::now().format("%Y%m%d_%H%M%S"));
    let target = path.with_file_name(format!("{PENDING_RESTORE_FILE}.failed-{stamp}"));
    if let Err(e) = std::fs::rename(path, &target) {
        tracing::error!(
            "待恢复标记改名失败（{e}）：它还在 {}，下次启动还会再试一次",
            path.display()
        );
    }
    RestoreReport {
        restored: Vec::new(),
        skipped: Vec::new(),
        snapshot: None,
        error: Some(why),
    }
}
