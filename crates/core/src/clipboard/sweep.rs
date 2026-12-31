//! 剪贴板图片/文件的磁盘清理（从 `clipboard/mod.rs` 抽出，逻辑未改）。
//!
//! 三件事：删行时顺手删掉没人再引用的图片、数据目录被搬走后把陈旧绝对路径改回当前根、
//! 启动时扫一遍孤儿图片。判据都写在各函数上 —— 一句话：读不出来就不清理，宁可不删也不误删。

use std::path::PathBuf;

use super::image_codec::{images_dir, thumbs_dir};

// ---------------------------------------------------------------------------
// 图片/文件的磁盘清理
// ---------------------------------------------------------------------------

pub(super) fn collect_item_paths(conn: &rusqlite::Connection, ids: &[i64]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if ids.is_empty() {
        return out;
    }
    let Ok(mut stmt) =
        conn.prepare("SELECT image_path, thumb_path FROM clipboard_items WHERE id=?1")
    else {
        return out;
    };
    for id in ids {
        if let Ok((img, thumb)) = stmt.query_row([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for p in [img, thumb] {
                if !p.is_empty() {
                    out.push(PathBuf::from(p));
                }
            }
        }
    }
    out
}

/// 删掉"已经没有任何一行引用"的图片/缩略图。别的行还指着同一路径时留着（hash 去重下
/// 正常不会发生，但删错就是删掉用户还会再看到的内容）。
pub(super) fn unlink_unreferenced(conn: &rusqlite::Connection, paths: &[PathBuf]) {
    for p in paths {
        let s = p.to_string_lossy().to_string();
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM clipboard_items WHERE image_path=?1 OR thumb_path=?1",
                [&s],
                |r| r.get(0),
            )
            .unwrap_or(1); // 查不动就当还有人用：宁可留下孤儿文件，也不删活的
        if refs == 0 {
            if let Err(e) = std::fs::remove_file(p) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("删除剪贴板图片文件失败（{}）：{e}", p.display());
                }
            }
        }
    }
}

pub(super) fn delete_rows_cleaning_files(
    conn: &rusqlite::Connection,
    ids: &[i64],
) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let paths = collect_item_paths(conn, ids);
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("剪贴板库事务开不起来：{e}"))?;
    let mut n = 0usize;
    for id in ids {
        n += tx
            .execute("DELETE FROM clipboard_items WHERE id=?1", [id])
            .map_err(|e| format!("删除剪贴板条目失败：{e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("提交剪贴板删除失败：{e}"))?;
    unlink_unreferenced(conn, &paths);
    Ok(n)
}

/// 把指向旧数据根的图片/缩略图路径改回当前目录（按行内 `hash` 认文件，不猜）。
///
/// 触发面不止"设置页换数据文件夹"：默认数据根就是程序目录，整个便携目录被搬走也会让
/// 绝对路径全部失效。图片文件名是内容哈希（`{hash}.png`），所以当前目录里能找到同名
/// 文件就一定是同一张；找不到的不动，交给清扫按原规则判断。`file_paths` 是用户自己的
/// 文件，绝不改写。
pub(super) fn repair_stale_image_paths(conn: &rusqlite::Connection) -> rusqlite::Result<usize> {
    let images = images_dir();
    let thumbs = thumbs_dir();
    let tx = conn.unchecked_transaction()?;
    let mut rows: Vec<(i64, String, String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, hash, image_path, thumb_path FROM clipboard_items \
             WHERE image_path<>'' OR thumb_path<>''",
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for row in mapped {
            rows.push(row?);
        }
    }
    let mut fixed = 0usize;
    for (id, hash, image_path, thumb_path) in rows {
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file = format!("{hash}.png");
        if let Some(next) = stale_path_replacement(&image_path, &images, &file) {
            tx.execute(
                "UPDATE clipboard_items SET image_path=?1 WHERE id=?2",
                rusqlite::params![next, id],
            )?;
            fixed += 1;
        }
        if let Some(next) = stale_path_replacement(&thumb_path, &thumbs, &file) {
            tx.execute(
                "UPDATE clipboard_items SET thumb_path=?1 WHERE id=?2",
                rusqlite::params![next, id],
            )?;
            fixed += 1;
        }
    }
    tx.commit()?;
    Ok(fixed)
}

/// 陈旧路径的替换值：已经在当前目录下的不动；当前目录里没有对应文件的也不动。
fn stale_path_replacement(stored: &str, dir: &std::path::Path, file: &str) -> Option<String> {
    if stored.is_empty() {
        return None;
    }
    if std::path::Path::new(stored).parent() == Some(dir) {
        return None;
    }
    let candidate = dir.join(file);
    candidate
        .is_file()
        .then(|| candidate.to_string_lossy().to_string())
}

/// 启动时扫一遍：库还没引用的图片/缩略图删掉（"文件写了、库没写成"那一路的残局）。
///
/// `modified` 在 `now` 之后（系统时钟被回拨）按刚写入保护：`now - modified` 会
/// 报错，不能把报错折成"已经过了十分钟"。与截图清理同一口径。
fn orphan_image_is_fresh(modified: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    now.duration_since(modified)
        .map(|age| age < std::time::Duration::from_secs(600))
        .unwrap_or(true)
}

pub(super) fn sweep_orphan_images(conn: &rusqlite::Connection) {
    let mut referenced = std::collections::HashSet::new();
    // 先证明引用清单**读全了**：读不出来不等于"一条引用都没有"。把它当成空集合，
    // 下面就会把所有十分钟前的图片当作孤儿删掉 —— 库被占住/碰上坏页的那一次启动
    // 会删掉仍被历史引用的截图。宁可不清理，也不误删。
    let read = (|| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(
            "SELECT image_path FROM clipboard_items WHERE image_path<>''
             UNION SELECT thumb_path FROM clipboard_items WHERE thumb_path<>''",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for p in rows {
            referenced.insert(p?);
        }
        Ok(())
    })();
    if let Err(e) = read {
        tracing::warn!(
            "剪贴板图片引用清单读不出来，这一轮跳过孤儿图片清理（宁可不删也不误删）：{e}"
        );
        return;
    }
    for dir in [images_dir(), thumbs_dir()] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if referenced.contains(&path.to_string_lossy().to_string()) {
                continue;
            }
            // 十分钟内的文件可能是另一条链路刚写好、库还没来得及记的那一张。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .is_some_and(|t| orphan_image_is_fresh(t, std::time::SystemTime::now()));
            if fresh {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!("清理没被引用的剪贴板图片：{}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("清理剪贴板图片失败（{}）：{e}", path.display()),
            }
        }
    }
}
