/// 「打开数据目录」这个按钮不许自己起 Explorer。
///
/// 症状只在 `data_home` 写成正斜杠形式时露出来（README 里就那么写着，core 也一路容忍）：
/// `explorer C:/…` 开出来的是「文档」，不报错、不提示，日志还写着「打开数据目录：C:/…」，
/// 于是用户以为数据在文档里。本机 2026-10-30 实测三种写法，只有反斜杠那一版开到目标。
/// 斜杠与引号那把尺子在 `focusflow_core::reveal` 里已经有一份了，这里只许调用。
#[test]
fn the_data_dir_button_reuses_the_explorer_ruler() {
    // O1.1：`open_data_dir` 搬到了 `app_misc.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let body = &prod[prod
        .find("fn open_data_dir(")
        .expect("open_data_dir 不见了")..];
    let body = &body[..body
        .find("\n    }")
        .expect("open_data_dir 的函数体结束不见了")];
    assert!(
        body.contains("reveal::open_dir("),
        "「打开数据目录」不再走 core 那把斜杠尺子: {body}"
    );
    assert!(
        !body.contains("Command::new(\"explorer\")"),
        "这里又自己起了一次 Explorer：斜杠与引号的规矩从此有两份"
    );
}

/// 「打开数据目录」与「还原设备名」失败不能只写日志：界面必须把原因写进
/// `self.status`（打不开已命中警告「打不开」；设备名没有还原也要进警告口径）。
#[test]
fn data_dir_and_restore_alias_failures_reach_the_status_bar() {
    use crate::hotkey_tray::status_is_warning;
    assert!(status_is_warning("打不开数据目录：拒绝访问"));
    assert!(status_is_warning(
        "设备名没有还原：设备别名文件此刻读不出来"
    ));
    assert!(!status_is_warning("设备名已还原"));
    assert!(!status_is_warning("已打开数据目录：E:\\data"));

    let prod = crate::src_scan_util::prod_src_without_ui();
    let misc = &prod[prod
        .find("fn open_data_dir(")
        .expect("open_data_dir 不见了")..];
    let open = &misc[..misc
        .find("pub(crate) fn restore_device(")
        .expect("open_data_dir 收尾不见了")];
    let open_code: String = open
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        open_code.contains("fn open_data_dir(&mut self, hwnd: HWND)")
            && open_code.contains("打不开数据目录：{e}")
            && open_code.contains("self.status = Some(msg)")
            && open_code.contains("InvalidateRect(Some(hwnd), None, false)"),
        "open_data_dir 失败又只写日志/不重画，界面点击后毫无反馈"
    );
    let restore = &misc[misc.find("pub(crate) fn restore_device(").unwrap()..];
    let restore = &restore[..restore
        .find("pub(crate) fn make_weekly_report(")
        .expect("restore_device 收尾不见了")];
    let restore_code: String = restore
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        restore_code.contains("设备名没有还原：{e}")
            && restore_code.contains("self.status = Some(msg)"),
        "restore_device 失败只 tracing_note：老设备名还在，用户看不到为什么没还原"
    );
    let prod_all = crate::src_scan_util::prod_src_without_ui();
    assert!(
        prod_all.contains("SItem::Basic(Basic::DataDir) => self.open_data_dir(hwnd)"),
        "设置页打开数据目录调用没把窗口句柄传进来（失败无法重画状态栏）"
    );
}
