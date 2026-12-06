//! 宿主投给插件的进程级事件件口（方案 3.6 的第三条事件：`app_change`）。
//!
//! 形状与 `plugin_refresh` 那个"谁脏了"的件口一致：**写的人只投一个名字，读的人在
//! GUI 那一拍取走**。为什么不能直接回调：前台应用是采样线程看见的，而回调函数住在插件
//! 自己的 Lua 里 —— `mlua::Function` 与 `Lua` 都不是 `Send`，跨线程只能投请求，不能投 VM
//! （与按键攒批同一条约束）。
//!
//! **只留最新那一个，不做队列**：件口存的是"此刻前台是谁"这个事实，不是"发生过几次切换"
//! 的历史。把十次切换排成队列表面上是"一次不漏"，实际交给用户的是十个他早已切走的应用名，
//! 而插件回调拿到的载荷本来就该是"现在前台是哪个"。丢掉的中间态不是丢数据。
//!
//! 隐私那一条按 `[app_stats] exclude` 的既有语义走：被排除的进程**连名字都不投**
//! （调用方在投之前就判过），所以"完全不记录"这句话对插件这一侧同样成立。

use std::sync::Mutex;

/// 剪贴板事件队列的上限。
///
/// 与 `app_change` 不同，剪贴板订阅的是"每一次复制"：只留最新一条会把事件吞掉。
/// 但队列也不能无界 —— 没人取的那一边会把整段历史囤在内存里。32 条足够覆盖一拍
/// （100ms）内的正常复制量；真的刷过去了，丢最旧的并在调用方留一句。
const CLIP_QUEUE_MAX: usize = 32;

static CLIP_QUEUE: Mutex<std::collections::VecDeque<String>> =
    Mutex::new(std::collections::VecDeque::new());

/// 投一段刚入库的文本。队列满了丢最旧的并交回 `false`（调用方决定要不要出声）。
pub fn post_clipboard_text(text: &str) -> bool {
    let mut q = CLIP_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let mut kept = true;
    if q.len() >= CLIP_QUEUE_MAX {
        q.pop_front();
        kept = false;
    }
    q.push_back(text.to_string());
    kept
}

/// GUI 那一拍取走全部待投文本（取完即空）。
pub fn take_clipboard_texts() -> Vec<String> {
    let mut q = CLIP_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.drain(..).collect()
}

/// 清空队列：给用例用。
pub fn reset_clipboard_events() {
    CLIP_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// 件口的两个格子：`current` 是"上一次投出去的是谁"（用来去重），
/// `pending` 是"GUI 还没取走的那一个"。合成一个 `Mutex` 是为了让"变了才投"这一步
/// 读与写之间没有缝 —— 分两把锁的话，两次同名投递可能都被判成"变了"。
#[derive(Default)]
struct Slot {
    current: Option<String>,
    pending: Option<String>,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot {
    current: None,
    pending: None,
});

/// 采样线程投一次"前台换成 `name` 了"。同名不重复投，交回**这次到底投没投**。
///
/// 交回布尔值不是为了好看：调用方（`app_stats` 那条循环）由此能在日志里说清"这一轮投了
/// 还是没投"，而"没投出去"与"投了但没人取"是两种不同的事。
pub fn post_app_change(name: &str) -> bool {
    let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
    if slot.current.as_deref() == Some(name) {
        return false;
    }
    slot.current = Some(name.to_string());
    slot.pending = Some(name.to_string());
    true
}

/// GUI 那一拍取走（取完即空）。没有新事件时回 `None`。
///
/// 取走**不清** `current`：那是"上一次投出去的是谁"，去重要靠它。前台一直停在同一个应用时
/// 不该每一拍都给插件一次回调。
pub fn take_app_change() -> Option<String> {
    SLOT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending
        .take()
}

/// 清空件口：给用例与"关掉应用统计"那一路用（关掉之后不许还有旧名字等着被投给插件）。
pub fn reset_app_change() {
    let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Slot::default();
}

#[cfg(test)]
mod tests;
