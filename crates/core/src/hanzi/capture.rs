//! Windows 汉字上屏采集线程（UI Automation 文本差分 + 键盘信号）。
//!
//! 线程模型：组合根在键鼠监听起来之后调用 super::start；本线程独占一份
//! IUIAutomation（STA COM，循环里泵消息），把焦点编辑控件当前段落的文本逐拍卷进来。
//! 与键鼠链路共用同一份 PauseFlag：暂停时不再读文本/不计数，恢复后重建基线。
//!
//! 这里不存原文：段落文本只在调用栈与本线程的 ParagraphTracker 上一拍缓存里存在，
//! 差分出新增汉字数之后立刻丢掉；落库（store::record_count）只收整数。
//!
//! 轮询节奏：有普通键入键活动（或粘贴/剪贴板刚动过）时约 60ms 一拍；
//! 空闲时不再定频轮询 UIA —— 等待被键入/粘贴手势（`input::note_press`）、
//! 剪贴板变化（`clipboard/win.rs`）与暂停/恢复（`listener::set_paused`）叫醒，
//! 心跳最长 500ms 刷一次；焦点/文本/跳过原因的空闲复查是每 3 秒一次，
//! 页面上的「最近一次成功读取」不会停更，也不拿旧状态冒充当前状态。
//! 活跃窗口由 `input::snapshot` 的按键时刻决定，叫醒只影响响应速度、不改变计数口径。
//!
//! 权限提醒：调用方的进程完整性级别不能低于目标应用，否则 UIA 只会返回 HWND 代理树、
//! 读不到 TextPattern，表现就是状态 Active 但永远 0 字。正式安装的 FocusFlow 以普通
//! 用户权限（中型完整性）运行；自动化冒烟时若把 exe 放在低完整性目录里运行要留意这一点。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRange, TextPatternRangeEndpoint_Start,
    TextUnit_Paragraph, UIA_TextPattern2Id, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

use super::gate::{KeySignals, ParagraphTracker};
use super::input;
use super::store;
use super::{
    health_counted, health_heartbeat, health_ime_counted, health_ime_enabled, health_read_ok,
    health_skip, reset_capture_health, set_capture_status, CaptureSkip, CaptureStatus,
};
use crate::listener::PauseFlag;

/// 单个段落最多读这么多 UTF-16 码元；再长就这一拍不适用（不读半截做差分，免得把
/// 被截掉的后半段误当删除/插入）。常见聊天框、笔记段落远小于这个量级。
const MAX_PARAGRAPH_UNITS: usize = 32_768;

/// 最近一次按下普通键入键之后多久内保持「活跃轮询」：
/// 至少覆盖 gate::TYPING_FRESH_MS 加 UIA 出文字 / 按键到提交的余量。
const ACTIVE_WINDOW_MS: u64 = 3_000;

/// 剪贴板序号变过多久内仍按「刚动过剪贴板」对待（粘贴判定用）。
const CLIPBOARD_PASTE_WINDOW_MS: u64 = 1_000;

/// 空闲时复查焦点/段落/跳过原因的最长间隔。
/// 心跳不跟它绑定：下面 `IDLE_TICK` 更短，健康度仍每 500ms 刷新，不会误报卡住。
const IDLE_TEXT_REFRESH_MS: u64 = 3_000;

/// 活跃 / 空闲两档轮询间隔。
const ACTIVE_TICK: Duration = Duration::from_millis(60);
/// 空闲时只等事件或到点：到点先刷心跳；只有 `read_due` 到期的拍才碰 UIA。
const IDLE_TICK: Duration = Duration::from_millis(500);
const PAUSED_TICK: Duration = Duration::from_millis(120);

/// 新建一个 auto-reset 的唤醒事件。失败返回 `None`，等待侧退回只看消息队列的超时等待。
pub(super) fn new_wake_event() -> Option<HANDLE> {
    unsafe { CreateEventW(None, false, false, PCWSTR::null()).ok() }
}

/// 进程内唯一的事件句柄。存成 isize 过 `OnceLock`，避免 HANDLE 的线程约束。
fn global_wake_event() -> Option<HANDLE> {
    static EVENT: OnceLock<isize> = OnceLock::new();
    let raw = *EVENT.get_or_init(|| new_wake_event().map_or(0, |h| h.0 as isize));
    (raw != 0).then_some(HANDLE(raw as *mut core::ffi::c_void))
}

/// 叫醒汉字采集线程：键入 / 粘贴手势 / 剪贴板变化 / 暂停恢复 / 退出时调用。
///
/// 只 signal 一个事件，不保存任何按键或文本；采集线程醒来后照旧读原子信号决定口径。
pub(crate) fn wake() {
    if let Some(event) = global_wake_event() {
        let _ = unsafe { SetEvent(event) };
    }
}

struct CaptureHandle {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn handle_slot() -> &'static Mutex<Option<CaptureHandle>> {
    static SLOT: OnceLock<Mutex<Option<CaptureHandle>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 启动采集线程（幂等；上一个线程若已自行结束则允许重新起一条）。
pub(crate) fn start(paused: PauseFlag) -> Result<(), String> {
    let mut guard = handle_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = guard.as_ref() {
        if !h.finished.load(Ordering::SeqCst) {
            return Ok(());
        }
    }
    // 清掉上一个已结束线程的句柄（若在）。
    guard.take();
    let stop = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let stop_for_thread = Arc::clone(&stop);
    let finished_for_thread = Arc::clone(&finished);
    let path = store::db_path();
    let spawned = thread::Builder::new()
        .name("hanzi-capture".into())
        .spawn(move || {
            // 正常关闭由 shutdown() 置 NotStarted，起不来/写失败的分支自己置 Unavailable；
            // 只有「没被要求停、状态却还停在 Active/Paused」的退出（如恐慌展开）才补一句。
            struct FinishGuard {
                finished: Arc<AtomicBool>,
                stop: Arc<AtomicBool>,
            }
            impl Drop for FinishGuard {
                fn drop(&mut self) {
                    self.finished.store(true, Ordering::SeqCst);
                    if !self.stop.load(Ordering::SeqCst)
                        && matches!(
                            super::capture_status(),
                            CaptureStatus::Active | CaptureStatus::Paused
                        )
                    {
                        set_capture_status(CaptureStatus::Unavailable(
                            "汉字采集线程意外退出".to_string(),
                        ));
                    }
                }
            }
            let _finish = FinishGuard {
                finished: finished_for_thread,
                stop: Arc::clone(&stop_for_thread),
            };
            capture_main(paused, stop_for_thread, path);
        });
    let thread = match spawned {
        Ok(t) => t,
        Err(e) => {
            let why = format!("汉字采集线程起不来：{e}");
            set_capture_status(CaptureStatus::Unavailable(why.clone()));
            return Err(why);
        }
    };
    *guard = Some(CaptureHandle {
        stop,
        finished,
        thread: Some(thread),
    });
    Ok(())
}

/// 收尾：置停止位并等线程退出（最多等约 1.2 秒，避免目标应用 UIA 卡住拖死退出）。
///
/// 每次上屏的计数已经单条提交，这里不需要再刷盘；只保证退出备份开始前采集已停。
pub(crate) fn shutdown() {
    let taken = handle_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(mut h) = taken {
        h.stop.store(true, Ordering::SeqCst);
        // 空闲等待现在是事件驱动的：不叫醒就得等到 1 秒超时，逼近这里的 1.2 秒收尾上限。
        wake();
        let deadline = Instant::now() + Duration::from_millis(1_200);
        while !h.finished.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if h.finished.load(Ordering::SeqCst) {
            if let Some(t) = h.thread.take() {
                let _ = t.join();
            }
        } else {
            tracing::warn!(
                "汉字采集线程收尾超时（可能在等某个应用的 UIA 调用返回），本次退出不再等它"
            );
        }
    }
    set_capture_status(CaptureStatus::NotStarted);
    reset_capture_health();
}

/// COM 初始化守卫：线程退出时反初始化。
struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// 把本线程 STA 消息队列里的事件泵掉：UIA STA 客户端依赖消息泵让带外回调/提供程序
/// 激活消息能进来；纯 sleep 不泵消息时，部分应用的 UIA 调用会失败或退化。
fn pump_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 把一次计数写进 FocusFlow 汉字库并同步健康度/状态；`via_ime` 只用于水杉统计增补。
fn persist_han_count(
    path: &std::path::Path,
    app: &str,
    han: u64,
    via_ime: bool,
    write_fault: &mut Option<String>,
) {
    use chrono::Timelike;
    let local = chrono::Local::now();
    let day = local.format("%Y-%m-%d").to_string();
    let hour = local.hour();
    match store::record_count(path, &day, hour, app, han) {
        Ok(()) => {
            let now = input::now_ms();
            if via_ime {
                health_ime_counted(now);
            } else {
                health_counted(now);
            }
            if write_fault.take().is_some() {
                tracing::info!("汉字统计库写入已恢复");
            }
            if !matches!(super::capture_status(), CaptureStatus::Active) {
                set_capture_status(CaptureStatus::Active);
            }
        }
        Err(e) => {
            let why = format!("写入汉字统计库失败：{e}");
            if write_fault.is_none() {
                tracing::warn!("{why}");
            }
            *write_fault = Some(why.clone());
            set_capture_status(CaptureStatus::Unavailable(why));
        }
    }
}

/// 从暂停恢复后第一拍的状态：写库故障还没恢复时继续报 Unavailable（带原因），
/// 不能让 Paused 留在界面上，也不能用 Active 盖掉真实故障。
pub(super) fn status_after_resume(write_fault: Option<&str>) -> CaptureStatus {
    match write_fault {
        Some(why) => CaptureStatus::Unavailable(why.to_string()),
        None => CaptureStatus::Active,
    }
}

fn capture_main(paused: PauseFlag, stop: Arc<AtomicBool>, path: std::path::PathBuf) {
    // UI Automation 客户端：STA + 循环里泵消息。失败就明说采集不可用，不假装在跑。
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        let why = format!("初始化 COM 失败：{hr:?}");
        tracing::warn!("汉字上屏采集不可用：{why}");
        set_capture_status(CaptureStatus::Unavailable(why));
        return;
    }
    let _com = ComGuard;

    let automation: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
            Ok(a) => a,
            Err(e) => {
                let why = format!("初始化 UI Automation 失败：{e}");
                tracing::warn!("汉字上屏采集不可用：{why}");
                set_capture_status(CaptureStatus::Unavailable(why));
                return;
            }
        };

    if let Err(e) = store::ensure_schema(&path) {
        let why = format!("打开汉字统计库失败：{e}");
        tracing::warn!("汉字上屏采集不可用：{why}");
        set_capture_status(CaptureStatus::Unavailable(why));
        return;
    }

    // 可选输入法统计增补（水杉）：只读其聚合计数，且只在 UIA 判定「不支持文本读取」时采用。
    let mut ime_supplement = super::ime::open_from_config();
    if ime_supplement.is_some() {
        tracing::info!("汉字统计增补：UIA 不支持的控件仅计水杉输入法已聚合的提交汉字（不读原文）");
    }
    tracing::info!("汉字上屏采集已启动（UI Automation 文本差分；只存计数，不存原文）");
    reset_capture_health();
    health_ime_enabled(ime_supplement.is_some());
    set_capture_status(CaptureStatus::Active);

    let mut tracker = ParagraphTracker::new();
    let mut prev_elem: Option<IUIAutomationElement> = None;
    let mut prev_para: Option<IUIAutomationTextRange> = None;
    // None = 还没读过焦点文本（首拍就要读）。不能写成 `Instant::now() - 10s`：
    // 开机不足 10 秒时 Instant 减法下溢 panic（release 是 panic=abort，开机自启会直接崩）。
    // 同族告诫见 listener/mod.rs、app_stats.rs 与 db/queries/years.rs。
    let mut last_read_at: Option<Instant> = None;
    let mut last_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
    let mut last_clipboard_change_ms: Option<u64> = None;
    let mut last_hwnd: isize = 0;
    let mut last_pid: u32 = 0;
    let mut last_uia_error_log: Option<Instant> = None;
    let mut status_paused = false;
    // 库写失败后保持 Unavailable，直到真的有一次写入成功，不用下一拍的 Active 把错误盖掉。
    // 保存具体原因：暂停会把状态盖成 Paused，恢复时要还原成带原因的 Unavailable。
    let mut write_fault: Option<String> = None;
    // 只有连续两拍都停在「同一个 UIA 不支持的应用」时才采用水杉增量：
    // 从可读应用切到不支持应用的第一拍可能还带着上一个应用迟到的统计，丢弃避免重复归属。
    let mut ime_unreadable_app: Option<String> = None;
    // 空闲拍取到的水杉增量先攒着，到下一次真正的读拍再交给 NoPattern 分支定性；
    // 直接丢会让「普通键入已超过 3 秒、之后用鼠标点候选上屏」的那批字永远计不上。
    let mut ime_pending = super::ime::ImePending::default();

    loop {
        pump_messages();
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = input::now_ms();
        health_heartbeat(now);
        let paused_now = paused.load(Ordering::Relaxed);
        if paused_now {
            if !status_paused {
                set_capture_status(CaptureStatus::Paused);
                status_paused = true;
            }
            health_skip(None);
            // 暂停期间不读、不计数；丢掉上一段基线，恢复后重新立基线（不会把暂停期间的
            // 文本变化算到恢复后的头上）。
            tracker.reset(&input::snapshot(now));
            prev_elem = None;
            prev_para = None;
            last_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
            last_clipboard_change_ms = None;
            if let Some(ime) = ime_supplement.as_mut() {
                let _ = ime.poll(); // 暂停期间的水杉增量只推进基线，不计数
            }
            ime_pending.clear();
            ime_unreadable_app = None;
            wait_interruptible(PAUSED_TICK, &stop);
            continue;
        }
        // 刚离开暂停态：不能一直挂着 Paused（那会让界面说「已暂停」而线程其实已恢复）。
        // 有写库故障就还原成 Unavailable（保留原因），否则回到 Active。
        if std::mem::take(&mut status_paused) {
            set_capture_status(status_after_resume(write_fault.as_deref()));
        }
        let active_sig = input::snapshot(now);
        let key_recent = active_sig
            .last_typing_key_ms
            .is_some_and(|t| now.saturating_sub(t) <= ACTIVE_WINDOW_MS);

        // 剪贴板序号：每拍都看（很便宜），不仅活跃时看——这样复制/粘贴后进入活跃窗口。
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != last_clipboard_seq {
            last_clipboard_seq = seq;
            last_clipboard_change_ms = Some(now);
        }
        let clipboard_recent = last_clipboard_change_ms
            .is_some_and(|t| now.saturating_sub(t) <= CLIPBOARD_PASTE_WINDOW_MS);

        let active = key_recent || clipboard_recent || now < active_sig.paste_until_ms;
        let tick = if active { ACTIVE_TICK } else { IDLE_TICK };

        // 空闲拍 500ms 一次，但只有到 read_due 才查焦点/读文本，其余只刷心跳。
        // 被键入/剪贴板事件叫醒时 active 已经为真；被暂停/恢复叫醒会先走上面的暂停分支。
        let read_due = active
            || last_read_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(IDLE_TEXT_REFRESH_MS));
        // 水杉统计库每拍都轮询（含不需要读 UIA 的空闲拍），只有落在 NoPattern 分支的值才会被采用。
        // 空闲拍没有读焦点，不能替增量改归属：归属状态与增量都留到下一次读拍再定性，
        // 由「连续两个读取拍都停在同一个不支持应用」那条闸决定采不采用。
        ime_pending.add(ime_supplement.as_mut().map_or(0, |ime| ime.poll()));
        if !read_due {
            wait_interruptible(tick, &stop);
            continue;
        }
        // 这一拍要读 UIA：把上次读拍之后积下的水杉增量一并取走（只有本拍 NoPattern 才使用）。
        let ime_delta = ime_pending.take();

        // 当前焦点元素。失败（无焦点/锁屏/UIA 暂不可用）就这一拍不计数并丢基线。
        let focused = match unsafe { automation.GetFocusedElement() } {
            Ok(el) => el,
            Err(_) => {
                tracker.reset(&active_sig);
                prev_elem = None;
                prev_para = None;
                // 没有焦点元素是正常状态（桌面/锁屏/切换瞬间），不算 UIA 故障；
                // 但要把上一拍的跳过原因清掉，别把旧应用的提示留在桌面上。
                health_skip(None);
                if write_fault.is_none() {
                    set_capture_status(CaptureStatus::Active);
                }
                ime_unreadable_app = None;
                wait_interruptible(tick, &stop);
                continue;
            }
        };

        let same_element = match prev_elem.as_ref() {
            Some(prev) => {
                matches!(unsafe { automation.CompareElements(prev, &focused) }, Ok(v) if v.as_bool())
            }
            None => false,
        };
        if !same_element {
            tracker.reset(&active_sig);
            prev_para = None;
        }
        last_read_at = Some(Instant::now());

        // 密码框：不读文本、不计数。IsPassword 自己查失败时也必须按密码框处理（失败关闭），
        // 不能把「问不出来」当成「不是密码框」继续去读。
        match unsafe { focused.CurrentIsPassword() } {
            Ok(v) if v.as_bool() => {
                tracker.reset(&active_sig);
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(Some(CaptureSkip::PasswordField));
                ime_unreadable_app = None;
                wait_interruptible(tick, &stop);
                continue;
            }
            Err(e) => {
                tracker.reset(&active_sig);
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(Some(CaptureSkip::PasswordField));
                if last_uia_error_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                    last_uia_error_log = Some(Instant::now());
                    tracing::debug!("查询焦点控件是否密码框失败（按不可读处理）：{e}");
                }
                ime_unreadable_app = None;
                wait_interruptible(tick, &stop);
                continue;
            }
            Ok(_) => {}
        }

        // 先解析「这段文本属于谁」，再决定读不读：`[app_stats] exclude` 是隐私闸，
        // 命中时连焦点文本都不读（不是读完再丢掉）。进程未换时复用上次的名字。
        let focus_pid = element_pid(&focused);
        let mut app_name: Option<String> = None;
        if let Some(pid) = focus_pid {
            // PID 会被系统复用：只按 pid 是否变化决定刷新，会让「旧应用退出、新应用
            // 在同一 PID 的另一个焦点元素上输入」沿用 30 秒快照里的旧进程名。
            let force = should_force_process_refresh(pid != last_pid, same_element);
            if let Some(name) = crate::app_stats::process_name(pid, force) {
                last_pid = pid;
                app_name = Some(name);
            }
        }
        if app_name.is_none() {
            if let Some((hwnd, name)) = crate::app_stats::foreground_app(last_hwnd) {
                last_hwnd = hwnd;
                app_name = Some(name);
            }
        }
        if app_name
            .as_deref()
            .is_some_and(crate::app_stats::is_name_excluded)
        {
            tracker.reset(&active_sig);
            prev_para = None;
            prev_elem = Some(focused);
            health_skip(Some(CaptureSkip::ExcludedApp));
            if write_fault.is_none() {
                set_capture_status(CaptureStatus::Active);
            }
            ime_unreadable_app = None;
            wait_interruptible(tick, &stop);
            continue;
        }

        // 读文本之前先记下键入代号水位：UIA 调用期间新按下的键属于下一拍，
        // 不能被这次慢读顺手消费掉（见 ParagraphTracker::observe_at）。
        let sampled_gen = input::snapshot(input::now_ms()).typing_gen;
        // 进入真正的读段落分支后，先取走上一拍的不支持控件归属；只有本拍仍是 NoPattern 才恢复。
        let previous_unreadable_app = ime_unreadable_app.take();
        match read_paragraph(&focused) {
            Ok(ReadOutcome::Text { text, para_range }) => {
                let same_paragraph = prev_para
                    .as_ref()
                    .and_then(|prev| compare_paragraph_start(prev, &para_range));
                // 在真正判定的时刻重新取一次按键信号（UIA 读段落可能花了几毫秒）。
                let mut sig: KeySignals = input::snapshot(input::now_ms());
                sig.last_clipboard_change_ms = last_clipboard_change_ms;
                let counted = tracker.observe_at(Some(&text), same_paragraph, &sig, sampled_gen);
                // 整段读到了就是「读取成功」——哪怕这段没变、没新计数，也证明读链路是通的。
                health_read_ok(input::now_ms());
                prev_para = Some(para_range);
                prev_elem = Some(focused);
                if let Some(han) = counted {
                    // 用读文本之前已经解析好的身份，不在这里再查一次（避免与排除闸各查一次）。
                    let app = app_name.unwrap_or_else(|| "未知应用".to_string());
                    persist_han_count(&path, &app, han as u64, false, &mut write_fault);
                } else {
                    if write_fault.is_none() {
                        set_capture_status(CaptureStatus::Active);
                    }
                }
            }
            Ok(ReadOutcome::NoPattern) => {
                // 焦点控件不提供 UI Automation 文本读取：读不到就不猜，并如实记下原因。
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(Some(CaptureSkip::UnsupportedControl));
                if write_fault.is_none() {
                    set_capture_status(CaptureStatus::Active);
                }
                let unreadable_app = app_name.unwrap_or_else(|| "未知应用".to_string());
                // 仅连续停留在同一个不支持 UIA 的应用时采用：UIA 明确读不到文本，
                // 且增量的归属窗口完整落在本应用内（切换首拍可能夹带上一应用迟到的统计）。
                if super::ime::should_credit_ime_delta(
                    previous_unreadable_app.as_deref(),
                    &unreadable_app,
                    ime_delta,
                ) {
                    persist_han_count(&path, &unreadable_app, ime_delta, true, &mut write_fault);
                }
                ime_unreadable_app = Some(unreadable_app);
            }
            Ok(ReadOutcome::TooLong) => {
                // 单个段落超过上限：整拍跳过（不读半截做差分），记下原因。
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(Some(CaptureSkip::ParagraphTooLong));
                if write_fault.is_none() {
                    set_capture_status(CaptureStatus::Active);
                }
            }
            Ok(ReadOutcome::NoCaret) => {
                // 有文本能力但此刻没有活动光标/选区为空：正常现象，不是 UIA 故障。
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(None);
                if write_fault.is_none() {
                    set_capture_status(CaptureStatus::Active);
                }
            }
            Err(e) => {
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                health_skip(Some(CaptureSkip::UiaError));
                if write_fault.is_none() {
                    set_capture_status(CaptureStatus::Active);
                }
                let should_log =
                    last_uia_error_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
                if should_log {
                    last_uia_error_log = Some(Instant::now());
                    tracing::debug!("读取焦点控件文本失败（这一拍不计数）：{e}");
                }
            }
        }
        wait_interruptible(tick, &stop);
    }

    tracing::info!("汉字上屏采集线程已退出");
}

/// 等到超时，或更早被输入/剪贴板/暂停/退出叫醒。
fn wait_interruptible(duration: Duration, stop: &AtomicBool) {
    wait_on_event(duration, stop, global_wake_event());
}

/// 在 `event`（若可用）或消息队列上等最多 `duration`。
///
/// 必须用 MsgWaitForMultipleObjectsEx 而不是裸 Sleep：UIA 的 STA 线程在等待期间仍要泵消息。
/// 事件是 auto-reset 的：等到 `WAIT_OBJECT_0` 就立刻回上层重读原子信号，不把这一拍睡满。
pub(super) fn wait_on_event(duration: Duration, stop: &AtomicBool, event: Option<HANDLE>) {
    let deadline = Instant::now() + duration;
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        pump_messages();
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remain = deadline - now;
        // 调用点的时长是 60ms–1s，不会碰到 u32 上限；这里仍夹一下防止未来传大值溢出。
        let ms = remain.as_millis().clamp(1, u32::MAX as u128) as u32;
        let (result, watches_event) = match event {
            Some(event) => (
                unsafe {
                    MsgWaitForMultipleObjectsEx(
                        Some(&[event]),
                        ms,
                        QS_ALLINPUT,
                        MWMO_INPUTAVAILABLE,
                    )
                },
                true,
            ),
            None => (
                unsafe { MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) },
                false,
            ),
        };
        if watches_event && result == WAIT_OBJECT_0 {
            pump_messages();
            return;
        }
        if result == WAIT_FAILED {
            // 等待接口失败时退回分片睡眠：不能因为失败变成忙等。
            thread::sleep(remain.min(Duration::from_millis(20)));
        }
        // 消息队列有动静（WAIT_OBJECT_0 + 1）或零句柄时的消息返回：回到循环先泵消息。
    }
}

/// 一拍读段落的结果。以前几种「没读到」都压成 `Ok(None)`，页面只能看到 Active+0；
/// 分开之后工厂仍按 `Err`/`None` 做同样的重置与不计数，只是能说清为什么。
enum ReadOutcome {
    /// 读到整段文本与段落 range（作为下一拍的同段锚点）。
    Text {
        text: String,
        para_range: IUIAutomationTextRange,
    },
    /// 焦点控件不提供 TextPattern（自绘/游戏/部分终端等）：读不到，不猜。
    NoPattern,
    /// 有文本能力，但此刻没有活动光标或选区为空。
    NoCaret,
    /// 段落超过采集上限：整拍跳过，不读半截。
    TooLong,
}

/// 读当前编辑控件的光标所在段落文本。
///
/// 优先 IUIAutomationTextPattern2::GetCaretRange（明确给出活动光标）；不支持时退回
/// IUIAutomationTextPattern::GetSelection 的第一个 range。都失败返回 Err。
fn read_paragraph(element: &IUIAutomationElement) -> windows::core::Result<ReadOutcome> {
    let mut caret: Option<IUIAutomationTextRange> = None;
    if let Ok(tp2) =
        unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) }
    {
        let mut is_active = BOOL(0);
        if let Ok(range) = unsafe { tp2.GetCaretRange(&mut is_active) } {
            if is_active.as_bool() {
                caret = Some(range);
            }
        }
    }
    if caret.is_none() {
        let tp = match unsafe {
            element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        } {
            Ok(tp) => tp,
            Err(_) => return Ok(ReadOutcome::NoPattern),
        };
        let selection = unsafe { tp.GetSelection()? };
        let len = unsafe { selection.Length()? };
        if len <= 0 {
            return Ok(ReadOutcome::NoCaret);
        }
        caret = Some(unsafe { selection.GetElement(0)? });
    }
    let Some(range) = caret else {
        return Ok(ReadOutcome::NoCaret);
    };
    unsafe { range.ExpandToEnclosingUnit(TextUnit_Paragraph)? };
    let bstr = unsafe { range.GetText((MAX_PARAGRAPH_UNITS + 1) as i32)? };
    let text = bstr.to_string();
    if text.encode_utf16().count() > MAX_PARAGRAPH_UNITS {
        return Ok(ReadOutcome::TooLong);
    }
    Ok(ReadOutcome::Text {
        text,
        para_range: range,
    })
}

/// 两个段落 range 的起点是不是同一个文档位置。Some(false) = 明确换段了；
/// None = 比较不可用（退回文本启发式）。
fn compare_paragraph_start(
    prev: &IUIAutomationTextRange,
    current: &IUIAutomationTextRange,
) -> Option<bool> {
    match unsafe {
        current.CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            prev,
            TextPatternRangeEndpoint_Start,
        )
    } {
        Ok(0) => Some(true),
        Ok(_) => Some(false),
        Err(_) => None,
    }
}

/// 焦点元素的进程号；0 / 负数 / 查询失败都当没有。
fn element_pid(element: &IUIAutomationElement) -> Option<u32> {
    let pid = unsafe { element.CurrentProcessId() }.ok()?;
    (pid > 0).then_some(pid as u32)
}

/// 进程名快照何时必须绕过缓存：换进程，或焦点元素变了（PID 复用/旧快照过期）。
pub(super) fn should_force_process_refresh(pid_changed: bool, same_element: bool) -> bool {
    pid_changed || !same_element
}
