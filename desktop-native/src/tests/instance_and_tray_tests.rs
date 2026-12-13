/// 第二个实例只能投消息，不能跨进程解引用已有窗口的 `GWLP_USERDATA`。
#[test]
fn a_second_instance_posts_a_message_instead_of_touching_the_other_process() {
    let src = super::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let start = prod
        .find("fn already_running() -> Option<HANDLE>")
        .expect("already_running 不见了");
    // O2.3：唤窗那一半拆成了 `wake_existing_instance`，判据要覆盖两个函数体。
    let wake = start
        + prod[start..]
            .find("fn wake_existing_instance()")
            .expect("wake_existing_instance 不见了");
    let wake_end = wake
        + prod[wake..]
            .find("\n}\n")
            .expect("wake_existing_instance 函数体没收尾")
        + 3;
    let body = &prod[start..wake_end];
    assert!(
        body.contains("WM_SECOND_INSTANCE"),
        "新进程没有投唤窗消息：又回到跨进程调 bring_to_front 了"
    );
    assert!(
        body.contains("AllowSetForegroundWindow"),
        "允许已有进程抢前台那一步不见了"
    );
    assert!(
        !body.contains("bring_to_front"),
        "already_running 里出现了 bring_to_front：那是另一个进程的 App 指针"
    );
}

/// 自动验收用的互斥体后缀：设了才动名字（空串也算没设），不设时与从前逐字相同。
#[test]
fn the_acceptance_instance_suffix_only_applies_when_set() {
    use crate::hotkey_tray::instance_name_with_suffix;
    let base = "Global\\FocusFlow.Native.P0.S-1-5-21".to_string();
    assert_eq!(instance_name_with_suffix(base.clone(), None), base);
    assert_eq!(instance_name_with_suffix(base.clone(), Some("")), base);
    assert_eq!(
        instance_name_with_suffix(base.clone(), Some("uiacc")),
        format!("{base}.uiacc")
    );
}

/// 托盘左键是唤窗，不是开菜单；crate 默认两者都会做。
#[test]
fn tray_left_click_does_not_open_the_menu() {
    let src = super::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    assert!(
        prod.contains(".with_menu_on_left_click(false)"),
        "托盘左键会连菜单一起弹出来"
    );
}

/// 设置页任何一次点击都要先放弃"等热键"的录入态（值框那一支随后会重新置位）。
#[test]
fn a_settings_click_drops_the_hotkey_capture() {
    // O1.1：`on_click` 搬到了 `app_click.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod
        .find("if self.view == V_SETTINGS {")
        .expect("设置页点击分支不见了");
    let body = &prod[start..start + 600];
    assert!(
        body.contains("self.capturing = None;"),
        "设置页点击不再清录入态：换分类后下一下按键仍会写进旧行"
    );
}

/// 插件动作后必须清掉旧的勾选与悬停落点；否则筛选/翻页后的删除会带上看不见的 id。
#[test]
fn a_plugin_action_drops_the_invisible_selection() {
    // O1.1：`run_plugin_action` 搬到了 `app_plugins.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    // 夹具已是生产段、换行统一过：`"\n    }\n"` 切函数体照旧能切。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod
        .find("fn run_plugin_action(&mut self, hwnd: HWND, name: &str, action: &str)")
        .expect("run_plugin_action 不见了");
    let body = &prod[start..start + prod[start..].find("\n    }\n").expect("函数体没收尾")];
    assert!(
        body.contains("self.plugin_sel.clear();"),
        "插件动作后没清勾选：筛选/翻页后删除会删到屏幕外的行"
    );
    assert!(
        body.contains("self.pv_targets_key = None;") && body.contains("self.pv_hover = None;"),
        "插件动作后没清悬停落点：同一滚动位重排后高亮会落到旧矩形"
    );
}

/// 「自动压缩（天）」必须有生产调用点；否则设置页上的开关永远不做事。
#[test]
fn the_auto_vacuum_setting_reaches_a_background_thread() {
    // O1.1：那个后台线程随 `App::new` 搬到了 `app_paint.rs`。
    let prod = crate::src_scan_util::prod_src_without_ui();
    assert!(
        prod.contains(".name(\"auto-vacuum\"")
            && prod.contains("maybe_auto_vacuum(auto_vacuum_days)"),
        "自动压缩仍然没有调用方：设置页那一行是假的"
    );
}

/// 关机/注销要走与托盘退出同一条路；否则退出备份和最后一次去抖落盘被系统掐掉。
#[test]
fn system_shutdown_takes_the_exit_backup_path() {
    let prod = crate::src_scan_util::prod_src();
    assert!(prod.contains("WM_QUERYENDSESSION"), "没接关机/注销消息");
    let at = prod
        .find("WM_QUERYENDSESSION =>")
        .expect("关机处理块不见了");
    let body = &prod[at..at + 700];
    assert!(
        body.contains("quit_app(hwnd)"),
        "关机没有走退出那条路：备份与落盘都不会发生"
    );
    assert!(
        body.contains("config::instance().save()"),
        "关机前没有同步保存配置：最后 300ms 的去抖改动会丢"
    );
}
