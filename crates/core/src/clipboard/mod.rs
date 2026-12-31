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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use crate::paths;

mod image_codec;

#[cfg(test)]
use image_codec::channel8;
pub use image_codec::{
    check_image_dims, decode_png_rgba_loose, dib_to_rgba, image_hash, images_dir, make_thumb,
    sha256_hex, thumbs_dir,
};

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
/// 超限的路径不能被静默过滤掉：整条复制跳过，并在界面上说明原因。
pub const MAX_FILE_PATH_CHARS: usize = 1024;

/// 默认排除的进程（密码管理器）。格式标记（`CanIncludeInClipboardHistory=0` 那三项）
/// 是更可靠的一层，但并非所有管理器都设；这份名单是兜底的隐私保险丝。
pub const DEFAULT_EXCLUDE: &str = "1Password.exe,Bitwarden.exe,KeePass.exe,KeePassXC.exe,LastPass.exe,Dashlane.exe,Keeper.exe,Enpass.exe,RoboForm.exe,NordPass.exe";

// 暂停/故障/未收录原因/自写抑制这些进程内状态在 `guard.rs`。
mod guard;
pub use guard::{
    auto_paste_enabled, capture_notice, is_paused, is_self_sequence, is_self_text,
    note_capture_issue, note_self_sequence, note_self_text, pause_for, pause_until_ms,
    report_watcher_fault, resume_now, should_log, watcher_fault, window_belongs_to_us,
};
// 只有本模块和 win/测试用：win 按 super::xxx 取，走的就是这条私有 use。
use guard::{
    capture_is_cleared, capture_start_mark, clear_gate, clear_watcher_fault,
    current_clipboard_sequence, next_capture_order, record_clear_capture_start,
    record_clear_sequence, update_capture_notice,
};

/// 后台重试的节拍：3 次、每次 500 ms（合计 ≤1.5 s）。监听线程**不**睡这一段，
/// 失败就入队（见 `win::queue_retry`）；节拍放这里是为了让用例能数清楚总预算。
pub(crate) const CAPTURE_RETRY_DELAYS_MS: [u64; 3] = [500, 500, 500];

/// 一次剪贴板采集尝试的结局（监听线程与后台重试共用同一支 `capture_attempt`）。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureAttempt {
    /// 拿到了剪贴板（不管里面有没有要收的内容）：这一笔到此为止。
    Opened,
    /// 被别的程序占着：值得后台再试。
    Busy,
    /// 采集关掉/暂停/这一笔不该收：安静停下，不提示。
    Aborted,
}

/// 后台重试走完之后的结局。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryOutcome {
    /// 某次尝试拿到了剪贴板。
    Opened,
    /// 整个预算都还被占用：这一笔真的丢了，调用方发一次提示。
    GaveUp,
    /// 中途采集被关掉/暂停：安静停下。
    Aborted,
}

/// 按固定节拍重试，直到拿到剪贴板、被暂停、或用完预算。
///
/// `attempt` 与 `wait` 是参数而不是内联线程：真实调用方传 `capture_attempt` 与
/// `thread::sleep`，用例传脚本化的结局序列与记账的 `wait` —— 判定（试几次、还要不要
/// 提示）因此不需要真的去抢全局剪贴板，也不会把用户正在粘的东西搅乱。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_retry_plan(
    attempt: &mut impl FnMut() -> CaptureAttempt,
    wait: &mut impl FnMut(u64),
) -> (RetryOutcome, usize) {
    for (i, delay) in CAPTURE_RETRY_DELAYS_MS.iter().enumerate() {
        wait(*delay);
        match attempt() {
            CaptureAttempt::Opened => return (RetryOutcome::Opened, i + 1),
            CaptureAttempt::Aborted => return (RetryOutcome::Aborted, i + 1),
            CaptureAttempt::Busy => {}
        }
    }
    (RetryOutcome::GaveUp, CAPTURE_RETRY_DELAYS_MS.len())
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

// 建表与旧库补列在 `schema.rs`。
mod schema;
pub use schema::init_db;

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
///
/// 来源已知就按来源进程判。来源**未知**（剪贴板 owner 为 NULL，或 owner 的进程名
/// 这一轮解析不出来）时，旧写法直接放行，默认排除清单就形同虚设——密码管理器复制
/// 口令时通常就在前台。此时拿复制当下的前台进程做第二道排除判定：只用于排除，
/// 不回填 `source_app`（来源仍然诚实记空、不把字归到别人头上）。前台**已知且命中
/// 名单**才拦；连前台都问不出来时（锁屏、无前台窗口等）照旧放行，不因读不到就丢掉
/// 用户正常的复制（`clip.exe` 这类无主写法的端到端用例也走在这条上）。
pub fn capture_source_allowed(source: &str, foreground: Option<&str>, exclude: &[String]) -> bool {
    if exclude.is_empty() {
        return true;
    }
    let source = source.trim();
    if source.is_empty() {
        return foreground
            .map(|name| crate::app_stats::is_recordable(name.trim(), exclude))
            .unwrap_or(true);
    }
    crate::app_stats::is_recordable(source, exclude)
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

/// 「最近 N 天（含今天）」窗口的起始日（`YYYY-MM-DD`）。
///
/// 不能写成 `now_ms - (N-1)*86_400_000` 再取本地日期：跨夏令时时同一段绝对毫秒对应的
/// 本地日期会差一天（7 天窗口变成 6 或 8 个日期），而 `db::queries` 那一族的口径是
/// `today - (n - 1)` 的**日历日**。这里按日期往回数，与时区规则无关。
pub(crate) fn window_since_day(today: chrono::NaiveDate, days: i64) -> String {
    let back = days.max(1) as u64 - 1;
    today
        .checked_sub_days(chrono::Days::new(back))
        .unwrap_or(today)
        .format("%Y-%m-%d")
        .to_string()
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
    /// 同一剪贴板序号已经成功入库过（重复发布或后台占用重试的第二份）。
    Duplicate,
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
            // 固定状态是用户显式动作，不能被一次重新复制抹掉；内容同 hash 相同，
            // 但落盘路径可能已经换了数据根、或旧行当时没生成出缩略图。新一次落盘
            // 有非空路径就补/修回行里，否则旧路径会失效、新缩略图会变成无引用的孤儿。
            // 新路径为空（本次生成失败）时保留旧值，不能用空串把原本可用的路径抹掉。
            tx.execute(
                "UPDATE clipboard_items SET copied_at=?1, source_app=?2, \
                 image_path = CASE WHEN ?4 <> '' THEN ?4 ELSE image_path END, \
                 thumb_path = CASE WHEN ?5 <> '' THEN ?5 ELSE thumb_path END \
                 WHERE id=?3",
                rusqlite::params![
                    new.copied_at_ms,
                    new.source_app,
                    id,
                    new.image_path,
                    new.thumb_path
                ],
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
    // `store_image` 会在同 hash 的旧文件已存在时直接复用路径；从落盘到轮到 UI
    // 线程入库之间，用户可能正好清空历史或删掉那条旧记录，清理方查不到新引用就把
    // 文件删了。入库前确认文件还在，不在就用当初编码好的字节补写，绝不让新行指向
    // 一个已经不存在的路径。
    ensure_stored_image_files(stored)?;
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
    /// 至少有一条非空路径超过 [`MAX_FILE_PATH_CHARS`]：不能静默丢弃后照常收录其余文件。
    TooLong,
}

pub fn files_verdict(paths: &[String], max_files: usize) -> FilesVerdict {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        if p.chars().count() > MAX_FILE_PATH_CHARS {
            return FilesVerdict::TooLong;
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
    let paths = match files_verdict(paths, MAX_FILES_PER_ITEM) {
        FilesVerdict::Ok(paths) => paths,
        FilesVerdict::TooLong => return Ok(IngestOutcome::Skipped(SkipReason::TooLarge)),
        FilesVerdict::Empty | FilesVerdict::TooMany => {
            return Ok(IngestOutcome::Skipped(SkipReason::Empty));
        }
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
    // 与采集入库共用一把闸：取名单 → 取界 → 删行 → 落界之间不允许有清空前的采集件
    // 写进来，否则它不在 `ids` 里，清空结束后仍留在历史上。
    let _gate = clear_gate().lock().unwrap_or_else(|e| e.into_inner());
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
    let (clear_sequence, capture_boundary) =
        clear_marks(current_clipboard_sequence, capture_start_mark);
    let deleted = delete_rows_cleaning_files(&conn, &ids)?;
    record_clear_capture_start(capture_boundary);
    record_clear_sequence(clear_sequence);
    Ok(deleted)
}

/// 清空前的两枚标记：**先取剪贴板序号，再领采集起点界**。
///
/// 反过来（先界后序号）时，两步之间发生的新复制会把它的序号记成清空屏障：
/// 这一笔的采集起点虽晚于界，仍会被 `sequence <= cleared_sequence` 当成旧序号丢掉。
/// 序号先取之后，之后发生的任何新复制序号都更大，序号那一关放行；起点早于界的
/// 采集件仍按「清空前的旧件」处理。
fn clear_marks(sequence: impl FnOnce() -> u32, mark: impl FnOnce() -> u64) -> (u32, u64) {
    let clear_sequence = sequence();
    let capture_boundary = mark();
    (clear_sequence, capture_boundary)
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
    // clipboard_daily 没有非负约束：手改/坏导入留下的负数行不能抵小统计，也不能进来源榜。
    let positive_count = "CASE WHEN count > 0 THEN count ELSE 0 END";
    let today_date = chrono::Local::now().date_naive();
    let today = today_date.format("%Y-%m-%d").to_string();
    // "最近 N 天"是**日历日**，含今天：今天 + 往前 N-1 天。用 `- N` 会多算一天
    // （7 天窗口变成 8 个日期），与 `db::queries` 那一族 `today - (n - 1)` 的口径对齐；
    // 也不能拿固定 24h 的毫秒往回减 —— 跨夏令时会差一天（见 `window_since_day`）。
    let since = window_since_day(today_date, window_days);
    let ledger_since = window_since_day(today_date, LEDGER_DAYS);
    let today_count: i64 = conn
        .query_row(
            &format!("SELECT COALESCE(SUM({positive_count}), 0) FROM clipboard_daily WHERE day=?1"),
            [&today],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    // 上界是今天：墙钟在错误的年份上待过一阵（手工改表、RTC 没电）会留下未来日期的
    // 台账行；只写 `day>=since` 的话它们会永远算进「最近 N 天」，而且到了那天还会再算一遍。
    let window_count: i64 = conn
        .query_row(
            &format!(
                "SELECT COALESCE(SUM({positive_count}), 0) FROM clipboard_daily \
                 WHERE day>=?1 AND day<=?2"
            ),
            [&since, &today],
            |r| r.get(0),
        )
        .map_err(|e| format!("读剪贴板统计失败：{e}"))?;
    // 「近一年复制」按台账窗口算，不只依赖 trim 已经跑过：抄录停用一年以上时旧行
    // 仍在表里，但标签说的是近一年。
    let total_copies: i64 = conn
        .query_row(
            &format!(
                "SELECT COALESCE(SUM({positive_count}), 0) FROM clipboard_daily \
                 WHERE day>=?1 AND day<=?2"
            ),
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
        let sql = format!(
            "SELECT source_app, SUM({positive_count}) AS cnt FROM clipboard_daily \
             WHERE day>=?1 AND day<=?2 GROUP BY source_app HAVING cnt > 0 \
             ORDER BY cnt DESC LIMIT 5"
        );
        let mut stmt = conn
            .prepare(&sql)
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

// 文本加工（`Transform`、URL 去追踪、空白合并）在 `transform.rs`。
mod transform;
pub use transform::Transform;

/// 一张已经落盘的剪贴板图片。
#[derive(Debug, Clone)]
pub struct StoredImage {
    pub hash: String,
    pub png_path: PathBuf,
    pub thumb_path: Option<PathBuf>,
    pub png_bytes: usize,
    /// 原图的 PNG 字节：路径在排队期间被清理掉时据此补写。
    pub png_data: Vec<u8>,
    /// 缩略图的 PNG 字节（生成并写盘成功才有）：同样用于补齐被删掉的缩略图。
    pub thumb_data: Option<Vec<u8>>,
    pub width: u32,
    pub height: u32,
}

/// 入库前确认 `StoredImage` 的两个文件仍在；丢了就补写。
fn ensure_stored_image_files(stored: &StoredImage) -> Result<(), String> {
    if !stored.png_path.exists() {
        if stored.png_data.is_empty() {
            return Err("图片文件不见了，也没有可补写的原始字节".to_string());
        }
        if let Some(dir) = stored.png_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建图片目录失败：{e}"))?;
        }
        write_atomic(&stored.png_path, &stored.png_data)
            .map_err(|e| format!("补写剪贴板图片失败：{e}"))?;
    }
    if let (Some(path), Some(bytes)) = (stored.thumb_path.as_ref(), stored.thumb_data.as_ref()) {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = write_atomic(path, bytes) {
                tracing::warn!("补写剪贴板缩略图失败（这张图仍会入库）：{e}");
            }
        }
    }
    Ok(())
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    // 临时名带进程内递增号：监听线程与 UI 线程可能同时补写同一张图，
    // 共用 `{pid}.tmp` 会让两边的 rename/remove 互相踩掉。
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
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
    let (thumb_path, thumb_data) = match make_thumb(rgba, w, h, THUMB_MAX_SIDE) {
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
                    Ok(()) => (Some(path), Some(bytes)),
                    Err(e) => {
                        tracing::warn!("剪贴板缩略图落盘失败（这张图仍会入库）：{e}");
                        (None, None)
                    }
                }
            }
            Err(e) => {
                tracing::warn!("剪贴板缩略图编码失败（这张图仍会入库）：{e}");
                (None, None)
            }
        },
        Err(e) => {
            tracing::warn!("剪贴板缩略图生成失败（这张图仍会入库）：{e}");
            (None, None)
        }
    };
    Ok(StoredImage {
        hash,
        png_path,
        thumb_path,
        png_bytes: png.len(),
        png_data: png,
        thumb_data,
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
            out.push(ansi_bytes_to_string(part));
        }
    }
    out
}

/// `CF_HDROP` 的 ANSI 路径按系统 ANSI 代码页（`CP_ACP`）解码。
///
/// 原先用 `from_utf8_lossy`：中文 Windows（CP936）下 GBK 路径会被解成一串 U+FFFD，
/// 入库存的是乱码，复制回剪贴板时又按乱码路径找不到原文件。非 Windows 平台或
/// 转换失败才退回有损 UTF-8（不让坏字节变成 panic）。
#[cfg(windows)]
fn ansi_bytes_to_string(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
    };
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let need = MultiByteToWideChar(CP_ACP, flags, bytes, None);
        if need > 0 {
            let mut buf = vec![0u16; need as usize];
            let got = MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut buf));
            if got > 0 {
                buf.truncate(got as usize);
                return String::from_utf16_lossy(&buf);
            }
        }
    }
    String::from_utf8_lossy(bytes).to_string()
}

#[cfg(not(windows))]
fn ansi_bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// 一个路径「在不在」的三态。
///
/// `Path::exists()` 只答得了两件（在 / 没有）：`metadata` 的任何一次失败都被它折成
/// 「没有」，于是网络盘掉线、杀软首扫、ACL 拒绝这些「这一刻问不出来」，在回执里就
/// 变成了「文件已失效」。判据与 `data_location::is_confirmed_absent` 同一把尺子：
/// 只有 `NotFound` 才算确认没有。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathState {
    /// stat 说在
    Alive,
    /// stat 说确认没有（只有 `NotFound` 算）
    Absent,
    /// stat 本身失败了：既不是「在」也不是「没有」
    Unreadable,
}

/// 判据部分（不经系统调用就能钉）：`Ok` = 在、`NotFound` = 确认没有、其余 = 问不出来。
pub(crate) fn classify_path(stat: std::io::Result<std::fs::Metadata>) -> PathState {
    match stat {
        Ok(_) => PathState::Alive,
        Err(e) if crate::data_location::is_confirmed_absent(&e) => PathState::Absent,
        Err(_) => PathState::Unreadable,
    }
}

/// 一条文件记录里那串路径按三态分好的组。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathSplit {
    /// 问到了、可以拿去写 CF_HDROP 的
    pub alive: Vec<String>,
    /// 确认已经不存在的
    pub absent: Vec<String>,
    /// 这一刻问不出来的（不是「没有」）
    pub unreadable: Vec<String>,
}

impl PathSplit {
    /// 「这条粘不全」的那个数：已确认不存在 + 问不出来。
    ///
    /// 行内提示把它合成一个数（见 `desktop-native` 的 `missing_files`），但回执不能
    /// 把两件事说成一件 —— 那是 `file_paste_message` 的活。
    pub fn gone_len(&self) -> usize {
        self.absent.len() + self.unreadable.len()
    }
}

/// 文件条目里的路径分三组，只问磁盘、不碰库。
pub fn split_paths(paths: &[String]) -> PathSplit {
    let mut out = PathSplit::default();
    for p in paths {
        match classify_path(std::fs::metadata(p)) {
            PathState::Alive => out.alive.push(p.clone()),
            PathState::Absent => out.absent.push(p.clone()),
            PathState::Unreadable => out.unreadable.push(p.clone()),
        }
    }
    out
}

/// 一条文件记录复制回剪贴板时那句话。
///
/// 三件事必须分开说：复制成功的、确认没了的、这一刻问不出来的。后两者都念成
/// 「已失效」就是「读不出来被念成没有」—— 用户看到「文件没了」，而它可能只是盘没挂上。
pub(crate) fn file_paste_message(copied: usize, absent: usize, unreadable: usize) -> String {
    if copied == 0 {
        let mut parts: Vec<String> = Vec::new();
        if absent > 0 {
            parts.push(format!("{absent} 个文件已不存在"));
        }
        if unreadable > 0 {
            parts.push(format!(
                "{unreadable} 个路径问不出来（盘没挂上、被占用或没有权限）"
            ));
        }
        // 两种都是 0 只可能来自空清单（调用方在碰剪贴板之前就拒绝了），兜一句不撒谎的话
        if parts.is_empty() {
            return "没有可复制的路径".to_string();
        }
        return format!("{}，已把路径作为文本复制", parts.join("、"));
    }
    let mut parts: Vec<String> = Vec::new();
    if absent > 0 {
        parts.push(format!("{absent} 个已不存在"));
    }
    if unreadable > 0 {
        parts.push(format!("{unreadable} 个路径问不出来"));
    }
    if parts.is_empty() {
        format!("已复制 {copied} 个文件")
    } else {
        format!("已复制 {copied} 个文件（{}，未复制）", parts.join("、"))
    }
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
            let split = split_paths(file_paths);
            if split.alive.is_empty() {
                // 一个都问不到：写回路径文本仍比"什么也没发生"有用，但必须说清是文本，
                // 而且不能把「问不出来」念成「没了」（见 `file_paste_message`）。
                let text = file_paths.join("\r\n");
                win::write_text(&text)?;
                return Ok(file_paste_message(
                    0,
                    split.absent.len(),
                    split.unreadable.len(),
                ));
            }
            let n = win::write_files(&split.alive)?;
            Ok(file_paste_message(
                n,
                split.absent.len(),
                split.unreadable.len(),
            ))
        }
    }
}

// 图片/文件的磁盘清理（删行带文件、陈旧路径改写、孤儿清扫）在 `sweep.rs`。
mod sweep;
use sweep::{collect_item_paths, delete_rows_cleaning_files, unlink_unreferenced};

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{start, write_text, Captured, Watcher};

#[cfg(all(windows, any(test, feature = "test-utils")))]
pub use win::read_text_for_test;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
