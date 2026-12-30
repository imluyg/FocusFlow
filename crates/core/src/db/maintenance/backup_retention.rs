//! 备份保留策略与轮转（从 `db/maintenance/backup.rs` 抽出，逻辑未改）。
//!
//! 一份库备份的组 = 文件名去掉首尾与尾部时间戳（`edge_history` 与 `edge_visits` 的第一段都是
//! `edge`，按第一段分组会让一个库的轮转删掉另一个库仅存的恢复点）；保留 = 最近 N 份 + 每天/
//! 每周/每月各一份，冻结时只算不删。
use super::*;

/// 保留策略：最近 N 份 + 每天/每周/每月各一份。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RetentionPolicy {
    /// 最近 N 份（近端全留）
    pub(crate) recent: usize,
    pub(crate) daily: usize,
    pub(crate) weekly: usize,
    pub(crate) monthly: usize,
}

impl RetentionPolicy {
    pub(super) fn from_config(config: &FocusFlowConfig) -> Self {
        let get =
            |key: &str, default: i64| config.get_int("database", key, default).max(0) as usize;
        Self {
            // 兼容旧键：max_backups 语义不变（最近 N 份）
            recent: config.get_int("database", "max_backups", 5).max(1) as usize,
            daily: get("backup_keep_daily", 7),
            weekly: get("backup_keep_weekly", 4),
            monthly: get("backup_keep_monthly", 6),
        }
    }
}

/// 一份库备份的轮转分组键：`focusflow_<组>_<YYYYMMDD>_<HHMMSS[mmm]>.db` 去掉首尾与尾部时间戳。
///
/// 不能按第一段分组：`edge_history` 与 `edge_visits` 的第一段都是 `edge`，两个库共用
/// 一套保留名额，一个库的轮转能把另一个库仅存的恢复点删掉。与 [`state_backup_group`]
/// 同一条口径：认不出这个形状交 `None`，宁可这一份不参与轮转，也不要认成别的库的组。
pub(crate) fn backup_group(stem: &str) -> Option<String> {
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() < 3 {
        return None;
    }
    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(is_num(parts[parts.len() - 2]) && is_num(parts[parts.len() - 1])) {
        return None;
    }
    Some(parts[..parts.len() - 2].join("_"))
}

/// 从备份文件名解析日期（`focusflow_{组}_{YYYYMMDD}_{HHMMSS[mmm]}.db`），
/// 解析失败回退文件修改时间。
pub(crate) fn backup_file_date(path: &Path) -> Option<NaiveDate> {
    // 与 [`backup_stamp`] 同一把尺子：从**尾部**取两段。原先是从头部数第 3 段，
    // 组名带下划线的那些（`focusflow_edge_history_{日期}_{时间}.db`）在第 3 段拿到的是
    // "history"，解不开就静默回落到 mtime —— 于是这一组的日/周/月分层桶用的是另一把尺子，
    // 而同一个函数里的年份库/单名附属库用的是文件名尺子。mtime 会被同步盘与复制改写，
    // `backup_stamp` 的注释记的正是这件事。
    if let Some(stamp) = backup_stamp(path) {
        if let Some(date) = stamp.split('_').next() {
            if let Ok(d) = NaiveDate::parse_from_str(date, "%Y%m%d") {
                return Some(d);
            }
        }
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dt: chrono::DateTime<Local> = modified.into();
    Some(dt.date_naive())
}

/// 按桶保留：每桶（天/周/月）只留最新的一份，最多 `max_buckets` 个桶（桶按新→旧取）。
/// `files` 必须已按新→旧排序；已被近端保留的条目跳过（但计入桶去重）。
pub(crate) fn retain_newest_per_bucket(
    files: &[std::path::PathBuf],
    keep: &mut [bool],
    max_buckets: usize,
    bucket_of: impl Fn(&Path) -> Option<String>,
) {
    if max_buckets == 0 {
        return;
    }
    let mut seen: Vec<String> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let Some(bucket) = bucket_of(f.as_path()) else {
            continue;
        };
        if seen.iter().any(|s| s == &bucket) {
            continue;
        }
        if seen.len() >= max_buckets {
            // 桶已按新→旧取满，更旧的桶整体丢弃
            return;
        }
        // 该桶最新的一份：已被近端保留也算（不重复保留，但占用桶名额）
        if !keep[i] {
            keep[i] = true;
        }
        seen.push(bucket);
    }
}

/// 选出要保留的备份（与 `files` 等长，true = 保留）。
///
/// 为什么不做「只留最新 N 份」：一旦异常数据进入统计，之后每次备份都会把它固化，
/// 最新 N 份被依次顶掉 —— 几轮之后就没有任何干净的历史了（按份数轮转时，
/// 开关几次程序就能把 5 个槽位全换一遍）。分层保留保证无论短期备份多密集，
/// 都留着「约 1 天前 / 1 周前 / 1 个月前」的快照。
pub(crate) fn select_retained(files: &[std::path::PathBuf], policy: RetentionPolicy) -> Vec<bool> {
    let mut keep = vec![false; files.len()];
    for k in keep.iter_mut().take(policy.recent.min(files.len())) {
        *k = true;
    }
    // 每天一份
    retain_newest_per_bucket(files, &mut keep, policy.daily, |p| {
        backup_file_date(p).map(|d| d.format("%Y%m%d").to_string())
    });
    // 每周一份（ISO 周）
    retain_newest_per_bucket(files, &mut keep, policy.weekly, |p| {
        backup_file_date(p).map(|d| format!("{}-W{:02}", d.iso_week().year(), d.iso_week().week()))
    });
    // 每月一份
    retain_newest_per_bucket(files, &mut keep, policy.monthly, |p| {
        backup_file_date(p).map(|d| d.format("%Y%m").to_string())
    });
    keep
}

/// backup/ 下现存的异常说明文件，按文件名升序（文件名里的时间戳是
/// `%Y%m%d_%H%M%S%3f`，字典序即时间序）。
pub(crate) fn suspect_notes() -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(paths::backup_dir()) else {
        return Vec::new();
    };
    let mut notes: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with("SUSPECT-") && n.ends_with(".txt")
                })
                .unwrap_or(false)
        })
        .collect();
    notes.sort();
    notes
}

/// 某次备份全部通过校验后，把历史的异常说明清掉。
///
/// 那些文件是设置页红字的来源（界面取最近两份读）。异常只出现过一次、之后每次
/// 备份都干净，红字还挂着就是对着用户说谎，而界面上没有任何东西能把它清掉 ——
/// 只能人肉去 backup/ 删。日志里那条 error 不动，要追溯历史去 logs/。
pub(crate) fn clear_suspect_notes() {
    let notes = suspect_notes();
    if notes.is_empty() {
        return;
    }
    for path in &notes {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!("旧异常说明删除失败 {}: {e}", path.display());
        }
    }
    tracing::info!(
        "本轮备份全部通过校验，已清理 {} 份旧的异常说明（{}）",
        notes.len(),
        paths::backup_dir().display()
    );
}

/// 异常说明文件（`backup/SUSPECT-*.txt`）在**一直不干净**时也只留最近 5 份。
///
/// 轮转原先只认 `.db`，说明文件每检出一次异常就多一份且永不删除 —— 用不了多久
/// backup/ 里就躺着几十份内容重复的说明，真要看的那份反倒被埋在里面。
/// 冻结轮转时也照样清：冻的是**可恢复的备份库**，说明文件不是。
pub(crate) fn rotate_suspect_notes() {
    const KEEP: usize = 5;
    let notes = suspect_notes();
    if notes.len() <= KEEP {
        return;
    }
    for old in notes.iter().take(notes.len() - KEEP) {
        if let Err(e) = std::fs::remove_file(old) {
            tracing::warn!("旧异常说明删除失败 {}: {e}", old.display());
        }
    }
}

/// 按保留策略清理每组的旧备份（同时删掉其 `-wal`/`-shm`）。
///
/// `freeze = true` 时**本次不删任何文件**：异常体检发现数据可疑时用它兜底，
/// 宁可多留旧备份，也不让坏数据把干净的历史顶掉。
/// 分组键是去掉尾部时间戳的整段库名（见 [`backup_group`]）：`focusflow_2026_…` →
/// "2026"、`focusflow_edge_history_…` → "edge_history"。此前按第二段分组取到的是日期，
/// 每天自成一组导致轮转永远删不到旧日期的备份，backup/ 目录无限增长。
/// `protected_stamp` 名下的备份一律不删：恢复流程拍恢复前快照时会传正在恢复的那一组，
/// 那一刻它还在 `backup/` 里，不能被这次快照的轮转挤出去——否则恢复中途失败后
/// 就没有同一份恢复点可重试了。其余调用方传 `None`。
pub(crate) fn rotate_backups(policy: RetentionPolicy, freeze: bool, protected_stamp: Option<&str>) {
    rotate_suspect_notes();
    let mut groups: HashMap<String, Vec<std::path::PathBuf>> = HashMap::new();
    let entries = match std::fs::read_dir(paths::backup_dir()) {
        Ok(it) => it,
        // 与别名那半边同一把尺子：列表读不出来 ⇒ 认不出哪些是旧的 ⇒ 这一轮一份都删不到，
        // 而备份本身照样报成功。不吭声就是"backup/ 无限增长、日志里查不出为什么"
        // —— 那个症状本仓已经归给过另一个原因（分组键取错段），别再把它折进静默分支。
        Err(e) => {
            tracing::warn!(
                "备份轮转跳过：备份目录读不出来（{}）: {e}，旧备份一份都没删",
                paths::backup_dir().display()
            );
            return;
        }
    };
    let dir = paths::backup_dir();
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "备份轮转",
        &dir,
        unreadable,
        first_err,
        "这些备份这一轮不参与轮转，旧的那几份可能多留一轮",
    );
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        // focusflow_2026_20260723_075125.db / focusflow_accounting_20260723_075125.db
        if let Some(stem) = name
            .strip_prefix("focusflow_")
            .and_then(|s| s.strip_suffix(".db"))
        {
            // 分组键是**去掉尾部时间戳的整段库名**，不是第一段：`edge_history` 与
            // `edge_visits` 同属 `edge_*`，按第一段分组会让两个库共用一套保留名额，
            // 一个库的轮转能把另一个库仅存的恢复点删掉。时间戳是 `%Y%m%d_%H%M%S[mmm]`，
            // 尾部两段一定是数字；认不出这个形状就不参与轮转（与 `state_backup_group` 同口径）。
            if let Some(group) = backup_group(stem) {
                groups.entry(group).or_default().push(entry.path());
            }
        }
    }
    for (group, files) in groups.iter_mut() {
        sort_backups_newest_first(files);
        if freeze {
            tracing::warn!(
                "数据异常，冻结轮转：{group} 组保留全部 {} 份备份（未删除）",
                files.len()
            );
            continue;
        }
        let mut keep = select_retained(files, policy);
        if let Some(stamp) = protected_stamp {
            for (i, f) in files.iter().enumerate() {
                if backup_stamp(f).as_deref() == Some(stamp) {
                    keep[i] = true;
                }
            }
        }
        // 「删了几份」要数**真的删掉的**那些：原先先按名单算好 N 再去删，
        // 每条 remove_file 的结果都丢掉 ⇒ 删不掉时这句 debug 说的是"删除 N 份"，
        // 而 backup/ 里那几份还站着、名额也被它们占着。
        let mut removed = 0usize;
        for (i, f) in files.iter().enumerate() {
            if !keep[i] {
                match remove_backup(f) {
                    Ok(()) => removed += 1,
                    Err(e) => tracing::warn!(
                        "轮转：{group} 组这一份该删的旧备份删不掉（{e}），\
                         它还占着名额，backup/ 不会按配置缩小"
                    ),
                }
            }
        }
        if removed > 0 {
            tracing::debug!(
                "轮转：{group} 组删除 {removed} 份旧备份，保留 {} 份",
                files.len() - removed
            );
        }
    }
    cleanup_orphan_incomplete_markers();
}

/// 不完整标记只在同一时间戳还有 `.db` 文件时才有意义。轮转把旧组删光之后，
/// 对应标记也一并收走，避免 `backup/` 里永远堆着指向空组的说明。
fn cleanup_orphan_incomplete_markers() {
    let dir = paths::backup_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(it) => it,
        Err(_) => return,
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    warn_unreadable_entries(
        "不完整备份标记清理",
        &dir,
        unreadable,
        first_err,
        "这些条目不参与清理，对应的旧标记可能多留一轮",
    );
    let mut stamps: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut markers: Vec<(std::path::PathBuf, String)> = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(stamp) = incomplete_marker_stamp(&name) {
            markers.push((entry.path(), stamp));
        } else if name.ends_with(".db") {
            if let Some(stamp) = backup_stamp(&entry.path()) {
                stamps.insert(stamp);
            }
        }
    }
    for (path, stamp) in markers {
        if stamps.contains(&stamp) {
            continue;
        }
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::warn!(
                "不完整备份标记清理失败 {}: {e}（对应时间戳已没有备份库）",
                path.display()
            );
        }
    }
}
