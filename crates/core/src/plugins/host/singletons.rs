//! 番茄钟与调度线程的「登记在谁名下」那一半（本体已搬到 core：`pomodoro::runtime` /
//! `scheduler::runtime` —— 内置页面要直接用，页面不该反过来依赖插件宿主）。
//!
//! 两样资源的释放口径不同：番茄钟是「当前会话」的单持有者资源，谁用谁拆；
//! 调度线程按持有者计数，最后一个用户走了才真的停（口径搬到了 `scheduler::runtime` 里）。

use std::sync::{Arc, LazyLock, Mutex};

use crate::pomodoro::{self, PomodoroTimer};
use crate::scheduler;

// ---- 番茄钟 / 调度器的进程级单例 ----
//
// 番茄钟本体与建库闩已经搬到 `crate::pomodoro::runtime`（内置页面要直接计时，页面不该
// 反过来依赖插件宿主）。这里只剩两样：番茄钟的「登记在谁名下」与调度线程那份按持有者
// 计数的名册。

/// 调度线程的单例已经搬到 `crate::scheduler::runtime`（内置「定时任务」页要直接用它，
/// 页面不该反过来依赖插件宿主）。这里只留转调：插件 API 的语义一个字节没改。
pub(crate) use crate::scheduler::runtime::Snapshot as SchedulerSnapshot;

pub(crate) fn begin_scheduler_load() -> SchedulerSnapshot {
    scheduler::runtime::begin_load()
}

pub(crate) fn rollback_scheduler_load(snapshot: SchedulerSnapshot) {
    scheduler::runtime::rollback_load(snapshot);
}

pub(crate) fn commit_scheduler_load(snapshot: SchedulerSnapshot) {
    scheduler::runtime::commit_load(snapshot);
}

pub(super) fn pomodoro_timer() -> Arc<PomodoroTimer> {
    pomodoro::runtime::timer()
}

/// 只保证库建好，不启动计时线程：读历史/汇总的接口用。
///
/// **只在成功时才落闩**。原来是 `get_or_init(|| { let _ = init_db(); })`：
/// `open_local()` 已经把文件建出来了，所以只要有一次 `CREATE TABLE` 失败
/// （24 小时在线备份线程正持着库、杀软占着 `-wal`、第二个实例正在退出），
/// 闩就落下了、schema 永不重试 —— 之后整个进程里每次 `save_session` 都是
/// "no such table"，而他不重启的话表现是"这好几周的番茄钟一条都没存下"。
pub(super) fn ensure_pomodoro_db() {
    pomodoro::runtime::ensure_db();
}

/// 测试专用：清掉番茄钟的单例与建库闩。
///
/// 用例各用一套临时数据目录，而这两样都是进程级的；不清的话，"上一个用例把单例
/// 建在了它自己的目录里"会让当前用例看到"调用 API 之后库没建出来"——红的是当前
/// 这条的断言，坏的是跨用例共享状态。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn reset_pomodoro_for_test() {
    pomodoro::runtime::reset_for_test();
}

/// 番茄钟的持有者（插件文件名，与 `claim_scheduler` 同一个口径）。
///
/// 为什么只记"是谁在用"而不计数：一个 `PomodoroTimer` 就是一个「当前番茄会话」的状态，
/// 两个插件同时计时本就无意义（见 `shutdown_pomodoro` 的注释）。但**记名字**是必需的：
/// 出错回收时如果不分主人就拆，调度插件自己超限会把用户正在跑的番茄钟一起打断——
/// 那比"线程留在原地跑"更糟。
static POMODORO_OWNER: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

pub(crate) fn claim_pomodoro(owner: &str) {
    *POMODORO_OWNER.lock().unwrap_or_else(|e| e.into_inner()) = Some(owner.to_string());
}

#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn set_pomodoro_for_test(timer: Arc<PomodoroTimer>) {
    pomodoro::runtime::set_for_test(timer);
}

/// 出错兜底：只有当这个插件确实是番茄钟的主人时才回收计时线程，交回有没有动手。
pub fn shutdown_pomodoro_if_owned_by(owner: &str) -> bool {
    {
        let mut slot = POMODORO_OWNER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_deref() != Some(owner) {
            return false;
        }
        *slot = None;
    }
    shutdown_pomodoro();
    true
}

/// 测试/诊断用：番茄钟此刻登记在谁名下。
///
/// 与调度线程那条同理由：全局槽会被并行用例踩，判据只问"我这个名字还在不在登记上"。
#[cfg(any(test, feature = "test-utils"))]
pub fn pomodoro_owner_for_test() -> Option<String> {
    POMODORO_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 回收番茄钟：落盘进行中的阶段并结束计时线程（重新启用插件会再起）。
///
/// 由番茄钟插件在自己的 `cleanup()` 里调用 —— 谁用资源谁负责释放，
/// 核心层不必知道哪个插件在用。
///
/// 刻意**不**按持有者计数（与调度线程不同）：一个 PomodoroTimer 就是一个
/// 「当前番茄会话」的状态，两个插件同时计时本就无意义，所以它是单持有者资源，
/// 拆掉就是拆掉。多个插件共用、且拆错会无声改变行为的是调度线程，见下面 `SchedulerSlot`。
pub fn shutdown_pomodoro() {
    *POMODORO_OWNER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    pomodoro::runtime::shutdown();
}

/// 取用调度线程，并把 `owner`（插件文件名，见 `PluginManager::stem_of`）记为用户之一。
///
/// 走 [`crate::plugins::resources`] 的名册登记：归还那一路要按同一份名册叫完，
/// 所以"谁在用"这一侧也必须出自同一处（只写 `release` 的登记表没有意义）。
/// 线程本体在 `crate::scheduler::runtime`（与内置页面共用同一份）。
pub(crate) fn claim_scheduler(owner: &str) {
    scheduler::runtime::acquire(owner);
}

/// 归还调度线程：只有最后一个用户走了才真的停线程。
pub fn release_scheduler(owner: &str) {
    release_scheduler_checked(owner);
}

/// 同一件事，交回"这一趟有没有把线程拆掉"。
pub(crate) fn release_scheduler_checked(owner: &str) -> bool {
    scheduler::runtime::release(owner)
}

/// 测试/诊断用：调度线程当前状态（`None` = 线程已回收，`Some(n)` = 在跑且有 n 个用户）。
#[cfg(any(test, feature = "test-utils"))]
pub fn scheduler_state_for_test() -> Option<usize> {
    scheduler::runtime::state_for_test()
}

/// 测试用：某个 owner（插件文件名 stem）此刻还占着调度线程吗。
///
/// 只问 owner、不问"线程还在不在"：调度槽是**进程全局**的，并行跑的别的用例也会各占
/// 一个用户，拿 `users.len()` 或 `runner.is_some()` 当判据会互相踩。这条缺陷的判据本来就
/// 是「我这个插件的登记没了没有」，所以按名字问。
#[cfg(any(test, feature = "test-utils"))]
pub fn scheduler_has_owner_for_test(owner: &str) -> bool {
    scheduler::runtime::has_owner_for_test(owner)
}
