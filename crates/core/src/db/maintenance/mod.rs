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
mod cleanup;

// 对外仍是 `db::maintenance::*` 这一层路径（其它 crate 在用），公开项在这里转出去；
// 私有助手用 glob 引进来，供本文件余下的代码与 `tests.rs` 的 `use super::*` 使用。
pub use archive::{
    archive_stale_years, archive_year_data, archive_year_range, check_yearly_archive, migrate_v2,
};
pub use backup::{
    backup_database, batch_missed_note, migrate_all_year_device_keys, prune_side_archives,
    start_periodic_backup, sweep_stale_sidecars, BackupOutcome,
};
pub use cleanup::{
    cleanup_line, cleanup_old_data, last_vacuum_stamp, maybe_auto_vacuum, parse_keep_days,
    vacuum_all, vacuum_line, vacuum_path, CleanupReport, MaintenanceReport,
};
// 这两项本来就是 `pub(crate)`，`queries/migration/manager/edge_history` 按全路径在用。
use archive::*;
use backup::*;
pub(crate) use backup::{aux_db_name, collect_dir_entries};
use cleanup::*;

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
