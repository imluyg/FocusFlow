//! 番茄钟与调度线程的进程级单例（从 `plugins/host/mod.rs` 抽出，逻辑未改）。
//!
//! 两样资源都只有一个实例，但释放口径不同：番茄钟是「当前会话」的单持有者资源，谁用谁拆；
//! 调度线程按持有者计数，最后一个用户走了才真的停（见 `SchedulerSlot` 上的注释）。

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use crate::pomodoro::{self, PomodoroTimer};
use crate::scheduler;

// ---- 番茄钟 / 调度器的进程级单例 ----
//
// 用 `Mutex<Option<Arc<_>>>` 而不是 `OnceLock`：停用插件时要能拆掉后台线程，
// 而 OnceLock 占用后永远换不进去，用户重新启用插件时线程不会再起来。
static POMODORO: Mutex<Option<Arc<PomodoroTimer>>> = Mutex::new(None);
/// 哪一份番茄钟库已经建过 schema。**按路径记**，不是"本进程建过一次就永远算"。
///
/// 数据目录是会换的（每个用例一套临时目录；产品侧的换目录/回滚也一样）。只记一个
/// boolean 会让换过去之后的那份库永远没人建表 —— 症状是本进程里每次 `save_session`
/// 都报 "no such table"，而用户只说"这几周一条都没存下"。
static POMODORO_DB: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

/// 调度线程额外记一份「哪些插件在用它」。
///
/// 单例只有一个线程，用户却可能装了多个各自调 `scheduler_*` 的插件。若
/// `scheduler_shutdown` 无条件拆线程，那么**停用任何一个**在 cleanup 里照
/// `host.rs` 文档写了 `scheduler_shutdown()` 的插件，就会把别的插件（含内置
/// 「定时任务」）正在依赖的调度线程一起停掉，而且是无声的：任务列表还在，
/// 到点却再也不启动程序，只有重新打开定时任务面板才会把线程唤回来。
/// 所以改成按持有者计数，最后一个用户走了才真的停。
struct SchedulerSlot {
    runner: Option<Arc<scheduler::Scheduler>>,
    users: HashSet<String>,
}
static SCHEDULER: LazyLock<Mutex<SchedulerSlot>> = LazyLock::new(|| {
    Mutex::new(SchedulerSlot {
        runner: None,
        users: HashSet::new(),
    })
});

thread_local! {
    static SCHEDULER_LOADING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct SchedulerSnapshot {
    runner: Option<Arc<scheduler::Scheduler>>,
    users: HashSet<String>,
}

pub(crate) fn begin_scheduler_load() -> SchedulerSnapshot {
    let snapshot = {
        let slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
        SchedulerSnapshot {
            runner: slot.runner.clone(),
            users: slot.users.clone(),
        }
    };
    SCHEDULER_LOADING.with(|loading| loading.set(true));
    snapshot
}

pub(crate) fn rollback_scheduler_load(snapshot: SchedulerSnapshot) {
    let current = {
        let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
        let same = matches!(
            (&slot.runner, &snapshot.runner),
            (Some(a), Some(b)) if Arc::ptr_eq(a, b)
        );
        let current = slot.runner.take();
        slot.runner = snapshot.runner;
        slot.users = snapshot.users;
        (current, same)
    };
    SCHEDULER_LOADING.with(|loading| loading.set(false));
    let (current, same) = current;
    if let Some(runner) = current {
        if !same {
            runner.stop();
        }
    }
}

pub(crate) fn commit_scheduler_load(snapshot: SchedulerSnapshot) {
    let stop = {
        let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.runner.is_none() && !slot.users.is_empty() {
            slot.runner = snapshot.runner;
            None
        } else if slot.users.is_empty() {
            slot.runner.take()
        } else {
            None
        }
    };
    SCHEDULER_LOADING.with(|loading| loading.set(false));
    if let Some(runner) = stop {
        runner.stop();
    }
}

pub(super) fn pomodoro_timer() -> Arc<PomodoroTimer> {
    let mut slot = POMODORO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = slot.as_ref() {
        // 缓存的是"当前会话"，不是"当前那一份库"：数据目录换了之后，新路径上的
        // 那份库仍然需要自己的 schema（见 `POMODORO_DB` 的注释）。
        ensure_pomodoro_db();
        // 上次 spawn 失败时实例照样缓存着；每次取用都再试一次（否则整个进程里
        // 倒计时永远不动，而面板每 2 秒读一次 `pomodoro_state` 正好当重试点）。
        if let Err(e) = t.ensure_tick_thread() {
            tracing::error!("番茄钟计时线程仍起不来，开始/休息会被拒绝: {e}");
        }
        return Arc::clone(t);
    }
    ensure_pomodoro_db();
    let t = PomodoroTimer::new();
    // config.ini 里的 [pomodoro] 三键必须真的起作用（见 apply_config 的注释）
    t.apply_config(crate::config::instance());
    *slot = Some(Arc::clone(&t));
    t
}

/// 只保证库建好，不启动计时线程：读历史/汇总的接口用。
///
/// **只在成功时才落闩**。原来是 `get_or_init(|| { let _ = init_db(); })`：
/// `open_local()` 已经把文件建出来了，所以只要有一次 `CREATE TABLE` 失败
/// （24 小时在线备份线程正持着库、杀软占着 `-wal`、第二个实例正在退出），
/// 闩就落下了、schema 永不重试 —— 之后整个进程里每次 `save_session` 都是
/// "no such table"，而他不重启的话表现是"这好几周的番茄钟一条都没存下"。
pub(super) fn ensure_pomodoro_db() {
    let want = pomodoro::db_path();
    {
        let latch = POMODORO_DB.lock().unwrap_or_else(|e| e.into_inner());
        if latch.as_deref() == Some(want.as_path()) {
            return;
        }
    }
    match pomodoro::init_db() {
        Ok(()) => {
            *POMODORO_DB.lock().unwrap_or_else(|e| e.into_inner()) = Some(want);
        }
        Err(e) => tracing::error!("番茄钟库初始化失败，下次调用会重试: {e}"),
    }
}

/// 测试专用：清掉番茄钟的单例与建库闩。
///
/// 用例各用一套临时数据目录，而这两样都是进程级的；不清的话，"上一个用例把单例
/// 建在了它自己的目录里"会让当前用例看到"调用 API 之后库没建出来"——红的是当前
/// 这条的断言，坏的是跨用例共享状态。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn reset_pomodoro_for_test() {
    *POMODORO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *POMODORO_DB.lock().unwrap_or_else(|e| e.into_inner()) = None;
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

pub(crate) fn record_pomodoro_key(key_name: &str) {
    let timer = POMODORO
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned();
    if let Some(timer) = timer {
        timer.record_key(key_name, 1);
    }
}

#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn set_pomodoro_for_test(timer: Arc<PomodoroTimer>) {
    *POMODORO.lock().unwrap_or_else(|e| e.into_inner()) = Some(timer);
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
    let timer = POMODORO.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(t) = timer {
        t.shutdown();
    }
}

/// 取用调度线程，并把 `owner`（插件文件名，见 `PluginManager::stem_of`）记为用户之一。
///
/// 走 [`crate::plugins::resources`] 的名册登记：归还那一路要按同一份名册叫完，
/// 所以"谁在用"这一侧也必须出自同一处（只写 `release` 的登记表没有意义）。
pub(crate) fn claim_scheduler(owner: &str) {
    let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.runner.is_none() {
        slot.runner = Some(scheduler::Scheduler::start());
    }
    slot.users.insert(owner.to_string());
}

/// 归还调度线程：只有最后一个用户走了才真的停线程。
pub fn release_scheduler(owner: &str) {
    release_scheduler_checked(owner);
}

/// 同一件事，交回"这一趟有没有把线程拆掉"：名册的 `release` 要说得出这句话，
/// 而"跑过了"与"拆掉了"是两句话（`resources::HostResource::release` 的注释）。
pub(crate) fn release_scheduler_checked(owner: &str) -> bool {
    let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    slot.users.remove(owner);
    if slot.users.is_empty() {
        // 候选 init() 里的 shutdown 只记录意图，不能真拆旧实例正在用的线程；
        // 加载失败时快照会恢复，加载成功时由 commit_scheduler_load 收尾。
        if SCHEDULER_LOADING.with(|loading| loading.get()) {
            return false;
        }
        if let Some(s) = slot.runner.take() {
            s.stop();
            return true;
        }
    }
    false
}

/// 测试/诊断用：调度线程当前状态（`None` = 线程已回收，`Some(n)` = 在跑且有 n 个用户）。
#[cfg(any(test, feature = "test-utils"))]
pub fn scheduler_state_for_test() -> Option<usize> {
    let slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    slot.runner.as_ref().map(|_| slot.users.len())
}

/// 测试用：某个 owner（插件文件名 stem）此刻还占着调度线程吗。
///
/// 只问 owner、不问"线程还在不在"：调度槽是**进程全局**的，并行跑的别的用例也会各占
/// 一个用户，拿 `users.len()` 或 `runner.is_some()` 当判据会互相踩。这条缺陷的判据本来就
/// 是「我这个插件的登记没了没有」，所以按名字问。
#[cfg(any(test, feature = "test-utils"))]
pub fn scheduler_has_owner_for_test(owner: &str) -> bool {
    SCHEDULER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .users
        .contains(owner)
}
