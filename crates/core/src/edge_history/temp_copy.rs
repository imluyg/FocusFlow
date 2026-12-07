//! 系统临时目录里的 Edge 历史副本：随机名副本、删除与启动清扫。
//! 从 `edge_history/mod.rs` 抽出（O1.2 生产段按域拆，逻辑未改）。

use super::*;

/// 复制兜底用的临时副本路径：放系统临时目录 + 随机文件名。
/// 副本包含 Edge 完整浏览记录（URL/标题/时间），不落在程序目录，
/// 且随机名 + 短生命周期把崩溃残留的风险窗口压到最低。
pub(super) fn temp_copy_path() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEMP_COPY_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return p;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "{TEMP_COPY_PREFIX}{}_{nanos}.db",
        std::process::id()
    ))
}

/// 删除副本及其 WAL/SHM 附属文件，回**删不动的那几份**（带系统原因）。
///
/// 副本里是明文浏览记录（URL、标题、时间）。正常路径每一轮兜底都走这里，而
/// `cleanup_stale_copies_once` 一个进程只跑一次、门槛又是一小时 ⇒ 这一份此刻删不动时
/// 没有任何机制会在本次运行里再扫它一遍，只能等下次启动 —— 原先三处 `let _ =`
/// 让这件事在日志里一个字都没有。上面 `SweepReport` 那段立的规矩（"删不动"与"没得删"
/// 必须分开说）当时只落了清扫那半边，正常路径这半边漏下了。
///
/// `NotFound` 不算删不动：那份本来就不在（复制没建成、或只建了主文件没有 sidecar），
/// 把它报成"有一份清不掉"是让假警。
pub(super) fn remove_temp_copy(temp: &std::path::Path) -> Vec<String> {
    let mut stuck: Vec<String> = Vec::new();
    let mut discard = |path: &std::path::Path| {
        if let Err(e) = std::fs::remove_file(path) {
            if !crate::data_location::is_confirmed_absent(&e) {
                stuck.push(format!("{}: {e}", path.display()));
            }
        }
    };
    discard(temp);
    for suffix in ["-wal", "-shm"] {
        discard(&crate::data_location::with_suffix(temp, suffix));
    }
    stuck
}

/// 丢掉副本，并把"哪一份还留在临时目录里"说到日志上（清单原样交回，供用例数）。
///
/// 调用方是快照读取的三条出路（复制没成／查成功／查不动），每一条都不该因为
/// "这只是收尾"就把话咽下去：这一刻留在 `%TEMP%` 里的那份文件比什么都可读。
pub(super) fn discard_temp_copy(temp: &std::path::Path) -> Vec<String> {
    let stuck = remove_temp_copy(temp);
    if !stuck.is_empty() {
        tracing::warn!(
            "有 {} 份 Edge 历史的明文副本删不掉（{}）—— 它会留在系统临时目录里，\
             直到下一次启动的清扫（约一小时后才会再试一次）",
            stuck.len(),
            stuck.join("；")
        );
    }
    stuck
}

/// 副本名里稳定的前缀，供启动时清扫识别。
pub(super) const TEMP_COPY_PREFIX: &str = "focusflow_edge_";

/// 清扫 `%TEMP%` 里残留副本的年龄门槛。
///
/// 一份副本只在 `with_edge_snapshot` 兜底期间存在（毫秒到秒级），留够一个数量级
/// 的余量就不会碰到另一个实例正在用的文件；门槛再短就成了"两个实例互删"。
pub(super) const STALE_TEMP_COPY_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

/// 一次清扫的三种结局，分开交回来。
///
/// 原先这个函数只回一个 `usize`：「目录读不出来」「目录里没有超龄副本」
/// 「有超龄副本但一份都删不动」三件事共用同一个 0，而调用方只在 `> 0` 时说话 ⇒
/// 一份含明文浏览记录的副本可以永远躺在临时目录里，日志一个字都没有。
/// 这条清扫存在的理由恰恰是"那份 History 谁都能读"，所以删不动与没得删必须分开说。
#[derive(Debug, Default)]
pub(super) struct SweepReport {
    /// 真删掉的份数
    pub(super) removed: usize,
    /// 超龄却删不动的副本（带系统原因）：杀软实时扫描、另一个实例握着句柄
    pub(super) stuck: Vec<String>,
    /// 目录本身读不出来的原因；`None` = 读到了
    pub(super) unreadable: Option<String>,
    /// 枚举到一半列不出来的条目：连名字都没有，进不了 `stuck`，但里面可能就有
    /// 一份明文浏览记录副本 —— 这一轮没检查到，必须说出来。
    pub(super) entry_gaps: Vec<String>,
}

/// 删除目录里老于 `max_age` 的 Edge 副本（含 `-wal`/`-shm`）。
///
/// 为什么需要这一条：副本里是**明文浏览记录**，正常路径每次都走 `discard_temp_copy`
/// （它把删不动的那几份说到日志上），
/// 但 release 是 `panic = "abort"`、被任务管理器直接杀也来不及删 —— 那份完整的
/// History 就永久躺在 `%TEMP%`，谁都能读。`dir` 参数是为测试留的：单测扫自己的
/// 临时目录，不去碰系统 `%TEMP%`。
pub(super) fn sweep_stale_temp_copies_in(
    dir: &std::path::Path,
    max_age: std::time::Duration,
) -> SweepReport {
    let mut report = SweepReport::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            report.unreadable = Some(format!("{}: {e}", dir.display()));
            return report;
        }
    };
    let (entries, unreadable, first_err) = crate::db::maintenance::collect_dir_entries(entries);
    if unreadable > 0 {
        report.entry_gaps.push(format!(
            "系统临时目录 {} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        ));
    }
    let now = std::time::SystemTime::now();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(TEMP_COPY_PREFIX) || !name.contains(".db") {
            continue;
        }
        // mtime 读不出来就留着：宁可少删，也不要把一个状态不明的文件删掉
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        // 时钟回拨/未来 mtime → 当作 0 龄，不删
        let age = now
            .duration_since(mtime)
            .unwrap_or(std::time::Duration::ZERO);
        if age <= max_age {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => report.removed += 1,
            Err(e) => report.stuck.push(format!("{name}: {e}")),
        }
    }
    report
}

/// 旧版本曾把副本放在程序目录 `data/_edge_history_temp.db`，
/// 崩溃时会残留明文浏览记录；顺手扫 `%TEMP%` 里本模块留下的副本。
/// 一个进程只跑一次，所以放在每次快照读取的入口，而不是等到真要复制时才清。
pub(super) fn cleanup_stale_copies_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let legacy = paths::data_dir().join("_edge_history_temp.db");
        // 与正常路径同一把尺子：删不动要说出来（NotFound 不算）。原先三处 `let _ =`
        // 让"这份明文浏览记录还在"在日志里一个字都没有，而 ONCE 又要等到下次启动。
        let stuck = remove_temp_copy(&legacy);
        if !stuck.is_empty() {
            tracing::warn!(
                "旧版留在数据目录的 Edge 历史明文副本删不掉（{}）—— \
                 它会一直留着，直到下一次启动的清扫再试",
                stuck.join("；")
            );
        }
        let report = sweep_stale_temp_copies_in(&std::env::temp_dir(), STALE_TEMP_COPY_AGE);
        // 三种结局各说一句：副本里是明文浏览记录，"清不动"和"没得清"必须分得开，
        // 否则这份隐私数据可以一直留着而日志上一个字都没有。
        if let Some(reason) = report.unreadable {
            tracing::warn!(
                "系统临时目录读不出来（{reason}）：上一次异常退出留下的 Edge 历史副本（明文浏览记录）\
                 可能还在那里，这次一份都没清动"
            );
        }
        for gap in &report.entry_gaps {
            tracing::warn!(
                "{gap} —— 这些条目没被检查，里面若有 Edge 历史副本（明文浏览记录）这一轮没清动"
            );
        }
        if !report.stuck.is_empty() {
            tracing::warn!(
                "有 {} 份超龄的 Edge 历史副本删不掉（系统临时目录，内含明文浏览记录）：{} —— \
                 关掉握着这些文件的程序（杀软实时扫描、另一个 FocusFlow 实例）之后再试，或手动删除",
                report.stuck.len(),
                report.stuck.join("；")
            );
        }
        if report.removed > 0 {
            // 说清"为什么会有"，否则用户只看到一句"我删了你临时目录里的东西"
            tracing::warn!(
                "清理了 {} 份上一次异常退出残留的 Edge 历史副本（位于系统临时目录，含明文浏览记录）",
                report.removed
            );
        }
    });
}
