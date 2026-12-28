//! 只读/无效的 CLI 调用不能顺手执行待办数据搬迁并删掉旧目录。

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
    let path = std::env::temp_dir().join(format!("ff_cli_{tag}_{}_{nonce}", std::process::id()));
    fs::create_dir_all(&path).expect("创建隔离目录");
    Scratch(path)
}

fn write_config(app_dir: &Path, old_root: &Path, new_root: &Path) {
    fs::create_dir_all(app_dir).expect("创建程序目录");
    let text = format!(
        "[paths]\ndata_home = {}\ndata_migrate_from = {}\n",
        new_root.display(),
        old_root.display()
    );
    fs::write(app_dir.join("config.ini"), text).expect("写隔离配置");
}

fn seed_pending_migration(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let app_dir = root.join("app");
    let old_root = root.join("old-root");
    let new_root = root.join("new-root");
    let old_db = old_root.join("data").join("focusflow_2026.db");
    fs::create_dir_all(old_db.parent().expect("旧 data 目录的父级")).expect("创建旧数据目录");
    fs::write(&old_db, b"sentinel-old-history").expect("写旧库哨兵");
    write_config(&app_dir, &old_root, &new_root);
    (app_dir, old_db, old_root, new_root)
}

#[test]
fn help_does_not_trigger_a_pending_data_migration() {
    let scratch = scratch("help_migration");
    let (app_dir, old_db, _old_root, new_root) = seed_pending_migration(&scratch.0);
    let out = Command::new(env!("CARGO_BIN_EXE_focusflow-cli"))
        .arg("--help")
        .env("FOCUSFLOW_APP_DIR", &app_dir)
        .current_dir(&scratch.0)
        .output()
        .expect("启动已构建的 CLI");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "--help 应退 0，实际 {:?}; stderr={stderr}",
        out.status.code()
    );
    assert!(
        stdout.contains("用法: focusflow-cli"),
        "应输出用法，实际 stdout={stdout}"
    );
    assert!(
        old_db.is_file(),
        "--help 不得执行待办迁移并删掉旧数据库: {}",
        old_db.display()
    );
    assert_eq!(
        fs::read(&old_db).expect("旧库仍在且可读"),
        b"sentinel-old-history"
    );
    assert!(
        !new_root.join("data").join("focusflow_2026.db").exists(),
        "只读 --help 不该把数据复制到新目录"
    );
    let cfg = fs::read_to_string(app_dir.join("config.ini")).expect("配置仍可读");
    assert!(
        cfg.contains("data_migrate_from"),
        "待搬迁标记应保留给真正会用数据的命令: {cfg}"
    );
}

#[test]
fn typo_missing_and_excess_arguments_do_not_trigger_migration() {
    let cases: [&[&str]; 13] = [
        &["--nope"],
        &["--stats"],
        &["--cleanup"],
        &["--stats", "7", "extra"],
        &["--stats", "bogus"],
        &["--stats-year", "0"],
        &["--cleanup", "0"],
        &["--export", "pdf"],
        &["--rename-device", "", "新名字"],
        &["--rename-device", "   ", "新名字"],
        &["--restore", "not-a-stamp"],
        &["--restore", "missing.db"],
        &["--restore", "outside\\missing.txt"],
    ];
    for (i, args) in cases.iter().enumerate() {
        let scratch = scratch(&format!("bad_args_migration_{i}"));
        let (app_dir, old_db, _old_root, new_root) = seed_pending_migration(&scratch.0);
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
        assert!(
            old_db.is_file(),
            "{args:?} 被拒后旧数据库仍应在: {}",
            old_db.display()
        );
        assert!(
            !new_root.join("data").join("focusflow_2026.db").exists(),
            "{args:?} 不该把数据复制到新目录"
        );
    }
}

#[test]
fn a_valid_data_command_still_runs_the_pending_migration() {
    let scratch = scratch("valid_migration");
    let (app_dir, old_db, old_root, new_root) = seed_pending_migration(&scratch.0);
    let new_db = new_root.join("data").join("focusflow_2026.db");
    let out = Command::new(env!("CARGO_BIN_EXE_focusflow-cli"))
        .arg("--list-backups")
        .env("FOCUSFLOW_APP_DIR", &app_dir)
        .current_dir(&scratch.0)
        .output()
        .expect("启动已构建的 CLI");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "合法的数据命令应正常完成，实际 {:?}; stdout={stdout}; stderr={stderr}",
        out.status.code()
    );
    assert!(
        new_db.is_file(),
        "合法命令必须先完成待办搬迁，新库应在 {}",
        new_db.display()
    );
    assert_eq!(
        fs::read(&new_db).expect("新库可读"),
        b"sentinel-old-history"
    );
    assert!(
        !old_db.exists() && !old_root.join("data").exists(),
        "迁移核对通过后旧数据目录应已收走"
    );
    let cfg = fs::read_to_string(app_dir.join("config.ini")).expect("配置仍可读");
    assert!(
        cfg.lines().all(|line| {
            let t = line.trim_start();
            !t.starts_with("data_migrate_from")
                || t.split_once('=').is_some_and(|(_, v)| v.trim().is_empty())
        }),
        "迁移完成后标记应被清空: {cfg}"
    );
}
