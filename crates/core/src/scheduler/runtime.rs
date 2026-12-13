//! 调度线程的进程级单例（原 `plugins/host/singletons.rs` 里的那一份）。
//!
//! 为什么搬：内置的「定时任务」页由 core 直接出图，它同样需要「有一份调度线程在跑」。
//! 页面不该反过来依赖插件宿主（P5 拆宿主时还得再搬一次），所以线程与名册归本模块，
//! 宿主那边只剩转调（插件 API 的语义一个字节都没改）。
//!
//! 两条刻意保留的口径：
//! - **按持有者计数**：单例只有一个线程，用户却可能有多个。无条件拆线程的后果是无声的 ——
//!   任务列表还在，到点却再也不启动程序，只有重新打开那一页才会把线程唤回来；
//! - 加载中的「只记意图、不真拆」：候选插件 `init()` 里的 shutdown 不能把旧实例正在用的
//!   线程拆掉，加载失败时由快照恢复、成功时由 `commit_load` 收尾。

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

use super::Scheduler;

struct Slot {
    runner: Option<Arc<Scheduler>>,
    users: HashSet<String>,
}

static SCHEDULER: LazyLock<Mutex<Slot>> = LazyLock::new(|| {
    Mutex::new(Slot {
        runner: None,
        users: HashSet::new(),
    })
});

thread_local! {
    static LOADING: Cell<bool> = const { Cell::new(false) };
}

/// 一次「加载候选插件」前后的快照：失败要能把线程与名册原样放回去。
pub struct Snapshot {
    runner: Option<Arc<Scheduler>>,
    users: HashSet<String>,
}

pub fn begin_load() -> Snapshot {
    let snapshot = {
        let slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
        Snapshot {
            runner: slot.runner.clone(),
            users: slot.users.clone(),
        }
    };
    LOADING.with(|loading| loading.set(true));
    snapshot
}

pub fn rollback_load(snapshot: Snapshot) {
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
    LOADING.with(|loading| loading.set(false));
    let (current, same) = current;
    if let Some(runner) = current {
        if !same {
            runner.stop();
        }
    }
}

pub fn commit_load(snapshot: Snapshot) {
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
    LOADING.with(|loading| loading.set(false));
    if let Some(runner) = stop {
        runner.stop();
    }
}

/// 取用调度线程，并把 `owner` 记为用户之一（第一个用户到达时才真的起线程）。
pub fn acquire(owner: &str) {
    let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.runner.is_none() {
        slot.runner = Some(Scheduler::start());
    }
    slot.users.insert(owner.to_string());
}

/// 归还调度线程：只有最后一个用户走了才真的停线程，交回「这一趟有没有把线程拆掉」。
pub fn release(owner: &str) -> bool {
    let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    slot.users.remove(owner);
    if slot.users.is_empty() {
        // 候选 init() 里的 shutdown 只记录意图，不能真拆旧实例正在用的线程。
        if LOADING.with(|loading| loading.get()) {
            return false;
        }
        if let Some(s) = slot.runner.take() {
            s.stop();
            return true;
        }
    }
    false
}

/// 停掉线程、清空名册（进程退出或测试收尾用）。
pub fn shutdown() {
    let runner = {
        let mut slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
        slot.users.clear();
        slot.runner.take()
    };
    if let Some(runner) = runner {
        runner.stop();
    }
}

/// 测试/诊断用：调度线程当前状态（`None` = 线程已回收，`Some(n)` = 在跑且有 n 个用户）。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn state_for_test() -> Option<usize> {
    let slot = SCHEDULER.lock().unwrap_or_else(|e| e.into_inner());
    slot.runner.as_ref().map(|_| slot.users.len())
}

/// 测试用：某个 owner 此刻还占着调度线程吗。
///
/// 只问 owner、不问「线程还在不在」：调度槽是进程全局的，并行跑的别的用例也会各占一个用户，
/// 拿 `users.len()` 或 `runner.is_some()` 当判据会互相踩。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn has_owner_for_test(owner: &str) -> bool {
    SCHEDULER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .users
        .contains(owner)
}
