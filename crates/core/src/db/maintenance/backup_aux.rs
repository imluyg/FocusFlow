//! 备份范围：附属库与插件状态（从 `db/maintenance/backup.rs` 抽出，逻辑未改）。
//!
//! 附属库按 `focusflow_<名字>.db` 通用发现（不再列清单：新出现的库漏备是「直到要恢复才发现」）；
//! 插件 `state/` 不按停用跳过 —— 两类数据的语义不同，理由在各函数注释里。
//! 目录枚举的「读不出来」按 `collect_dir_entries` 那把尺子交回，不许 `.flatten()` 静默吃掉。
use super::*;

/// 附属数据库：`(库名, 对应插件的文件名 stem, 路径)`。
///
/// **通用发现，不再列清单**（方案 3.8）：数据目录里凡是 `focusflow_<名字>.db` 且不是年度库的，
/// 都算附属库。以前这里是四行硬编码，代价不是"多写四行"而是**新出现的库永远不会被备份**：
/// 插件声明了自己的库、或内置模块换了名字，备份这一头一个字都不报，直到要恢复时才发现没有那一份。
/// 名字与路径都从同一个文件名派生，所以这一份清单与盘上事实不可能各说一套。
///
/// 第二个字段用于判断该插件是否已被停用 —— 停用的插件其库不再被写入，
/// 没必要占用备份轮转名额（可用 `[database] backup_disabled_plugins = true` 强制全量）。
/// 注意这一条**只适用于附属库**：插件的 `state/` 不按停用跳过，理由见
/// [`plugin_state_backup_files`]（两类数据的语义不同）。
/// 目录迭代里"条目读不出来"的计数与第一个原因；成功条目按原序交回。
///
/// `read_dir` 本身失败只挡住开头，**枚举到一半**的条目错误才是隐蔽的那一半：
/// `.flatten()` 把它们静默吃掉，那个文件既不进备份也不进导入清单，而回执照样念「完成」。
/// 备份发现（本文件的附属库/插件状态）与旧目录导入（`migration::list_*`）共用这一把尺子。
pub(crate) fn collect_dir_entries<T>(
    entries: impl Iterator<Item = std::io::Result<T>>,
) -> (Vec<T>, usize, Option<String>) {
    let mut out = Vec::new();
    let mut unreadable = 0usize;
    let mut first_err: Option<String> = None;
    for entry in entries {
        match entry {
            Ok(v) => out.push(v),
            Err(e) => {
                unreadable += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    (out, unreadable, first_err)
}

/// 一次 `metadata` 的三态结局（判据部分，便于用合成错误钉）。
///
/// `is_dir()` / `is_file()` 只答得了两件：是 / 不是。stat 自己失败时它们都回 false，
/// 于是"问不出来"被折成"没有/不是"，而备份回执照样念「完成」。三态分开之后，
/// 问不出来的那一格进 `gaps`（那会让 `Done::is_complete` 为假）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EntryState {
    Dir,
    File,
    /// 在，但既不是目录也不是普通文件（重解析点、设备…）：安静跳过
    Other,
    /// 确认没有（只有 `NotFound` 算）
    Absent,
    /// stat 自己失败：既不是"在"也不是"没有"
    Unreadable(String),
}

/// 判据本体：`Ok` 交回类型、`NotFound` 交回 `Absent`、其余交回 `Unreadable`。
pub(crate) fn entry_state(stat: std::io::Result<std::fs::Metadata>) -> EntryState {
    match stat {
        Ok(m) if m.is_dir() => EntryState::Dir,
        Ok(m) if m.is_file() => EntryState::File,
        Ok(_) => EntryState::Other,
        Err(e) if crate::data_location::is_confirmed_absent(&e) => EntryState::Absent,
        Err(e) => EntryState::Unreadable(e.to_string()),
    }
}

/// 启动自愈/轮转那边的一句话：条目列不出来时点名目录、条数与后果，别静默跳过。
///
/// 与 [`report_entry_gaps`] 的区别只在去向：那边要交回给备份回执，这里只留日志
/// （这一轮没做成的事下次启动/下一轮再试，但"为什么没做"必须能查到）。
pub(crate) fn warn_unreadable_entries(
    what: &str,
    dir: &std::path::Path,
    unreadable: usize,
    first: Option<String>,
    consequence: &str,
) {
    if unreadable == 0 {
        return;
    }
    tracing::warn!(
        "{what}：{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）—— {consequence}",
        dir.display(),
        first.unwrap_or_else(|| "(没带上原因)".to_string())
    );
}

/// 把一次"有 N 个条目列不出来"记进日志，并交回同一句话给备份回执。
///
/// 只写日志不够：`--backup` 挂在计划任务上，收 stdout 的那一份记录是唯一读者，
/// 而"少了一个条目"会让回执照样念「完成」。交回的那句由 `BackupOutcome::Done`
/// 带出去，`is_complete()` 也据此为假。
pub(crate) fn report_entry_gaps(
    what: &str,
    dir: &std::path::Path,
    unreadable: usize,
    first: Option<String>,
) -> Option<String> {
    if unreadable == 0 {
        return None;
    }
    let note = format!(
        "{what}：{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）—— 这些没进本次备份",
        dir.display(),
        first.unwrap_or_else(|| "(没带上原因)".to_string())
    );
    tracing::error!("{note}");
    Some(note)
}

/// 附属库在发现名单里、逐份备份时却不在原位：名单来自目录枚举，进不了名单的才叫
/// "插件没建过库"，所以这一档不是正常态。
pub(crate) fn aux_missing_note(name: &str) -> String {
    format!("{name} 附属库（发现后文件消失，本轮没有备份）")
}

pub(crate) fn auxiliary_db_paths() -> (Vec<(String, String, std::path::PathBuf)>, Option<String>) {
    let dir = paths::data_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(it) => it,
        // 数据目录读不出来 ⇒ 一份附属库都没发现。这不能悄悄过去：本轮"备份成功"
        // 而附属库全没进包，正是这一族最难查的形状（与本文件那句"目录读不出来不交空清单"同源）。
        Err(e) => {
            let note = format!(
                "附属库发现：数据目录读不出来（{}）: {e} —— 本轮没有附属库进备份",
                dir.display()
            );
            tracing::error!("{note}");
            return (Vec::new(), Some(note));
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    let listing_gap = report_entry_gaps("附属库发现", &dir, unreadable, first_err);
    let mut out: Vec<(String, String, std::path::PathBuf)> = entries
        .into_iter()
        .filter_map(|entry| {
            let path = entry.path();
            let name = aux_db_name(&path)?;
            Some((name.clone(), name, path))
        })
        .collect();
    // 顺序按库名稳定：轮转与日志都要能对拍，别让目录返回顺序决定备份顺序
    out.sort_by(|a, b| a.0.cmp(&b.0));
    (out, listing_gap)
}

/// `focusflow_<名字>.db` 里那个"名字"；不是这个形状（含年度库）交 `None`。
///
/// 年度库必须排除：它有自己的那一条备份与轮转流程（按年份分组、异常体检的基线也按它算）。
/// 名字只收字母/数字/下划线且非空 —— `focusflow_.db`、`focusflow_a-b.db` 这种形状不进清单，
/// 因为它们进不了备份文件名那一段（会拼出一个解不回来的名字）。
///
/// 导入侧（`migration::list_aux_dbs`）也读这一把尺子：备份与导入各列一份清单的话，
/// 新出现的库会在其中一侧被静默漏掉。
pub(crate) fn aux_db_name(path: &std::path::Path) -> Option<String> {
    let file = path.file_name()?.to_str()?;
    let stem = file.strip_prefix("focusflow_")?.strip_suffix(".db")?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    if crate::paths::is_year_db_file(path).is_some() {
        return None;
    }
    Some(stem.to_string())
}

/// 解析 `[plugins] disabled`（逗号分隔的插件文件名 stem，与 plugins::manager 同语义）。
pub(crate) fn disabled_plugin_stems(config: &FocusFlowConfig) -> Vec<String> {
    config
        .get_or("plugins", "disabled", "")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 该附属库是否参与本次备份：插件停用时跳过（`force` = 强制全量）。
///
/// 名字对得上两种写法都算停用：库叫 `focusflow_accounting.db` 而插件文件叫
/// `accounting_plugin.lua` 是这批内置模块的既有形状，`mytool.db` / `mytool.lua` 同名单则是
/// 新插件更自然的写法。认不出主人的那个库**照常备份** —— 认不出顶多多占一格轮转名额，
/// 而"停用一次就再也不备份"是丢数据。
pub(crate) fn should_backup_aux(db_name: &str, disabled: &[String], force: bool) -> bool {
    force
        || !disabled
            .iter()
            .any(|stem| stem == db_name || *stem == format!("{db_name}_plugin"))
}

/// 插件运行时数据的通用发现：`data/plugins/state/**` 里的 `.json` 文件。
///
/// 三条口径都写在方案 3.8 上，而且每一条都有反面：
/// - **只扫数据目录** ⇒ `app_dir/plugins/builtin/` 不进备份。那是程序的一部分（重装即恢复、
///   也不许用户改），跟着轮转只会让备份包里存着一份与安装目录争嘴的脚本副本；
///   顺带解决了"安装版 Program Files 不可写"与"备份扫程序目录"两件事。
/// - **停用不跳过**：停用是临时状态，用户重新启用后数据必须还在，而备份轮转只留最近几份 ——
///   跳过几次就真没了。这一条与上面的附属库**故意不同**，两类数据的语义不一样。
/// - 交回 `(插件名, 文件名字段, 路径)`，一个插件有多个运行时文件时各占一格。
///
/// 目录读不出来时交回空清单**并 error 一句**：这一格的缺失不影响主库备份成败，
/// 但不能没声音（与别名快照那一族同一口径）。
pub(crate) fn plugin_state_backup_files() -> (Vec<(String, String, std::path::PathBuf)>, Vec<String>)
{
    let root = paths::plugins_state_dir();
    let entries = match std::fs::read_dir(&root) {
        Ok(it) => it,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), Vec::new()),
        Err(e) => {
            let note = format!(
                "插件状态目录：读不出来（{}）: {e} —— 插件的运行时数据没进本次备份",
                root.display()
            );
            tracing::error!("{note}");
            return (Vec::new(), vec![note]);
        }
    };
    let (entries, unreadable, first_err) = collect_dir_entries(entries);
    let mut gaps: Vec<String> = report_entry_gaps("插件状态目录", &root, unreadable, first_err)
        .into_iter()
        .collect();
    let mut out = Vec::new();
    for entry in entries {
        let dir = entry.path();
        // 三态：只有"确认不是目录"（同名普通文件等）才安静跳过。`is_dir()` 把 stat 的
        // 任何失败都折成"不是目录"，于是这一格到底有没有状态数据没人知道 —— 整轮备份
        // 却会在回执上念「完成」，那个插件的运行时数据一个字都没进包。
        match entry_state(std::fs::metadata(&dir)) {
            EntryState::Dir => {}
            EntryState::Absent | EntryState::File | EntryState::Other => continue,
            EntryState::Unreadable(why) => {
                gaps.push(format!(
                    "插件状态目录里的 {} 问不出来（{why}）—— 这一份没进本次备份",
                    dir.display()
                ));
                continue;
            }
        }
        let stem = match dir.file_name().and_then(|n| n.to_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        let files = match std::fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) => {
                let note = format!(
                    "插件 {stem} 的状态目录：读不出来（{}）: {e} —— 这一份没进本次备份",
                    dir.display()
                );
                tracing::error!("{note}");
                gaps.push(note);
                continue;
            }
        };
        let (files, unreadable, first_err) = collect_dir_entries(files);
        if let Some(note) = report_entry_gaps(
            &format!("插件 {stem} 的状态目录"),
            &dir,
            unreadable,
            first_err,
        ) {
            gaps.push(note);
        }
        for file in files {
            let path = file.path();
            // 扩展名先判（不碰磁盘）；是 .json 才问"在不在"，而这一问同样三态：
            // stat 失败不是"没有这个文件"，它只是"这一次没问到"。
            if path.extension().map(|e| e != "json").unwrap_or(true) {
                continue;
            }
            match entry_state(std::fs::metadata(&path)) {
                EntryState::File => {}
                EntryState::Absent | EntryState::Dir | EntryState::Other => continue,
                EntryState::Unreadable(why) => {
                    gaps.push(format!(
                        "插件 {stem} 的状态文件 {} 问不出来（{why}）—— 这一份没进本次备份",
                        path.display()
                    ));
                    continue;
                }
            }
            let field = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("state")
                .to_string();
            out.push((stem.clone(), field, path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    (out, gaps)
}
