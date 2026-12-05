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

mod archive;
mod backup;

// 对外仍是 `db::maintenance::*` 这一层路径（其它 crate 在用），公开项在这里转出去；
// 私有助手用 glob 引进来，供本文件余下的代码与 `tests.rs` 的 `use super::*` 使用。
pub use archive::{
    archive_stale_years, archive_year_data, archive_year_range, check_yearly_archive, migrate_v2,
};
pub use backup::{
    backup_database, batch_missed_note, migrate_all_year_device_keys, prune_side_archives,
    start_periodic_backup, sweep_stale_sidecars, BackupOutcome,
};
// 这两项本来就是 `pub(crate)`，`queries/migration/manager/edge_history` 按全路径在用。
use archive::*;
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
