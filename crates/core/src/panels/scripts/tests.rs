use super::*;

fn has_heading(view: &PluginView, want: &str) -> bool {
    view.widgets
        .iter()
        .any(|w| matches!(w, Widget::Heading(text) if text == want))
}

fn open_modal(view: &PluginView) -> Option<(&str, &str, &str, &str, &str)> {
    view.widgets.iter().find_map(|w| match w {
        Widget::ModalForm {
            id,
            title,
            submit,
            cancel,
            content,
            open: true,
            ..
        } => Some((
            id.as_str(),
            title.as_str(),
            submit.as_str(),
            cancel.as_str(),
            content.as_str(),
        )),
        _ => None,
    })
}

fn button_ids(view: &PluginView) -> Vec<String> {
    let mut out = Vec::new();
    for w in &view.widgets {
        if let Widget::Row { children } = w {
            for c in children {
                if let Widget::Button { id, disabled, .. } = c {
                    out.push(format!(
                        "{id}|{}",
                        if *disabled { "disabled" } else { "enabled" }
                    ));
                }
            }
        }
    }
    out
}

#[test]
fn missing_manifest_renders_the_empty_state() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_panel_empty");
    let mut panel = ScriptsPanel::with_manifest(app.path().join("data").join("scripts.json"));
    let view = panel.view();
    assert_eq!(view.title, "脚本");
    assert!(has_heading(&view, "还没有登记脚本"));
    assert!(view
        .widgets
        .iter()
        .any(|w| matches!(w, Widget::TextArea(text)
        if text.contains("data/scripts.json") && text.contains("不会进入版本库"))));
    assert!(
        button_ids(&view).is_empty(),
        "找不到条目时不该凭空出现运行按钮"
    );
}

#[test]
fn running_needs_a_click_plus_a_confirmation_and_then_tracks_the_child() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_panel_run");
    let data = app.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let cwd = app.path().to_string_lossy().into_owned();
    let log_dir = app.path().join("logs");
    let path = data.join("scripts.json");
    let manifest = serde_json::json!({
        "scripts": [{
            "id": "demo",
            "name": "演示条目",
            "description": "只用于测试的本地条目",
            "program": "cmd.exe",
            "args": ["/D", "/C", "exit 0"],
            "cwd": cwd,
            "confirm": "只用于测试的确认说明",
            "log_dir": log_dir.to_string_lossy(),
            "script_dir": cwd
        }]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    let mut panel = ScriptsPanel::with_manifest(path);

    let view = panel.view();
    assert!(has_heading(&view, "演示条目"));
    assert!(view.widgets.iter().any(|w| matches!(w,
        Widget::KeyValue(k, v) if k == "状态" && v == "尚未运行")));
    assert_eq!(
        button_ids(&view),
        vec![
            "run:demo|enabled".to_string(),
            "open_log:demo|enabled".to_string(),
            "open_dir:demo|enabled".to_string(),
        ]
    );
    assert!(open_modal(&view).is_none(), "还没点运行，不该先弹确认框");

    panel.action("run:demo");
    let view = panel.view();
    let (id, title, submit, cancel, content) = open_modal(&view).expect("点运行必须先弹确认框");
    assert_eq!(id, "confirm_run");
    assert!(title.contains("演示条目"), "{title}");
    assert!(content.contains("只用于测试的确认说明"), "{content}");
    assert!(content.contains("不代表脚本内部每一步都成功"), "{content}");
    assert_eq!((submit, cancel), ("confirm_run", "cancel_run"));
    assert!(
        panel.launcher.record("demo").is_none(),
        "确认之前一个进程都不该起"
    );

    panel.action("cancel_run");
    let view = panel.view();
    assert!(open_modal(&view).is_none(), "取消要收起确认框");
    assert!(
        panel.launcher.record("demo").is_none(),
        "取消绝不能偷偷启动"
    );

    panel.action("run:demo");
    panel.action("confirm_run");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let view = panel.view();
        assert!(open_modal(&view).is_none(), "确认后弹窗要收起");
        if !panel.launcher.is_running("demo") {
            break;
        }
        // 运行中：运行按钮必须禁用，状态要写「运行中」。
        assert!(
            button_ids(&view).contains(&"run:demo|disabled".to_string()),
            "运行中按钮没禁用"
        );
        assert!(view.widgets.iter().any(|w| matches!(w,
            Widget::KeyValue(k, v) if k == "状态" && v.contains("运行中"))));
        assert!(
            std::time::Instant::now() < deadline,
            "测试子进程没有在预算内结束"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    let view = panel.view();
    assert!(
        button_ids(&view).contains(&"run:demo|enabled".to_string()),
        "进程结束后按钮要恢复"
    );
    assert!(view.widgets.iter().any(|w| matches!(w,
        Widget::KeyValue(k, v) if k == "状态" && v.contains("已结束") && v.contains("退出码 0"))));
    assert!(!view.widgets.iter().any(|w| matches!(w,
        Widget::KeyValue(k, v) if k == "状态" && v.contains("成功"))));
}

#[test]
fn manifest_problems_show_without_hiding_valid_entries_and_a_removed_entry_drops_the_prompt() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_panel_problems");
    let data = app.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let cwd = app.path().to_string_lossy().into_owned();
    let path = data.join("scripts.json");
    let valid = serde_json::json!({
        "id": "demo",
        "name": "演示条目",
        "program": "cmd.exe",
        "args": ["/D", "/C", "exit 0"],
        "cwd": cwd,
        "log_dir": app.path().join("missing-logs").to_string_lossy()
    });
    let manifest = serde_json::json!({ "scripts": [
        valid,
        { "id": "bad id", "name": "坏条目", "program": "cmd.exe", "cwd": cwd }
    ] });
    std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    let mut panel = ScriptsPanel::with_manifest(path.clone());
    let view = panel.view();
    assert!(has_heading(&view, "演示条目"));
    assert!(view
        .widgets
        .iter()
        .any(|w| matches!(w, Widget::TextArea(text)
        if text.contains("清单里有些内容没被接受") && text.contains("bad id"))));

    // 日志目录不存在：点开只给说明，不假装已经打开。
    panel.action("open_log:demo");
    let view = panel.view();
    assert!(view.widgets.iter().any(|w| matches!(w, Widget::Label(text)
        if text.contains("日志目录不存在"))));

    // 弹出确认框后把条目从清单里删掉：视图刷新要把确认框收起，确认动作不能再启动旧条目。
    panel.action("run:demo");
    assert!(open_modal(&panel.view()).is_some());
    let now_empty = serde_json::json!({ "scripts": [] });
    std::fs::write(&path, serde_json::to_string_pretty(&now_empty).unwrap()).unwrap();
    // 在下次 500ms 刷新之前就点确认：动作自己会重读清单，发现条目已不在，不启动并给说明。
    panel.action("confirm_run");
    let view = panel.view();
    assert!(open_modal(&view).is_none());
    assert!(has_heading(&view, "清单里还没有可用的脚本"));
    assert!(view.widgets.iter().any(|w| matches!(w, Widget::Label(text)
        if text.contains("清单已经变化"))));
    assert!(panel.launcher.record("demo").is_none());
}

#[test]
fn closing_the_panel_cancels_a_pending_confirmation_and_clears_notices() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("scripts_panel_closed");
    let data = app.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let cwd = app.path().to_string_lossy().into_owned();
    let path = data.join("scripts.json");
    let manifest = serde_json::json!({ "scripts": [{
        "id": "demo", "name": "演示条目", "program": "cmd.exe", "cwd": cwd
    }] });
    std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    let mut panel = ScriptsPanel::with_manifest(path);
    panel.action("run:demo");
    assert!(open_modal(&panel.view()).is_some());
    panel.action(PANEL_CLOSED);
    let view = panel.view();
    assert!(open_modal(&view).is_none(), "关面板要清掉悬着的确认框");
    assert!(panel.launcher.record("demo").is_none());
}
