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

/// 被拒的参数不能在报错前读/生成/改写 `config.ini`：`FocusFlowConfig::load` 结尾会把
/// 补全后的默认键写回文件（原文件读不出来时还会把它改名成 `.corrupt-<ts>`），
/// 与被拒命令「不产生任何副作用」相反。日志目录的创建是 `logger::init_logging`
/// 的既有行为，这里只断言配置与配置派生文件。
#[test]
fn invalid_commands_leave_the_config_file_untouched() {
    let cases: [&[&str]; 4] = [
        &["--stats", "bogus"],
        &["--export", "pdf"],
        &["--no-such-command"],
        &["--rename-device", "   ", "别名"],
    ];
    for (i, args) in cases.iter().enumerate() {
        let scratch = scratch(&format!("config_untouched_{i}"));
        let app_dir = scratch.0.join("app");
        fs::create_dir_all(&app_dir).expect("建隔离程序目录");
        let cfg = app_dir.join("config.ini");
        // 只有一条真正的用户配置：若被 load 改写，它会变成补齐全部默认键的大文件。
        let original = "[database]\nmax_backups = 9\n";
        fs::write(&cfg, original).expect("写一份最小配置");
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
            fs::read_to_string(&cfg).expect("原配置还在"),
            original,
            "{args:?} 被拒后却改写了 config.ini"
        );
        assert_no_config_side_files(&app_dir, args);
    }
}

/// 读不出来的原配置也不许被无效命令改名挪走：那会把用户唯一一份可手工修复的配置变成 `.corrupt-*`，
/// 并生成一份默认 config.ini。
#[test]
fn an_unreadable_config_is_not_renamed_by_an_invalid_command() {
    let scratch = scratch("config_unreadable_untouched");
    let app_dir = scratch.0.join("app");
    fs::create_dir_all(&app_dir).expect("建隔离程序目录");
    let cfg = app_dir.join("config.ini");
    let original = [0xFFu8, 0xFE, 0x00, 0x41];
    fs::write(&cfg, original).expect("写一份读不出来的配置");
    let args = ["--stats", "bogus"];
    let out = Command::new(env!("CARGO_BIN_EXE_focusflow-cli"))
        .args(args)
        .env("FOCUSFLOW_APP_DIR", &app_dir)
        .current_dir(&scratch.0)
        .output()
        .expect("启动已构建的 CLI");
    assert!(!out.status.success(), "应被拒并非 0 退出");
    assert_eq!(
        fs::read(&cfg).expect("原配置还在"),
        original,
        "无效命令把读不出来的原配置改名或覆盖了"
    );
    assert_no_config_side_files(&app_dir, &args);
}

/// 原来没有配置文件时，被拒的参数也不许顺手生成一份默认 config.ini。
#[test]
fn invalid_commands_do_not_create_a_default_config() {
    let scratch = scratch("config_not_created");
    let app_dir = scratch.0.join("app");
    fs::create_dir_all(&app_dir).expect("建隔离程序目录");
    let args = ["--stats", "bogus"];
    let out = Command::new(env!("CARGO_BIN_EXE_focusflow-cli"))
        .args(args)
        .env("FOCUSFLOW_APP_DIR", &app_dir)
        .current_dir(&scratch.0)
        .output()
        .expect("启动已构建的 CLI");
    assert!(!out.status.success(), "应被拒并非 0 退出");
    assert!(
        !app_dir.join("config.ini").exists(),
        "被拒命令不该把默认 config.ini 生成出来"
    );
    assert_no_config_side_files(&app_dir, &args);
}

fn assert_no_config_side_files(app_dir: &Path, args: &[&str]) {
    let names: Vec<String> = fs::read_dir(app_dir)
        .expect("读隔离程序目录")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n == "config.ini.bak" || n.starts_with("config.ini.corrupt-")),
        "{args:?} 被拒后留下了配置派生文件: {names:?}"
    );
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
