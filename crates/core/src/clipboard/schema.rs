//! 剪贴板库的建表与旧库补列（从 `clipboard/mod.rs` 抽出，逻辑未改）。
//!
//! 没有版本号：只有 `CREATE TABLE IF NOT EXISTS` + 逐列 `ALTER TABLE … ADD COLUMN`，
//! 每列各自判一次，半截迁移下次启动会补完。建完顺手修陈旧图片路径、清孤儿文件（在 `sweep`）。

use super::open;
use super::sweep::{repair_stale_image_paths, sweep_orphan_images};

/// 幂等建表。和另外几块附属库一样：没有版本号，只有 `CREATE TABLE IF NOT EXISTS`。
///
/// v1.2 加了图片/文件那几列：新库直接建全，旧库走 `ensure_item_columns` 的
/// `ALTER TABLE … ADD COLUMN`（每列各自判一次，半截迁移下次启动会补完）。
pub fn init_db() -> anyhow::Result<()> {
    let conn = open().map_err(|e| anyhow::anyhow!("打开剪贴板库失败：{e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clipboard_items (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            content    TEXT    NOT NULL,
            hash       TEXT    NOT NULL,
            source_app TEXT    NOT NULL DEFAULT '',
            copied_at  INTEGER NOT NULL,
            pinned     INTEGER NOT NULL DEFAULT 0,
            byte_len   INTEGER NOT NULL,
            kind       TEXT    NOT NULL DEFAULT 'text',
            image_path TEXT    NOT NULL DEFAULT '',
            thumb_path TEXT    NOT NULL DEFAULT '',
            file_paths TEXT    NOT NULL DEFAULT '',
            width      INTEGER NOT NULL DEFAULT 0,
            height     INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_clip_copied ON clipboard_items(pinned DESC, copied_at DESC);
        CREATE TABLE IF NOT EXISTS clipboard_daily (
            day        TEXT    NOT NULL,
            source_app TEXT    NOT NULL DEFAULT '',
            count      INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (day, source_app)
        );
        CREATE TABLE IF NOT EXISTS clipboard_snippets (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT    NOT NULL,
            content    TEXT    NOT NULL,
            created_at INTEGER NOT NULL,
            use_count  INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    ensure_item_columns(&conn)?;
    ensure_kind_hash_index(&conn)?;
    // 数据目录换过（设置页「更改数据文件夹」或整个便携目录被搬走）时，行里存的绝对路径
    // 仍指向旧根，而图片已随 data/ 整棵复制到新根。先按行内 hash 把陈旧路径改回当前目录，
    // 再清扫 —— 顺序反了会把新根下这些文件当孤儿删掉。
    match repair_stale_image_paths(&conn) {
        Ok(n) if n > 0 => {
            tracing::info!(
                "剪贴板图片路径已按当前数据目录改写 {n} 处（数据目录换过或程序目录被搬走）"
            );
        }
        Ok(_) => {}
        Err(e) => {
            // 与清扫同一条口径：读不出来/改不动就不清理。半截改写后照常清扫会误删。
            tracing::warn!(
                "剪贴板图片路径修不回来（{e}）：这一轮跳过孤儿图片清理，宁可不删也不误删"
            );
            return Ok(());
        }
    }
    sweep_orphan_images(&conn);
    Ok(())
}

/// v1.1 及更早的库只有前七列。补列是 `ALTER TABLE … ADD COLUMN`（自带提交），
/// 所以每列单独判、单独补：任何一列失败都带着原因返回，已经补上的列不会因为
/// 后面失败而被误判成"迁移没跑过"。
fn ensure_item_columns(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    use crate::db::connection::{column_presence, Presence};

    const EXTRA: [(&str, &str); 6] = [
        ("kind", "TEXT NOT NULL DEFAULT 'text'"),
        ("image_path", "TEXT NOT NULL DEFAULT ''"),
        ("thumb_path", "TEXT NOT NULL DEFAULT ''"),
        ("file_paths", "TEXT NOT NULL DEFAULT ''"),
        ("width", "INTEGER NOT NULL DEFAULT 0"),
        ("height", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (name, decl) in EXTRA {
        match column_presence(conn, "clipboard_items", name) {
            Presence::Yes => {}
            Presence::No => {
                conn.execute(
                    &format!("ALTER TABLE clipboard_items ADD COLUMN {name} {decl}"),
                    [],
                )
                .map_err(|e| anyhow::anyhow!("剪贴板迁移：补 {name} 列失败：{e}"))?;
            }
            Presence::Unreadable(why) => {
                // 读不出列清单就不能补列（补错是 duplicate column），但也不能假装这列在：
                // 带着原因失败，调用方会把这层能力关掉并说出来。
                anyhow::bail!("剪贴板迁移：读不出 clipboard_items 有没有 {name} 这一列（{why}）");
            }
        }
    }
    Ok(())
}

fn ensure_kind_hash_index(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_clip_hash;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_clip_hash_kind
         ON clipboard_items(kind, hash);",
    )
    .map_err(|e| anyhow::anyhow!("剪贴板迁移：按类型去重索引失败：{e}"))
}
