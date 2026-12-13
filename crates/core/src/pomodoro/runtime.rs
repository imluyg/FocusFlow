//! 番茄钟的进程级单例（原 `plugins/host/singletons.rs` 里那两份 static）。
//!
//! 为什么搬到这儿：内置页面要直接计时，而「取用计时器」原先挂在插件宿主底下 ——
//! 页面反过来依赖插件层是错的方向（P5 拆宿主时还得再搬一次）。搬完之后宿主只剩
//! 「这个番茄钟登记在谁名下」的名册，计时器与建库闩归本模块。
//!
//! 两条刻意保留的口径：
//! - **惰性**：只有真要计时才建库、才起线程（早前是注册即 spawn，启用任意插件都会
//!   把 focusflow_pomodoro.db 建出来）；
//! - 建库闩**按路径**记：数据目录会换，只记一个布尔会让换过去的那份库永远没人建表，
//!   症状是「这好几周一条都没存下」。

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use super::PomodoroTimer;

static TIMER: Mutex<Option<Arc<PomodoroTimer>>> = Mutex::new(None);
static DB_LATCH: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

/// 取当前番茄会话（没有就建一个，并读一次 `[pomodoro]` 三键）。
///
/// 用 `Mutex<Option<Arc<_>>>` 而不是 `OnceLock`：停用插件时要能拆掉后台线程，
/// 而 `OnceLock` 占用后永远换不进去，重新启用时线程不会再起来。
pub fn timer() -> Arc<PomodoroTimer> {
    let mut slot = TIMER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = slot.as_ref() {
        // 缓存的是「当前会话」，不是「当前那一份库」：数据目录换了之后，新路径上的
        // 那份库仍然需要自己的 schema。
        ensure_db();
        // 上次 spawn 失败时实例照样缓存着；每次取用都再试一次（否则整个进程里
        // 倒计时永远不动，而面板每秒读一次状态正好当重试点）。
        if let Err(e) = t.ensure_tick_thread() {
            tracing::error!("番茄钟计时线程仍起不来，开始/休息会被拒绝: {e}");
        }
        return Arc::clone(t);
    }
    ensure_db();
    let t = PomodoroTimer::new();
    // config.ini 里的 [pomodoro] 三键必须真的起作用。
    t.apply_config(crate::config::instance());
    *slot = Some(Arc::clone(&t));
    t
}

/// 只保证库建好，不启动计时线程：读历史/汇总的接口用。
///
/// **只在成功时才落闩**。原来是 `get_or_init(|| { let _ = init_db(); })`：
/// `open_local()` 已经把文件建出来了，所以只要有一次 `CREATE TABLE` 失败
/// （24 小时在线备份线程正持着库、杀软占着 `-wal`、第二个实例正在退出），
/// 闩就落下了、schema 永不重试。
pub fn ensure_db() {
    let want = super::db_path();
    {
        let latch = DB_LATCH.lock().unwrap_or_else(|e| e.into_inner());
        if latch.as_deref() == Some(want.as_path()) {
            return;
        }
    }
    match super::init_db() {
        Ok(()) => {
            *DB_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(want);
        }
        Err(e) => tracing::error!("番茄钟库初始化失败，下次调用会重试: {e}"),
    }
}

/// 按键回调：只加到**正在运行**的那个番茄会话上（没有会话就什么都不做）。
pub fn record_key(key_name: &str) {
    let timer = TIMER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned();
    if let Some(timer) = timer {
        timer.record_key(key_name, 1);
    }
}

/// 拆掉当前番茄会话：落盘进行中的阶段并结束计时线程（重新启用会再起）。
///
/// 与「谁在用」那一侧分开：本函数只管计时器本体，名册在 `plugins::host`。
pub fn shutdown() {
    let timer = TIMER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(t) = timer {
        t.shutdown();
    }
}

/// 测试专用：清掉单例与建库闩。
///
/// 用例各用一套临时数据目录，而这两样都是进程级的；不清的话「上一个用例把单例建在
/// 它自己的目录里」会让当前用例看到「调用 API 之后库没建出来」。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn reset_for_test() {
    *TIMER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *DB_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 测试专用：塞一个现成的计时器当单例（busy_lock 那族用例要一个「线程不在」的实例）。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn set_for_test(timer: Arc<PomodoroTimer>) {
    *TIMER.lock().unwrap_or_else(|e| e.into_inner()) = Some(timer);
}
