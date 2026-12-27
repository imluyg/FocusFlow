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
mod backup_aux;
mod backup_fingerprint;
mod backup_retention;
mod backup_verify;
mod cleanup;
mod reset;
mod restore;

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
    vacuum_all, vacuum_line, vacuum_path, year_db_files_for_reset, CleanupReport,
    MaintenanceReport,
};
pub use reset::{delete_key_today, heal_daily_consistency, reset_all_data};
pub use restore::{
    list_backup_sets, parse_backup_db_name, pending_restore_path, pending_restore_stamp,
    restore_set, run_pending_restore, stamp_of_backup_file, write_pending_restore, BackupFile,
    BackupSet, RestoreReport, PENDING_RESTORE_FILE,
};
// 这两项本来就是 `pub(crate)`，`queries/migration/manager/edge_history` 按全路径在用。
pub(crate) use archive::migrate_v2_file_result;
use archive::*;
use backup::*;
pub(crate) use backup_aux::*;
pub(crate) use backup_aux::{aux_db_name, collect_dir_entries};
pub(crate) use backup_fingerprint::*;
pub(crate) use backup_retention::*;
use backup_verify::*;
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

/// 暂存明细 `key_log.timestamp`（Unix 秒）→ 本地日序号（`date_key` 同口径）的 SQL 表达式。
///
/// 迁移（`archive::migrate_v2_file`）与按日期清理（`cleanup_old_data`）必须用同一式：
/// 否则清理按一种本地日期口径删、迁移按另一种聚合，边界日的明细会漏删或错桶，
/// 下一次启动又从 key_log 聚回已清理的日期。
pub(crate) const KEY_LOG_LOCAL_DAY_KEY: &str =
    "CAST(julianday(date(timestamp,'unixepoch','localtime')) - 2440587.5 AS INTEGER)";

#[cfg(test)]
mod tests;
