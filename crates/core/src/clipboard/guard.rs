//! 采集侧的进程内状态（从 `clipboard/mod.rs` 抽出，逻辑未改）。
//!
//! 四件事：临时暂停记录、监听故障、"这一笔没收进来"的原因（60 秒）、自写抑制（序号 + 内容哈希）。
//! 全是进程级全局，不碰库也不碰剪贴板句柄 —— 监听线程与 UI 线程都读这里。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(windows)]
use super::win;
use super::{now_ms, sha256_hex};

/// 自己刚写进剪贴板时的序号。监听线程看到同一个序号就跳过，避免"程序自己复制"也进历史。
///
/// 写入方必须在**持有剪贴板锁时**、`CloseClipboard` 之前记录，顺序反了监听线程会抢在
/// 记录之前读到并入库（`GetClipboardSequenceNumber` 在锁内才是稳定的）。
static SELF_SEQ: AtomicU32 = AtomicU32::new(0);

/// 本次运行里的临时暂停（托盘「暂停 15 分钟」）。与 `[clipboard] enabled` 不同：
/// 这条不落盘，重启就恢复记录；0 = 没暂停。
pub(super) static PAUSED_UNTIL_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

pub fn pause_for(seconds: i64) {
    if seconds > 0 {
        PAUSED_UNTIL_MS.store(
            now_ms().saturating_add(seconds.saturating_mul(1000)),
            Ordering::Release,
        );
    }
}

/// 取消本次运行里的临时暂停（托盘/弹窗里的「恢复记录」）。
///
/// 暂停只有 15/60 两档时，点错一次就得等满或重启；这条是那条路的反向出口。
pub fn resume_now() {
    PAUSED_UNTIL_MS.store(0, Ordering::Release);
}

/// 暂停到什么时候（Unix ms）；0 = 没暂停（过期也当没暂停）。
pub fn pause_until_ms() -> i64 {
    let until = PAUSED_UNTIL_MS.load(Ordering::Acquire);
    if until > now_ms() {
        until
    } else {
        0
    }
}

pub fn is_paused() -> bool {
    pause_until_ms() > 0
}

/// 监听线程的健康状况：`None` = 正常；`Some(原因)` = 这一跑不会再有新复制进来。
///
/// 只在日志里说等于没说：弹窗照常打开、旧记录还在，用户会以为仍在记录。GUI 读它，
/// 在弹窗与管理页上把结论说出来（原因保留一句，全文在日志里）。
static WATCHER_FAULT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 采集链路当前有没有故障（`Some` 里是人能读的一句话）。
pub fn watcher_fault() -> Option<String> {
    WATCHER_FAULT.lock().ok().and_then(|slot| slot.clone())
}

/// 采集链路挂掉时留一句话。写它的三处：监听线程起不来、线程退出、启动时库打不开。
pub fn report_watcher_fault(reason: impl Into<String>) {
    if let Ok(mut slot) = WATCHER_FAULT.lock() {
        *slot = Some(reason.into());
    }
}

/// 监听真的起来了才清：启动失败后被别处顺手清掉，下一条故障就没出口了。
pub(super) fn clear_watcher_fault() {
    if let Ok(mut slot) = WATCHER_FAULT.lock() {
        *slot = None;
    }
}

/// "这一笔没收进来"的原因只留 60 秒：它不是监听故障，用户下一次成功复制就该盖掉它，
/// 也不该永久顶掉页脚的提示。
const CAPTURE_NOTICE_TTL_MS: i64 = 60_000;
struct CaptureNotice {
    order: u64,
    issue: Option<(i64, String)>,
}

static CAPTURE_NOTICE: std::sync::Mutex<CaptureNotice> = std::sync::Mutex::new(CaptureNotice {
    order: 0,
    issue: None,
});
static CAPTURE_ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// 上一次成功清空时领的"采集起点界"：起点**早于**它的采集一律丢弃（那是清空前的旧件）。
///
/// 为什么不按代次相等判：代次只能在删除成功之后推进，而删行 + 清图片可能持续几百毫秒 ——
/// 用户在这段里复制的那一笔（起点的号比界大）会被"代次还没推进"误杀，历史里静默没有它。
/// 界在**删除之前**领，失败时不落界：失败的清空不会丢掉队列里那些旧件。
pub(super) static CLEARED_CAPTURE_START: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(super) static CLEARED_CLIPBOARD_SEQUENCE: AtomicU32 = AtomicU32::new(0);

pub(super) fn next_capture_order() -> u64 {
    CAPTURE_ORDER.fetch_add(1, Ordering::Relaxed)
}

/// 一次采集**开始**时领的号（读剪贴板之前领，与 `capture_order` 共用同一枚递增计数器）。
///
/// 与 [`CLEARED_CAPTURE_START`] 比大小：起点在界之前的采集属于"清空前那一笔"，
/// 哪怕它的解码/落盘跨过了整次清空；起点在界之后的（清空进行中复制的那一笔）必须留下。
pub(super) fn capture_start_mark() -> u64 {
    next_capture_order()
}

/// 清空历史与采集入库之间的互斥闸。
///
/// 清空要原子地完成「取待删名单 → 取序号/采集界 → 删行 → 落界」；采集入库要原子地完成
/// 「看清空界 → 判重 → 写库」。两者交错时，清空前采集的一笔可能在清空的 SELECT 之后
/// 才写进去——它不在删行名单里，清空结束后仍留在历史上（用户点了清空却漏一条）。
pub(super) fn clear_gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

pub(super) fn record_clear_capture_start(boundary: u64) {
    CLEARED_CAPTURE_START.fetch_max(boundary, Ordering::Release);
}

/// 这次采集该不该按"清空前的旧件"丢掉。
///
/// 两条各自挡一类：起点早于界（清空开始之前就已经在读的那一笔）；或读到的剪贴板序号
/// 不晚于清空时记下的序号（旧内容被监听消息迟到地重读一遍 —— 起点虽晚，内容仍是旧的）。
pub(super) fn capture_is_cleared(
    start: u64,
    boundary: u64,
    sequence: u32,
    cleared_sequence: u32,
) -> bool {
    // `GetClipboardSequenceNumber` 失败会返回 0（未知，不是真实序号）。"从未清空"
    // 时 cleared_sequence 也是 0；把未知的 0 当真实序号比较，会让 `0 <= 0` 把每一条
    // 采集都判成清空前的旧件，剪贴板历史从此静默停止收录。序号这一关只在两边都
    // 拿到真实序号时生效；起点界仍然照常拦清空前的采集。
    let seq_says_old = sequence != 0 && cleared_sequence != 0 && sequence <= cleared_sequence;
    start < boundary || seq_says_old
}

pub(super) fn current_clipboard_sequence() -> u32 {
    #[cfg(windows)]
    {
        win::clipboard_sequence()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub(super) fn record_clear_sequence(sequence: u32) {
    CLEARED_CLIPBOARD_SEQUENCE.fetch_max(sequence, Ordering::Release);
}

/// 已经成功入库的剪贴板序号（按库路径分桶，只在本次进程内有效）。
///
/// Windows 会为一次复制重复发 `WM_CLIPBOARDUPDATE`，后台占用重试也会再读同一份剪贴板：
/// 同一个序号可能先后交来两件 `Captured`。条目/次数只在第一件入库，后到的必须跳过；
/// 用户真的再复制一次同一段文本时序号会变，仍照常记一次。
///
/// 不落盘：序号在系统重启后会重新变小，持久化会把重启后的新复制误当重复。
static INGESTED_SEQUENCES: OnceLock<Mutex<HashMap<PathBuf, VecDeque<u32>>>> = OnceLock::new();
const INGESTED_SEQUENCE_CAP: usize = 256;

pub(super) fn sequence_already_ingested(sequence: u32) -> bool {
    if sequence == 0 {
        return false;
    }
    let key = super::db_path();
    INGESTED_SEQUENCES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .is_some_and(|recent| recent.contains(&sequence))
}

pub(super) fn remember_ingested_sequence(sequence: u32) {
    if sequence == 0 {
        return;
    }
    let key = super::db_path();
    let mut map = INGESTED_SEQUENCES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let recent = map.entry(key).or_default();
    if recent.contains(&sequence) {
        return;
    }
    if recent.len() >= INGESTED_SEQUENCE_CAP {
        recent.pop_front();
    }
    recent.push_back(sequence);
}

#[cfg(test)]
pub(super) fn reset_clear_sequence_for_test() {
    CLEARED_CLIPBOARD_SEQUENCE.store(0, Ordering::Release);
    // 清空界是进程级全局：用例之间必须一起归零，否则上一个用例落的界会把下一个用例
    // "当前时刻"的采集全判成旧件（起点号虽然一直在涨，但界也可能比它大）。
    CLEARED_CAPTURE_START.store(0, Ordering::Release);
}

pub(super) fn update_capture_notice(order: u64, issue: Option<String>) {
    if let Ok(mut slot) = CAPTURE_NOTICE.lock() {
        // 排队中的旧收录完成，不能覆盖监听线程刚报告的新失败。
        if order >= slot.order {
            slot.order = order;
            slot.issue = issue.map(|msg| (now_ms(), msg));
        }
    }
}

/// 记一条"这次复制没收录"的原因（文本超限、图片超限、剪贴板被占用……）。
pub fn note_capture_issue(msg: impl Into<String>) {
    update_capture_notice(next_capture_order(), Some(msg.into()));
}

#[cfg(test)]
pub(super) fn note_capture_ok() {
    update_capture_notice(next_capture_order(), None);
}

/// 最近一条未收录原因（只在 60 秒内返回）。`now_ms` 由调用方给，新鲜度能脱离时钟单测。
pub fn capture_notice(now_ms: i64) -> Option<String> {
    let slot = CAPTURE_NOTICE.lock().ok()?;
    slot.issue.as_ref().and_then(|(at, msg)| {
        (now_ms.saturating_sub(*at) < CAPTURE_NOTICE_TTL_MS).then(|| msg.clone())
    })
}

/// 同一类噪声日志要不要记：距上次已经超过 `window_ms`（或从没记过）。剪贴板被占用
/// 可能一秒发生好几次，逐条写会把日志刷满。
pub fn should_log(prev_ms: Option<i64>, now_ms: i64, window_ms: i64) -> bool {
    prev_ms.is_none_or(|prev| now_ms.saturating_sub(prev) >= window_ms)
}

/// 复制后是否自动向原窗口粘贴（v2 自动粘贴）。
///
/// 默认开：剪贴板弹窗的主路径就是"选中即粘"，还要用户再按一次 Ctrl+V 等于让热键白按。
/// 关掉的人仍然只复制，弹窗行为与 v1.2 一致。
pub fn auto_paste_enabled() -> bool {
    crate::config::instance().get_bool("clipboard", "auto_paste", true)
}

/// 这个窗口是不是本进程的。自动粘贴先要排掉"粘回自己"（比如从主窗打开弹窗）。
#[cfg(windows)]
pub fn window_belongs_to_us(hwnd: isize) -> bool {
    crate::app_stats::window_process_id(hwnd) == Some(std::process::id())
}

pub fn note_self_sequence(seq: u32) {
    if seq != 0 {
        SELF_SEQ.store(seq, Ordering::Release);
    }
}

pub fn is_self_sequence(seq: u32) -> bool {
    seq != 0 && SELF_SEQ.load(Ordering::Acquire) == seq
}

/// 自己刚写进去的文本（哈希 + 时刻）。序号在系统剪贴板服务/历史面板插一脚时会跳，
/// 光靠序号会漏；内容哈希加一个短窗口兜住"同一段文本被服务重新发布"这一次。
/// 窗口只有 3 秒：用户在这之后主动复制同一段文本仍然会被收录。
static SELF_TEXT: std::sync::Mutex<Option<(String, std::time::Instant)>> =
    std::sync::Mutex::new(None);

pub fn note_self_text(text: &str) {
    let hash = sha256_hex(text.as_bytes());
    if let Ok(mut slot) = SELF_TEXT.lock() {
        *slot = Some((hash, std::time::Instant::now()));
    }
}

pub fn is_self_text(text: &str) -> bool {
    let Ok(mut slot) = SELF_TEXT.lock() else {
        return false;
    };
    let Some((hash, at)) = slot.as_ref() else {
        return false;
    };
    if at.elapsed() > std::time::Duration::from_secs(3) {
        *slot = None;
        return false;
    }
    *hash == sha256_hex(text.as_bytes())
}
