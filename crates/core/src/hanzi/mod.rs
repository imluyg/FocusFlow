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
//!
//! # 采集方式与边界
//!   * 采集线程（仅 Windows，见 `capture`）用 UI Automation 读取**焦点编辑控件当前段落**
//!     的文本，逐拍与上一拍做差分（[`diff`]），再用按键信号（`input`）与规则
//!     （[`gate`]）判断这次新增是不是键盘打出来的汉字。
//!   * 覆盖：暴露 UIA TextPattern 的编辑控件（WinUI/UWP 记事本、WPF、Win32 EDIT/RichEdit、
//!     Office、Chromium/Electron 类应用等在聚焦时可读到）。不暴露文本的应用（部分游戏、
//!     自绘控件、终端、远程桌面、提权窗口等）读不到 → 不计，不会猜。
//!   * 不读取密码框（UIA IsPassword）；UIA 调用失败/焦点不适用时只是这一拍不计。
//!   * 采集不到时状态是 [`CaptureStatus::Unavailable`]，页面会明说；不是用 0 冒充。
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
