//! 参数非法而被拒的 CLI 命令不能在报错前先执行会写库的旧数据迁移。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch(tag: &str) -> Scratch {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time after epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ff_cli_reject_{tag}_{}_{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("创建隔离目录");
    Scratch(path)
}

/// 造一份只有旧版暂存表 `key_log` 的年度库；`migrate_v2` 一跑就会把它聚合并删表。
fn seed_legacy_key_log(app_dir: &Path) -> PathBuf {
    let data = app_dir.join("data");
    fs::create_dir_all(&data).expect("创建数据目录");
    let db = data.join("focusflow_2023.db");
    let conn = focusflow_core::db::connection::open_rw(&db).expect("建旧年度库");
    focusflow_core::db::connection::ensure_staging_table(&conn).expect("建 key_log");
    conn.execute(
        "INSERT INTO key_log (key_name, timestamp) VALUES ('A', 1700000000)",
        [],
    )
    .expect("插一条旧版明细");
    drop(conn);
    db
}

fn key_log_state(db: &Path) -> (bool, i64) {
    let conn = focusflow_core::db::connection::open_ro(db).expect("打开旧年度库");
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='key_log'",
            [],
            |r| r.get(0),
        )
        .expect("查 table 清单");
    let rows = if tables > 0 {
        conn.query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
            .expect("数 key_log")
    } else {
        0
    };
    (tables > 0, rows)
}

#[test]
fn invalid_data_command_arguments_do_not_run_the_legacy_migration() {
    let cases: [&[&str]; 7] = [
        &["--stats", "bogus"],
        &["--devices", "bogus"],
        &["--apps", "bogus"],
        &["--hours", "bogus"],
        &["--device-keys", "bogus"],
        &["--export", "pdf"],
        &["--export", "csv", "bogus"],
    ];
    for (i, args) in cases.iter().enumerate() {
        let scratch = scratch(&format!("side_effects_{i}"));
        let app_dir = scratch.0.join("app");
        let db = seed_legacy_key_log(&app_dir);
        let out = Command::new(env!("CARGO_BIN_EXE_focusflow-cli"))
            .args(*args)
            .env("FOCUSFLOW_APP_DIR", &app_dir)
            .current_dir(&scratch.0)
            .output()
            .expect("启动已构建的 CLI");
        assert!(
            !out.status.success(),
            "{args:?} 应被拒并非 0 退出，实际 {:?}",
            out.status.code()
        );
        assert_eq!(
            key_log_state(&db),
            (true, 1),
            "{args:?} 在报参数错误之前已经执行了 key_log 迁移：旧明细被消费、暂存表被删"
        );
    }
}
