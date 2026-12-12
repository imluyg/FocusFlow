#![allow(unused_imports)]

use super::super::reset::*;
use super::super::*;

/// 生产码源码：`mod.rs` + `archive.rs` + `backup.rs` + `backup_verify.rs` + `cleanup.rs` + `reset.rs` 拼起来
/// （O1.2 把归档域、备份/轮转/指纹、清理/VACUUM、重置/自愈这几大块分文件拆出去了）。
///
/// 两个文件都在 `#[cfg(test)]` 之前收尾，所以各切一刀再拼 —— 扫描口径与拆分前那份
/// 单文件完全一致（拆分前是"整份文件切在 `#[cfg(test)]`"）。
pub(super) fn prod_src() -> String {
    let mut out = String::new();
    for f in [
        include_str!("../mod.rs"),
        include_str!("../archive.rs"),
        include_str!("../backup.rs"),
        include_str!("../backup_fingerprint.rs"),
        include_str!("../backup_retention.rs"),
        include_str!("../backup_aux.rs"),
        include_str!("../backup_verify.rs"),
        include_str!("../cleanup.rs"),
        include_str!("../reset.rs"),
        include_str!("../restore.rs"),
    ] {
        let s = f.replace("\r\n", "\n");
        let cut = s.find("#[cfg(test)]").unwrap_or(s.len());
        out.push_str(&s[..cut]);
        out.push('\n');
    }
    out
}

pub(super) fn ffi_err(code: rusqlite::ErrorCode) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code,
            extended_code: 0,
        },
        None,
    )
}

/// 造一份「目标库已提交、源库还没扣减」的现场：源库一行 `(count, seconds)`，
/// 目标库已经含这批数据、且带着同一份批次标记（＝进程在源库清理前崩掉）。
pub(super) fn stage_committed_archive(
    source_year: i32,
    target_year: i32,
    from: i64,
    to: i64,
    row: (i64, i64),
) -> ArchiveBatch {
    let source_path = paths::year_db_path(source_year);
    let target_path = paths::year_db_path(target_year);
    {
        let conn = connection::open_rw(&source_path).unwrap();
        connection::ensure_schema(&conn, source_year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) VALUES (?1, ?2, ?3)",
            rusqlite::params![from, row.0, row.1],
        )
        .unwrap();
    }
    {
        let conn = connection::open_rw(&target_path).unwrap();
        connection::ensure_schema(&conn, target_year).unwrap();
    }
    let batch = snapshot_archive_range(
        &connection::open_ro(&source_path).unwrap(),
        source_year,
        from,
        to,
    )
    .unwrap();
    {
        let conn = connection::open_rw(&target_path).unwrap();
        conn.execute(
            "ATTACH DATABASE ?1 AS source",
            [source_path.to_str().unwrap()],
        )
        .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) \
             SELECT date_key, count, seconds FROM source.daily_counts \
              WHERE date_key >= ?1 AND date_key < ?2",
            rusqlite::params![from, to],
        )
        .unwrap();
        write_archive_batch(&conn, &batch).unwrap();
        conn.execute_batch("COMMIT; DETACH DATABASE source;")
            .unwrap();
    }
    batch
}

/// backup/ 里有几份备份库（只数 .db，SUSPECT 说明等旁证文件不算）。
pub(super) fn backup_db_count() -> usize {
    std::fs::read_dir(paths::backup_dir())
        .map(|it| {
            it.flatten()
                .filter(|e| {
                    e.path()
                        .file_name()
                        .map(|n| n.to_string_lossy().ends_with(".db"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0)
}

/// 退出时把记下的一批文件恢复可写。
///
/// 必须恢复：临时目录是 `TestAppDir::drop` 删的，留一个只读文件在里头
/// `remove_dir_all` 就会失败 —— 那是本仓测过好几轮的 `%TEMP%` 泄漏路径。
pub(super) struct RestoreWritable(pub(super) Vec<std::path::PathBuf>);

impl Drop for RestoreWritable {
    // clippy 不让 set_readonly(false)：在 Unix 上它会把权限一律设成 0o666 而不是
    // 还原原值。这里只在 Windows 的测试里成对使用（先 true 后 false），且目录本身就是
    // 用完即删的临时程序目录，不存在"误放开别人文件"的口子。
    #[allow(clippy::permissions_set_readonly_false)]
    fn drop(&mut self) {
        for p in &self.0 {
            if let Ok(mut perm) = std::fs::metadata(p).map(|m| m.permissions()) {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
            }
        }
    }
}

/// 某个年度库里那一天在 `daily_counts` 的合计（0 = 那一行不在这套库里）。
pub(super) fn sum_of_day(path: std::path::PathBuf, dk: i64) -> i64 {
    let conn = connection::open_ro(&path).expect("读年度库");
    conn.query_row(
        "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
        [dk],
        |r| r.get(0),
    )
    .unwrap_or(0)
}
