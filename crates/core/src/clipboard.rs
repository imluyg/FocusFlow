//! 剪贴板历史（文本 / 图片 / 文件）。
//!
//! 与截图那条路的边界：`capture` 负责把图写进剪贴板，这里负责**读回用户复制的内容**。
//!
//! 线程模型：监听线程只读剪贴板、做判定（图片在这里解码并落盘），然后把一件 `Captured`
//! 经通道交给 UI 线程；入库由 UI 线程做。附属库连接是线程本地池（`db::connection::aux_conn`），
//! 单写者省掉了退出刷新、`clear_aux_cache`、换数据目录时的跨线程协调。
//!
//! 隐私口径（写进代码而不是只写进文档）：
//! - 收 `CF_UNICODETEXT`、图片（`PNG` / `CF_DIB`）与 `CF_HDROP`；富文本不碰。
//! - 三种类型共用同一套隐私判定：三个隐私格式、排除进程、自写抑制。
//! - 超长文本**整条跳过**，不截断保存：用户点它粘贴却得到半截，比不收录更坏。
//! - `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory=0`、
//!   `CanUploadToCloudClipboard=0` 三个格式任一生效都不收录。
//! - 来源应用取剪贴板所有者窗口的进程名；取不到就留空，**不回退前台窗口**——
//!   后台复制/热键复制会把来源记到前台应用上，错数据比空数据更坏。
//! - 日志里只记长度与 hash 前缀，绝不记内容。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use crate::paths;

/// 单条文本上限的默认值（字节）。超过整条跳过，不截断。
pub const DEFAULT_MAX_TEXT_BYTES: usize = 16 * 1024;
pub const DEFAULT_MAX_ITEMS: i64 = 500;
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
/// 次数台账（`clipboard_daily`）保留多少天。`trim` 按它删旧行，统计也只念这一段：
/// 两处共用同一个数，「近一年复制」才不会在别处漂成另一种窗口。
const LEDGER_DAYS: i64 = 365;
/// 未固定条目的总字节上限。固定项不计入（用户显式保护的内容不该被别人挤掉）。
///
/// 图片按落盘 PNG 的大小计入。默认给到 64 MB：一张 4K 截图的 PNG 常有 3–8 MB，
/// 8 MB 的总预算会让第二张图就把第一张裁掉，图片支持等于摆设。
pub const DEFAULT_MAX_TOTAL_BYTES: i64 = 64 * 1024 * 1024;

/// 单张图片的默认上限（PNG 字节）。超限整张跳过 —— 不缩放了再收：用户复制的是原图，
/// 存一份已经被压过的版本，粘回去就变糊了。
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// 图片轴长/总像素上限。只防御"解出来要 4 GB"的坏数据，正常截图远低于这个。
pub const MAX_IMAGE_SIDE: u32 = 8192;
pub const MAX_IMAGE_PIXELS: u64 = 32_000_000;
/// 缩略图长边（像素）。列表里只画 32–48 px，留到 160 是为了高分屏下仍不发虚。
pub const THUMB_MAX_SIDE: u32 = 160;

/// 一条记录最多带多少个文件路径。再多就只是"路径列表"，收进历史也没有粘贴价值。
pub const MAX_FILES_PER_ITEM: usize = 20;
/// 单条路径的字符上限。Windows 长路径上限 32767，这里按"够用且不让一条记录吃掉整库"取。
pub const MAX_FILE_PATH_CHARS: usize = 1024;

/// 默认排除的进程（密码管理器）。格式标记（`CanIncludeInClipboardHistory=0` 那三项）
/// 是更可靠的一层，但并非所有管理器都设；这份名单是兜底的隐私保险丝。
pub const DEFAULT_EXCLUDE: &str = "1Password.exe,Bitwarden.exe,KeePass.exe,KeePassXC.exe,LastPass.exe,Dashlane.exe,Keeper.exe,Enpass.exe,RoboForm.exe,NordPass.exe";

/// 自己刚写进剪贴板时的序号。监听线程看到同一个序号就跳过，避免"程序自己复制"也进历史。
///
/// 写入方必须在**持有剪贴板锁时**、`CloseClipboard` 之前记录，顺序反了监听线程会抢在
/// 记录之前读到并入库（`GetClipboardSequenceNumber` 在锁内才是稳定的）。
static SELF_SEQ: AtomicU32 = AtomicU32::new(0);

/// 本次运行里的临时暂停（托盘「暂停 15 分钟」）。与 `[clipboard] enabled` 不同：
/// 这条不落盘，重启就恢复记录；0 = 没暂停。
static PAUSED_UNTIL_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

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
fn clear_watcher_fault() {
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
static CLEARED_CAPTURE_START: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CLEARED_CLIPBOARD_SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn next_capture_order() -> u64 {
    CAPTURE_ORDER.fetch_add(1, Ordering::Relaxed)
}

/// 一次采集**开始**时领的号（读剪贴板之前领，与 `capture_order` 共用同一枚递增计数器）。
///
/// 与 [`CLEARED_CAPTURE_START`] 比大小：起点在界之前的采集属于"清空前那一笔"，
/// 哪怕它的解码/落盘跨过了整次清空；起点在界之后的（清空进行中复制的那一笔）必须留下。
fn capture_start_mark() -> u64 {
    next_capture_order()
}

fn record_clear_capture_start(boundary: u64) {
    CLEARED_CAPTURE_START.fetch_max(boundary, Ordering::Release);
}

/// 这次采集该不该按"清空前的旧件"丢掉。
///
/// 两条各自挡一类：起点早于界（清空开始之前就已经在读的那一笔）；或读到的剪贴板序号
/// 不晚于清空时记下的序号（旧内容被监听消息迟到地重读一遍 —— 起点虽晚，内容仍是旧的）。
fn capture_is_cleared(start: u64, boundary: u64, sequence: u32, cleared_sequence: u32) -> bool {
    start < boundary || sequence <= cleared_sequence
}

fn current_clipboard_sequence() -> u32 {
    #[cfg(windows)]
    {
        win::clipboard_sequence()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

fn record_clear_sequence(sequence: u32) {
    CLEARED_CLIPBOARD_SEQUENCE.fetch_max(sequence, Ordering::Release);
}

#[cfg(test)]
fn reset_clear_sequence_for_test() {
    CLEARED_CLIPBOARD_SEQUENCE.store(0, Ordering::Release);
    // 清空界是进程级全局：用例之间必须一起归零，否则上一个用例落的界会把下一个用例
    // "当前时刻"的采集全判成旧件（起点号虽然一直在涨，但界也可能比它大）。
    CLEARED_CAPTURE_START.store(0, Ordering::Release);
}

fn update_capture_notice(order: u64, issue: Option<String>) {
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
fn note_capture_ok() {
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

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn db_path() -> PathBuf {
    paths::data_dir().join("focusflow_clipboard.db")
}

fn open() -> rusqlite::Result<crate::db::connection::AuxConn> {
    crate::db::connection::aux_conn(&db_path(), |conn| {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "synchronous", "NORMAL").ok();
        conn.busy_timeout(Duration::from_secs(15)).ok();
    })
}

/// 幂等建表。和另外几块附属库一样：没有版本号，只有 `CREATE TABLE IF NOT EXISTS`。
///
/// v1.2 加了图片/文件那几列：新库直接建全，旧库走 `ensure_item_columns` 的
/// `ALTER TABLE … ADD COLUMN`（每列各自判一次，半截迁移下次启动会补完）。
pub fn init_db() -> anyhow::Result<()> {
    let conn = open().map_err(|e| anyhow::anyhow!("打开剪贴板库失败：{e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clipboard_items (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            content    TEXT    NOT NULL,
            hash       TEXT    NOT NULL,
            source_app TEXT    NOT NULL DEFAULT '',
            copied_at  INTEGER NOT NULL,
            pinned     INTEGER NOT NULL DEFAULT 0,
            byte_len   INTEGER NOT NULL,
            kind       TEXT    NOT NULL DEFAULT 'text',
            image_path TEXT    NOT NULL DEFAULT '',
            thumb_path TEXT    NOT NULL DEFAULT '',
            file_paths TEXT    NOT NULL DEFAULT '',
            width      INTEGER NOT NULL DEFAULT 0,
            height     INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_clip_copied ON clipboard_items(pinned DESC, copied_at DESC);
        CREATE TABLE IF NOT EXISTS clipboard_daily (
            day        TEXT    NOT NULL,
            source_app TEXT    NOT NULL DEFAULT '',
            count      INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (day, source_app)
        );
        CREATE TABLE IF NOT EXISTS clipboard_snippets (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT    NOT NULL,
            content    TEXT    NOT NULL,
            created_at INTEGER NOT NULL,
            use_count  INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    ensure_item_columns(&conn)?;
    ensure_kind_hash_index(&conn)?;
    // 数据目录换过（设置页「更改数据文件夹」或整个便携目录被搬走）时，行里存的绝对路径
    // 仍指向旧根，而图片已随 data/ 整棵复制到新根。先按行内 hash 把陈旧路径改回当前目录，
    // 再清扫 —— 顺序反了会把新根下这些文件当孤儿删掉。
    match repair_stale_image_paths(&conn) {
        Ok(n) if n > 0 => {
            tracing::info!(
                "剪贴板图片路径已按当前数据目录改写 {n} 处（数据目录换过或程序目录被搬走）"
            );
        }
        Ok(_) => {}
        Err(e) => {
            // 与清扫同一条口径：读不出来/改不动就不清理。半截改写后照常清扫会误删。
            tracing::warn!(
                "剪贴板图片路径修不回来（{e}）：这一轮跳过孤儿图片清理，宁可不删也不误删"
            );
            return Ok(());
        }
    }
    sweep_orphan_images(&conn);
    Ok(())
}

/// v1.1 及更早的库只有前七列。补列是 `ALTER TABLE … ADD COLUMN`（自带提交），
/// 所以每列单独判、单独补：任何一列失败都带着原因返回，已经补上的列不会因为
/// 后面失败而被误判成"迁移没跑过"。
fn ensure_item_columns(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    use crate::db::connection::{column_presence, Presence};

    const EXTRA: [(&str, &str); 6] = [
        ("kind", "TEXT NOT NULL DEFAULT 'text'"),
        ("image_path", "TEXT NOT NULL DEFAULT ''"),
        ("thumb_path", "TEXT NOT NULL DEFAULT ''"),
        ("file_paths", "TEXT NOT NULL DEFAULT ''"),
        ("width", "INTEGER NOT NULL DEFAULT 0"),
        ("height", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (name, decl) in EXTRA {
        match column_presence(conn, "clipboard_items", name) {
            Presence::Yes => {}
            Presence::No => {
                conn.execute(
                    &format!("ALTER TABLE clipboard_items ADD COLUMN {name} {decl}"),
                    [],
                )
                .map_err(|e| anyhow::anyhow!("剪贴板迁移：补 {name} 列失败：{e}"))?;
            }
            Presence::Unreadable(why) => {
                // 读不出列清单就不能补列（补错是 duplicate column），但也不能假装这列在：
                // 带着原因失败，调用方会把这层能力关掉并说出来。
                anyhow::bail!("剪贴板迁移：读不出 clipboard_items 有没有 {name} 这一列（{why}）");
            }
        }
    }
    Ok(())
}

fn ensure_kind_hash_index(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_clip_hash;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_clip_hash_kind
         ON clipboard_items(kind, hash);",
    )
    .map_err(|e| anyhow::anyhow!("剪贴板迁移：按类型去重索引失败：{e}"))
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    pub enabled: bool,
    pub max_items: i64,
    pub retention_days: i64,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub max_total_bytes: i64,
    pub exclude: Vec<String>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_items: DEFAULT_MAX_ITEMS,
            retention_days: DEFAULT_RETENTION_DAYS,
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            exclude: Vec::new(),
        }
    }
}

pub fn capture_config() -> CaptureConfig {
    let cfg = crate::config::instance();
    let (exclude, widened) =
        crate::app_stats::parse_exclude(&cfg.get_or("clipboard", "exclude", DEFAULT_EXCLUDE));
    if !widened.is_empty() {
        // 配置里写了不带扩展名的项时，每次复制都会走这里；只提醒一次，别把日志刷满。
        static WARNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        if WARNED.set(()).is_ok() {
            tracing::warn!(
                "剪贴板排除清单里有没写扩展名的项（已按补 .exe 处理）：{}",
                widened.join(", ")
            );
        }
    }
    CaptureConfig {
        enabled: cfg.get_bool("clipboard", "enabled", true),
        max_items: cfg
            .get_int("clipboard", "max_items", DEFAULT_MAX_ITEMS)
            .max(0),
        retention_days: cfg
            .get_int("clipboard", "retention_days", DEFAULT_RETENTION_DAYS)
            .max(0),
        max_text_bytes: cfg
            .get_int("clipboard", "max_text_bytes", DEFAULT_MAX_TEXT_BYTES as i64)
            .clamp(1, 4 * 1024 * 1024) as usize,
        max_image_bytes: cfg
            .get_int(
                "clipboard",
                "max_image_bytes",
                DEFAULT_MAX_IMAGE_BYTES as i64,
            )
            .clamp(1, 64 * 1024 * 1024) as usize,
        // 0 = 不设上限（与 `trim_plan` 的口径一致）。
        max_total_bytes: cfg
            .get_int(
                "clipboard",
                "max_total_mb",
                DEFAULT_MAX_TOTAL_BYTES / (1024 * 1024),
            )
            .clamp(0, 4096)
            .saturating_mul(1024 * 1024),
        exclude,
    }
}

// ---------------------------------------------------------------------------
// 采集判定（纯函数，可脱离窗口与库单测）
// ---------------------------------------------------------------------------

/// 三个隐私格式的实际读数。`None` = 格式不存在；`Some(0)` = 应用明确说"别收"。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrivacyFlags {
    pub exclude_monitor: bool,
    pub history_flag: Option<u32>,
    pub cloud_flag: Option<u32>,
}

/// `true` = 可以收录。
pub fn privacy_verdict(flags: PrivacyFlags) -> bool {
    !(flags.exclude_monitor || flags.history_flag == Some(0) || flags.cloud_flag == Some(0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextVerdict {
    Ok,
    Empty,
    TooLarge,
}

pub fn text_verdict(text: &str, max_bytes: usize) -> TextVerdict {
    if text.trim().is_empty() {
        return TextVerdict::Empty;
    }
    if text.len() > max_bytes {
        return TextVerdict::TooLarge;
    }
    TextVerdict::Ok
}

/// `CF_UNICODETEXT` 的单位（UTF-16 单元）预检上限。字节上限换算成单元再多给两个：
/// 结尾 NUL 占一个，另一个留给"字节刚好在限内、单元数对不齐"的边角。
pub fn text_precheck_units(max_bytes: usize) -> usize {
    max_bytes.saturating_add(2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextReadVerdict {
    /// 尺寸在可读范围：照常拷出来，再按字节判一次。
    Ok,
    /// 超过预检上限：别拷，也别落到图片/文件那几路。
    TooLarge,
    /// 连一个字符都没有。
    Empty,
}

/// 只凭剪贴板报出来的单元数就判这一条文本能不能读。字节判据要拿到内容才算得出来，
/// 而这一步的目的就是"别把一段超过上限的文本先整个搬进内存"。
pub fn text_read_verdict(units: usize, max_bytes: usize) -> TextReadVerdict {
    if units == 0 {
        TextReadVerdict::Empty
    } else if units > text_precheck_units(max_bytes) {
        TextReadVerdict::TooLarge
    } else {
        TextReadVerdict::Ok
    }
}

/// 来源应用是否不在排除清单里（大小写不敏感）。
pub fn source_allowed(source: &str, exclude: &[String]) -> bool {
    source.is_empty() || crate::app_stats::is_recordable(source, exclude)
}

/// 来源应用名归一：去首尾空白；空就是空，不编一个"未知"出来。
pub fn normalize_source_app(source: &str) -> String {
    source.trim().to_string()
}

pub fn day_key(ts_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string())
}

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Image,
    File,
}

impl ClipKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ClipKind::Text => "text",
            ClipKind::Image => "image",
            ClipKind::File => "file",
        }
    }

    /// 库里读到不认识的值时按文本处理：这是 v1 唯一的类型，也是最无害的退路
    /// （宁可把一个坏值当文本展示，也别让整行读不出来）。
    pub fn from_db(s: &str) -> ClipKind {
        match s {
            "image" => ClipKind::Image,
            "file" => ClipKind::File,
            _ => ClipKind::Text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipItem {
    pub id: i64,
    pub content: String,
    pub source_app: String,
    pub copied_at: i64,
    pub pinned: bool,
    pub byte_len: i64,
    pub kind: ClipKind,
    /// 图片落盘的 PNG 绝对路径；非图片为空。
    pub image_path: Option<String>,
    /// 缩略图绝对路径；生成失败时为空（界面退回文字徽标）。
    pub thumb_path: Option<String>,
    /// 文件条目里的路径（按复制时的顺序）。
    pub file_paths: Vec<String>,
    /// 图片像素尺寸；非图片为 0。
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub id: i64,
    pub name: String,
    pub content: String,
    pub created_at: i64,
    pub use_count: i64,
}

/// `ClipStats::total_copies` 的口径：台账只保留一年（见 `trim`），屏上不许念「累计」。
///
/// 这句统计同时出现在弹窗与管理页，标签只留这一份：把「近一年」写死两遍，
/// 将来改台账上界时另一处很容易忘了跟。
pub const TOTAL_COPIES_LABEL: &str = "近一年复制";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipStats {
    pub today: i64,
    pub window_days: i64,
    pub window_count: i64,
    /// `clipboard_daily` 台账（近一年）里的复制次数；不是全历史累计。
    pub total_copies: i64,
    pub total_items: i64,
    pub pinned_items: i64,
    /// (来源应用名, 次数)，按次数倒序；空名表示未知来源。
    pub per_app: Vec<(String, i64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Empty,
    TooLarge,
    Cleared,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    Stored { id: i64, dedup: bool },
    Skipped(SkipReason),
}

fn row_to_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipItem> {
    let image_path: String = r.get(7)?;
    let thumb_path: String = r.get(8)?;
    let files_json: String = r.get(9)?;
    Ok(ClipItem {
        id: r.get(0)?,
        content: r.get(1)?,
        source_app: r.get(2)?,
        copied_at: r.get(3)?,
        pinned: r.get::<_, i64>(4)? != 0,
        byte_len: r.get(5)?,
        kind: ClipKind::from_db(&r.get::<_, String>(6)?),
        image_path: (!image_path.is_empty()).then_some(image_path),
        thumb_path: (!thumb_path.is_empty()).then_some(thumb_path),
        file_paths: parse_json_paths(&files_json),
        width: r.get(10)?,
        height: r.get(11)?,
    })
}

const ITEM_COLS: &str = "id, content, source_app, copied_at, pinned, byte_len, kind, \
                         image_path, thumb_path, file_paths, width, height";

fn parse_json_paths(json: &str) -> Vec<String> {
    if json.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(json).unwrap_or_default()
}

/// 一次入库需要的全部列。文本/图片/文件共用同一条"去重 → 置顶 → 记次数 → 裁剪"。
struct NewItem<'a> {
    kind: ClipKind,
    content: &'a str,
    hash: &'a str,
    source_app: &'a str,
    copied_at_ms: i64,
    byte_len: i64,
    image_path: &'a str,
    thumb_path: &'a str,
    file_paths: &'a str,
    width: i32,
    height: i32,
}

fn insert_or_touch(new: NewItem<'_>) -> Result<IngestOutcome, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("剪贴板库事务开不起来：{e}"))?;
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM clipboard_items WHERE kind=?1 AND hash=?2",
            rusqlite::params![new.kind.as_str(), new.hash],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("查剪贴板去重失败：{e}"))?;
    let (id, dedup) = match existing {
        Some(id) => {
            // 只动时间和来源：固定状态是用户显式动作，不能被一次重新复制抹掉。
            tx.execute(
                "UPDATE clipboard_items SET copied_at=?1, source_app=?2 WHERE id=?3",
                rusqlite::params![new.copied_at_ms, new.source_app, id],
            )
            .map_err(|e| format!("更新剪贴板条目失败：{e}"))?;
            (id, true)
        }
        None => {
            tx.execute(
                "INSERT INTO clipboard_items(
                     content, hash, source_app, copied_at, pinned, byte_len,
                     kind, image_path, thumb_path, file_paths, width, height)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    new.content,
                    new.hash,
                    new.source_app,
                    new.copied_at_ms,
                    new.byte_len,
                    new.kind.as_str(),
                    new.image_path,
                    new.thumb_path,
                    new.file_paths,
                    new.width,
                    new.height
                ],
            )
            .map_err(|e| format!("写入剪贴板条目失败：{e}"))?;
            (tx.last_insert_rowid(), false)
        }
    };
    let day = day_key(new.copied_at_ms);
    tx.execute(
        "INSERT INTO clipboard_daily(day, source_app, count) VALUES (?1, ?2, 1)
         ON CONFLICT(day, source_app) DO UPDATE SET count = count + 1",
        rusqlite::params![day, new.source_app],
    )
    .map_err(|e| format!("记剪贴板次数失败：{e}"))?;
    tx.commit()
        .map_err(|e| format!("提交剪贴板条目失败：{e}"))?;
    // 到这里条目与次数都已经提交。裁剪失败只说明"这一轮没按预算瘦身"（库被写锁、
    // 磁盘出错、触发器拒绝删除），不能反过来说入库失败 —— 调用方会把这句话原样
    // 念成「剪贴板入库失败」，而用户要的东西其实已经在历史里了。裁剪每次收录都会
    // 再跑一遍，失败留下的超额条目下一次补上。
    if let Err(e) = trim(&conn) {
        tracing::warn!("剪贴板条目已入库，但按配置裁剪失败（下次收录会再试）: {e}");
    }
    Ok(IngestOutcome::Stored { id, dedup })
}

/// 入库：空/超长跳过，同 hash 只置顶不新增，次数照记，随后按配置裁剪。
pub fn ingest(text: &str, source_app: &str, copied_at_ms: i64) -> Result<IngestOutcome, String> {
    let cfg = capture_config();
    match text_verdict(text, cfg.max_text_bytes) {
        TextVerdict::Empty => return Ok(IngestOutcome::Skipped(SkipReason::Empty)),
        TextVerdict::TooLarge => return Ok(IngestOutcome::Skipped(SkipReason::TooLarge)),
        TextVerdict::Ok => {}
    }
    let source_app = normalize_source_app(source_app);
    let hash = sha256_hex(text.as_bytes());
    insert_or_touch(NewItem {
        kind: ClipKind::Text,
        content: text,
        hash: &hash,
        source_app: &source_app,
        copied_at_ms,
        byte_len: text.len() as i64,
        image_path: "",
        thumb_path: "",
        file_paths: "",
        width: 0,
        height: 0,
    })
}

/// 图片入库。`stored` 已经由监听线程落盘（见 `store_image`），这里只写库。
pub fn ingest_image(
    stored: &StoredImage,
    source_app: &str,
    copied_at_ms: i64,
) -> Result<IngestOutcome, String> {
    let image_path = stored.png_path.to_string_lossy().to_string();
    let thumb_path = stored
        .thumb_path
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let content = format!("图片 {} × {}", stored.width, stored.height);
    let source_app = normalize_source_app(source_app);
    insert_or_touch(NewItem {
        kind: ClipKind::Image,
        content: &content,
        hash: &stored.hash,
        source_app: &source_app,
        copied_at_ms,
        byte_len: stored.png_bytes as i64,
        image_path: &image_path,
        thumb_path: &thumb_path,
        file_paths: "",
        width: stored.width as i32,
        height: stored.height as i32,
    })
}

/// 文件路径清单的判定：去掉空串与重复项后是否还够一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesVerdict {
    Ok(Vec<String>),
    Empty,
    TooMany,
}

pub fn files_verdict(paths: &[String], max_files: usize) -> FilesVerdict {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let p = p.trim();
        if p.is_empty() || p.chars().count() > MAX_FILE_PATH_CHARS {
            continue;
        }
        if !out.iter().any(|q| q.eq_ignore_ascii_case(p)) {
            out.push(p.to_string());
        }
    }
    if out.is_empty() {
        FilesVerdict::Empty
    } else if out.len() > max_files {
        FilesVerdict::TooMany
    } else {
        FilesVerdict::Ok(out)
    }
}

/// 行里显示的文件清单："3 个文件：a.png, b.txt, c.pdf"，超过三个只点名前三个。
pub fn files_label(paths: &[String]) -> String {
    let names: Vec<String> = paths
        .iter()
        .map(|p| {
            std::path::Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.clone())
        })
        .collect();
    let shown: Vec<String> = names.iter().take(3).cloned().collect();
    let tail = if names.len() > shown.len() {
        " …".to_string()
    } else {
        String::new()
    };
    format!("{} 个文件：{}{tail}", names.len(), shown.join(", "))
}

/// 文件入库。路径原样存 JSON，失效与否在显示/复制时现问磁盘。
pub fn ingest_files(
    paths: &[String],
    source_app: &str,
    copied_at_ms: i64,
) -> Result<IngestOutcome, String> {
    let FilesVerdict::Ok(paths) = files_verdict(paths, MAX_FILES_PER_ITEM) else {
        return Ok(IngestOutcome::Skipped(SkipReason::Empty));
    };
    let json = serde_json::to_string(&paths).map_err(|e| format!("文件路径序列化失败：{e}"))?;
    let content = files_label(&paths);
    let source_app = normalize_source_app(source_app);
    let hash = sha256_hex(json.as_bytes());
    insert_or_touch(NewItem {
        kind: ClipKind::File,
        content: &content,
        hash: &hash,
        source_app: &source_app,
        copied_at_ms,
        byte_len: json.len() as i64,
        image_path: "",
        thumb_path: "",
        file_paths: &json,
        width: 0,
        height: 0,
    })
}

/// 列表顺序：固定项优先，然后按复制时间新→旧；同一毫秒再按 id 新→旧。
///
/// 少了最后那一半，并列的两笔谁在前由查询实现决定 —— `latest_text` 与裁剪在边界上
/// 会各挑一条，同一份历史两次读到的"最新"可能不是同一条。
pub fn list_recent(limit: i64) -> Result<Vec<ClipItem>, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {ITEM_COLS} FROM clipboard_items ORDER BY pinned DESC, copied_at DESC, id DESC LIMIT ?1"
        ))
        .map_err(|e| format!("查剪贴板历史失败：{e}"))?;
    let rows = stmt
        .query_map([limit.clamp(1, 500)], row_to_item)
        .map_err(|e| format!("查剪贴板历史失败：{e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("读剪贴板历史失败：{e}"))
}

/// 搜索框里最多认几个词。再多的词只会把 SQL 拉长，不会让结果更准。
const MAX_QUERY_TOKENS: usize = 6;
/// 单个查询词的字符上限：够放一段路径或文件名，又不至于把整段粘贴文本当查询。
const MAX_QUERY_TOKEN_CHARS: usize = 64;

/// 一个查询词作用在哪些列上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryField {
    /// 内容 / 来源 / 图片路径 / 文件路径，任一命中即可。
    Any,
    /// 只匹配来源应用（`app:` 前缀）。
    Source,
    /// 只在某一类型里找（`img:` / `file:` / `text:` 前缀）。
    Kind(ClipKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueryToken {
    field: QueryField,
    term: String,
}

/// 把 `img:` / `file:` / `text:` / `app:` 前缀拆出来；不认识的前缀原样当文本。
fn parse_query_token(raw: &str) -> QueryToken {
    let lowered = raw.to_ascii_lowercase();
    for (prefix, kind) in [
        ("img:", ClipKind::Image),
        ("file:", ClipKind::File),
        ("text:", ClipKind::Text),
    ] {
        if lowered.starts_with(prefix) {
            return QueryToken {
                field: QueryField::Kind(kind),
                term: raw[prefix.len()..].to_string(),
            };
        }
    }
    if lowered.starts_with("app:") {
        return QueryToken {
            field: QueryField::Source,
            term: raw["app:".len()..].to_string(),
        };
    }
    QueryToken {
        field: QueryField::Any,
        term: raw.to_string(),
    }
}

/// `file_paths` 存的是 JSON：路径里的 `\` 与 `"` 各多一层转义。
fn json_path_term(term: &str) -> String {
    term.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn search(query: &str, limit: i64) -> Result<Vec<ClipItem>, String> {
    let q = query.trim();
    if q.is_empty() {
        return list_recent(limit);
    }
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    for raw in q.split_whitespace().take(MAX_QUERY_TOKENS) {
        let raw: String = raw.chars().take(MAX_QUERY_TOKEN_CHARS).collect();
        let token = parse_query_token(&raw);
        match token.field {
            QueryField::Kind(kind) => {
                conds.push("kind = ?".to_string());
                args.push(rusqlite::types::Value::Text(kind.as_str().to_string()));
                if !token.term.is_empty() {
                    conds.push(
                        "(instr(lower(content), lower(?)) > 0
                          OR instr(lower(source_app), lower(?)) > 0
                          OR instr(lower(image_path), lower(?)) > 0
                          OR instr(lower(file_paths), lower(?)) > 0)"
                            .to_string(),
                    );
                    for _ in 0..3 {
                        args.push(rusqlite::types::Value::Text(token.term.clone()));
                    }
                    args.push(rusqlite::types::Value::Text(json_path_term(&token.term)));
                }
            }
            QueryField::Source => {
                if !token.term.is_empty() {
                    conds.push("instr(lower(source_app), lower(?)) > 0".to_string());
                    args.push(rusqlite::types::Value::Text(token.term));
                }
            }
            QueryField::Any => {
                conds.push(
                    "(instr(lower(content), lower(?)) > 0
                      OR instr(lower(source_app), lower(?)) > 0
                      OR instr(lower(image_path), lower(?)) > 0
                      OR instr(lower(file_paths), lower(?)) > 0)"
                        .to_string(),
                );
                for _ in 0..3 {
                    args.push(rusqlite::types::Value::Text(token.term.clone()));
                }
                args.push(rusqlite::types::Value::Text(json_path_term(&token.term)));
            }
        }
    }
    if conds.is_empty() {
        return list_recent(limit);
    }
    let sql = format!(
        "SELECT {ITEM_COLS} FROM clipboard_items WHERE {} ORDER BY pinned DESC, copied_at DESC, id DESC LIMIT ?",
        conds.join(" AND ")
    );
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("搜索剪贴板失败：{e}"))?;
    args.push(rusqlite::types::Value::Integer(limit.clamp(1, 500)));
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args.iter()), row_to_item)
        .map_err(|e| format!("搜索剪贴板失败：{e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("读剪贴板搜索结果失败：{e}"))
}

/// 收藏能不能被这个筛选词命中。
///
/// 收藏只有名称与正文，没有来源/图片/文件那几列；但管理页是**同一个搜索框**同时筛
/// 历史与收藏（提示写着「筛选历史 / 收藏」）。从前收藏那一路拿整串 trim 后的词做一次
/// `contains`，而历史那一路按空白分词、逐词 AND：同一个框里打「微信 支付」，历史能同时
/// 命中两个词，收藏却只认整句连着的「微信 支付」。这里与 [`search`] 共用同一份
/// 前缀解析（`parse_query_token`，私有）、同一个词数/长度上限与同一个 AND 口径。
pub fn snippet_matches(query: &str, name: &str, content: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let name = name.to_ascii_lowercase();
    let content = content.to_ascii_lowercase();
    for raw in q.split_whitespace().take(MAX_QUERY_TOKENS) {
        let raw: String = raw.chars().take(MAX_QUERY_TOKEN_CHARS).collect();
        let token = parse_query_token(&raw);
        let term = token.term.to_ascii_lowercase();
        let matches_text = || term.is_empty() || name.contains(&term) || content.contains(&term);
        match token.field {
            // 收藏都是文本：`text:` 与无前缀落在同一批列上。
            QueryField::Any | QueryField::Kind(ClipKind::Text) => {
                if !matches_text() {
                    return false;
                }
            }
            // `app:` 只筛来源，收藏没有来源；空词与 `search` 一样不构成条件。
            QueryField::Source => {
                if !term.is_empty() {
                    return false;
                }
            }
            QueryField::Kind(_) => return false,
        }
    }
    true
}

/// 最近一条**文本**的内容（插件 `clipboard.read_text` 的唯一数据源）。
///
/// 只读文本：图片/文件在这一版不对外，所以"最新那条"如果是图片，就往更早找文本，
/// 而不是把图片的尺寸标签当内容交出去。超过 `max_bytes` 的不截断，带着原因回来 ——
/// 插件拿到半截文本比拿不到更糟（与收录口径同一条）。
pub fn latest_text(max_bytes: usize) -> Result<Option<String>, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let row: Option<String> = conn
        .query_row(
            "SELECT content FROM clipboard_items
             WHERE kind='text' ORDER BY copied_at DESC, id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("读最近一条文本失败：{e}"))?;
    match row {
        None => Ok(None),
        Some(text) if text.len() > max_bytes => Err(format!(
            "最近一条文本有 {} 字节，超过上限 {max_bytes} 字节，未交给插件",
            text.len()
        )),
        Some(text) => Ok(Some(text)),
    }
}

pub fn get(id: i64) -> Result<Option<ClipItem>, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    conn.query_row(
        &format!("SELECT {ITEM_COLS} FROM clipboard_items WHERE id=?1"),
        [id],
        row_to_item,
    )
    .optional()
    .map_err(|e| format!("读剪贴板条目失败：{e}"))
}

/// 固定/取消固定；交回"这一条还在不在"。
pub fn set_pinned(id: i64, pinned: bool) -> Result<bool, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let n = conn
        .execute(
            "UPDATE clipboard_items SET pinned=?1 WHERE id=?2",
            rusqlite::params![if pinned { 1 } else { 0 }, id],
        )
        .map_err(|e| format!("更新剪贴板固定状态失败：{e}"))?;
    Ok(n > 0)
}

/// 批量固定/取消固定，一个事务里做完。交回真正改到的条数。
pub fn set_pinned_many(ids: &[i64], pinned: bool) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("剪贴板库事务开不起来：{e}"))?;
    let mut n = 0usize;
    for id in ids {
        n += tx
            .execute(
                "UPDATE clipboard_items SET pinned=?1 WHERE id=?2",
                rusqlite::params![if pinned { 1 } else { 0 }, id],
            )
            .map_err(|e| format!("更新剪贴板固定状态失败：{e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("提交剪贴板固定状态失败：{e}"))?;
    Ok(n)
}

/// 批量删除，一个事务里做完；图片/缩略图随行一起清掉。
pub fn delete_many(ids: &[i64]) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    delete_rows_cleaning_files(&conn, ids)
}

pub fn delete(id: i64) -> Result<bool, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    Ok(delete_rows_cleaning_files(&conn, &[id])? > 0)
}

/// 清空历史，保留固定项。交回删了几条。
pub fn clear_unpinned() -> Result<usize, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let ids: Vec<i64> = {
        let mut stmt = conn
            .prepare("SELECT id FROM clipboard_items WHERE pinned=0")
            .map_err(|e| format!("清空剪贴板历史失败：{e}"))?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| format!("清空剪贴板历史失败：{e}"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("清空剪贴板历史失败：{e}"))?
    };
    // 清空界在**删除之前**领：删行 + 清图片可能持续几百毫秒，用户在这段里复制的那一笔
    // 起点比界大，必须留下（原先按"代次相等"判，代次只能等删除成功后才推进，于是这段里
    // 的新复制全被当代次过期丢掉，历史里静默没有）。失败时**不落界**：失败的清空一个
    // 旧件都不该丢（见 `a_failed_clear_does_not_discard_queued_items`）。
    let capture_boundary = capture_start_mark();
    let clear_sequence = current_clipboard_sequence();
    let deleted = delete_rows_cleaning_files(&conn, &ids)?;
    record_clear_capture_start(capture_boundary);
    record_clear_sequence(clear_sequence);
    Ok(deleted)
}

// ---------------------------------------------------------------------------
// 裁剪
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimRow {
    pub id: i64,
    pub byte_len: i64,
    pub pinned: bool,
    pub copied_at: i64,
}

/// 按"新→旧"排好的行，算出该删哪些 id。固定项永不删，也不占未固定的条数/字节预算。
///
/// 条数/字节预算都是**最新优先的前缀**：从新到旧一直收，收到某条放不下就停手，剩下的
/// （更旧的）全部删——不能跳过放不下的那条再往回捡更旧的，那会变成"删新的、留旧的"。
///
/// `max_items` / `retention_days` / `max_total_bytes` 为 0 都表示不设该项上限。
pub fn trim_plan(
    rows: &[TrimRow],
    retention_days: i64,
    max_items: i64,
    max_total_bytes: i64,
    now_ms: i64,
) -> Vec<i64> {
    let cutoff = if retention_days > 0 {
        Some(now_ms.saturating_sub(retention_days.saturating_mul(86_400_000)))
    } else {
        None
    };
    let mut doomed = Vec::new();
    let mut kept = 0i64;
    let mut kept_bytes = 0i64;
    // 一旦某条放不进字节预算，后面更旧的也不再往回捡（见函数头"最新优先的前缀"）。
    let mut over_budget = false;
    for row in rows {
        if row.pinned {
            continue;
        }
        let too_old = cutoff.is_some_and(|c| row.copied_at < c);
        let too_many = max_items > 0 && kept >= max_items;
        let within_bytes =
            max_total_bytes <= 0 || kept_bytes + row.byte_len.max(0) <= max_total_bytes;
        let too_big = !within_bytes || over_budget;
        if too_old || too_many || too_big {
            if !within_bytes {
                over_budget = true;
            }
            doomed.push(row.id);
        } else {
            kept += 1;
            kept_bytes += row.byte_len.max(0);
        }
    }
    doomed
}

fn trim(conn: &rusqlite::Connection) -> Result<(), String> {
    let cfg = capture_config();
    let rows: Vec<TrimRow> = {
        let mut stmt = conn
            .prepare("SELECT id, byte_len, pinned, copied_at FROM clipboard_items ORDER BY copied_at DESC, id DESC")
            .map_err(|e| format!("读剪贴板裁剪清单失败：{e}"))?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(TrimRow {
                    id: r.get(0)?,
                    byte_len: r.get(1)?,
                    pinned: r.get::<_, i64>(2)? != 0,
                    copied_at: r.get(3)?,
                })
            })
            .map_err(|e| format!("读剪贴板裁剪清单失败：{e}"))?;
        mapped
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("读剪贴板裁剪清单失败：{e}"))?
    };
    let doomed = trim_plan(
        &rows,
        cfg.retention_days,
        cfg.max_items,
        cfg.max_total_bytes,
        now_ms(),
    );
    let paths = collect_item_paths(conn, &doomed);
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("剪贴板裁剪事务开不起来：{e}"))?;
    for id in &doomed {
        tx.execute("DELETE FROM clipboard_items WHERE id=?1", [id])
            .map_err(|e| format!("裁剪剪贴板条目失败：{e}"))?;
    }
    // 次数台账比内容活得更久，但也留一条上界：见 `LEDGER_DAYS`。
    let cutoff_day = day_key(now_ms().saturating_sub(LEDGER_DAYS.saturating_mul(86_400_000)));
    tx.execute("DELETE FROM clipboard_daily WHERE day < ?1", [cutoff_day])
        .map_err(|e| format!("裁剪剪贴板次数台账失败：{e}"))?;
    tx.commit()
        .map_err(|e| format!("提交剪贴板裁剪失败：{e}"))?;
    unlink_unreferenced(conn, &paths);
    Ok(())
}

// ---------------------------------------------------------------------------
// 收藏（库表沿用 `clipboard_snippets`）
// ---------------------------------------------------------------------------

pub fn snippets() -> Result<Vec<Snippet>, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let mut stmt = conn
        .prepare(
            "SELECT id, name, content, created_at, use_count
             FROM clipboard_snippets ORDER BY created_at DESC, id DESC",
        )
        .map_err(|e| format!("读收藏失败：{e}"))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Snippet {
                id: r.get(0)?,
                name: r.get(1)?,
                content: r.get(2)?,
                created_at: r.get(3)?,
                use_count: r.get(4)?,
            })
        })
        .map_err(|e| format!("读收藏失败：{e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("读收藏失败：{e}"))
}

pub fn derive_snippet_name(content: &str) -> String {
    let line = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("收藏");
    let mut out: String = line.chars().take(40).collect();
    if line.chars().count() > 40 {
        out.push('…');
    }
    if out.is_empty() {
        "收藏".to_string()
    } else {
        out
    }
}

pub fn add_snippet(name: &str, content: &str) -> Result<i64, String> {
    if content.trim().is_empty() {
        return Err("收藏内容为空".to_string());
    }
    let name = if name.trim().is_empty() {
        derive_snippet_name(content)
    } else {
        name.trim().to_string()
    };
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    conn.execute(
        "INSERT INTO clipboard_snippets(name, content, created_at, use_count) VALUES (?1, ?2, ?3, 0)",
        rusqlite::params![name, content, now_ms()],
    )
    .map_err(|e| format!("写入收藏失败：{e}"))?;
    Ok(conn.last_insert_rowid())
}

pub fn delete_snippet(id: i64) -> Result<bool, String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let n = conn
        .execute("DELETE FROM clipboard_snippets WHERE id=?1", [id])
        .map_err(|e| format!("删除收藏失败：{e}"))?;
    Ok(n > 0)
}

pub fn rename_snippet(id: i64, name: &str) -> Result<bool, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("收藏名不能为空".to_string());
    }
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let n = conn
        .execute(
            "UPDATE clipboard_snippets SET name=?1 WHERE id=?2",
            rusqlite::params![name, id],
        )
        .map_err(|e| format!("重命名收藏失败：{e}"))?;
    Ok(n > 0)
}

pub fn touch_snippet(id: i64) -> Result<(), String> {
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    conn.execute(
        "UPDATE clipboard_snippets SET use_count = use_count + 1 WHERE id=?1",
        [id],
    )
    .map_err(|e| format!("记收藏使用次数失败：{e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 统计
// ---------------------------------------------------------------------------

pub fn stats(window_days: i64) -> Result<ClipStats, String> {
    let window_days = window_days.clamp(1, 3650);
    let conn = open().map_err(|e| format!("打开剪贴板库失败：{e}"))?;
    let now = now_ms();
    let today = day_key(now);
    // "最近 N 天"是**日历日**，含今天：今天 + 往前 N-1 天。用 `- N` 会多算一天
    // （7 天窗口变成 8 个日期），与 `db::queries` 那一族 `today - (n - 1)` 的口径对齐。
    let since =
        day_key(now.saturating_sub(window_days.saturating_sub(1).saturating_mul(86_400_000)));
    let ledger_since =
        day_key(now.saturating_sub(LEDGER_DAYS.saturating_sub(1).saturating_mul(86_400_000)));
    let today_count: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM clipboard_daily WHERE day=?1",
            [&today],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    // 上界是今天：墙钟在错误的年份上待过一阵（手工改表、RTC 没电）会留下未来日期的
    // 台账行；只写 `day>=since` 的话它们会永远算进「最近 N 天」，而且到了那天还会再算一遍。
    let window_count: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM clipboard_daily WHERE day>=?1 AND day<=?2",
            [&since, &today],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    // 「近一年复制」按台账窗口算，不只依赖 trim 已经跑过：抄录停用一年以上时旧行
    // 仍在表里，但标签说的是近一年。
    let total_copies: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM clipboard_daily WHERE day>=?1 AND day<=?2",
            [&ledger_since, &today],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    let total_items: i64 = conn
        .query_row("SELECT COUNT(*) FROM clipboard_items", [], |r| r.get(0))
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    let pinned_items: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM clipboard_items WHERE pinned=1",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    let per_app = {
        let mut stmt = conn
            .prepare(
                "SELECT source_app, SUM(count) FROM clipboard_daily
                 WHERE day>=?1 AND day<=?2 GROUP BY source_app ORDER BY 2 DESC LIMIT 5",
            )
            .map_err(|e| format!("读剪贴板来源失败：{e}"))?;
        let rows = stmt
            .query_map([&since, &today], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| format!("读剪贴板来源失败：{e}"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("读剪贴板来源失败：{e}"))?
    };
    Ok(ClipStats {
        today: today_count,
        window_days,
        window_count,
        total_copies,
        total_items,
        pinned_items,
        per_app,
    })
}

// ---------------------------------------------------------------------------
// 文本加工
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    Trim,
    CollapseWhitespace,
    StripTracking,
    PrettyJson,
    Upper,
    Lower,
}

impl Transform {
    pub const ALL: [Transform; 6] = [
        Transform::Trim,
        Transform::CollapseWhitespace,
        Transform::StripTracking,
        Transform::PrettyJson,
        Transform::Upper,
        Transform::Lower,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Transform::Trim => "去首尾空白",
            Transform::CollapseWhitespace => "合并空白与空行",
            Transform::StripTracking => "URL 去追踪参数",
            Transform::PrettyJson => "JSON 美化",
            Transform::Upper => "转大写",
            Transform::Lower => "转小写",
        }
    }

    pub fn apply(self, text: &str) -> Result<String, String> {
        match self {
            Transform::Trim => Ok(text.trim().to_string()),
            Transform::CollapseWhitespace => Ok(collapse_whitespace(text)),
            Transform::StripTracking => Ok(strip_tracking(text)),
            Transform::PrettyJson => serde_json::from_str::<serde_json::Value>(text)
                .map_err(|e| format!("不是合法 JSON：{e}"))
                .and_then(|v| {
                    serde_json::to_string_pretty(&v).map_err(|e| format!("JSON 格式化失败：{e}"))
                }),
            Transform::Upper => Ok(text.to_uppercase()),
            Transform::Lower => Ok(text.to_lowercase()),
        }
    }
}

fn collapse_whitespace(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let joined = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !joined.is_empty() {
            out.push(joined);
        }
    }
    out.join("\n")
}

fn is_tracking_key(key: &str) -> bool {
    key.starts_with("utm_")
        || matches!(
            key,
            "fbclid" | "gclid" | "yclid" | "msclkid" | "mc_eid" | "mc_cid" | "igshid"
        )
}

/// 文字里出现这些标点时，URL 到这儿就结束了：后面那半句不是查询参数。
fn is_url_stop(c: char) -> bool {
    matches!(
        c,
        ',' | ';'
            | '"'
            | '\''
            | '<'
            | '>'
            | ')'
            | '，'
            | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '”'
            | '’'
    )
}

/// 只改一个词里的 URL：没带追踪参数就原样返回 `None`。
fn strip_tracking_in_word(word: &str) -> Option<String> {
    let q = word.find('?')?;
    // `#` 之前的那一段才是 HTTP 查询串。`#` 出现在 `?` 前面时，这个问号已经在
    // fragment 里（哈希路由 `#/route?utm_source=…` 就是这种形状），拆掉的会是页面
    // 自己的路由参数而不是追踪参数 —— 原样返回，不许改。
    let hash = match word.find('#') {
        Some(h) if h < q => return None,
        Some(h) => h,
        None => word.len(),
    };
    let base = &word[..q];
    let query = &word[q + 1..hash];
    let frag = &word[hash..];
    let pairs: Vec<&str> = query.split('&').collect();
    let kept: Vec<&str> = pairs
        .iter()
        .copied()
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            !is_tracking_key(&key)
        })
        .collect();
    if kept.len() == pairs.len() {
        return None;
    }
    let mut out = String::with_capacity(word.len());
    out.push_str(base);
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out.push_str(frag);
    Some(out)
}

fn strip_tracking(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    // 逐行、逐词处理：查询串只到空白或标点为止，URL 后面的字与后续行都不是
    // 参数，不能被当成查询串一起扔掉。
    for line in text.split_inclusive('\n') {
        let (body, newline) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let mut rebuilt = String::with_capacity(body.len());
        let mut line_changed = false;
        let mut idx = 0;
        while idx < body.len() {
            let ch = body[idx..].chars().next().expect("idx 落在字符边界上");
            if ch.is_whitespace() || is_url_stop(ch) {
                rebuilt.push(ch);
                idx += ch.len_utf8();
                continue;
            }
            let start = idx;
            while idx < body.len() {
                let c = body[idx..].chars().next().expect("idx 落在字符边界上");
                if c.is_whitespace() || is_url_stop(c) {
                    break;
                }
                idx += c.len_utf8();
            }
            match strip_tracking_in_word(&body[start..idx]) {
                Some(word) => {
                    rebuilt.push_str(&word);
                    line_changed = true;
                }
                None => rebuilt.push_str(&body[start..idx]),
            }
        }
        if line_changed {
            changed = true;
            out.push_str(&rebuilt);
            out.push_str(newline);
        } else {
            out.push_str(line);
        }
    }
    if changed {
        out
    } else {
        text.to_string()
    }
}

// ---------------------------------------------------------------------------
// 写入剪贴板（供界面与弹窗共用）
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

// ---------------------------------------------------------------------------
// 图片：解码、缩略图、落盘
// ---------------------------------------------------------------------------

pub fn images_dir() -> PathBuf {
    paths::data_dir().join("clipboard").join("images")
}

pub fn thumbs_dir() -> PathBuf {
    paths::data_dir().join("clipboard").join("thumbs")
}

/// 像素数据的 hash：宽高一起进哈希，免得"2×2 与 1×4 字节恰好相同"的两张图被合并。
pub fn image_hash(rgba: &[u8], w: u32, h: u32) -> String {
    let mut hsh = Sha256::new();
    hsh.update(w.to_le_bytes());
    hsh.update(h.to_le_bytes());
    hsh.update(rgba);
    format!("{:x}", hsh.finalize())
}

pub fn check_image_dims(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err(format!("图片尺寸不可用（{w}x{h}）"));
    }
    if w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE {
        return Err(format!("图片太大（{w}x{h}，单轴上限 {MAX_IMAGE_SIDE}）"));
    }
    if w as u64 * h as u64 > MAX_IMAGE_PIXELS {
        return Err(format!(
            "图片太大（{w}x{h}，总像素上限 {MAX_IMAGE_PIXELS}）"
        ));
    }
    Ok(())
}

/// `CF_DIB` → RGBA8。只接 `BI_RGB` 的 24/32 bpp（GDI 与绝大多数应用交的就是这两种）；
/// 其他压缩交给调用方跳过并记日志 —— 猜错格式的代价是存进来一张花屏。
///
/// `biHeight < 0` 是 top-down（屏幕截图常见），正数是 bottom-up（GDI 默认）。
/// 32 bpp 的 alpha 常常整片为 0（GDI 不填）：全 0 时按不透明处理，否则粘回去是透明的。
pub fn dib_to_rgba(dib: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if dib.len() < 40 {
        return Err(format!("DIB 太短（{} 字节）", dib.len()));
    }
    // 少数程序把带 BITMAPFILEHEADER 的整张 .bmp 塞进 CF_DIB：认出来就跳过 14 字节。
    let at = if dib.len() >= 54 && &dib[0..2] == b"BM" {
        14
    } else {
        0
    };
    if dib.len() < at + 40 {
        return Err("DIB 头被截断".to_string());
    }
    let rd_u32 = |off: usize| u32::from_le_bytes(dib[off..off + 4].try_into().unwrap());
    let rd_i32 = |off: usize| i32::from_le_bytes(dib[off..off + 4].try_into().unwrap());
    let header_size = rd_u32(at) as usize;
    if header_size < 40 || at + header_size > dib.len() {
        return Err(format!("DIB 头长度不可用（{header_size}）"));
    }
    let w = rd_i32(at + 4);
    let raw_h = rd_i32(at + 8);
    let planes = u16::from_le_bytes(dib[at + 12..at + 14].try_into().unwrap());
    let bpp = u16::from_le_bytes(dib[at + 14..at + 16].try_into().unwrap());
    let compression = rd_u32(at + 16);
    let clr_used = rd_u32(at + 32) as usize;
    if planes != 1 {
        return Err(format!("DIB 平面数异常（{planes}）"));
    }
    if w <= 0 || raw_h == 0 {
        return Err(format!("DIB 尺寸异常（{w}x{raw_h}）"));
    }
    let (w, h) = (w as u32, raw_h.unsigned_abs());
    check_image_dims(w, h)?;
    if bpp != 24 && bpp != 32 {
        return Err(format!("不支持的 DIB 位深（{bpp} bpp）"));
    }
    let stride = (w as usize * (bpp as usize / 8)).div_ceil(4) * 4;
    let pixel_bytes = stride * h as usize;
    // BI_RGB(0) 是直接通道顺序；BI_BITFIELDS(3) 把红绿蓝掩码放在头后面
    //（40 字节的老头紧跟着 12 字节掩码；V4/V5 头则已经含在头里）。
    // .NET 的 `Clipboard.SetImage` 交的就是后者，不认它等于"从 WinForms 应用复制图片收不到"。
    let (masks, mask_bytes): (Option<(u32, u32, u32, u32)>, usize) = match compression {
        0 => (None, 0),
        3 => {
            if bpp != 32 {
                return Err(format!("BI_BITFIELDS 只支持 32 bpp，这份是 {bpp}"));
            }
            let m_off = if header_size >= 52 {
                at + 40
            } else {
                at + header_size
            };
            if dib.len() < m_off + 12 {
                return Err("DIB 通道掩码被截断".to_string());
            }
            let rm = rd_u32(m_off);
            let gm = rd_u32(m_off + 4);
            let bm = rd_u32(m_off + 8);
            if rm == 0 || gm == 0 || bm == 0 {
                return Err(format!("DIB 通道掩码不可用（{rm:#x}/{gm:#x}/{bm:#x}）"));
            }
            let alpha_off = m_off + 12;
            let (am, extra) = if header_size >= 56 {
                (rd_u32(alpha_off), 0)
            } else if dib.len() >= alpha_off + 4 + pixel_bytes {
                (rd_u32(alpha_off), 4)
            } else {
                (0, 0)
            };
            let rgb_bytes = if header_size < 52 { 12 } else { 0 };
            (Some((rm, gm, bm, am)), rgb_bytes + extra)
        }
        other => return Err(format!("不支持的 DIB 压缩方式（{other}）")),
    };
    let pixel_at = at + header_size + mask_bytes + clr_used * 4;
    let need = pixel_at + stride * h as usize;
    if need > dib.len() {
        return Err(format!(
            "DIB 数据不完整：需要 {need} 字节，只有 {}",
            dib.len()
        ));
    }
    let top_down = raw_h < 0;
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let src_row = if top_down { y } else { h as usize - 1 - y };
        let row = &dib[pixel_at + src_row * stride..];
        let dst = &mut rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
        for x in 0..w as usize {
            let d = &mut dst[x * 4..x * 4 + 4];
            match masks {
                Some((rm, gm, bm, am)) => {
                    let px = u32::from_le_bytes(
                        row[x * 4..x * 4 + 4]
                            .try_into()
                            .expect("32 bpp 每像素四字节"),
                    );
                    d[0] = channel8(px, rm);
                    d[1] = channel8(px, gm);
                    d[2] = channel8(px, bm);
                    d[3] = if am == 0 { 255 } else { channel8(px, am) };
                }
                None => {
                    let s = &row[x * (bpp as usize / 8)..];
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = if bpp == 32 { s[3] } else { 255 };
                    any_alpha |= d[3] != 0;
                }
            }
        }
    }
    if masks.is_none() && bpp == 32 && !any_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok((rgba, w, h))
}

/// 按掩码取一个通道并缩到 0..255。
///
/// 用 u64 算：坏 DIB 可能把 24 位以上的掩码塞进来，`v * 255` 在 u32 里会溢出
/// （debug 直接 panic，release 静默回绕）。这份数据来自别的进程，不能按"掩码总是 8 位"假设。
fn channel8(px: u32, mask: u32) -> u8 {
    let shift = mask.trailing_zeros();
    let max = (mask >> shift) as u64;
    let v = ((px & mask) >> shift) as u64;
    ((v * 255 + max / 2) / max) as u8
}

/// 任意常见 PNG → RGBA8。剪贴板上别家应用交来的 PNG 可能是调色板/灰度/带 tRNS，
/// 而落盘统一是 RGBA8：这里用 `png` 的变换把差异抹平，落盘之后就只有一种形状。
pub fn decode_png_rgba_loose(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    use png::Transformations;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(Transformations::ALPHA | Transformations::STRIP_16);
    decoder.set_limits(png::Limits {
        bytes: 256 * 1024 * 1024,
    });
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG 头读不出来：{e}"))?;
    let (w, h) = {
        let info = reader.info();
        (info.width, info.height)
    };
    check_image_dims(w, h)?;
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let out = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG 解码失败（{w}x{h}）：{e}"))?;
    match out.color_type {
        png::ColorType::Rgba
        | png::ColorType::GrayscaleAlpha
        | png::ColorType::Rgb
        | png::ColorType::Grayscale => {}
        other => return Err(format!("PNG 色型不受支持：{other:?}")),
    }
    let px = w as usize * h as usize;
    let src = &buf[..out.buffer_size()];
    let rgba = match out.color_type {
        png::ColorType::Rgba => src.to_vec(),
        png::ColorType::Rgb => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                v[i * 4] = src[i * 3];
                v[i * 4 + 1] = src[i * 3 + 1];
                v[i * 4 + 2] = src[i * 3 + 2];
                v[i * 4 + 3] = 255;
            }
            v
        }
        png::ColorType::Grayscale => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                let g = src[i];
                v[i * 4] = g;
                v[i * 4 + 1] = g;
                v[i * 4 + 2] = g;
                v[i * 4 + 3] = 255;
            }
            v
        }
        png::ColorType::GrayscaleAlpha => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                let g = src[i * 2];
                v[i * 4] = g;
                v[i * 4 + 1] = g;
                v[i * 4 + 2] = g;
                v[i * 4 + 3] = src[i * 2 + 1];
            }
            v
        }
        _ => unreachable!("上面已经挡掉了"),
    };
    if rgba.len() != px * 4 {
        return Err(format!(
            "PNG 像素长度不符：{} 字节，按 {w}x{h} RGBA 应是 {}",
            rgba.len(),
            px * 4
        ));
    }
    Ok((rgba, w, h))
}

/// 长边压到 `max_side` 以内（区域平均）。图本身比上限小就原样返回。
pub fn make_thumb(
    rgba: &[u8],
    w: u32,
    h: u32,
    max_side: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    check_image_dims(w, h)?;
    let want = w as usize * h as usize * 4;
    if rgba.len() != want {
        return Err(format!(
            "缩略图输入长度不符：{} 字节，应为 {want}（{w}x{h}）",
            rgba.len()
        ));
    }
    let max_side = max_side.max(1);
    if w <= max_side && h <= max_side {
        return Ok((rgba.to_vec(), w, h));
    }
    let long = w.max(h) as f64;
    let scale = max_side as f64 / long;
    let dw = ((w as f64 * scale).round() as u32).max(1).min(max_side);
    let dh = ((h as f64 * scale).round() as u32).max(1).min(max_side);
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    for dy in 0..dh as usize {
        let y0 = dy * h as usize / dh as usize;
        let y1 = ((dy + 1) * h as usize / dh as usize).max(y0 + 1);
        for dx in 0..dw as usize {
            let x0 = dx * w as usize / dw as usize;
            let x1 = ((dx + 1) * w as usize / dw as usize).max(x0 + 1);
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in y0..y1.min(h as usize) {
                for x in x0..x1.min(w as usize) {
                    let i = (y * w as usize + x) * 4;
                    for c in 0..4 {
                        acc[c] += rgba[i + c] as u64;
                    }
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = (dy * dw as usize + dx) * 4;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    Ok((out, dw, dh))
}

/// 一张已经落盘的剪贴板图片。
#[derive(Debug, Clone)]
pub struct StoredImage {
    pub hash: String,
    pub png_path: PathBuf,
    pub thumb_path: Option<PathBuf>,
    pub png_bytes: usize,
    pub width: u32,
    pub height: u32,
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("把临时文件换到 {} 失败：{e}", path.display())
    })
}

/// 图片落盘：`images/<hash>.png` + `thumbs/<hash>.png`（长边 `THUMB_MAX_SIDE`）。
///
/// 已经存在就复用（同一张图复制两次不该再写一遍盘）。缩略图失败不算整条失败：
/// 库里那行照样入库，界面退回文字徽标 —— 比"复制了图片却什么也没记下"好。
pub fn store_image(rgba: &[u8], w: u32, h: u32) -> Result<StoredImage, String> {
    check_image_dims(w, h)?;
    let want = w as usize * h as usize * 4;
    if rgba.len() != want {
        return Err(format!(
            "图片像素长度不符：{} 字节，应为 {want}（{w}x{h}）",
            rgba.len()
        ));
    }
    let cfg = capture_config();
    let png = crate::capture::encode_png(rgba, w, h)?;
    if png.len() > cfg.max_image_bytes {
        return Err(format!(
            "图片 PNG 有 {} 字节，超过单张上限 {} 字节，整条跳过",
            png.len(),
            cfg.max_image_bytes
        ));
    }
    let hash = image_hash(rgba, w, h);
    let dir = images_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("建图片目录失败：{e}"))?;
    let png_path = dir.join(format!("{hash}.png"));
    if !png_path.exists() {
        write_atomic(&png_path, &png)?;
    }
    let thumb_path = match make_thumb(rgba, w, h, THUMB_MAX_SIDE) {
        Ok((trgba, tw, th)) => match crate::capture::encode_png(&trgba, tw, th) {
            Ok(bytes) => {
                let tdir = thumbs_dir();
                let path = tdir.join(format!("{hash}.png"));
                let written = std::fs::create_dir_all(&tdir)
                    .map_err(|e| format!("建缩略图目录失败：{e}"))
                    .and_then(|_| {
                        if path.exists() {
                            Ok(())
                        } else {
                            write_atomic(&path, &bytes)
                        }
                    });
                match written {
                    Ok(()) => Some(path),
                    Err(e) => {
                        tracing::warn!("剪贴板缩略图落盘失败（这张图仍会入库）：{e}");
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!("剪贴板缩略图编码失败（这张图仍会入库）：{e}");
                None
            }
        },
        Err(e) => {
            tracing::warn!("剪贴板缩略图生成失败（这张图仍会入库）：{e}");
            None
        }
    };
    Ok(StoredImage {
        hash,
        png_path,
        thumb_path,
        png_bytes: png.len(),
        width: w,
        height: h,
    })
}

/// 解析 `CF_HDROP` 的负载（`DROPFILES` 头 + 以 null 收尾的路径表）。
///
/// 宽字符与 ANSI 两种都认：`fWide=1` 是 Windows 资源管理器的常态，老程序仍可能交 ANSI。
/// 空路径就是列表结束（双 null 收尾），超出缓冲的路径直接截断，绝不让坏数据越过边界。
pub fn parse_hdrop(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < 20 {
        return Vec::new();
    }
    let p_files = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let f_wide = i32::from_le_bytes(bytes[16..20].try_into().unwrap()) != 0;
    if p_files < 20 || p_files >= bytes.len() {
        return Vec::new();
    }
    let body = &bytes[p_files..];
    let mut out = Vec::new();
    if f_wide {
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let mut start = 0usize;
        for (i, &u) in units.iter().enumerate() {
            if u != 0 {
                continue;
            }
            if i == start {
                break;
            }
            out.push(String::from_utf16_lossy(&units[start..i]));
            start = i + 1;
        }
    } else {
        for part in body.split(|&b| b == 0) {
            if part.is_empty() {
                break;
            }
            out.push(String::from_utf8_lossy(part).to_string());
        }
    }
    out
}

/// 文件条目里"还在的 / 已经没了的"。只问磁盘，不碰库。
pub fn split_alive_paths(paths: &[String]) -> (Vec<String>, Vec<String>) {
    let mut alive = Vec::new();
    let mut gone = Vec::new();
    for p in paths {
        if std::path::Path::new(p).exists() {
            alive.push(p.clone());
        } else {
            gone.push(p.clone());
        }
    }
    (alive, gone)
}

/// 把一条历史复制回剪贴板。弹窗与管理页共用，行为差异只在这里分。
///
/// 返回值是给人看的一句话（写了哪几种格式 / 为什么只剩路径文本）。
pub fn copy_item(item: &ClipItem) -> Result<String, String> {
    copy_parts(
        item.kind,
        &item.content,
        item.image_path.as_deref(),
        &item.file_paths,
    )
}

/// 与 `copy_item` 同一套行为，只是界面那边手里只有行摘要、没有整个 `ClipItem`。
pub fn copy_parts(
    kind: ClipKind,
    content: &str,
    image_path: Option<&str>,
    file_paths: &[String],
) -> Result<String, String> {
    match kind {
        ClipKind::Text => win::write_text(content).map(|_| "已复制文本".to_string()),
        ClipKind::Image => {
            let path = image_path.ok_or_else(|| "这条图片记录没有落盘路径".to_string())?;
            let png = std::fs::read(path).map_err(|e| format!("读图片文件失败：{e}"))?;
            let (rgba, w, h) = decode_png_rgba_loose(&png)?;
            let mut bgra = rgba;
            for px in bgra.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let formats = crate::capture::win::write_image_to_clipboard(
                &bgra,
                w,
                h,
                &png,
                Some(std::path::Path::new(path)),
            )?;
            Ok(format!("已复制图片 {} × {}（{}）", w, h, formats.join("+")))
        }
        ClipKind::File => {
            // 空清单只可能来自坏记录（入库时 `files_verdict::Empty` 已整条跳过，JSON 损坏
            // 则被解析成空表）。照旧走下面的"都失效"分支会写一段空文本进剪贴板，还回一句
            // 「0 个文件都已不存在，已把路径作为文本复制」——既说反了，也把用户原来的
            // 剪贴板内容清掉了。
            if file_paths.is_empty() {
                return Err("这条文件记录里没有路径（记录可能已损坏），没有写入剪贴板".to_string());
            }
            let (alive, gone) = split_alive_paths(file_paths);
            if alive.is_empty() {
                // 文件都不在了：写回路径文本仍比"什么也没发生"有用，但必须说清是文本。
                let text = file_paths.join("\r\n");
                win::write_text(&text)?;
                return Ok(format!(
                    "{} 个文件都已不存在，已把路径作为文本复制",
                    file_paths.len()
                ));
            }
            let n = win::write_files(&alive)?;
            if gone.is_empty() {
                Ok(format!("已复制 {n} 个文件"))
            } else {
                Ok(format!(
                    "已复制 {n} 个文件（{} 个路径已失效，跳过）",
                    gone.len()
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 图片/文件的磁盘清理
// ---------------------------------------------------------------------------

fn collect_item_paths(conn: &rusqlite::Connection, ids: &[i64]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if ids.is_empty() {
        return out;
    }
    let Ok(mut stmt) =
        conn.prepare("SELECT image_path, thumb_path FROM clipboard_items WHERE id=?1")
    else {
        return out;
    };
    for id in ids {
        if let Ok((img, thumb)) = stmt.query_row([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for p in [img, thumb] {
                if !p.is_empty() {
                    out.push(PathBuf::from(p));
                }
            }
        }
    }
    out
}

/// 删掉"已经没有任何一行引用"的图片/缩略图。别的行还指着同一路径时留着（hash 去重下
/// 正常不会发生，但删错就是删掉用户还会再看到的内容）。
fn unlink_unreferenced(conn: &rusqlite::Connection, paths: &[PathBuf]) {
    for p in paths {
        let s = p.to_string_lossy().to_string();
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM clipboard_items WHERE image_path=?1 OR thumb_path=?1",
                [&s],
                |r| r.get(0),
            )
            .unwrap_or(1); // 查不动就当还有人用：宁可留下孤儿文件，也不删活的
        if refs == 0 {
            if let Err(e) = std::fs::remove_file(p) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("删除剪贴板图片文件失败（{}）：{e}", p.display());
                }
            }
        }
    }
}

fn delete_rows_cleaning_files(conn: &rusqlite::Connection, ids: &[i64]) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let paths = collect_item_paths(conn, ids);
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("剪贴板库事务开不起来：{e}"))?;
    let mut n = 0usize;
    for id in ids {
        n += tx
            .execute("DELETE FROM clipboard_items WHERE id=?1", [id])
            .map_err(|e| format!("删除剪贴板条目失败：{e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("提交剪贴板删除失败：{e}"))?;
    unlink_unreferenced(conn, &paths);
    Ok(n)
}

/// 把指向旧数据根的图片/缩略图路径改回当前目录（按行内 `hash` 认文件，不猜）。
///
/// 触发面不止"设置页换数据文件夹"：默认数据根就是程序目录，整个便携目录被搬走也会让
/// 绝对路径全部失效。图片文件名是内容哈希（`{hash}.png`），所以当前目录里能找到同名
/// 文件就一定是同一张；找不到的不动，交给清扫按原规则判断。`file_paths` 是用户自己的
/// 文件，绝不改写。
fn repair_stale_image_paths(conn: &rusqlite::Connection) -> rusqlite::Result<usize> {
    let images = images_dir();
    let thumbs = thumbs_dir();
    let tx = conn.unchecked_transaction()?;
    let mut rows: Vec<(i64, String, String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, hash, image_path, thumb_path FROM clipboard_items \
             WHERE image_path<>'' OR thumb_path<>''",
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for row in mapped {
            rows.push(row?);
        }
    }
    let mut fixed = 0usize;
    for (id, hash, image_path, thumb_path) in rows {
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file = format!("{hash}.png");
        if let Some(next) = stale_path_replacement(&image_path, &images, &file) {
            tx.execute(
                "UPDATE clipboard_items SET image_path=?1 WHERE id=?2",
                rusqlite::params![next, id],
            )?;
            fixed += 1;
        }
        if let Some(next) = stale_path_replacement(&thumb_path, &thumbs, &file) {
            tx.execute(
                "UPDATE clipboard_items SET thumb_path=?1 WHERE id=?2",
                rusqlite::params![next, id],
            )?;
            fixed += 1;
        }
    }
    tx.commit()?;
    Ok(fixed)
}

/// 陈旧路径的替换值：已经在当前目录下的不动；当前目录里没有对应文件的也不动。
fn stale_path_replacement(stored: &str, dir: &std::path::Path, file: &str) -> Option<String> {
    if stored.is_empty() {
        return None;
    }
    if std::path::Path::new(stored).parent() == Some(dir) {
        return None;
    }
    let candidate = dir.join(file);
    candidate
        .is_file()
        .then(|| candidate.to_string_lossy().to_string())
}

/// 启动时扫一遍：库还没引用的图片/缩略图删掉（"文件写了、库没写成"那一路的残局）。
fn sweep_orphan_images(conn: &rusqlite::Connection) {
    let mut referenced = std::collections::HashSet::new();
    // 先证明引用清单**读全了**：读不出来不等于"一条引用都没有"。把它当成空集合，
    // 下面就会把所有十分钟前的图片当作孤儿删掉 —— 库被占住/碰上坏页的那一次启动
    // 会删掉仍被历史引用的截图。宁可不清理，也不误删。
    let read = (|| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(
            "SELECT image_path FROM clipboard_items WHERE image_path<>''
             UNION SELECT thumb_path FROM clipboard_items WHERE thumb_path<>''",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for p in rows {
            referenced.insert(p?);
        }
        Ok(())
    })();
    if let Err(e) = read {
        tracing::warn!(
            "剪贴板图片引用清单读不出来，这一轮跳过孤儿图片清理（宁可不删也不误删）：{e}"
        );
        return;
    }
    for dir in [images_dir(), thumbs_dir()] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if referenced.contains(&path.to_string_lossy().to_string()) {
                continue;
            }
            // 十分钟内的文件可能是另一条链路刚写好、库还没来得及记的那一张。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < std::time::Duration::from_secs(600));
            if fresh {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!("清理没被引用的剪贴板图片：{}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("清理剪贴板图片失败（{}）：{e}", path.display()),
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use std::cell::Cell;
    use std::sync::mpsc;
    use std::sync::Mutex;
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
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG,
        WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
    };

    use super::{
        capture_config, is_self_sequence, note_self_sequence, now_ms, privacy_verdict,
        source_allowed, text_verdict, PrivacyFlags, TextVerdict,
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

    static WATCHER_TX: Mutex<Option<mpsc::Sender<Captured>>> = Mutex::new(None);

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
            // 两条都按"清空"处理，各自的由来见 `super::capture_is_cleared` 的注释。
            let cleared = super::capture_is_cleared(
                self.capture_start(),
                super::CLEARED_CAPTURE_START.load(std::sync::atomic::Ordering::Acquire),
                self.clipboard_sequence(),
                super::CLEARED_CLIPBOARD_SEQUENCE.load(std::sync::atomic::Ordering::Acquire),
            );
            if cleared {
                return Ok(super::IngestOutcome::Skipped(super::SkipReason::Cleared));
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
            }
        }

        pub fn shutdown(&mut self) {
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
    pub fn start() -> Result<(Watcher, mpsc::Receiver<Captured>), String> {
        let (tx, rx) = mpsc::channel();
        {
            let mut slot = WATCHER_TX
                .lock()
                .map_err(|_| "剪贴板通道锁坏了".to_string())?;
            *slot = Some(tx);
        }
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let join = match std::thread::Builder::new()
            .name("focusflow-clipboard".into())
            .spawn(move || watcher_thread(ready_tx))
        {
            Ok(j) => j,
            Err(e) => {
                clear_sender();
                let why = format!("剪贴板监听线程起不来：{e}");
                super::report_watcher_fault(why.clone());
                return Err(why);
            }
        };
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => {
                super::clear_watcher_fault();
                Ok((
                    Watcher {
                        hwnd,
                        join: Some(join),
                    },
                    rx,
                ))
            }
            Ok(Err(e)) => {
                let _ = join.join();
                clear_sender();
                super::report_watcher_fault(e.clone());
                Err(e)
            }
            Err(_) => {
                clear_sender();
                let why = "剪贴板监听线程 5 秒内没有报到".to_string();
                super::report_watcher_fault(why.clone());
                Err(why)
            }
        }
    }

    fn clear_sender() {
        if let Ok(mut slot) = WATCHER_TX.lock() {
            *slot = None;
        }
    }

    fn watcher_thread(ready: mpsc::SyncSender<Result<isize, String>>) {
        let hwnd = match create_watcher_window() {
            Ok(h) => h,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        if unsafe { AddClipboardFormatListener(hwnd) }.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            let _ = ready.send(Err(
                "注册剪贴板监听失败（AddClipboardFormatListener）".to_string()
            ));
            return;
        }
        let _ = ready.send(Ok(hwnd.0 as isize));
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        super::report_watcher_fault("剪贴板监听线程已退出：本进程不再收录复制内容");
        clear_sender();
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

    fn capture_once() {
        let cfg = capture_config();
        if !cfg.enabled || super::is_paused() {
            return;
        }
        let owner = super::super::capture::win::clip_owner_hwnd().ok();
        let mut opened = false;
        for attempt in 0..6u32 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                opened = true;
                break;
            }
            if attempt < 5 {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        if !opened {
            // 这一笔真的丢了，要说出来；日志按 30 秒节流，别让占用它的程序刷满文件。
            super::note_capture_issue("剪贴板被别的程序占用，这一笔没收录");
            let now = now_ms();
            let prev = LAST_BUSY_LOG_MS.load(std::sync::atomic::Ordering::Acquire);
            let prev = (prev > 0).then_some(prev);
            if super::should_log(prev, now, 30_000) {
                LAST_BUSY_LOG_MS.store(now, std::sync::atomic::Ordering::Release);
                tracing::info!("剪贴板被别的程序占用（OpenClipboard 重试 6 次都失败），这一笔跳过");
            }
            return;
        }

        // 采集起点号必须在读剪贴板**之前**领：清空若发生在解码/落盘期间，这件仍算
        // "清空开始前就在读的那一笔"（起点比清空界小）；反之，清空进行中才开始的采集
        // 起点比界大，会照常入库。代次那一套（只能等删除成功才推进）已经废弃，理由见
        // `CLEARED_CAPTURE_START`。
        let capture_start = super::capture_start_mark();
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
        if !source_allowed(&source_app, &cfg.exclude) {
            return;
        }
        let sender = WATCHER_TX.lock().ok().and_then(|s| s.as_ref().cloned());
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
                    copied_at_ms: now_ms(),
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
                    copied_at_ms: now_ms(),
                    capture_order: super::next_capture_order(),
                    capture_start,
                    clipboard_sequence: LAST_READ_SEQUENCE.with(|last| last.get()),
                });
            }
            RawClip::Files(paths) => {
                let paths = match super::files_verdict(&paths, super::MAX_FILES_PER_ITEM) {
                    super::FilesVerdict::Ok(paths) => paths,
                    super::FilesVerdict::Empty => return,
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
                    copied_at_ms: now_ms(),
                    capture_order: super::next_capture_order(),
                    capture_start,
                    clipboard_sequence: LAST_READ_SEQUENCE.with(|last| last.get()),
                });
            }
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
            match read_unicode_text() {
                TextRead::Text(text) => return Some((RawClip::Text(text), owner)),
                // 超限是"这一条文本"的结论，不是"读不出来"：立刻了结，别再落到
                // 图片/文件那几路（Excel 一类复制同时带文本与 DIB，会把文字记成图）。
                TextRead::TooLarge { units } => {
                    return Some((RawClip::TextTooLarge { units }, owner));
                }
                // 文本格式在、内容却读不出来：继续按图片/文件试，不因一次坏文本丢掉这次更新。
                TextRead::Unreadable => {}
            }
        }
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
            match read_global_bytes(png_fmt, MAX_READ_BYTES) {
                PayloadRead::Ok(bytes) => {
                    return Some((RawClip::Image(RawImage::Png(bytes)), owner))
                }
                PayloadRead::TooLarge(n) => note_image_too_large(n),
                PayloadRead::Unavailable => {}
            }
        }
        if IsClipboardFormatAvailable(CF_DIB).is_ok() {
            match read_global_bytes(CF_DIB, MAX_READ_BYTES) {
                PayloadRead::Ok(bytes) => {
                    return Some((RawClip::Image(RawImage::Dib(bytes)), owner))
                }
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
                        Err(WriteError::Untouched(e)) | Err(WriteError::ClearedButFailed(e)) => {
                            Err(e)
                        }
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
}

#[cfg(windows)]
pub use win::{start, write_text, Captured, Watcher};

#[cfg(all(windows, any(test, feature = "test-utils")))]
pub use win::read_text_for_test;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, byte_len: i64, pinned: bool, copied_at: i64) -> TrimRow {
        TrimRow {
            id,
            byte_len,
            pinned,
            copied_at,
        }
    }

    #[test]
    fn privacy_formats_with_zero_flag_block_capture() {
        assert!(privacy_verdict(PrivacyFlags::default()));
        assert!(!privacy_verdict(PrivacyFlags {
            exclude_monitor: true,
            ..Default::default()
        }));
        assert!(!privacy_verdict(PrivacyFlags {
            history_flag: Some(0),
            ..Default::default()
        }));
        assert!(privacy_verdict(PrivacyFlags {
            history_flag: Some(1),
            ..Default::default()
        }));
        assert!(!privacy_verdict(PrivacyFlags {
            cloud_flag: Some(0),
            ..Default::default()
        }));
    }

    /// 同一个搜索框筛历史与收藏：两页必须同一套分词与 AND 口径。
    #[test]
    fn the_snippet_filter_speaks_the_same_query_language_as_history() {
        // 两个词分别落在名称与正文里：历史那一路能命中，收藏也不许只认整句。
        assert!(snippet_matches("微信 支付", "微信", "扫码支付成功"));
        assert!(
            !snippet_matches("微信 支付", "微信", "扫码成功"),
            "缺一个词就不算命中"
        );
        assert!(
            snippet_matches("  微信   支付  ", "微信", "支付"),
            "空白分词"
        );
        assert!(snippet_matches("", "任意", "任意"), "空筛选放行");
        assert!(
            snippet_matches("微信", "", "微信支付"),
            "名称空着也能按正文命中"
        );
        // 前缀与历史同一套：text: 落在正文，img:/file:/app: 在收藏里无从命中。
        assert!(snippet_matches("text:支付", "", "微信支付"));
        assert!(!snippet_matches("img:支付", "", "微信支付"));
        assert!(!snippet_matches("file:支付", "", "微信支付"));
        assert!(!snippet_matches("app:微信", "微信", "支付"));
        assert!(
            snippet_matches("app:", "微信", "支付"),
            "空前缀词不构成条件"
        );
        // 大小写：与 SQL 的 lower() 同口径（ASCII 不敏感）。
        assert!(snippet_matches("CHROME", "chrome", ""));
    }

    #[test]
    fn text_verdict_rejects_blank_and_oversize() {
        assert_eq!(text_verdict("  \n\t ", 10), TextVerdict::Empty);
        assert_eq!(text_verdict("hello", 5), TextVerdict::Ok);
        assert_eq!(text_verdict("hello!", 5), TextVerdict::TooLarge);
    }

    #[test]
    fn the_unicode_precheck_works_in_units() {
        // 字节上限 6 ⇒ 单元预检上限 8（结尾 NUL 两个余量）。
        assert_eq!(text_precheck_units(6), 8);
        assert_eq!(text_precheck_units(usize::MAX), usize::MAX, "加法要饱和");
        assert_eq!(
            text_read_verdict(0, 6),
            TextReadVerdict::Empty,
            "空全局内存（连 NUL 都没有）"
        );
        assert_eq!(
            text_read_verdict(1, 6),
            TextReadVerdict::Ok,
            "只有一个 NUL 的空串：读出来之后按空串跳过"
        );
        assert_eq!(
            text_read_verdict(3, 6),
            TextReadVerdict::Ok,
            "CJK「中文」= 2 个单元 + NUL"
        );
        assert_eq!(
            text_read_verdict(8, 6),
            TextReadVerdict::Ok,
            "恰好等于预检上限"
        );
        assert_eq!(
            text_read_verdict(9, 6),
            TextReadVerdict::TooLarge,
            "多一个单元就整条跳过"
        );
    }

    #[test]
    fn the_oversize_fixture_dib_is_decodable() {
        // 验收脚本里「超长文本 + DIB」那份夹具的图片一半必须真的解得出来：否则
        // 「没有多出图片」那条断言就分不出「守卫生效」和「图片本来就是坏的」。
        let mut dib = vec![0u8; 56];
        dib[0..4].copy_from_slice(&40i32.to_le_bytes()); // biSize
        dib[4..8].copy_from_slice(&2i32.to_le_bytes()); // biWidth
        dib[8..12].copy_from_slice(&2i32.to_le_bytes()); // biHeight
        dib[12..14].copy_from_slice(&1i16.to_le_bytes()); // biPlanes
        dib[14..16].copy_from_slice(&24i16.to_le_bytes()); // biBitCount
        dib[20..24].copy_from_slice(&16i32.to_le_bytes()); // biSizeImage
        for b in dib.iter_mut().skip(40) {
            *b = 0x80;
        }
        let (rgba, w, h) = dib_to_rgba(&dib).expect("夹具里的 DIB 必须解得出来");
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba.len(), 16);
    }

    #[test]
    fn trim_keeps_pinned_and_applies_three_budgets() {
        let now = 1_000_000_000_000i64;
        let day = 86_400_000i64;

        // 条数：五条未固定、三条配额 ⇒ 最旧两条删。
        let five: Vec<TrimRow> = (1..=5)
            .map(|i| row(i, 10, false, now - (i - 1) * day))
            .collect();
        assert_eq!(trim_plan(&five, 0, 3, 0, now), vec![4, 5]);

        // 天数：90 天前那条删；固定项即便 90 天前也留下。
        let ages = vec![
            row(1, 10, false, now),
            row(2, 10, false, now - 90 * day),
            row(3, 10, true, now - 90 * day),
        ];
        assert_eq!(trim_plan(&ages, 30, 0, 0, now), vec![2]);

        // 字节：25 字节预算、每条 10 ⇒ 只有最新两条（20）装得下，其余从旧到新删。
        assert_eq!(trim_plan(&five, 0, 0, 25, now), vec![3, 4, 5]);

        // 固定项不占未固定的条数/字节配额。
        let mixed = vec![
            row(1, 10, true, now),
            row(2, 10, true, now - day),
            row(3, 10, false, now - 2 * day),
            row(4, 10, false, now - 3 * day),
        ];
        assert_eq!(trim_plan(&mixed, 0, 1, 0, now), vec![4]);
        assert_eq!(trim_plan(&mixed, 0, 0, 10, now), vec![4]);
    }

    /// 字节预算按"最新优先的前缀"：一条放不下就停，更旧的（哪怕更小）也要删。
    /// 旧写法会删掉较新的大件、保留更旧的小件 —— 方向正好反了。
    #[test]
    fn trim_byte_budget_stops_at_the_first_that_does_not_fit() {
        let now = 1_000_000_000_000i64;
        let day = 86_400_000i64;
        // 新→旧：80、60、10；预算 100 ⇒ 只有最新那条 80 收得下，其余从旧到新全删。
        let rows = vec![
            row(1, 80, false, now),
            row(2, 60, false, now - day),
            row(3, 10, false, now - 2 * day),
        ];
        assert_eq!(
            trim_plan(&rows, 0, 0, 100, now),
            vec![2, 3],
            "放不下 60 之后不能再回去捡更旧的 10（那样就是删新留旧）"
        );

        // 反向腿：装得下就别误删。80 + 10 = 90 ≤ 100 ⇒ 一条都不删。
        let fits = vec![row(1, 80, false, now), row(2, 10, false, now - day)];
        assert!(trim_plan(&fits, 0, 0, 100, now).is_empty());

        // 固定项不占预算、也不触发"停手"：最新的固定大件只跳过它，后面照常按预算收。
        let pinned = vec![
            row(1, 500, true, now),
            row(2, 80, false, now - day),
            row(3, 10, false, now - 2 * day),
        ];
        assert!(trim_plan(&pinned, 0, 0, 100, now).is_empty());
    }

    #[test]
    fn trim_zero_means_unlimited() {
        let now = 1_000_000_000_000i64;
        let rows = vec![row(1, 999_999, false, 0), row(2, 999_999, false, 0)];
        assert!(trim_plan(&rows, 0, 0, 0, now).is_empty());
    }

    #[test]
    fn collapse_whitespace_joins_lines_and_drops_blanks() {
        let got = Transform::CollapseWhitespace
            .apply("  a\t b \n\n c\n")
            .unwrap();
        assert_eq!(got, "a b\nc");
    }

    #[test]
    fn strip_tracking_keeps_other_params_and_fragment() {
        let got = Transform::StripTracking
            .apply("https://e.com/p?a=1&utm_source=x&fbclid=y&b=2#frag")
            .unwrap();
        assert_eq!(got, "https://e.com/p?a=1&b=2#frag");
        assert_eq!(
            Transform::StripTracking
                .apply("https://e.com/p?utm_source=x")
                .unwrap(),
            "https://e.com/p"
        );
        assert_eq!(
            Transform::StripTracking.apply("没有问号的文本").unwrap(),
            "没有问号的文本"
        );
        assert_eq!(
            Transform::StripTracking
                .apply("https://e.com/p?utm_source=x&UTM_Medium=y")
                .unwrap(),
            "https://e.com/p",
            "键名大小写不敏感"
        );
        // `#` 在 `?` 前面：这个问号属于 fragment（哈希路由的查询段），不是 HTTP
        // 查询串。当成查询拆掉，剪贴板里的链接就会丢掉页面自己的路由参数。
        assert_eq!(
            Transform::StripTracking
                .apply("https://e.com/#/route?utm_source=x&a=1")
                .unwrap(),
            "https://e.com/#/route?utm_source=x&a=1",
            "哈希路由里的问号不是查询串，原样保留"
        );
    }

    #[test]
    fn strip_tracking_keeps_text_after_the_url_and_other_lines() {
        // 查询串到空白为止：URL 后面的字不是参数，不能被吞掉。
        let got = Transform::StripTracking
            .apply(
                "看这个 https://e.com/p?utm_source=x&a=1 挺好\n第二行 https://f.com/?fbclid=y 收到",
            )
            .unwrap();
        assert_eq!(
            got,
            "看这个 https://e.com/p?a=1 挺好\n第二行 https://f.com/ 收到"
        );
        assert_eq!(
            Transform::StripTracking
                .apply("https://e.com/?utm_source=x#frag 后面")
                .unwrap(),
            "https://e.com/#frag 后面",
            "fragment 与其后的字都要留下"
        );
        assert_eq!(
            Transform::StripTracking
                .apply("https://e.com/?utm_source=x 后面")
                .unwrap(),
            "https://e.com/ 后面",
            "URL 后面的字不是查询参数"
        );
    }

    #[test]
    fn pretty_json_reports_invalid_input() {
        let got = Transform::PrettyJson.apply("{\"a\":1}").unwrap();
        assert!(got.contains("\n  \"a\": 1"));
        assert!(Transform::PrettyJson.apply("不是 json").is_err());
    }

    #[test]
    fn pretty_json_keeps_key_order() {
        // 美化只该动空白，不该把对象的键按字母重排（默认 serde_json 会）。
        let got = Transform::PrettyJson
            .apply("{\"z\":1,\"a\":{\"y\":2,\"b\":3}}")
            .unwrap();
        let z = got.find("\"z\"").expect("z");
        let a = got.find("\"a\"").expect("a");
        let y = got.find("\"y\"").expect("y");
        let b = got.find("\"b\"").expect("b");
        assert!(z < a, "外层键顺序变了：{got}");
        assert!(y < b, "内层键顺序变了：{got}");
    }

    #[test]
    fn pretty_json_keeps_integers_wider_than_u64() {
        // Value 默认把装不下的整数转成 f64，美化后数字会被悄悄改掉。
        let got = Transform::PrettyJson
            .apply("{\"id\":123456789012345678901234567890}")
            .unwrap();
        assert!(got.contains("123456789012345678901234567890"), "{got}");
    }

    #[test]
    fn case_transforms_are_unicode_aware() {
        assert_eq!(Transform::Upper.apply("abc 中文").unwrap(), "ABC 中文");
        assert_eq!(Transform::Lower.apply("ABC 中文").unwrap(), "abc 中文");
    }

    #[test]
    fn snippet_name_is_first_non_empty_line_and_bounded() {
        assert_eq!(derive_snippet_name("\n  第一行  \n第二行"), "第一行");
        let long = "字".repeat(60);
        let name = derive_snippet_name(&long);
        assert_eq!(name.chars().count(), 41);
        assert!(name.ends_with('…'));
        assert_eq!(derive_snippet_name("   "), "收藏");
    }

    #[test]
    fn self_sequence_matches_only_the_recorded_value() {
        note_self_sequence(0xDEAD_BEEF);
        assert!(is_self_sequence(0xDEAD_BEEF));
        assert!(!is_self_sequence(0xDEAD_BEE0));
        assert!(!is_self_sequence(0), "0 是未知，不当作自己");
    }

    #[test]
    fn day_key_has_calendar_shape() {
        let key = day_key(1_700_000_000_000);
        assert_eq!(key.len(), 10);
        assert_eq!(&key[4..5], "-");
        assert_eq!(&key[7..8], "-");
    }

    #[test]
    fn pause_is_session_only_and_expires() {
        pause_for(3600);
        assert!(is_paused(), "暂停一小时之内应当算暂停");
        assert!(pause_until_ms() > now_ms());
        PAUSED_UNTIL_MS.store(0, Ordering::Release);
        assert!(!is_paused(), "清掉之后立刻恢复记录");
        assert_eq!(pause_until_ms(), 0);
        // 「恢复记录」那条出口：暂停之后再点它，必须立刻回到未暂停。
        pause_for(3600);
        assert!(is_paused());
        resume_now();
        assert!(!is_paused(), "恢复记录不能等截止时间到");
        assert_eq!(pause_until_ms(), 0);
    }

    #[test]
    fn watcher_fault_is_reported_and_cleared() {
        // 全局 watching 状态：与其它碰它的用例串行，否则并发跑会互相清掉。
        let _lock = crate::paths::test_app_dir_lock();
        clear_watcher_fault();
        assert_eq!(watcher_fault(), None);
        report_watcher_fault("剪贴板监听线程 5 秒内没有报到");
        assert!(watcher_fault().is_some_and(|s| s.contains("5 秒内没有报到")));
        clear_watcher_fault();
        assert_eq!(watcher_fault(), None, "监听正常之后故障要说没就没");
    }

    #[test]
    fn capture_notice_lives_for_sixty_seconds_and_success_clears_it() {
        let _lock = crate::paths::test_app_dir_lock();
        note_capture_ok();
        assert_eq!(capture_notice(now_ms()), None, "没出过问题就没有提示");

        note_capture_issue("剪贴板被别的程序占用");
        assert_eq!(
            capture_notice(now_ms()).as_deref(),
            Some("剪贴板被别的程序占用")
        );
        assert_eq!(
            capture_notice(now_ms() + 59_000).as_deref(),
            Some("剪贴板被别的程序占用"),
            "60 秒内还看得见"
        );
        assert_eq!(
            capture_notice(now_ms() + 120_000),
            None,
            "过了 60 秒不再顶页脚"
        );

        note_capture_issue("复制的内容太长");
        note_capture_ok();
        assert_eq!(capture_notice(now_ms()), None, "成功收录一次就清掉上一条");
    }

    #[cfg(windows)]
    #[test]
    fn captured_ingest_failure_is_visible_and_success_clears_it() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_ingest_notice");
        init_db().unwrap();
        reset_clear_sequence_for_test();
        note_capture_ok();
        let conn = open().unwrap();
        conn.execute_batch("CREATE TRIGGER reject_ingest BEFORE INSERT ON clipboard_items BEGIN SELECT RAISE(ABORT, 'fixture-ingest-denied'); END;").unwrap();
        let captured = Captured::Text {
            text: "notice fixture".to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: win::clipboard_sequence(),
        };
        assert!(captured
            .ingest()
            .unwrap_err()
            .contains("fixture-ingest-denied"));
        assert!(
            list_recent(10).unwrap().is_empty(),
            "数据库应真正拒绝这条写入"
        );
        assert!(
            capture_notice(now_ms()).is_some_and(|s| s.contains("fixture-ingest-denied")),
            "入库失败必须有可见原因"
        );
        conn.execute_batch("DROP TRIGGER reject_ingest;").unwrap();
        assert!(matches!(
            captured.ingest().unwrap(),
            IngestOutcome::Stored { .. }
        ));
        assert_eq!(list_recent(10).unwrap().len(), 1);
        assert_eq!(capture_notice(now_ms()), None);
    }

    #[cfg(windows)]
    #[test]
    fn clearing_history_discards_items_captured_before_it() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_clear_generation");
        init_db().unwrap();
        reset_clear_sequence_for_test();
        let sequence_before_clear = win::clipboard_sequence();
        let old = Captured::Text {
            text: "copied before clear".to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: sequence_before_clear,
        };
        assert_eq!(clear_unpinned().unwrap(), 0);
        assert!(matches!(
            old.ingest().unwrap(),
            IngestOutcome::Skipped(SkipReason::Cleared)
        ));
        assert!(list_recent(10).unwrap().is_empty(), "清空前的旧件不能复活");

        let delayed = Captured::Text {
            text: "read after clear".to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: sequence_before_clear,
        };
        assert!(
            matches!(
                delayed.ingest().unwrap(),
                IngestOutcome::Skipped(SkipReason::Cleared)
            ),
            "监听消息在清空后才处理时，旧剪贴板序号仍必须被丢弃"
        );

        let fresh = Captured::Text {
            text: "copied after clear".to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: sequence_before_clear.wrapping_add(1),
        };
        assert!(matches!(
            fresh.ingest().unwrap(),
            IngestOutcome::Stored { .. }
        ));
        assert_eq!(list_recent(10).unwrap().len(), 1, "清空后的新件仍要入库");
    }

    /// 清空窗口的判据：只按"采集起点 vs 清空界"与"读到的序号"两条，且各自只管一件事。
    #[test]
    fn only_captures_started_before_the_clear_or_reading_old_sequence_are_dropped() {
        // 起点在界之前 ⇒ 旧件（哪怕解码/落盘跨过了整次清空）
        assert!(capture_is_cleared(5, 10, 100, 50));
        // 清空进行中才开始、读到的序号更新 ⇒ 就是原先把"代次相等"误杀的那一类，必须放行
        assert!(!capture_is_cleared(11, 10, 51, 50));
        // 起点晚但读到的仍是清空时那个序号 ⇒ 旧内容被监听消息迟到重读，按旧件丢
        assert!(capture_is_cleared(11, 10, 50, 50));
        // 从没清空过（界与序号都为 0）⇒ 一律放行
        assert!(!capture_is_cleared(11, 10, 50, 0));
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_clear_does_not_discard_queued_items() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_clear_generation_failed");
        init_db().unwrap();
        reset_clear_sequence_for_test();
        assert!(matches!(
            ingest("seed", "fixture", now_ms()).unwrap(),
            IngestOutcome::Stored { .. }
        ));
        let queued = Captured::Text {
            text: "still valid".to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: win::clipboard_sequence(),
        };
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_clear BEFORE DELETE ON clipboard_items BEGIN SELECT RAISE(ABORT, 'fixture-clear-denied'); END;",
        )
        .unwrap();
        assert!(clear_unpinned().is_err(), "夹具前提：清空必须失败");
        conn.execute_batch("DROP TRIGGER reject_clear;").unwrap();
        assert_eq!(
            CLEARED_CAPTURE_START.load(std::sync::atomic::Ordering::Acquire),
            0,
            "失败的清空不许落界：否则队列里那些清空前的旧件会被一起丢掉"
        );
        assert!(matches!(
            queued.ingest().unwrap(),
            IngestOutcome::Stored { .. }
        ));
        assert_eq!(list_recent(10).unwrap().len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn queued_ingest_cannot_replace_a_newer_capture_issue() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_notice_order");
        init_db().unwrap();
        reset_clear_sequence_for_test();
        let make = |text: &str| Captured::Text {
            text: text.to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: win::clipboard_sequence(),
        };
        let old_success = make("queued success");
        let old_failure = make("queued failure");
        note_capture_issue("new capture failed");
        assert!(matches!(
            old_success.ingest().unwrap(),
            IngestOutcome::Stored { .. }
        ));
        assert_eq!(
            capture_notice(now_ms()).as_deref(),
            Some("new capture failed")
        );
        let conn = open().unwrap();
        conn.execute_batch("CREATE TRIGGER reject_ingest BEFORE INSERT ON clipboard_items BEGIN SELECT RAISE(ABORT, 'older-ingest-denied'); END;").unwrap();
        assert!(old_failure
            .ingest()
            .unwrap_err()
            .contains("older-ingest-denied"));
        assert_eq!(
            capture_notice(now_ms()).as_deref(),
            Some("new capture failed")
        );
        conn.execute_batch("DROP TRIGGER reject_ingest;").unwrap();
        let newest = make("newest success");
        assert!(matches!(
            newest.ingest().unwrap(),
            IngestOutcome::Stored { .. }
        ));
        assert_eq!(capture_notice(now_ms()), None);
    }

    #[test]
    fn repeated_busy_errors_do_not_flood_the_log() {
        assert!(should_log(None, 1_000, 30_000), "第一次要记");
        assert!(!should_log(Some(1_000), 30_999, 30_000));
        assert!(should_log(Some(1_000), 31_000, 30_000));
        assert!(should_log(Some(1_000), 1_000, 0), "窗口取 0 时永远记");
    }

    #[cfg(windows)]
    #[test]
    fn watcher_is_running_tracks_the_thread() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let mut watcher = super::win::Watcher::from_join_for_test(join);
        assert!(watcher.is_running(), "线程还在等消息");
        let _ = tx.send(());
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!watcher.is_running(), "线程结束之后要说没在跑");
        watcher.shutdown();
    }

    #[test]
    fn ingest_refuses_an_oversize_text_without_truncating() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_ingest_oversize");
        init_db().unwrap();
        let text = "x".repeat(DEFAULT_MAX_TEXT_BYTES + 1);
        assert_eq!(
            ingest(&text, "", now_ms()).unwrap(),
            IngestOutcome::Skipped(SkipReason::TooLarge),
            "超上限整条跳过，不截断保存"
        );
    }

    /// 同一毫秒复制的两笔要按 id 兜底成"后入库的在前"。
    ///
    /// `copied_at` 只有毫秒精度，程序化连续写两次剪贴板能撞进同一毫秒；没有 id 兜底时
    /// 并列先后由查询实现决定，插件问「最近一条文本」可能拿到较早那条，裁剪在预算边界
    /// 上也可能先保住旧的。
    #[test]
    fn items_copied_in_the_same_millisecond_keep_the_later_one_first() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_tie_order");
        init_db().unwrap();
        // 用当下时刻：裁剪按 30 天保留，写一个固定旧时刻会让两条都被裁掉。
        let t = now_ms();
        ingest("same-ms-older", "fixture", t).unwrap();
        ingest("same-ms-newer", "fixture", t).unwrap();
        let items = list_recent(10).unwrap();
        assert_eq!(
            items[0].content, "same-ms-newer",
            "同一毫秒：后入库的排前面"
        );
        assert_eq!(items[1].content, "same-ms-older");
        assert_eq!(
            latest_text(1024).unwrap().as_deref(),
            Some("same-ms-newer"),
            "同一毫秒里插件该拿到后入库那条，而不是由实现挑"
        );
    }

    // ---- v1.2：图片 / 文件 ----

    fn dib_header(w: i32, h: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&bpp.to_le_bytes());
        out.extend_from_slice(&compression.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn dib_24bpp_bottom_up_flips_rows_and_swaps_channels() {
        let mut dib = dib_header(2, 2, 24, 0);
        // bottom-up：先存最下面一行（蓝、白），再存上面一行（红、绿），每行补 2 字节对齐。
        dib.extend_from_slice(&[0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0x00]);
        dib.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00]);
        let (rgba, w, h) = dib_to_rgba(&dib).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            vec![
                255, 0, 0, 255, // 红
                0, 255, 0, 255, // 绿
                0, 0, 255, 255, // 蓝
                255, 255, 255, 255, // 白
            ]
        );
    }

    #[test]
    fn dib_24bpp_top_down_keeps_rows_as_written() {
        let mut dib = dib_header(2, -2, 24, 0);
        dib.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00]);
        dib.extend_from_slice(&[0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0x00]);
        let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
        assert_eq!(&rgba[0..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn dib_32bpp_all_zero_alpha_is_treated_opaque() {
        let mut dib = dib_header(1, 1, 32, 0);
        dib.extend_from_slice(&[0x10, 0x20, 0x30, 0x00]);
        let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
        assert_eq!(rgba, vec![0x30, 0x20, 0x10, 255]);
    }

    #[test]
    fn dib_bitfields_masks_map_channels() {
        let mut dib = dib_header(1, 1, 32, 3);
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
                                                              // 小端 32 位：低字节是 B。
        dib.extend_from_slice(&[0x10, 0x20, 0x30, 0x00]);
        let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
        assert_eq!(rgba, vec![0x30, 0x20, 0x10, 255]);
    }

    #[test]
    fn dib_bitfields_alpha_mask_preserves_transparent_pixels() {
        for header_size in [40u32, 108] {
            for alpha in [0u8, 128] {
                let mut dib = dib_header(1, 1, 32, 3);
                dib[0..4].copy_from_slice(&header_size.to_le_bytes());
                dib.resize(
                    if header_size > 40 {
                        header_size as usize
                    } else {
                        56
                    },
                    0,
                );
                dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
                dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
                dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
                dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
                dib.extend_from_slice(&[0x10, 0x20, 0x30, alpha]);
                let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
                assert_eq!(rgba, vec![0x30, 0x20, 0x10, alpha]);
            }
        }
    }

    #[test]
    fn wide_bitfield_masks_do_not_overflow() {
        // 坏 DIB 可以把整 32 位当通道掩码；u32 里乘 255 会溢出。这里只要求不 panic、
        // 结果落在 0..=255。
        assert_eq!(channel8(0xFFFF_FFFF, 0xFFFF_FFFF), 255);
        assert_eq!(channel8(0x8000_0000, 0xFFFF_FFFF), 128);
        assert_eq!(channel8(0x0000_0000, 0xFFFF_FFFF), 0);
    }

    #[test]
    fn dib_rejects_compressed_truncated_and_odd_depths() {
        let mut rle = dib_header(2, 2, 8, 1);
        rle.extend_from_slice(&[0, 0]);
        assert!(dib_to_rgba(&rle).is_err(), "RLE 不支持");

        let short = dib_header(4, 4, 24, 0);
        assert!(dib_to_rgba(&short).is_err(), "缺像素数据");

        let dib16 = dib_header(1, 1, 16, 0);
        assert!(dib_to_rgba(&dib16).is_err(), "16 bpp 不支持");
    }

    #[test]
    fn decode_png_loose_accepts_rgb_without_alpha() {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 2, 1);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
        }
        let (rgba, w, h) = decode_png_rgba_loose(&png).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn thumb_is_bounded_and_averages_source_blocks() {
        // 4×2：左两列 100、右两列 200 ⇒ 缩到 2×1 后应是 100 / 200。
        let mut rgba = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 100 } else { 200 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (thumb, w, h) = make_thumb(&rgba, 4, 2, 2).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(thumb, vec![100, 100, 100, 255, 200, 200, 200, 255]);

        let (same, w, h) = make_thumb(&rgba, 4, 2, 160).unwrap();
        assert_eq!((w, h), (4, 2), "小图不放大");
        assert_eq!(same, rgba);
    }

    #[test]
    fn image_hash_depends_on_dimensions_and_pixels() {
        let a = image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1);
        let b = image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 1, 2);
        let c = image_hash(&[8, 7, 6, 5, 4, 3, 2, 1], 2, 1);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a, image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1));
    }

    fn hdrop(paths: &[&str], wide: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&20u32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&(if wide { 1i32 } else { 0i32 }).to_le_bytes());
        for p in paths {
            if wide {
                for u in p.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out.extend_from_slice(&0u16.to_le_bytes());
            } else {
                out.extend_from_slice(p.as_bytes());
                out.push(0);
            }
        }
        if wide {
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            out.push(0);
        }
        out
    }

    #[test]
    fn parse_hdrop_reads_wide_and_ansi_lists() {
        assert_eq!(
            parse_hdrop(&hdrop(&["C:\\a.txt", "D:\\b.txt"], true)),
            vec!["C:\\a.txt".to_string(), "D:\\b.txt".to_string()]
        );
        assert_eq!(
            parse_hdrop(&hdrop(&["C:\\a.txt"], false)),
            vec!["C:\\a.txt".to_string()]
        );
        assert!(parse_hdrop(&[]).is_empty());
        assert!(parse_hdrop(&[0u8; 8]).is_empty());
    }

    #[test]
    fn files_verdict_dedups_and_enforces_limits() {
        let got = files_verdict(
            &[
                "C:\\a.txt".to_string(),
                "c:\\A.TXT".to_string(),
                "  ".to_string(),
                "D:\\b.txt".to_string(),
            ],
            MAX_FILES_PER_ITEM,
        );
        assert_eq!(
            got,
            FilesVerdict::Ok(vec!["C:\\a.txt".to_string(), "D:\\b.txt".to_string()]),
            "空串与非 Windows 大小写不敏感的重复项都该去掉"
        );
        assert_eq!(files_verdict(&[], MAX_FILES_PER_ITEM), FilesVerdict::Empty);
        assert_eq!(
            files_verdict(&["a".into(), "b".into()], 1),
            FilesVerdict::TooMany
        );
    }

    #[test]
    fn files_label_names_three_and_elides_the_rest() {
        let two = files_label(&["C:\\a.png".into(), "D:\\b.txt".into()]);
        assert_eq!(two, "2 个文件：a.png, b.txt");
        let four = files_label(&[
            "C:\\a.png".into(),
            "D:\\b.txt".into(),
            "E:\\c.pdf".into(),
            "F:\\d.doc".into(),
        ]);
        assert_eq!(four, "4 个文件：a.png, b.txt, c.pdf …");
    }

    #[test]
    fn image_rows_store_thumb_and_delete_removes_files() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_img");
        init_db().unwrap();

        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let stored = store_image(&rgba, 2, 2).unwrap();
        assert!(stored.png_path.exists(), "原图应落盘");
        let thumb = stored.thumb_path.clone().expect("缩略图应生成");
        assert!(thumb.exists());

        let IngestOutcome::Stored { id, dedup } =
            ingest_image(&stored, "paint.exe", now_ms()).unwrap()
        else {
            panic!("图片应当入库");
        };
        assert!(!dedup);
        let item = get(id).unwrap().unwrap();
        assert_eq!(item.kind, ClipKind::Image);
        assert_eq!((item.width, item.height), (2, 2));
        assert_eq!(item.content, "图片 2 × 2");
        assert_eq!(item.byte_len, stored.png_bytes as i64);

        // 同一张图再入库：只置顶不新增。
        let again = ingest_image(&stored, "paint.exe", now_ms() + 1).unwrap();
        assert!(matches!(again, IngestOutcome::Stored { dedup: true, .. }));

        delete(id).unwrap();
        assert!(!stored.png_path.exists(), "删行时原图应一起删掉");
        assert!(!thumb.exists(), "删行时缩略图应一起删掉");
    }

    #[test]
    fn orphan_sweep_keeps_images_when_the_reference_list_cannot_be_read() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_sweep_unreadable");
        init_db().unwrap();

        let dir = images_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("still-referenced.png");
        std::fs::write(&path, b"png").unwrap();
        // 十分钟内的文件本来就不会被清；把时间推到一小时前才能触发这条路径。
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // 让引用清单一问就失败：读不出来 ≠ 没有引用。
        let conn = open().unwrap();
        conn.execute("DROP TABLE clipboard_items", []).unwrap();
        sweep_orphan_images(&conn);

        assert!(
            path.exists(),
            "引用表读不出来时，不许把仍可能被引用的图片当孤儿删掉"
        );
    }

    /// 数据目录换过之后，行里的旧绝对路径要按 hash 改到当前目录，否则先清扫会把新根下
    /// 这些图片删掉（改前：路径原样保留，且文件被当孤儿删除）。
    #[test]
    fn stale_image_paths_are_repaired_before_the_sweep() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_img_repair");
        init_db().unwrap();

        let hash = "a".repeat(64);
        let dir = images_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{hash}.png"));
        std::fs::write(&path, b"png").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let stale = _dir
            .path()
            .join("old-root")
            .join("clipboard")
            .join("images")
            .join(format!("{hash}.png"))
            .to_string_lossy()
            .to_string();
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO clipboard_items(content, hash, source_app, copied_at, pinned, \
                 byte_len, kind, image_path, thumb_path, file_paths, width, height) \
                 VALUES ('图片 2 × 2', ?1, 'paint.exe', ?2, 0, 3, 'image', ?3, '', '', 2, 2)",
                rusqlite::params![hash, now_ms(), stale],
            )
            .unwrap();
        }

        init_db().unwrap();

        let stored: String = open()
            .unwrap()
            .query_row(
                "SELECT image_path FROM clipboard_items WHERE hash=?1",
                [&hash],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            stored,
            path.to_string_lossy(),
            "陈旧绝对路径应按 hash 改到当前数据目录"
        );
        assert!(path.exists(), "路径修好之后，清扫不许再把这张图当孤儿删掉");
    }

    #[test]
    fn files_row_shows_label_and_copy_round_trips_paths() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_files");
        init_db().unwrap();
        let IngestOutcome::Stored { id, .. } = ingest_files(
            &["C:\\gone-a.txt".into(), "C:\\gone-b.txt".into()],
            "explorer.exe",
            now_ms(),
        )
        .unwrap() else {
            panic!("文件条目应当入库");
        };
        let item = get(id).unwrap().unwrap();
        assert_eq!(item.kind, ClipKind::File);
        assert_eq!(item.file_paths.len(), 2);
        assert_eq!(item.content, "2 个文件：gone-a.txt, gone-b.txt");
        // 两个路径都不存在：复制应退成文本（这里只验证退路被选中，不碰真实剪贴板）。
        let (alive, gone) = split_alive_paths(&item.file_paths);
        assert!(alive.is_empty());
        assert_eq!(gone.len(), 2);
    }

    #[test]
    fn identical_bytes_in_text_and_file_rows_do_not_dedup_across_types() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_kind_dedup");
        init_db().unwrap();

        for paths in [
            vec!["C:\\same.txt".to_string()],
            vec!["D:\\same.txt".to_string(), "E:\\same.png".to_string()],
        ] {
            let json = serde_json::to_string(&paths).unwrap();
            let IngestOutcome::Stored {
                id: file_id,
                dedup: file_dedup,
            } = ingest_files(&paths, "explorer.exe", now_ms()).unwrap()
            else {
                panic!("文件件应入库");
            };
            let IngestOutcome::Stored {
                id: text_id,
                dedup: text_dedup,
            } = ingest(&json, "notepad.exe", now_ms()).unwrap()
            else {
                panic!("同字节的文本件也应入库");
            };
            assert!(!file_dedup && !text_dedup, "跨类型不能去重");
            assert_ne!(file_id, text_id, "文本与文件必须是两行");
            assert_eq!(get(file_id).unwrap().unwrap().kind, ClipKind::File);
            assert_eq!(get(text_id).unwrap().unwrap().kind, ClipKind::Text);
            assert!(matches!(
                ingest_files(&paths, "explorer.exe", now_ms()).unwrap(),
                IngestOutcome::Stored { id, dedup: true } if id == file_id
            ));
            assert!(matches!(
                ingest(&json, "notepad.exe", now_ms()).unwrap(),
                IngestOutcome::Stored { id, dedup: true } if id == text_id
            ));
        }
    }

    /// 空路径清单只可能来自坏记录：不许写一段空文本进剪贴板，还回一句「已把路径作为文本复制」。
    /// 这条分支在碰剪贴板之前就返回，所以用例不需要真的打开剪贴板。
    #[test]
    fn a_file_row_without_paths_fails_instead_of_claiming_an_empty_copy() {
        let e = copy_parts(ClipKind::File, "0 个文件", None, &[])
            .expect_err("没有路径的文件记录不能算复制成功");
        assert!(e.contains("路径"), "要说清缺的是路径: {e}");
        assert!(
            !e.contains("已把路径作为文本复制"),
            "不能替一次空写入念成功: {e}"
        );
    }

    #[test]
    fn trim_deletes_files_of_rows_it_drops() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_trim_img");
        init_db().unwrap();
        crate::config::instance()
            .set("clipboard", "max_items", "1")
            .unwrap();

        let older = store_image(&[255, 0, 0, 255], 1, 1).unwrap();
        let IngestOutcome::Stored { id: old_id, .. } =
            ingest_image(&older, "paint.exe", now_ms() - 10_000).unwrap()
        else {
            panic!("第一张应当入库");
        };
        assert!(older.png_path.exists());

        // 第二条入库时 trim 只留一条：旧的那一行与它的文件都该消失。
        let newer = store_image(&[0, 255, 0, 255], 1, 1).unwrap();
        ingest_image(&newer, "paint.exe", now_ms()).unwrap();
        assert!(get(old_id).unwrap().is_none(), "超出条数的那一行应被裁掉");
        assert!(!older.png_path.exists(), "被裁掉那一行的原图应一起删掉");
        if let Some(thumb) = &older.thumb_path {
            assert!(!thumb.exists(), "被裁掉那一行的缩略图应一起删掉");
        }
        assert!(newer.png_path.exists(), "留下的那一行不该被误删");

        crate::config::instance()
            .set("clipboard", "max_items", "500")
            .unwrap();
    }

    /// 条目已提交之后裁剪失败，不许把这次收录说成「入库失败」。
    ///
    /// 裁剪只是"按预算瘦身"；它失败（库被写锁、磁盘出错）时用户复制的东西其实已经
    /// 在历史里，面板却会念「剪贴板入库失败」。夹具用一条拒删触发器把 DELETE 按住，
    /// 让失败发生在提交之后——正是生产里那句假话的现场。
    #[test]
    fn a_failed_trim_does_not_turn_a_stored_item_into_an_ingest_failure() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_trim_fail_notice");
        init_db().unwrap();
        let cfg = crate::config::instance();
        cfg.set("clipboard", "max_items", "1").unwrap();

        let IngestOutcome::Stored { id: first_id, .. } =
            ingest("第一条", "explorer.exe", now_ms()).unwrap()
        else {
            panic!("第一条应当入库");
        };
        {
            let conn = open().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER refuse_trim BEFORE DELETE ON clipboard_items
                 BEGIN SELECT RAISE(ABORT, 'trim blocked'); END;",
            )
            .unwrap();
        }

        let second = ingest("第二条", "explorer.exe", now_ms() + 1);
        assert!(
            matches!(second, Ok(IngestOutcome::Stored { .. })),
            "条目已经落库，裁剪失败不能反过来说入库失败: {second:?}"
        );
        assert!(
            get(first_id).unwrap().is_some(),
            "裁剪失败时旧条目当然还在（这是超预算，不是丢数据）"
        );

        {
            let conn = open().unwrap();
            conn.execute_batch("DROP TRIGGER refuse_trim;").unwrap();
        }
        cfg.set("clipboard", "max_items", "500").unwrap();
    }

    /// 统计那三句里「近一年复制」的口径：`clipboard_daily` 台账只保留一年，不许写成
    /// 「累计」。台账一直涨不会有人清理，但一年前的计数确实被 `trim` 删掉 —— 屏上若
    /// 念「累计」，用满一年后那个数就会停涨甚至变小。
    #[test]
    fn the_total_copies_line_names_the_one_year_ledger_not_a_lifetime_total() {
        assert_eq!(TOTAL_COPIES_LABEL, "近一年复制");
        assert!(!TOTAL_COPIES_LABEL.contains("累计"));

        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_ledger_year");
        init_db().unwrap();
        let old = now_ms() - 400 * 86_400_000;
        ingest("四百天前的一次复制", "explorer.exe", old).unwrap();
        assert_eq!(
            stats(7).unwrap().total_copies,
            0,
            "台账只保留一年：那句若写「累计」，这里就是它说的谎"
        );
    }

    /// 未来日期的台账行（墙钟曾在错误的年份上待过一阵）不许算进任何「最近 N 天」。
    ///
    /// `day >= since` 对未来行永远成立；没有上界时它们会永久撑大窗口，直到那个日期
    /// 真的到来——「最近 7 天」变成「最近 7 天 + 明天的错误记录」，来源榜也一样。
    #[test]
    fn future_dated_ledger_rows_do_not_inflate_the_recent_windows() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_future_ledger");
        init_db().unwrap();
        let now = now_ms();
        ingest("今天的一次复制", "explorer.exe", now).unwrap();
        ingest("未来的一次复制", "paint.exe", now + 400 * 86_400_000).unwrap();

        let s = stats(7).unwrap();
        assert_eq!(s.window_count, 1, "明天以后的计数不属于最近 7 天");
        assert_eq!(s.total_copies, 1, "也不属于近一年");
        assert_eq!(
            s.per_app,
            vec![("explorer.exe".to_string(), 1)],
            "来源（最近 7 天）同样不许把未来那一行算进 paint.exe"
        );
    }

    #[test]
    fn migration_adds_v12_columns_to_old_table() {
        let _lock = crate::paths::test_app_dir_lock();
        let _dir = crate::paths::test_app_dir("clip_migrate");
        {
            let conn = open().unwrap();
            conn.execute_batch(
                "CREATE TABLE clipboard_items (
                    id         INTEGER PRIMARY KEY AUTOINCREMENT,
                    content    TEXT    NOT NULL,
                    hash       TEXT    NOT NULL,
                    source_app TEXT    NOT NULL DEFAULT '',
                    copied_at  INTEGER NOT NULL,
                    pinned     INTEGER NOT NULL DEFAULT 0,
                    byte_len   INTEGER NOT NULL
                );
                CREATE UNIQUE INDEX idx_clip_hash ON clipboard_items(hash);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO clipboard_items(content, hash, source_app, copied_at, pinned, byte_len)
                 VALUES ('旧文本', 'h1', '', 1, 0, 9)",
                [],
            )
            .unwrap();
        }
        init_db().unwrap();
        let conn = open().unwrap();
        let old_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_clip_hash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let kind_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_clip_hash_kind'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old_index, 0, "旧的全局 hash 唯一索引必须撤掉");
        assert_eq!(kind_index, 1, "新索引必须按类型 + hash 唯一");
        conn.execute(
            "INSERT INTO clipboard_items(content, hash, kind, copied_at, byte_len)
             VALUES ('同哈希文件', 'h1', 'file', 2, 1)",
            [],
        )
        .unwrap();
        assert_eq!(get(2).unwrap().unwrap().kind, ClipKind::File);
        let item = get(1).unwrap().unwrap();
        assert_eq!(item.kind, ClipKind::Text);
        assert!(item.image_path.is_none());
        assert!(item.file_paths.is_empty());
        assert_eq!((item.width, item.height), (0, 0));
        // 再跑一遍：补列幂等，不该报 duplicate column。
        init_db().unwrap();
    }
}
