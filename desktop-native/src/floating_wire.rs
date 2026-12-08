//! 悬浮窗接线与退出/主题开关（从 `main.rs` 抽出，逻辑未改）。
//!
//! 快照发布给悬浮卡、开关悬浮窗、切主题、退出、`tracing_note` 与日志轮转 —— 这一层只做「接线」，
//! 真正的实现分别在 `floating`、`ui`、`core::logger`。
use crate::*;

// ===== 悬浮窗接线 =====

/// 把快照里"悬浮窗要看的那两格"推给卡片线程；速度由卡片自己读 `collect::cpm()`。
pub(crate) fn publish_floating(snap: &Snapshot) {
    floating::publish(floating::Live {
        today: snap.today,
        today_unreadable: snap.today_unreadable,
        duration_sec: snap.today_app_seconds,
        duration_unreadable: snap.today_app_unreadable,
    });
}

/// 显示/隐藏悬浮窗 —— 托盘菜单与设置页那一行共用的**唯一**入口。
///
/// 写的是 `[floating] enabled`，所以"关掉"能跨重启记住；但**不要求重启**：
/// 开关这一下就把卡片显示/藏起来（与旧版同一个口径）。
///
/// ⚠ 「能跨重启记住」这句以前只是承诺：写盘走 `config::set`，它恒回 `Ok(())`（真写的是
/// 另一头的去抖线程），落没落成这里问不出来，而去抖线程死了以后**每一次**改动都不落盘。
/// 现在走 `set_now` 当场验一次，结局拼进交回的那句状态话（`config_write_note`）。
/// 交回给状态行那一句话，说的是"屏上真出现的状态"：显示那一步没成就不念"显示"。
pub(crate) fn toggle_floating(main: HWND, want: Option<bool>) -> String {
    let want = want.unwrap_or(!floating::is_visible());
    let cfg = focusflow_core::config::instance();
    let note = config_write_note(
        "悬浮窗开关",
        cfg.set_now("floating", "enabled", if want { "true" } else { "false" }),
    );
    if want && !floating::is_alive() {
        // 线程第一次就没起来（或已经关掉）时，再点一次要真的能起回来。
        if let Err(e) = floating::spawn(main) {
            let msg = format!("悬浮窗起不来：{e}{note}");
            tracing_note(&msg);
            return msg;
        }
    }
    let _ = floating::set_visible(want);
    let msg = format!(
        "悬浮窗：{}{note}",
        if floating::is_visible() {
            "显示"
        } else {
            "隐藏"
        }
    );
    tracing_note(&msg);
    msg
}

/// 深色 / 浅色切换（设置页那一行）。写 `[gui] theme`，当下重画，悬浮窗也立刻换色。
///
/// 与 [`toggle_floating`] 同一口径：当场落盘、把结局拼进交回的那句状态话（这一项重启后
/// 才生效的项另说，屏上念的是本次运行里的样子）。
pub(crate) fn toggle_theme(hwnd: HWND) -> String {
    let next = if theme_name().trim() == "dark" {
        "light"
    } else {
        "dark"
    };
    let cfg = focusflow_core::config::instance();
    let msg = format!(
        "主题已切换：{next}{}",
        config_write_note("主题", cfg.set_now("gui", "theme", next))
    );
    // 标题栏是非客户区，不归 D2D 管：深浅得单独告诉 DWM 一次。
    apply_title_theme(hwnd);
    // 悬浮窗自己每秒重读配置，这里催一帧让它当场变色（与主界面同一刻）。
    floating::refresh();
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    tracing_note(&msg);
    msg
}

/// 退出：托盘菜单与验收消息共用这一条。顺序有讲究 —— 先收卡片，再停采集并落库
/// （`collect::shutdown` 里是 flush → stop writer → backup_on_exit），最后才销毁主窗口。
///
/// 收尾还要显式 `logger::shutdown()`：日志走的是 non_blocking 通道，那个 `WorkerGuard`
/// 躺在 static 里不会自己析构，**退出前最后那几条（数据库已关闭、退出备份成没成）
/// 过去每次都留在缓冲区里没了**。CLI 那条路早就显式收（`crates/cli/src/main.rs` 里
/// 写着同样的理由），原生端当时漏了 —— 而排查崩溃与"退出没退干净"靠的正是日志的尾巴。
pub(crate) fn quit_app(hwnd: HWND) {
    // 插件存储是按 300ms 去抖落盘的：最后一次改动可能还停在内存里。退出前先把它们问一次，
    // 顺序不能反 —— 后面那句退出备份要把盘上的那份收进包里，内存里有而盘上没有，
    // 收进去的就是旧的那一份（用户看到的症状是"刚存的一条没了"）。
    for why in focusflow_core::plugins::plugin_store::flush_all() {
        tracing_note(&format!("退出前插件存储没落盘：{why}"));
    }
    // 台账那份同一个理由：常驻插件退出时不走卸载那条路，而 `health.json` 就是为了
    // "重启之后还查得到这一场跑了什么、坏在哪"。也要排在退出备份之前 —— `plugins/state/`
    // 会一起收进备份包，内存里有而盘上没有的，收进去的就是旧的那一份。
    for why in focusflow_core::plugins::plugin_health::flush_all() {
        tracing_note(&format!("退出前插件台账没落盘：{why}"));
    }
    // 最后补一次几何：拖完最后一下马上退出、最大化之后直接退出，都不经过 `WM_EXITSIZEMOVE`。
    save_main_geometry(hwnd);
    clipboard_popup::destroy();
    floating::shutdown();
    collect::shutdown(focusflow_core::config::instance());
    focusflow_core::logger::shutdown();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// GUI 的诊断日志（没有控制台时的"留一份现场"）。
///
/// 它不是结构性日志：那份按天滚在 `logs/` 下、带时间戳与级别（`logger::init_logging`，
/// 保留最近 4 个文件）。这一份落在**进程当前目录**（快捷方式起始位置正常时就是程序目录），
/// 内容是心跳、点击、截图事件这类原始流水，给现场排查用。
///
/// **默认关**，开关是设置页「高级 → 诊断日志」（`[gui] trace_log`）：读点就是这里，
/// 改完下一行立刻生效。关着时一行都不写 —— 它是排查用的，不是产品功能。
///
/// 体积有上限：超过 `MAX_LOG_BYTES` 就把当前内容挪成 `focusflow.log.1`（覆盖上一份），
/// 再从空文件写起 —— 总量最多两倍。没有这道闸时它是纯追加的：心跳每 5 秒一行、插件攒批
/// 最多每 10 秒一行，一台常开的机器一天一二百 KB，几个月就是几 MB，而且没人会去删。
pub(crate) fn tracing_note(msg: &str) {
    use std::io::Write;
    if !focusflow_core::config::instance().get_bool("gui", "trace_log", false) {
        return;
    }
    /// 单文件上限：512 KiB 装得下约一天半的心跳与事件（心跳约 13 KB/小时）。
    const MAX_LOG_BYTES: u64 = 512 * 1024;
    // 多个线程都会写（UI / 截图 / 悬浮窗 / 采集）：轮转期间必须互斥，否则一个线程刚把
    // 文件改名，另一个还拿着旧句柄往"已经挪走"的那份里写 —— 新文件反而少了这一段。
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::path::Path::new("focusflow.log");
    rotate_log_if_oversized(path, std::path::Path::new("focusflow.log.1"), MAX_LOG_BYTES);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

/// 超过上限就把 `path` 挪成 `rotated`（覆盖旧的）；挪不动就原地截断。
/// 两种结局都保证下一行从空文件写起，不再无限长。返回是否真的轮转过（测试用）。
pub(crate) fn rotate_log_if_oversized(
    path: &std::path::Path,
    rotated: &std::path::Path,
    max_bytes: u64,
) -> bool {
    let oversized = std::fs::metadata(path)
        .map(|m| m.len() >= max_bytes)
        .unwrap_or(false);
    if !oversized {
        return false;
    }
    match std::fs::remove_file(rotated) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            // 旧备份删不掉（被占用/是个目录）：这次改不了名，先原地截断。
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path);
            return true;
        }
    }
    if std::fs::rename(path, rotated).is_err() {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path);
    }
    true
}
