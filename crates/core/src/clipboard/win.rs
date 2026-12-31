//! Windows 剪贴板监听与读写（从 `clipboard/mod.rs` 的内联 `mod win` 外提，逻辑未改。）

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardOwner, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WM_CLOSE, WM_DESTROY, WNDCLASSW,
};

use super::{
    capture_config, capture_source_allowed, is_self_sequence, note_self_sequence, now_ms,
    privacy_verdict, text_verdict, CaptureConfig, PrivacyFlags, TextVerdict,
};

/// CF_UNICODETEXT（WinUser.h：13）、CF_DIB（8）、CF_HDROP（15）、CF_BITMAP（2）。
/// 和 capture 里的用法一样，不为几个常数开 Ole 模块。
const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const CF_BITMAP: u32 = 2;
/// 从剪贴板整块读出来的上限。必须与 [`super::MAX_IMAGE_PIXELS`] 同源：像素上限允许的图
/// 最坏是 32bpp 的 DIB（`4 × 像素` 字节），固定的 64 MB 会把 5000×4000≈80 MB 这类
/// 仍在像素上限内的图在**读取**阶段就砍掉，到不了解码那一步、也没有任何提示。这里留 1 MB
/// 给 DIB 头/对齐余量。
const MAX_READ_BYTES: usize = (super::MAX_IMAGE_PIXELS as usize) * 4 + 1024 * 1024;

/// 当前这一份监听通道 + 它的代号。代号用来让旧线程收尾时只清自己那一格：
/// 超时后调用方可能已经重试，全局槽里是新实例的通道。
static WATCHER_TX: Mutex<Option<(u64, mpsc::Sender<Captured>)>> = Mutex::new(None);

/// 通道代号（单调递增）。Sender 的 same_channel 还是 nightly-only，改用代号判。
static WATCHER_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static LAST_READ_SEQUENCE: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

#[derive(Debug, Clone)]
pub enum Captured {
    Text {
        text: String,
        source_app: String,
        copied_at_ms: i64,
        capture_order: u64,
        capture_start: u64,
        clipboard_sequence: u32,
    },
    Image {
        stored: super::StoredImage,
        source_app: String,
        copied_at_ms: i64,
        capture_order: u64,
        capture_start: u64,
        clipboard_sequence: u32,
    },
    Files {
        paths: Vec<String>,
        source_app: String,
        copied_at_ms: i64,
        capture_order: u64,
        capture_start: u64,
        clipboard_sequence: u32,
    },
}

impl Captured {
    pub fn ingest(&self) -> Result<super::IngestOutcome, String> {
        // 与 clear_unpinned 共用一把闸：清空的「取名单 → 取界 → 删行 → 落界」和这里的
        // 「看清空界 → 写库」不能交错，否则清空前采集的一笔可能在清空的 SELECT 之后
        // 入库，不在删行名单里，清空结束后仍留在历史上。
        let _gate = super::guard::clear_gate()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 两条都按"清空"处理，各自的由来见 `super::capture_is_cleared` 的注释。
        let sequence = self.clipboard_sequence();
        let cleared = super::capture_is_cleared(
            self.capture_start(),
            super::guard::CLEARED_CAPTURE_START.load(std::sync::atomic::Ordering::Acquire),
            sequence,
            super::guard::CLEARED_CLIPBOARD_SEQUENCE.load(std::sync::atomic::Ordering::Acquire),
        );
        if cleared {
            return Ok(super::IngestOutcome::Skipped(super::SkipReason::Cleared));
        }
        // 同一个剪贴板序号可能被监听线程和后台重试各送来一件：只有第一件能进库/记次数。
        // 上一件若写库失败这里不会记住它，所以失败后的重试仍可成功。
        if super::guard::sequence_already_ingested(sequence) {
            return Ok(super::IngestOutcome::Skipped(super::SkipReason::Duplicate));
        }
        let (order, outcome) = match self {
            Self::Text {
                text,
                source_app,
                copied_at_ms,
                capture_order,
                ..
            } => (
                *capture_order,
                super::ingest(text, source_app, *copied_at_ms),
            ),
            Self::Image {
                stored,
                source_app,
                copied_at_ms,
                capture_order,
                ..
            } => (
                *capture_order,
                super::ingest_image(stored, source_app, *copied_at_ms),
            ),
            Self::Files {
                paths,
                source_app,
                copied_at_ms,
                capture_order,
                ..
            } => (
                *capture_order,
                super::ingest_files(paths, source_app, *copied_at_ms),
            ),
        };
        match &outcome {
            Ok(super::IngestOutcome::Stored { .. }) => {
                super::guard::remember_ingested_sequence(sequence);
                super::update_capture_notice(order, None)
            }
            Err(e) => super::update_capture_notice(order, Some(format!("剪贴板入库失败：{e}"))),
            Ok(super::IngestOutcome::Skipped(_)) => {}
        }
        outcome
    }

    pub fn capture_start(&self) -> u64 {
        match self {
            Captured::Text { capture_start, .. }
            | Captured::Image { capture_start, .. }
            | Captured::Files { capture_start, .. } => *capture_start,
        }
    }

    pub fn clipboard_sequence(&self) -> u32 {
        match self {
            Captured::Text {
                clipboard_sequence, ..
            }
            | Captured::Image {
                clipboard_sequence, ..
            }
            | Captured::Files {
                clipboard_sequence, ..
            } => *clipboard_sequence,
        }
    }

    pub fn source_app(&self) -> &str {
        match self {
            Captured::Text { source_app, .. }
            | Captured::Image { source_app, .. }
            | Captured::Files { source_app, .. } => source_app,
        }
    }
}

/// 锁内从剪贴板抄出来的原始内容。PNG/DIB 在锁外才解码：解码一张 4K 图要几十毫秒，
/// 拿着剪贴板锁做这件事会让别的程序读不到剪贴板。`CF_BITMAP` 是个 GDI 句柄，
/// 只能在锁内 `GetDIBits` 出来，所以它交来的已经是 RGBA。
enum RawClip {
    Text(String),
    /// 单位预检就超限。**必须**当场了结：Excel 这类复制同时带文本与 DIB，
    /// 落回图片那一路会把一段 "复制不进来" 的文本记成一张图。
    TextTooLarge {
        units: usize,
    },
    Image(RawImage),
    Files(Vec<String>),
}

enum RawImage {
    Png(Vec<u8>),
    Dib(Vec<u8>),
    /// 已经从 `CF_BITMAP` 转好的 RGBA 像素与尺寸。
    Bitmap(Vec<u8>, u32, u32),
}

/// `CF_UNICODETEXT` 这一路的三种结局。
enum TextRead {
    Text(String),
    TooLarge {
        units: usize,
    },
    /// 格式在、内容读不出来（GlobalLock 失败等）：可以退回去试图片/文件。
    Unreadable,
}

/// 剪贴板被占用时的日志节流点（Unix ms）。0 = 从没记过。
static LAST_BUSY_LOG_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// 监听线程的句柄。
///
/// 不做 `catch_unwind`：release 构建是 `panic = "abort"`，线程里 panic 会直接结束
/// 进程，包一层捕不到。线程"还在不在"只能靠探活（`is_running`）与它退出前写的
/// 故障原因；屏上宁可说"监听未运行"，也不假装修复。
pub struct Watcher {
    hwnd: isize,
    join: Option<std::thread::JoinHandle<()>>,
    /// 主动 shutdown 置真：线程退出时不该把一次干净关闭报成“本进程不再收录”的故障。
    intentional: Arc<AtomicBool>,
}

impl Watcher {
    /// 监听线程还活着没有。线程正常结束会先让收件口断开；这一条是兜底：
    /// 没有它，线程以别的方式结束时屏上的"仍在记录"就没人纠正。
    pub fn is_running(&self) -> bool {
        self.join.as_ref().is_some_and(|j| !j.is_finished())
    }

    #[cfg(test)]
    pub fn from_join_for_test(join: std::thread::JoinHandle<()>) -> Self {
        Self {
            hwnd: 0,
            join: Some(join),
            intentional: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn shutdown(&mut self) {
        self.intentional.store(true, Ordering::SeqCst);
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        self.hwnd = 0;
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 起监听线程。交回（句柄, 收件口）。
///
/// 握手分两步：线程交回 hwnd 后还要等这里的 adopt 确认。调用方 5 秒没收到就放弃，
/// adopt 随之断开，线程自己拆窗退出 —— 旧写法直接 detach，超时一次就永久多一个
/// message-only 窗口和一个剪贴板监听；重试后两个窗口各收一次 WM_CLIPBOARDUPDATE，
/// 同一次复制会被记两遍。
pub fn start() -> Result<(Watcher, mpsc::Receiver<Captured>), String> {
    let (tx, rx) = mpsc::channel();
    let id = WATCHER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    {
        let mut slot = WATCHER_TX
            .lock()
            .map_err(|_| "剪贴板通道锁坏了".to_string())?;
        *slot = Some((id, tx));
    }
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (adopt_tx, adopt_rx) = mpsc::channel();
    let intentional = Arc::new(AtomicBool::new(false));
    let thread_intentional = Arc::clone(&intentional);
    let join = match std::thread::Builder::new()
        .name("focusflow-clipboard".into())
        .spawn(move || watcher_thread(ready_tx, adopt_rx, thread_intentional, id))
    {
        Ok(j) => j,
        Err(e) => {
            clear_sender_if(id);
            let why = format!("剪贴板监听线程起不来：{e}");
            super::report_watcher_fault(why.clone());
            return Err(why);
        }
    };
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(hwnd)) => {
            // 确认接管：线程收到这一下才进消息循环；收不到就自己拆窗退出。
            if adopt_tx.send(()).is_err() {
                let _ = join.join();
                clear_sender_if(id);
                let why = "剪贴板监听线程在接管前退出".to_string();
                super::report_watcher_fault(why.clone());
                return Err(why);
            }
            super::clear_watcher_fault();
            Ok((
                Watcher {
                    hwnd,
                    join: Some(join),
                    intentional,
                },
                rx,
            ))
        }
        Ok(Err(e)) => {
            let _ = join.join();
            clear_sender_if(id);
            super::report_watcher_fault(e.clone());
            Err(e)
        }
        Err(_) => {
            // 放弃接管：adopt 断开，线程会在自己的 recv 上看到并拆窗退出。
            drop(adopt_tx);
            clear_sender_if(id);
            let why = "剪贴板监听线程 5 秒内没有报到".to_string();
            super::report_watcher_fault(why.clone());
            Err(why)
        }
    }
}

/// 只清掉**自己那一份**发送端：超时后调用方可能已经重试，全局槽里是新实例的通道，
/// 旧线程收尾时把新的一起清掉，下一次复制就再也交不出件。
fn clear_sender_if(id: u64) {
    if let Ok(mut slot) = WATCHER_TX.lock() {
        if slot.as_ref().is_some_and(|(cur, _)| *cur == id) {
            *slot = None;
        }
    }
}

fn watcher_thread(
    ready: mpsc::SyncSender<Result<isize, String>>,
    adopt: mpsc::Receiver<()>,
    intentional: Arc<AtomicBool>,
    id: u64,
) {
    let hwnd = match create_watcher_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if unsafe { AddClipboardFormatListener(hwnd) }.is_err() {
        close_watcher_window(hwnd);
        let _ = ready.send(Err(
            "注册剪贴板监听失败（AddClipboardFormatListener）".to_string()
        ));
        return;
    }
    if ready.send(Ok(hwnd.0 as isize)).is_err() {
        // 调用方已经超时走了：窗口不能留在进程里，否则重试后两个窗口各收一次。
        close_watcher_window(hwnd);
        clear_sender_if(id);
        return;
    }
    // 等调用方确认接管；5 秒内没等到（它已判定超时并放弃）就自己拆窗退出。
    if adopt.recv_timeout(Duration::from_secs(5)).is_err() {
        close_watcher_window(hwnd);
        clear_sender_if(id);
        return;
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // 主动 shutdown 只拆窗退出，不该被记成“监听线程意外退出”的故障。
    if !intentional.load(Ordering::SeqCst) {
        super::report_watcher_fault("剪贴板监听线程已退出：本进程不再收录复制内容");
    }
    clear_sender_if(id);
}

fn close_watcher_window(hwnd: HWND) {
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
    }
}

fn create_watcher_window() -> Result<HWND, String> {
    static CLASS: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let registered = CLASS.get_or_init(|| {
        let hinstance =
            unsafe { GetModuleHandleW(None) }.map_err(|e| format!("取模块句柄失败：{e}"))?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(watcher_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("FocusFlowClipboardWatcher"),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err("注册剪贴板监听窗口类失败".to_string());
        }
        Ok(())
    });
    registered.as_ref().map_err(|e| e.clone())?;
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("取模块句柄失败：{e}"))?;
    unsafe {
        CreateWindowExW(
            Default::default(),
            w!("FocusFlowClipboardWatcher"),
            w!(""),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("创建剪贴板监听窗口失败：{e}"))
}

unsafe extern "system" fn watcher_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            // 汉字采集有空闲时长；剪贴板一变就叫它一声，让“序号变过”的时刻仍按当下记，
            // 不因空闲等待把普通复制后的第一次键入误挡在守卫之外。
            crate::hanzi::wake();
            capture_once();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 监听线程上开剪贴板只试两次、失败间隔 40 ms（合计约 40 ms）。再失败就交给后台重试：
/// 在消息循环里睡满一秒的代价不是"晚一秒"，而是那一秒里新的 `WM_CLIPBOARDUPDATE`
/// 只会排队，用户连按几次复制最后只剩最后那一笔（中间几条全丢）。
const OPEN_TRIES: u32 = 2;
const OPEN_GAP_MS: u64 = 40;

/// 后台重试在跑。同一时刻只允许一个：剪贴板只有一份，后到的失败没有额外信息。
static RETRY_QUEUED: AtomicBool = AtomicBool::new(false);

fn capture_once() {
    match capture_attempt() {
        super::CaptureAttempt::Busy => queue_retry(),
        super::CaptureAttempt::Opened | super::CaptureAttempt::Aborted => {}
    }
}

/// 一次采集尝试：拿到剪贴板就顺手把这一笔读完（`Opened`），被占着就交回 `Busy`。
///
/// 监听线程与后台重试线程共用这一支 —— 两边必须是同一份判定（开关/暂停/自写抑制/
/// 隐私格式/各类上限），否则"后台补录"会绕开监听线程上那几道闸。
fn capture_attempt() -> super::CaptureAttempt {
    let cfg = capture_config();
    if !cfg.enabled || super::is_paused() {
        return super::CaptureAttempt::Aborted;
    }
    let owner = super::super::capture::win::clip_owner_hwnd().ok();
    if !open_clipboard(owner) {
        return super::CaptureAttempt::Busy;
    }
    capture_opened(&cfg);
    super::CaptureAttempt::Opened
}

fn open_clipboard(owner: Option<HWND>) -> bool {
    for attempt in 0..OPEN_TRIES {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        if attempt + 1 < OPEN_TRIES {
            std::thread::sleep(Duration::from_millis(OPEN_GAP_MS));
        }
    }
    false
}

/// 起一段后台重试；线程起不来就直接按"这一笔丢了"处理（不许静默）。
fn queue_retry() {
    if RETRY_QUEUED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("clipboard-retry".into())
        .spawn(|| {
            let (outcome, tries) = super::run_retry_plan(&mut || capture_attempt(), &mut |ms| {
                std::thread::sleep(Duration::from_millis(ms))
            });
            if outcome == super::RetryOutcome::GaveUp {
                note_busy_after_retries(tries);
            }
            RETRY_QUEUED.store(false, Ordering::Release);
        });
    if let Err(e) = spawned {
        RETRY_QUEUED.store(false, Ordering::Release);
        tracing::error!("剪贴板重试线程起不来：{e}");
        note_busy_after_retries(0);
    }
}

/// 监听线程与后台重试都没拿到锁：这是"这一笔真的丢了"，提示一次；日志按 30 秒节流。
fn note_busy_after_retries(tries: usize) {
    super::note_capture_issue("剪贴板被别的程序占用，这一笔没收录");
    let now = now_ms();
    let prev = LAST_BUSY_LOG_MS.load(Ordering::Acquire);
    let prev = (prev > 0).then_some(prev);
    if super::should_log(prev, now, 30_000) {
        LAST_BUSY_LOG_MS.store(now, Ordering::Release);
        tracing::info!(
            "剪贴板被别的程序占用（监听线程 {OPEN_TRIES} 次 + 后台 {tries} 次都失败），这一笔跳过"
        );
    }
}

/// 剪贴板已经开着：读一份内容并交给入库通道（原来是 `capture_once` 的后半段，判定未改）。
fn capture_opened(cfg: &CaptureConfig) {
    // 采集起点号必须在读剪贴板**之前**领：清空若发生在解码/落盘期间，这件仍算
    // "清空开始前就在读的那一笔"（起点比清空界小）；反之，清空进行中才开始的采集
    // 起点比界大，会照常入库。代次那一套（只能等删除成功才推进）已经废弃，理由见
    // `CLEARED_CAPTURE_START`。
    let capture_start = super::capture_start_mark();
    // 复制时刻在**拿到锁、读到内容之后、任何解码/写盘之前**取：图片解码与 PNG
    // 落盘可能要几十毫秒，期间用户再复制一条文本会先入队；若等发送时才取时间，
    // 慢图片会被记成比后一次复制更新，历史顺序和裁剪的新旧判断都反了。
    let captured_at_ms = now_ms();
    let read = unsafe { read_locked() };
    let _ = unsafe { CloseClipboard() };
    let Some((raw, owner_hwnd)) = read else {
        return;
    };
    let source_app = if owner_hwnd.0.is_null() {
        String::new()
    } else {
        crate::app_stats::window_process_name(owner_hwnd.0 as isize).unwrap_or_default()
    };
    // 来源未知（owner 为 NULL / 进程名解析失败）时，用当前前台进程补一道排除判定：
    // 密码管理器复制口令通常就在前台；前台查不到则照旧放行（不因读不到而丢正常复制）。
    // 只在来源为空时现查，已知来源不多付一次快照。
    let foreground = if source_app.trim().is_empty() && !cfg.exclude.is_empty() {
        crate::app_stats::foreground_app(0).map(|(_, name)| name)
    } else {
        None
    };
    if !capture_source_allowed(&source_app, foreground.as_deref(), &cfg.exclude) {
        if source_app.trim().is_empty() {
            tracing::debug!("剪贴板这一笔来源未知，按当前前台进程/排除名单跳过");
        }
        return;
    }
    let sender = WATCHER_TX
        .lock()
        .ok()
        .and_then(|s| s.as_ref().map(|(_, tx)| tx.clone()));
    let Some(tx) = sender else {
        return;
    };
    match raw {
        RawClip::Text(text) => {
            if super::is_self_text(&text) {
                return;
            }
            match text_verdict(&text, cfg.max_text_bytes) {
                TextVerdict::Ok => {}
                TextVerdict::Empty => return,
                TextVerdict::TooLarge => {
                    tracing::info!(
                        "剪贴板有一条 {} 字节的文本，超过上限 {} 字节，整条跳过 clip_text_too_large bytes={}",
                        text.len(),
                        cfg.max_text_bytes,
                        text.len()
                    );
                    super::note_capture_issue(format!(
                        "复制的内容太长（{} 字节，上限 {} 字节），整条跳过",
                        text.len(),
                        cfg.max_text_bytes
                    ));
                    return;
                }
            }
            let _ = tx.send(Captured::Text {
                text,
                source_app,
                copied_at_ms: captured_at_ms,
                capture_order: super::next_capture_order(),
                capture_start,
                clipboard_sequence: LAST_READ_SEQUENCE.with(|last| last.get()),
            });
        }
        RawClip::TextTooLarge { units } => {
            tracing::info!(
                "剪贴板有一条 {units} 个 UTF-16 单元的文本，超过上限 {} 字节，整条跳过（不再按图片重试） clip_text_too_large units={units}",
                cfg.max_text_bytes
            );
            super::note_capture_issue(format!("复制的内容太长（{units} 个字符），整条跳过"));
        }
        RawClip::Image(image) => {
            // 锁已经放开：解码与落盘都在这一步做，慢也不挡别的程序读剪贴板。
            let decoded = match image {
                RawImage::Png(bytes) => super::decode_png_rgba_loose(&bytes),
                RawImage::Dib(bytes) => super::dib_to_rgba(&bytes),
                RawImage::Bitmap(rgba, w, h) => Ok((rgba, w, h)),
            };
            let (rgba, w, h) = match decoded {
                Ok(v) => v,
                Err(e) => {
                    tracing::info!("剪贴板里有一张图片读不出来，跳过：{e}");
                    super::note_capture_issue("剪贴板里的图片读不出来，这一张没收录");
                    return;
                }
            };
            let stored = match super::store_image(&rgba, w, h) {
                Ok(s) => s,
                Err(e) => {
                    tracing::info!("剪贴板图片没有入库：{e}");
                    super::note_capture_issue(format!("剪贴板图片没有收录：{e}"));
                    return;
                }
            };
            let _ = tx.send(Captured::Image {
                stored,
                source_app,
                copied_at_ms: captured_at_ms,
                capture_order: super::next_capture_order(),
                capture_start,
                clipboard_sequence: LAST_READ_SEQUENCE.with(|last| last.get()),
            });
        }
        RawClip::Files(paths) => {
            let paths = match super::files_verdict(&paths, super::MAX_FILES_PER_ITEM) {
                super::FilesVerdict::Ok(paths) => paths,
                super::FilesVerdict::Empty => return,
                super::FilesVerdict::TooLong => {
                    tracing::info!(
                        "剪贴板里有超过 {} 个字符的文件路径，整条跳过",
                        super::MAX_FILE_PATH_CHARS
                    );
                    super::note_capture_issue(format!(
                        "复制了超过 {} 个字符的文件路径，整条跳过",
                        super::MAX_FILE_PATH_CHARS
                    ));
                    return;
                }
                super::FilesVerdict::TooMany => {
                    tracing::info!(
                        "剪贴板里有超过 {} 个文件，整条跳过",
                        super::MAX_FILES_PER_ITEM
                    );
                    super::note_capture_issue(format!(
                        "复制了超过 {} 个文件，整条跳过",
                        super::MAX_FILES_PER_ITEM
                    ));
                    return;
                }
            };
            let _ = tx.send(Captured::Files {
                paths,
                source_app,
                copied_at_ms: captured_at_ms,
                capture_order: super::next_capture_order(),
                capture_start,
                clipboard_sequence: LAST_READ_SEQUENCE.with(|last| last.get()),
            });
        }
    }
}

/// 文本这一路读到的结果能不能作为本次采集的唯一内容。
///
/// 返回 `None` 表示这条文本没有可用内容（读不出来、空串或纯空白），调用方必须继续
/// 尝试后面的 PNG/DIB/Bitmap/文件格式；超限仍要返回 `Some(TextTooLarge)` 直接了结，
/// 不能把一份超长文本落成图片（Excel 一类复制同时带文本与 DIB）。
fn text_read_as_clip(reading: TextRead) -> Option<RawClip> {
    match reading {
        TextRead::Text(text) if !text.trim().is_empty() => Some(RawClip::Text(text)),
        TextRead::TooLarge { units } => Some(RawClip::TextTooLarge { units }),
        TextRead::Text(_) | TextRead::Unreadable => None,
    }
}

/// 锁已持有：读序号、隐私格式、所有权，以及**一份**内容（文本 > 图片 > 文件）。
/// 读取顺序就是优先级：Excel 单元格这类同时带文本与 DIB 的按文本收，不会一条变两条。
unsafe fn read_locked() -> Option<(RawClip, HWND)> {
    let seq = GetClipboardSequenceNumber();
    LAST_READ_SEQUENCE.with(|last| last.set(seq));
    if is_self_sequence(seq) {
        return None;
    }
    // 剪贴板所有者是我们自己的窗口 ⇒ 这一笔就是程序自己写的（截图复制/提示框复制/
    // 弹窗回车）。放在锁内问：所有者会在下一次 EmptyClipboard 时被别的程序换走。
    let owner = GetClipboardOwner().unwrap_or_default();
    if !owner.0.is_null()
        && crate::app_stats::window_process_id(owner.0 as isize) == Some(std::process::id())
    {
        return None;
    }
    let formats = privacy_formats();
    let flags = PrivacyFlags {
        exclude_monitor: IsClipboardFormatAvailable(formats.0).is_ok(),
        history_flag: read_dword_format(formats.1),
        cloud_flag: read_dword_format(formats.2),
    };
    if !privacy_verdict(flags) {
        return None;
    }
    if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
        // 空串/纯空白文本与"读不出来"同路：继续按图片/文件试，别让一个空文本格式
        // 挡住同一份剪贴板里真正的图片或文件。只有超限文本会在这里直接了结。
        if let Some(clip) = text_read_as_clip(read_unicode_text()) {
            return Some((clip, owner));
        }
    }
    let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
        match read_global_bytes(png_fmt, MAX_READ_BYTES) {
            PayloadRead::Ok(bytes) => return Some((RawClip::Image(RawImage::Png(bytes)), owner)),
            PayloadRead::TooLarge(n) => note_image_too_large(n),
            PayloadRead::Unavailable => {}
        }
    }
    if IsClipboardFormatAvailable(CF_DIB).is_ok() {
        match read_global_bytes(CF_DIB, MAX_READ_BYTES) {
            PayloadRead::Ok(bytes) => return Some((RawClip::Image(RawImage::Dib(bytes)), owner)),
            PayloadRead::TooLarge(n) => note_image_too_large(n),
            PayloadRead::Unavailable => {}
        }
    }
    // .NET 的 `Clipboard.SetImage` 只交 CF_BITMAP，Paint/浏览器那一路多半交 CF_DIB；
    // 两条都认，少一类"复制了图片却什么也没记下"。
    if IsClipboardFormatAvailable(CF_BITMAP).is_ok() {
        if let Ok((rgba, w, h)) = read_bitmap_rgba() {
            return Some((RawClip::Image(RawImage::Bitmap(rgba, w, h)), owner));
        }
    }
    if IsClipboardFormatAvailable(CF_HDROP).is_ok() {
        if let PayloadRead::Ok(bytes) = read_global_bytes(CF_HDROP, MAX_READ_BYTES) {
            let paths = super::parse_hdrop(&bytes);
            if !paths.is_empty() {
                return Some((RawClip::Files(paths), owner));
            }
        }
    }
    None
}

/// 整块抄出某个格式负载的结局。比 `Option<Vec<u8>>` 多分一档 `TooLarge`：
/// "格式在、只是比上限大"要能被上面说成"图片太大没收录"，而不是和"没有内容"一起静默返回。
enum PayloadRead {
    Ok(Vec<u8>),
    TooLarge(usize),
    Unavailable,
}

/// 整块抄出某个格式的负载。超过上限就放弃：读进来再判会先分配一大块内存。
unsafe fn read_global_bytes(fmt: u32, max_bytes: usize) -> PayloadRead {
    let Ok(h) = GetClipboardData(fmt) else {
        return PayloadRead::Unavailable;
    };
    let hg = HGLOBAL(h.0);
    let size = GlobalSize(hg);
    if size == 0 {
        return PayloadRead::Unavailable;
    }
    if size > max_bytes {
        return PayloadRead::TooLarge(size);
    }
    let p = GlobalLock(hg);
    if p.is_null() {
        return PayloadRead::Unavailable;
    }
    let bytes = std::slice::from_raw_parts(p as *const u8, size).to_vec();
    let _ = GlobalUnlock(hg);
    PayloadRead::Ok(bytes)
}

/// 图片格式在、但负载超过读取上限：这是"太大没收录"，要留一句话，不能静默丢掉。
fn note_image_too_large(bytes: usize) {
    super::note_capture_issue(format!(
        "剪贴板图片太大（约 {} MB），超过单张处理上限，这一张没收录",
        bytes / (1024 * 1024)
    ));
}

/// 剪贴板里的 `CF_BITMAP`（GDI 句柄）→ RGBA。必须在剪贴板锁内调用：
/// 那个句柄只在我们开着剪贴板的这段时间里有效。
unsafe fn read_bitmap_rgba() -> Result<(Vec<u8>, u32, u32), String> {
    let h = GetClipboardData(CF_BITMAP).map_err(|e| format!("取 CF_BITMAP 失败：{e}"))?;
    let hbmp = HBITMAP(h.0);
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        hbmp.into(),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut core::ffi::c_void),
    );
    if got == 0 {
        return Err("读 CF_BITMAP 尺寸失败（GetObjectW）".to_string());
    }
    let (w, hgt) = (bm.bmWidth, bm.bmHeight);
    if w <= 0 || hgt <= 0 {
        return Err(format!("CF_BITMAP 尺寸异常（{w}x{hgt}）"));
    }
    super::check_image_dims(w as u32, hgt as u32)?;
    let mut buf = vec![0u8; w as usize * hgt as usize * 4];
    let dc = GetDC(None);
    if dc.is_invalid() {
        return Err("GetDC 失败：拿不到设备上下文".to_string());
    }
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = crate::capture::win::dib_header(w as u32, hgt as u32);
    let lines = GetDIBits(
        dc,
        hbmp,
        0,
        hgt as u32,
        Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, dc);
    if lines != hgt {
        return Err(format!("GetDIBits 只取回 {lines} 行，应为 {hgt} 行"));
    }
    // BGRA → RGBA；GDI 位图通常不填 alpha，全零时按不透明处理。
    let mut any_alpha = false;
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        any_alpha |= px[3] != 0;
    }
    if !any_alpha {
        for px in buf.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok((buf, w as u32, hgt as u32))
}

fn privacy_formats() -> (u32, u32, u32) {
    static CACHE: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| unsafe {
        (
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        )
    })
}

unsafe fn read_dword_format(fmt: u32) -> Option<u32> {
    if fmt == 0 || IsClipboardFormatAvailable(fmt).is_err() {
        return None;
    }
    let h = GetClipboardData(fmt).ok()?;
    let hg = HGLOBAL(h.0);
    if GlobalSize(hg) < 4 {
        return None;
    }
    let p = GlobalLock(hg);
    if p.is_null() {
        return None;
    }
    let v = *(p as *const u32);
    let _ = GlobalUnlock(hg);
    Some(v)
}

unsafe fn read_unicode_text() -> TextRead {
    let Ok(h) = GetClipboardData(CF_UNICODETEXT) else {
        return TextRead::Unreadable;
    };
    let hg = HGLOBAL(h.0);
    let bytes = GlobalSize(hg);
    let units = bytes / 2;
    // 上限在拷贝之前就挡掉：先读进内存再判超限会让一条几 MB 的复制多一次全量分配。
    match super::text_read_verdict(units, super::capture_config().max_text_bytes) {
        super::TextReadVerdict::Empty => return TextRead::Unreadable,
        super::TextReadVerdict::TooLarge => return TextRead::TooLarge { units },
        super::TextReadVerdict::Ok => {}
    }
    let p = GlobalLock(hg);
    if p.is_null() {
        return TextRead::Unreadable;
    }
    let units = std::slice::from_raw_parts(p as *const u16, units);
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]);
    let _ = GlobalUnlock(hg);
    TextRead::Text(text)
}

/// 把文本写进剪贴板。返回后调用方可以关窗/还焦点，粘贴由用户自己按 Ctrl+V。
pub fn write_text(text: &str) -> Result<(), String> {
    write_text_inner(text, true)
}

/// 测试用：读当前的纯文本（保存/恢复用户的剪贴板，别让用例把人家正在粘的东西弄丢）。
#[cfg(any(test, feature = "test-utils"))]
pub fn read_text_for_test() -> Option<String> {
    let owner = super::super::capture::win::clip_owner_hwnd().ok();
    if unsafe { OpenClipboard(owner) }.is_err() {
        return None;
    }
    let text = match unsafe { read_unicode_text() } {
        TextRead::Text(t) => Some(t),
        _ => None,
    };
    let _ = unsafe { CloseClipboard() };
    text
}

fn write_text_inner(text: &str, mark_self: bool) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    let owner = super::super::capture::win::clip_owner_hwnd()?;
    let mut last = String::from("未尝试");
    for attempt in 1..=5u32 {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => {
                let result = unsafe { write_text_locked(&wide, bytes) };
                // 序号必须在锁内、关之前记：顺序反了监听线程会抢在记录之前入库。
                let touched = !matches!(&result, Err(WriteError::Untouched(_)));
                if mark_self && touched {
                    note_self_sequence(unsafe { GetClipboardSequenceNumber() });
                    // 只有真写成功才记内容哈希。清空后写失败时剪贴板里没有这段文本，
                    // 记了反而会把用户几秒内从别处复制同样文字的那一笔误当自己写的。
                    if result.is_ok() {
                        super::note_self_text(text);
                    }
                }
                if let Err(e) = unsafe { CloseClipboard() } {
                    tracing::warn!("关闭剪贴板失败（本次结果仍按 {result:?} 上报）：{e}");
                }
                return match result {
                    Ok(()) => Ok(()),
                    Err(WriteError::Untouched(e)) | Err(WriteError::ClearedButFailed(e)) => Err(e),
                };
            }
            Err(e) => last = format!("{e}"),
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Err(format!("剪贴板被其它程序占用，重试 5 次后放弃：{last}"))
}

/// 把一组文件路径写进剪贴板（`CF_HDROP`）。调用方负责先过滤掉已经不在的路径。
pub fn write_files(paths: &[String]) -> Result<usize, String> {
    if paths.is_empty() {
        return Err("没有可写的文件路径".to_string());
    }
    let files: Vec<std::path::PathBuf> = paths.iter().map(std::path::PathBuf::from).collect();
    let payload = crate::capture::win::hdrop_payload(&files);
    let owner = super::super::capture::win::clip_owner_hwnd()?;
    let mut last = String::from("未尝试");
    for attempt in 1..=5u32 {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => {
                let result = unsafe { write_hdrop_locked(&payload) };
                if result.is_ok() {
                    // 与写文本同一条口径：序号在锁内、Close 之前记。
                    note_self_sequence(unsafe { GetClipboardSequenceNumber() });
                }
                if let Err(e) = unsafe { CloseClipboard() } {
                    tracing::warn!("关闭剪贴板失败（本次结果仍按 {result:?} 上报）：{e}");
                }
                return result.map(|_| paths.len());
            }
            Err(e) => last = format!("{e}"),
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Err(format!("剪贴板被其它程序占用，重试 5 次后放弃：{last}"))
}

unsafe fn write_hdrop_locked(payload: &[u8]) -> Result<(), String> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, payload.len())
        .map_err(|e| format!("分配剪贴板内存失败：{e}"))?;
    let dst = GlobalLock(hg);
    if dst.is_null() {
        let _ = GlobalFree(Some(hg));
        return Err("GlobalLock 返回空指针".to_string());
    }
    std::ptr::copy_nonoverlapping(payload.as_ptr(), dst as *mut u8, payload.len());
    let _ = GlobalUnlock(hg);
    if let Err(e) = EmptyClipboard() {
        let _ = GlobalFree(Some(hg));
        return Err(format!("清空剪贴板失败：{e}"));
    }
    if let Err(e) = SetClipboardData(CF_HDROP, Some(HANDLE(hg.0))) {
        let _ = GlobalFree(Some(hg));
        return Err(format!("写入剪贴板失败：{e}"));
    }
    Ok(())
}

#[derive(Debug)]
enum WriteError {
    /// 还没动用户的内容（备料/打开失败）。
    Untouched(String),
    /// 已经清空、但新内容没写进去。
    ClearedButFailed(String),
}

unsafe fn write_text_locked(wide: &[u16], bytes: usize) -> Result<(), WriteError> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, bytes)
        .map_err(|e| WriteError::Untouched(format!("分配剪贴板内存失败：{e}")))?;
    let dst = GlobalLock(hg);
    if dst.is_null() {
        let _ = GlobalFree(Some(hg));
        return Err(WriteError::Untouched("GlobalLock 返回空指针".to_string()));
    }
    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst as *mut u16, wide.len());
    let _ = GlobalUnlock(hg);
    if let Err(e) = EmptyClipboard() {
        let _ = GlobalFree(Some(hg));
        return Err(WriteError::Untouched(format!("清空剪贴板失败：{e}")));
    }
    if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hg.0))) {
        let _ = GlobalFree(Some(hg));
        return Err(WriteError::ClearedButFailed(format!("写入剪贴板失败：{e}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空串或纯空白 CF_UNICODETEXT 不是一条内容，必须让读取方继续尝试图片/文件格式；
    /// 否则应用复制图片时顺手放一个空文本格式，整笔采集会被静默吞掉。超限文本相反，
    /// 仍要直接了结，不能把一份过长文本落成图片。
    #[test]
    fn blank_unicode_text_falls_through_instead_of_blocking_other_formats() {
        assert!(text_read_as_clip(TextRead::Text(String::new())).is_none());
        assert!(text_read_as_clip(TextRead::Text(" \n\t ".to_string())).is_none());
        assert!(text_read_as_clip(TextRead::Unreadable).is_none());
        assert!(matches!(
            text_read_as_clip(TextRead::Text("真实文本".to_string())),
            Some(RawClip::Text(t)) if t == "真实文本"
        ));
        assert!(matches!(
            text_read_as_clip(TextRead::TooLarge { units: 99 }),
            Some(RawClip::TextTooLarge { units: 99 })
        ));
    }
}
