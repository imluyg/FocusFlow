use super::*;

fn write_manifest(
    app: &crate::paths::TestAppDir,
    name: &str,
    value: &serde_json::Value,
) -> PathBuf {
    let dir = app.path().join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    path
}

#[test]
fn missing_manifest_is_an_empty_state_not_an_error() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_missing");
    let path = app.path().join("data").join(MANIFEST_FILE);
    let loaded = load_manifest(&path);
    assert!(!loaded.exists);
    assert!(loaded.entries.is_empty());
    assert!(loaded.problems.is_empty());
}

#[test]
fn manifest_path_is_under_the_current_data_dir() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_path");
    assert_eq!(
        manifest_path(),
        app.path().join("data").join(MANIFEST_FILE),
        "清单必须跟当前数据目录走；缓存路径在切换数据目录后会读错地方"
    );
}

#[test]
fn valid_entries_are_kept_and_bad_ones_do_not_hide_them() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_parse");
    let cwd = app.path().to_string_lossy().into_owned();
    let value = serde_json::json!({
        "scripts": [
            {
                "id": "first-one",
                "name": "第一项",
                "description": "只用于测试的条目",
                "program": "cmd.exe",
                "args": ["/C", "exit 0"],
                "cwd": cwd,
                "confirm": "会影响演示文件",
                "log_dir": cwd,
                "script_dir": cwd
            },
            { "id": "bad id", "name": "空格不是合法 id", "program": "cmd.exe", "cwd": cwd },
            { "id": "relative", "name": "工作目录不能相对", "program": "cmd.exe", "cwd": "relative\\dir" },
            { "id": "first-one", "name": "重复的 id", "program": "cmd.exe", "cwd": cwd }
        ]
    });
    let path = write_manifest(&app, MANIFEST_FILE, &value);
    let loaded = load_manifest(&path);
    assert!(loaded.exists);
    assert_eq!(loaded.entries.len(), 1, "一条坏条目不该让整份清单消失");
    assert_eq!(loaded.entries[0].id, "first-one");
    assert_eq!(loaded.entries[0].args, vec!["/C", "exit 0"]);
    assert_eq!(loaded.entries[0].confirm, "会影响演示文件");
    assert_eq!(
        loaded.problems.len(),
        3,
        "三条坏条目都要有说明: {:?}",
        loaded.problems
    );
    assert!(loaded.problems[0].contains("bad id") || loaded.problems[0].contains("第 2 项"));
    assert!(loaded.problems.iter().any(|p| p.contains("重复")));
}

#[test]
fn malformed_json_or_an_unknown_field_is_reported_instead_of_silently_ignored() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_json");
    let dir = app.path().join("data");
    std::fs::create_dir_all(&dir).unwrap();

    let broken = dir.join("broken.json");
    std::fs::write(&broken, "{ scripts: [ }").unwrap();
    let loaded = load_manifest(&broken);
    assert!(loaded.exists);
    assert!(loaded.entries.is_empty());
    assert!(
        loaded.problems[0].contains("JSON 解析失败"),
        "{:?}",
        loaded.problems
    );

    let typo = dir.join("typo.json");
    std::fs::write(
        &typo,
        "{\"scripts\":[{\"id\":\"x\",\"name\":\"X\",\"program\":\"cmd.exe\",\"cwd\":\"C:\\\\Windows\",\"programm\":\"typo\"}]}",
    )
    .unwrap();
    let loaded = load_manifest(&typo);
    assert!(loaded.entries.is_empty());
    assert!(
        loaded.problems[0].contains("JSON 解析失败"),
        "写错字段名要当场报，不能悄悄当默认值: {:?}",
        loaded.problems
    );
}

/// 一条的**结构**写错（缺必填字段、类型写错、字段名写错）只该废它自己：
/// 旧实现把整份 `scripts` 一次性按 `Vec<ScriptEntry>` 反序列化，一条坏的就让
/// 同清单里合法的脚本一起消失。`valid_entries_are_kept...` 的坏条目都能过 serde，
/// 照不出这一支。
#[test]
fn a_structurally_broken_entry_does_not_hide_the_valid_ones() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_mixed_structure");
    let cwd = app.path().to_string_lossy().into_owned();
    let value = serde_json::json!({
        "scripts": [
            { "id": "good", "name": "好条目", "program": "cmd.exe", "cwd": cwd },
            { "id": "missing-cwd", "name": "缺工作目录", "program": "cmd.exe" },
            { "id": "bad-args", "name": "参数不是数组", "program": "cmd.exe", "args": "/C exit 0", "cwd": cwd },
            { "id": "typo", "name": "字段写错", "programm": "cmd.exe", "cwd": cwd }
        ]
    });
    let path = write_manifest(&app, MANIFEST_FILE, &value);
    let loaded = load_manifest(&path);
    assert_eq!(
        loaded.entries.len(),
        1,
        "合法的同清单条目必须照常可用: {:?}",
        loaded.problems
    );
    assert_eq!(loaded.entries[0].id, "good");
    assert_eq!(loaded.problems.len(), 3, "{:?}", loaded.problems);
    for problem in &loaded.problems {
        assert!(problem.contains("JSON 解析失败"), "{problem}");
        assert!(problem.contains("已忽略"), "{problem}");
    }
    assert!(loaded.problems[0].contains("missing-cwd"));
    assert!(loaded.problems[1].contains("bad-args"));
    assert!(loaded.problems[2].contains("typo"));
}

#[test]
fn empty_scripts_array_is_a_valid_empty_manifest() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_empty");
    let path = write_manifest(&app, MANIFEST_FILE, &serde_json::json!({ "scripts": [] }));
    let loaded = load_manifest(&path);
    assert!(loaded.exists);
    assert!(loaded.entries.is_empty());
    assert!(loaded.problems.is_empty());
}

#[test]
fn utf8_bom_saved_manifest_is_accepted() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_manifest_bom");
    let dir = app.path().join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let cwd = app.path().to_string_lossy().into_owned();
    let value = serde_json::json!({ "scripts": [{
        "id": "one", "name": "一项", "program": "cmd.exe", "cwd": cwd
    }] });
    let path = dir.join(MANIFEST_FILE);
    std::fs::write(
        &path,
        format!("\u{feff}{}", serde_json::to_string(&value).unwrap()),
    )
    .unwrap();
    let loaded = load_manifest(&path);
    assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
    assert_eq!(loaded.entries.len(), 1);
}

#[test]
fn finished_status_reports_the_exit_code_without_claiming_success() {
    let record = RunRecord {
        state: RunState::Exited(Some(0)),
        started_at: "09:00:00".to_string(),
        finished_at: Some("09:00:02".to_string()),
        started: Instant::now(),
    };
    let text = record.status_text();
    assert!(text.contains("已结束"), "{text}");
    assert!(text.contains("退出码 0"), "{text}");
    assert!(!text.contains("成功"), "退出码 0 不等于业务成功: {text}");

    let no_code = RunRecord {
        state: RunState::Exited(None),
        ..record
    };
    assert!(no_code.status_text().contains("退出码 不可用"));
}

#[test]
fn spawn_failure_is_recorded_and_does_not_look_running() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_launcher_spawn_fail");
    let entry = ScriptEntry {
        id: "no-such-program".to_string(),
        name: "不存在的程序".to_string(),
        program: "definitely-no-such-focusflow-script-program.exe".to_string(),
        cwd: app.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut launcher = ScriptLauncher::new();
    assert_eq!(launcher.status_text(&entry.id), "尚未运行");
    let err = launcher
        .start(&entry)
        .expect_err("不存在的程序必须报启动失败");
    assert!(err.contains("启动失败"), "{err}");
    assert!(!launcher.is_running(&entry.id));
    let record = launcher.record(&entry.id).expect("失败也要留下记录");
    assert!(matches!(record.state(), RunState::Failed(_)));
    assert!(launcher.status_text(&entry.id).contains("启动失败"));
}

#[cfg(windows)]
#[test]
fn a_running_child_blocks_a_second_start_and_its_exit_code_is_polled() {
    use std::time::Duration;

    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_launcher_run");
    let entry = ScriptEntry {
        id: "sleep-then-7".to_string(),
        name: "测试子进程".to_string(),
        program: "cmd.exe".to_string(),
        args: vec![
            "/D".to_string(),
            "/C".to_string(),
            "ping -n 2 127.0.0.1 >nul & exit /b 7".to_string(),
        ],
        cwd: app.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut launcher = ScriptLauncher::new();
    launcher.start(&entry).expect("测试子进程应该能启动");
    assert!(launcher.is_running(&entry.id), "子进程还在跑时必须知道");
    assert!(launcher.status_text(&entry.id).contains("运行中"));
    let again = launcher.start(&entry).expect_err("运行中必须拒绝再次启动");
    assert!(again.contains("还在运行"), "{again}");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        launcher.poll();
        if !launcher.is_running(&entry.id) {
            break;
        }
        assert!(Instant::now() < deadline, "测试子进程没有在预算内结束");
        std::thread::sleep(Duration::from_millis(40));
    }
    let record = launcher.record(&entry.id).expect("结束之后记录还在");
    assert_eq!(
        record.state(),
        &RunState::Exited(Some(7)),
        "退出码要原样带回"
    );
    let text = launcher.status_text(&entry.id);
    assert!(
        text.contains("已结束") && text.contains("退出码 7"),
        "{text}"
    );
    assert!(!text.contains("成功"));
}
