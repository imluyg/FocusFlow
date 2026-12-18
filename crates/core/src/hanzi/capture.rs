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
//! 空闲时约 120ms 一拍，但空闲拍只在「焦点控件换了」或「距上次读文本 1 秒」时
//! 才真的去 UIA 读段落（GetFocusedElement + CompareElements 仍每拍一次，
//! 这样切到新编辑框时能先立基线）。
//!
//! 权限提醒：调用方的进程完整性级别不能低于目标应用，否则 UIA 只会返回 HWND 代理树、
//! 读不到 TextPattern，表现就是状态 Active 但永远 0 字。正式安装的 FocusFlow 以普通
//! 用户权限（中型完整性）运行；自动化冒烟时若把 exe 放在低完整性目录里运行要留意这一点。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::BOOL;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRange, TextPatternRangeEndpoint_Start,
    TextUnit_Paragraph, UIA_TextPattern2Id, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

use super::gate::{KeySignals, ParagraphTracker};
use super::input;
use super::store;
use super::{set_capture_status, CaptureStatus};
use crate::listener::PauseFlag;

/// 单个段落最多读这么多 UTF-16 码元；再长就这一拍不适用（不读半截做差分，免得把
/// 被截掉的后半段误当删除/插入）。常见聊天框、笔记段落远小于这个量级。
const MAX_PARAGRAPH_UNITS: usize = 32_768;

/// 最近一次按下普通键入键之后多久内保持「活跃轮询」：
/// 至少覆盖 gate::TYPING_FRESH_MS 加 UIA 出文字 / 按键到提交的余量。
const ACTIVE_WINDOW_MS: u64 = 3_000;

/// 剪贴板序号变过多久内仍按「刚动过剪贴板」对待（粘贴判定用）。
const CLIPBOARD_PASTE_WINDOW_MS: u64 = 1_000;

/// 空闲拍刷新段落文本的最长间隔（焦点没换时）。
const IDLE_TEXT_REFRESH_MS: u64 = 1_000;

/// 活跃 / 空闲两档轮询间隔。
const ACTIVE_TICK: Duration = Duration::from_millis(60);
const IDLE_TICK: Duration = Duration::from_millis(120);
const PAUSED_TICK: Duration = Duration::from_millis(120);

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
            struct FinishGuard(Arc<AtomicBool>);
            impl Drop for FinishGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _finish = FinishGuard(finished_for_thread);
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

    tracing::info!("汉字上屏采集已启动（UI Automation 文本差分；只存计数，不存原文）");
    set_capture_status(CaptureStatus::Active);

    let mut tracker = ParagraphTracker::new();
    let mut prev_elem: Option<IUIAutomationElement> = None;
    let mut prev_para: Option<IUIAutomationTextRange> = None;
    let mut last_read_at = Instant::now() - Duration::from_secs(10);
    let mut last_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
    let mut last_clipboard_change_ms: Option<u64> = None;
    let mut last_hwnd: isize = 0;
    let mut last_pid: u32 = 0;
    let mut last_uia_error_log: Option<Instant> = None;
    let mut status_paused = false;
    // 库写失败后保持 Unavailable，直到真的有一次写入成功，不用下一拍的 Active 把错误盖掉。
    let mut write_fault = false;

    loop {
        pump_messages();
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let now = input::now_ms();
        let paused_now = paused.load(Ordering::Relaxed);
        if paused_now {
            if !status_paused {
                set_capture_status(CaptureStatus::Paused);
                status_paused = true;
            }
            // 暂停期间不读、不计数；丢掉上一段基线，恢复后重新立基线（不会把暂停期间的
            // 文本变化算到恢复后的头上）。
            tracker.reset(&input::snapshot(now));
            prev_elem = None;
            prev_para = None;
            last_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
            last_clipboard_change_ms = None;
            sleep_interruptible(PAUSED_TICK, &stop);
            continue;
        }
        status_paused = false;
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

        // 当前焦点元素。失败（无焦点/锁屏/UIA 暂不可用）就这一拍不计数并丢基线。
        let focused = match unsafe { automation.GetFocusedElement() } {
            Ok(el) => el,
            Err(_) => {
                tracker.reset(&active_sig);
                prev_elem = None;
                prev_para = None;
                if !write_fault {
                    set_capture_status(CaptureStatus::Active);
                }
                sleep_interruptible(tick, &stop);
                continue;
            }
        };

        let same_element = match prev_elem.as_ref() {
            Some(prev) => {
                matches!(unsafe { automation.CompareElements(prev, &focused) }, Ok(v) if v.as_bool())
            }
            None => false,
        };
        let mut force_read = false;
        if !same_element {
            tracker.reset(&active_sig);
            prev_para = None;
            prev_elem = Some(focused.clone());
            force_read = true;
        }
        let read_due = active
            || force_read
            || last_read_at.elapsed() >= Duration::from_millis(IDLE_TEXT_REFRESH_MS);
        if !read_due {
            sleep_interruptible(tick, &stop);
            continue;
        }
        last_read_at = Instant::now();

        // 密码框：不读文本、不计数。IsPassword 自己查失败时也必须按密码框处理（失败关闭），
        // 不能把「问不出来」当成「不是密码框」继续去读。
        match unsafe { focused.CurrentIsPassword() } {
            Ok(v) if v.as_bool() => {
                tracker.reset(&active_sig);
                prev_para = None;
                prev_elem = Some(focused);
                sleep_interruptible(tick, &stop);
                continue;
            }
            Err(e) => {
                tracker.reset(&active_sig);
                prev_para = None;
                prev_elem = Some(focused);
                if last_uia_error_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                    last_uia_error_log = Some(Instant::now());
                    tracing::debug!("查询焦点控件是否密码框失败（按不可读处理）：{e}");
                }
                sleep_interruptible(tick, &stop);
                continue;
            }
            Ok(_) => {}
        }

        // 读文本之前先记下键入代号水位：UIA 调用期间新按下的键属于下一拍，
        // 不能被这次慢读顺手消费掉（见 ParagraphTracker::observe_at）。
        let sampled_gen = input::snapshot(input::now_ms()).typing_gen;
        match read_paragraph(&focused) {
            Ok(Some((text, para_range))) => {
                let same_paragraph = prev_para
                    .as_ref()
                    .and_then(|prev| compare_paragraph_start(prev, &para_range));
                // 在真正判定的时刻重新取一次按键信号（UIA 读段落可能花了几毫秒）。
                let mut sig: KeySignals = input::snapshot(input::now_ms());
                sig.last_clipboard_change_ms = last_clipboard_change_ms;
                let counted = tracker.observe_at(Some(&text), same_paragraph, &sig, sampled_gen);
                let focus_pid = element_pid(&focused);
                prev_para = Some(para_range);
                prev_elem = Some(focused);
                if let Some(han) = counted {
                    use chrono::Timelike;
                    let local = chrono::Local::now();
                    let day = local.format("%Y-%m-%d").to_string();
                    let hour = local.hour();
                    // 优先用焦点元素的 PID（文本真正属于谁），取不到才退回前台窗口。
                    let by_focus = focus_pid.and_then(|pid| {
                        crate::app_stats::process_name(pid, pid != last_pid).map(|name| (pid, name))
                    });
                    let app = match by_focus {
                        Some((pid, name)) => {
                            last_pid = pid;
                            name
                        }
                        None => match crate::app_stats::foreground_app(last_hwnd) {
                            Some((hwnd, name)) => {
                                last_hwnd = hwnd;
                                name
                            }
                            None => "未知应用".to_string(),
                        },
                    };
                    match store::record_count(&path, &day, hour, &app, han as u64) {
                        Ok(()) => {
                            if write_fault {
                                write_fault = false;
                                tracing::info!("汉字统计库写入已恢复");
                            }
                            if !matches!(super::capture_status(), CaptureStatus::Active) {
                                set_capture_status(CaptureStatus::Active);
                            }
                        }
                        Err(e) => {
                            let why = format!("写入汉字统计库失败：{e}");
                            if !write_fault {
                                tracing::warn!(why);
                            }
                            write_fault = true;
                            set_capture_status(CaptureStatus::Unavailable(why));
                        }
                    }
                } else {
                    if !write_fault {
                        set_capture_status(CaptureStatus::Active);
                    }
                }
            }
            Ok(None) => {
                // 当前焦点控件没有可用文本/段落太长：不猜，重建基线。
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                if !write_fault {
                    set_capture_status(CaptureStatus::Active);
                }
            }
            Err(e) => {
                tracker.reset(&input::snapshot(input::now_ms()));
                prev_para = None;
                prev_elem = Some(focused);
                if !write_fault {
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
        sleep_interruptible(tick, &stop);
    }

    tracing::info!("汉字上屏采集线程已退出");
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + duration;
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        pump_messages();
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remain = deadline - now;
        thread::sleep(remain.min(Duration::from_millis(20)));
    }
}

/// 读当前编辑控件的光标所在段落文本，并返回段落 range（作为下一拍的同段锚点）。
///
/// 优先 IUIAutomationTextPattern2::GetCaretRange（明确给出活动光标）；不支持时退回
/// IUIAutomationTextPattern::GetSelection 的第一个 range。都失败返回 Err。
fn read_paragraph(
    element: &IUIAutomationElement,
) -> windows::core::Result<Option<(String, IUIAutomationTextRange)>> {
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
        let tp =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }?;
        let selection = unsafe { tp.GetSelection()? };
        let len = unsafe { selection.Length()? };
        if len <= 0 {
            return Ok(None);
        }
        caret = Some(unsafe { selection.GetElement(0)? });
    }
    let Some(range) = caret else {
        return Ok(None);
    };
    unsafe { range.ExpandToEnclosingUnit(TextUnit_Paragraph)? };
    let bstr = unsafe { range.GetText((MAX_PARAGRAPH_UNITS + 1) as i32)? };
    let text = bstr.to_string();
    if text.encode_utf16().count() > MAX_PARAGRAPH_UNITS {
        return Ok(None);
    }
    Ok(Some((text, range)))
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
