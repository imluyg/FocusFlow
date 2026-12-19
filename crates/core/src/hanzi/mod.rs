//! 汉字上屏统计：只数「用键盘打出来并上屏的汉字」，语音与粘贴不算。
//!
//! # 口径（与 README 一致）
//!   * **上屏汉字数**：输入法提交到编辑控件里的 Han 字符（Unicode Script=Han）逐个计数；
//!     标点、空格、数字、拉丁字母、假名不算。先打出来上屏后又被删掉的仍算（删改重打
//!     会再次计入）；生僻字/扩展区汉字按一个 Unicode 码点算 1。
//!   * **只算键盘输入**：一次上屏必须能对应到刚发生的普通键入键（字母/数字/空格/回车/
//!     标点等，不要求是哪种输入方案——全拼、双拼、五笔在这一点上相同）。
//!   * **语音、粘贴不算**：语音输入不产生这些按键；Ctrl+V / Ctrl+Shift+V / Shift+Insert
//!     有粘贴守卫；同一拍剪贴板序号变过也不计。鼠标右键粘贴/拖放等没有普通键入键，不会
//!     计入；但若在刚打完字的 1.5 秒内立刻用鼠标菜单粘贴，存在误计一瞬的边界风险。
//!   * **只存计数**：库里只有 `(本地日期, 小时, 应用进程名) → 字数`；不存原文、不存
//!     按键序列、不存窗口标题。库在 `data/focusflow_hanzi.db`（见 [`store`]）。
//!   * **排除名单是隐私闸**：`[app_stats] exclude` 命中的进程在读段落之前就跳过，
//!     不读文本、不计数、不落应用名；改名单后下一拍生效。
//!
//! # 采集方式与边界
//!   * 采集线程（仅 Windows，见 `capture`）用 UI Automation 读取**焦点编辑控件当前段落**
//!     的文本，逐拍与上一拍做差分（[`diff`]），再用按键信号（`input`）与规则
//!     （[`gate`]）判断这次新增是不是键盘打出来的汉字。
//!   * 覆盖：暴露 UIA TextPattern 的编辑控件（WinUI/UWP 记事本、WPF、Win32 EDIT/RichEdit、
//!     Office、Chromium/Electron 类应用等在聚焦时可读到）。不暴露文本的应用（部分游戏、
//!     自绘控件、终端、远程桌面、提权窗口等）读不到 → 不计，不会猜。
//!     可选输入法统计增补（默认关闭，见 `ime` 模块）：配置 `[hanzi] ime_stats = metasequoia` 后，
//!     UIA 读不到的控件可由水杉输入法本地「输入统计」的每日汉字聚合增量补计；只在连续两拍
//!     停在同一个不支持 UIA 的应用时采用，其余路径的增补增量一律丢弃。
//!   * 不读取密码框（UIA IsPassword）；UIA 调用失败/焦点不适用时只是这一拍不计。
//!   * [`CaptureStatus`] 只说线程在不在跑；「到底有没有读到字」由 [`CaptureHealth`] 交出来：
//!     最近一次成功读取/计数、当前跳过原因（[`CaptureSkip`]）、心跳。页面据此在
//!     从未读成功时显示「—」和原因，不拿 0 冒充；线程意外退出时状态置 `Unavailable`。
//!
//! # 生命周期
//!   * 采集线程由组合根（`desktop-native/src/collect.rs`）在键鼠采集起来之后启动，
//!     与键鼠链路共用同一份 `PauseFlag`：暂停/停用键鼠采集时一起停计，恢复时一起继续；
//!     退出时在关闭主库之前调 [`shutdown`] 停线程、关连接（每次上屏已即时提交，
//!     不依赖退出刷盘）。
//!   * 每次上屏一条 UPSERT 立即提交，所以备份/导入/临时快照都能看到最新计数。

pub mod diff;
pub mod gate;
pub mod han;
pub(crate) mod ime;
pub(crate) mod input;
pub mod store;

#[cfg(windows)]
mod capture;

use std::sync::{Mutex, OnceLock};

use crate::listener::PauseFlag;

pub use han::{count_han, is_han};
pub use store::db_path;

/// 汉字采集线程此刻的状态（页面据此显示真实状态，不用 0 冒充）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureStatus {
    /// 尚未启动（采集关闭，或程序还没走到启动采集那一步）。
    NotStarted,
    /// 正在运行且未暂停。
    Active,
    /// 线程在，但键鼠采集被暂停/停用（这段时间不计）。
    Paused,
    /// 采集起不来/初始化失败（原因给页面看）。
    Unavailable(String),
}

fn status_slot() -> &'static Mutex<CaptureStatus> {
    static SLOT: OnceLock<Mutex<CaptureStatus>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(CaptureStatus::NotStarted))
}

/// 当前采集状态。
pub fn capture_status() -> CaptureStatus {
    status_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 采集线程写状态（后写覆盖）。
pub(crate) fn set_capture_status(status: CaptureStatus) {
    *status_slot().lock().unwrap_or_else(|e| e.into_inner()) = status;
}

/// 叫醒汉字采集线程：键入/粘贴手势、剪贴板变化、暂停恢复与退出时调用。
/// 只是 signal 一个事件，不携带任何内容；采集是否计数仍由原有原子信号与口径决定。
///
/// 非 Windows 没有采集线程，是空操作。
#[cfg(windows)]
pub fn wake() {
    capture::wake();
}

/// 非 Windows：没有采集线程可叫醒。
#[cfg(not(windows))]
pub fn wake() {}

/// 最近一拍没读取/没计数的原因（给页面说清「为什么这里是 0」）。
///
/// 只描述采集侧自己知道的事实，不拿来判断用户是否在打字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSkip {
    /// 当前焦点应用命中 `[app_stats] exclude`：读取文本之前就跳过（隐私闸）。
    ExcludedApp,
    /// 当前焦点是密码框：不读取、不计数。
    PasswordField,
    /// 焦点控件不提供 UI Automation TextPattern：读不到，不猜、不计。
    UnsupportedControl,
    /// 焦点段落超过采集上限（32768 个 UTF-16 码元）：整拍跳过，不读半截。
    ParagraphTooLong,
    /// 最近一拍 UIA 调用出错（取焦点/读段落失败），这一拍没有读数。
    UiaError,
}

/// 汉字采集健康度快照（与 [`CaptureStatus`] 分开：线程活着不等于真的读到了字）。
///
/// 时刻都是 `input::now_ms()` 同一把进程内单调时钟的毫秒数；页面据此算「几秒前」。
/// `None` 表示这件事还没发生过——不拿 0 冒充。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureHealth {
    /// 最近一次成功读到焦点段落（拿到整段文本）的时刻。
    pub last_read_ok_ms: Option<u64>,
    /// 最近一次成功把一串汉字计数写进库的时刻。
    pub last_counted_ms: Option<u64>,
    /// 最近一次由输入法统计增补写进库的时刻（与 UIA 主路径的 `last_counted_ms` 分开）。
    pub last_ime_counted_ms: Option<u64>,
    /// 本轮采集是否启用了输入法统计增补（水杉）；仅影响提示文案，不代表当前控件可读。
    pub ime_supplement: bool,
    /// 最近一拍被跳过的原因；`None` = 最近一拍照常读到了段落或只是没有焦点。
    pub last_skip: Option<CaptureSkip>,
    /// 采集线程最近一次心跳（每拍刷新，暂停时也刷新）。
    pub last_heartbeat_ms: Option<u64>,
}

fn health_slot() -> &'static Mutex<CaptureHealth> {
    static SLOT: OnceLock<Mutex<CaptureHealth>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(CaptureHealth::default()))
}

/// 当前采集健康度。页面用它决定是否已有可信读数、要不要给出跳过原因。
pub fn capture_health() -> CaptureHealth {
    *health_slot().lock().unwrap_or_else(|e| e.into_inner())
}

/// 采集线程启动/收尾时清空健康度，不把上一轮的时刻带进新一轮。
pub(crate) fn reset_capture_health() {
    *health_slot().lock().unwrap_or_else(|e| e.into_inner()) = CaptureHealth::default();
}

pub(crate) fn health_heartbeat(at_ms: u64) {
    health_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_heartbeat_ms = Some(at_ms);
}

/// 成功读到一整段焦点文本；顺手清掉上一拍留下的跳过原因。
pub(crate) fn health_read_ok(at_ms: u64) {
    let mut h = health_slot().lock().unwrap_or_else(|e| e.into_inner());
    h.last_read_ok_ms = Some(at_ms);
    h.last_skip = None;
}

/// 成功把这次上屏的汉字数写进库。
pub(crate) fn health_counted(at_ms: u64) {
    let mut h = health_slot().lock().unwrap_or_else(|e| e.into_inner());
    h.last_read_ok_ms = Some(at_ms);
    h.last_counted_ms = Some(at_ms);
    h.last_skip = None;
}

/// 记下本轮启用了水杉输入法统计增补（只改提示口径，不把 UIA 跳过改写成已读）。
pub(crate) fn health_ime_enabled(enabled: bool) {
    health_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ime_supplement = enabled;
}

/// 记下水杉统计增补成功写库；不清 `last_skip`、不伪造 UIA `last_read_ok_ms`。
pub(crate) fn health_ime_counted(at_ms: u64) {
    let mut h = health_slot().lock().unwrap_or_else(|e| e.into_inner());
    h.last_ime_counted_ms = Some(at_ms);
    h.last_counted_ms = Some(at_ms);
}

/// 记下这一拍被跳过的原因；`None` 表示当前没有需要特别说明的跳过（如无焦点）。
pub(crate) fn health_skip(reason: Option<CaptureSkip>) {
    health_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_skip = reason;
}

/// 启动汉字采集线程（Windows；其它平台不可用）。幂等：已在跑时直接 Ok。
///
/// `paused` 必须与键鼠主链路、设备侧信道是**同一份** `PauseFlag`。
#[cfg(windows)]
pub fn start(paused: PauseFlag) -> Result<(), String> {
    capture::start(paused)
}

/// 非 Windows：汉字上屏采集不可用（状态置为 Unavailable，不静默假装能计）。
#[cfg(not(windows))]
pub fn start(_paused: PauseFlag) -> Result<(), String> {
    let why = "汉字上屏采集仅支持 Windows".to_string();
    set_capture_status(CaptureStatus::Unavailable(why.clone()));
    Err(why)
}

/// 停掉汉字采集线程并等它收尾（关连接）。可重复调用；退出收尾在关主库/退出备份之前调。
#[cfg(windows)]
pub fn shutdown() {
    capture::shutdown();
}

/// 非 Windows 无需收尾。
#[cfg(not(windows))]
pub fn shutdown() {}

#[cfg(test)]
mod tests;
