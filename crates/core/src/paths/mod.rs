//! 应用路径管理。
//!
//! 镜像 Python 版 `config.py` 的目录约定：
//! - 程序目录 = exe 所在目录（或开发模式下工作区目录）
//! - `data/` 数据目录（年度数据库）
//! - `logs/` 日志目录
//! - `backup/` 备份目录
//! - `plugins/` 插件目录
//!
//! 运行时数据与 exe 同级存放，保证"拷贝整个文件夹即可迁移数据"的既有产品形态。
//!
//! 程序目录（`app_dir`）与数据目录（`data_home`）是两件事，见各自函数注释：
//! 前者放程序本体（exe、config.ini、window_state.ini、plugins/、logs/），后者放
//! 用户数据（`data/`、`backup/`）。不设 `[paths] data_home` 时两者同一个目录，
//! 上面那句"拷走整个文件夹即迁移"依然成立。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Datelike;

/// 应用名称（目录/文件命名用，与 Python 版一致）
pub const APP_NAME: &str = "FocusFlow";
/// 应用显示名称
pub const APP_DISPLAY_NAME: &str = "FocusFlow - 效率追踪器";
/// 应用描述
pub const APP_DESCRIPTION: &str = "FocusFlow - 效率与专注力分析工具";
/// 版本号：从 Cargo 包版本自动生成（focusflow-core 使用 workspace 版本）。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 产品版本：桌面端启动时把 native 的包版本注入进来，插件看到的 `app_info`
/// 与 `PLUGIN_MIN_APP` 判定都读这一个。没注入时退回 core 的编译版本（测试/CLI）。
static PRODUCT_VERSION: OnceLock<&'static str> = OnceLock::new();

/// 注入产品版本（只认第一次；native 在 `main` 最前面调用）。
#[doc(hidden)]
pub fn set_product_version(version: &'static str) {
    let _ = PRODUCT_VERSION.set(version);
}

/// 插件可见的产品版本。
pub fn product_version() -> &'static str {
    PRODUCT_VERSION.get().copied().unwrap_or(APP_VERSION)
}

/// 进程级 app_dir 覆盖（测试/部署指定数据目录用）。
///
/// 优先级：`set_app_dir` 显式设置 > 环境变量 `FOCUSFLOW_APP_DIR` > 当前工作目录。
static APP_DIR_OVERRIDE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// 进程级数据目录解析结果缓存（详见 [`data_home`]：一次运行只认一个数据目录）。
///
/// 缓存必须连同「按哪个 app_dir 解析出来的」一起记：`set_app_dir` 的切目录与清缓存
/// 不是原子的，并发读者可能在清缓存之后用旧 app_dir 写回一份结果；只比目录值会把
/// 别人的数据根当成当前 app_dir 的（测试里表现为随机读到哨兵目录下残留的库）。
static DATA_HOME: OnceLock<Mutex<Option<DataHomeCache>>> = OnceLock::new();

#[derive(Debug, Clone)]
struct DataHomeCache {
    /// 解析（或钉死）这份 data_home 时的 app_dir。
    app: PathBuf,
    /// 该 app_dir 对应的数据根。
    dir: PathBuf,
}

/// 本次进程里「配置的数据目录用不了、已经回落到程序目录」这句话（`None` = 没回落）。
///
/// 它跟着 [`DATA_HOME`] 一起作废：那件事实就是那一次解析留下的，换了 app_dir 或改口
/// 钉死数据目录之后，旧的那句就不再描述本进程正在用的目录了。与 `DATA_HOME` 一样
/// 连同 app_dir 一起记：并发读者用旧 app_dir 写回的回落提示不能念给新数据根。
static DATA_HOME_FALLBACK: OnceLock<Mutex<Option<DataHomeFallback>>> = OnceLock::new();

#[derive(Debug, Clone)]
struct DataHomeFallback {
    /// 解析出这句回落提示时的 app_dir。
    app: PathBuf,
    /// 给界面/日志看的那句话。
    note: String,
}

fn app_dir_override() -> &'static Mutex<Option<PathBuf>> {
    APP_DIR_OVERRIDE.get_or_init(|| Mutex::new(None))
}

fn data_home_cache() -> &'static Mutex<Option<DataHomeCache>> {
    DATA_HOME.get_or_init(|| Mutex::new(None))
}

fn data_home_fallback_slot() -> &'static Mutex<Option<DataHomeFallback>> {
    DATA_HOME_FALLBACK.get_or_init(|| Mutex::new(None))
}

/// 显式设置程序目录（测试隔离用；也可在打包版指向 exe 目录）。
pub fn set_app_dir(dir: impl Into<PathBuf>) {
    let dir = dir.into();
    *app_dir_override().lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    // 数据目录是从「当前 app_dir 下的 config.ini」抠出来的一个键，换了 app_dir 就等于
    // 换了一份配置，缓存必须一起作废：否则 `test_app_dir` 切目录之后，`data_dir()` 仍然
    // 指着上一个用例已经删掉的临时目录 —— 孤儿写入落进下一个用例刚建好的目录，正是本文件
    // 到处设哨兵、`TestAppDir::drop` 反复清理要防的那个形状。
    *data_home_cache().lock().unwrap_or_else(|e| e.into_inner()) = None;
    // 那句"回落到程序目录"是上一次解析留下的，换了 app_dir 就不该再被界面念出来。
    *data_home_fallback_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// 测试专用：切全局 app_dir 的串行锁守卫。
///
/// 并行测试共享进程级全局路径（`app_dir` / `data_home` 缓存 / 附属库连接池），
/// 不加锁会互相改写：轻则读到别人刚建出来、还没建表的空库（症状是
/// `no such table: clipboard_items` 这种"库是对的但表不在"的假红），重则把恢复
/// 文件或记录写进别的用例刚删掉的目录。
///
/// **可重入**：同一线程重复取只加深度。`test_app_dir()` 自己也要拿这把锁，而调用方
/// 按惯例已经先拿了一次 —— 换成不可重入的 `std::sync::Mutex` 会当场死锁。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub struct TestDirLock {
    // 锁的归属按线程算：守卫一旦被搬到别的线程，深度计数就和真正持锁的线程对不上。
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(any(test, feature = "test-utils"))]
thread_local! {
    static TEST_DIR_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_DIR_HELD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-utils"))]
impl Drop for TestDirLock {
    fn drop(&mut self) {
        let left = TEST_DIR_DEPTH.with(|d| {
            let left = d.get().saturating_sub(1);
            d.set(left);
            left
        });
        if left == 0 {
            // 最后一个守卫走人时才真的放开互斥量（guard 在 drop 里自己解锁）。
            TEST_DIR_HELD.with(|h| h.borrow_mut().take());
        }
    }
}

/// 测试专用：切换全局 app_dir 的测试必须持有此锁跑完全程。
///
/// 忘了拿也不会串台：[`test_app_dir`] 自己会取这把锁（可重入，重复取是安全的），
/// 所以"切目录 → 建库 → 读库 → 删目录"这一段始终是串行的。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn test_app_dir_lock() -> TestDirLock {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    if TEST_DIR_DEPTH.with(|d| d.get()) == 0 {
        let guard = LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        TEST_DIR_HELD.with(|h| *h.borrow_mut() = Some(guard));
    }
    TEST_DIR_DEPTH.with(|d| d.set(d.get() + 1));
    TestDirLock {
        _not_send: std::marker::PhantomData,
    }
}

/// 测试专用的临时程序目录：**Drop 时删除目录**。
///
/// 为什么要有它：各测试原来自己 `temp_dir().join(format!("ff_x_{}_{}", pid, 纳秒))`
/// 并在函数末尾手写一行 `remove_dir_all` —— 名字每轮都新，收尾又只在断言全过时
/// 才执行，于是一次失败（或干脆忘了写）就在 %TEMP% 里永久留下一份 SQLite 库。
/// 实测本机 %TEMP% 已堆到 2666 个目录 / 1.4GB，其中 `ff_acc_test_*` 一个前缀 333 个。
///
/// 两点刻意保留：
/// - 名字继续带 pid+纳秒：同一进程内多个用例必须各用一套目录，否则互相看数据；
/// - **自己握着串行锁**（可重入，见 [`TestDirLock`]）：调用方忘了 `test_app_dir_lock()`
///   也不会和别的用例交错 —— 2026-12-09 实测过 5% 概率的假红：一个已经拿锁的用例
///   在 `init_db` 与读库之间，被另一个切目录的用例换掉了全局 `app_dir`，读到的
///   就是刚建出来、还没建表的空库（`no such table`）。锁在 TestAppDir 自己手里之后，
///   这一整类"忘记拿锁"的串台从结构上不可能再发生。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub struct TestAppDir {
    dir: PathBuf,
    _lock: TestDirLock,
}

#[cfg(any(test, feature = "test-utils"))]
impl TestAppDir {
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl Drop for TestAppDir {
    fn drop(&mut self) {
        // 先把全局 app_dir 撤到哨兵，再放只读连接、删目录。
        // ① 用例留下的后台线程（写线程的收尾竞态、Database::init 带起的
        //    采样/备份这类不死线程、将来任何惰性解析 app_dir 的代码）在此刻
        //    之后解析到的是 target/ 的哨兵，而不是把刚删掉的目录原样建回来 ——
        //    实测泄漏目录里只有一份 config.ini 或一份年度库，正是这个形状。
        // ② Windows 上句柄没放完时 remove_dir_all 会静默失败：这些测试正是
        //    靠 with_ro_conn 的线程本地缓存反复读年度库的 —— 不先清缓存，
        //    删除就返回 Err，每个用例每跑一次留一个目录（历史上所有前缀一律
        //    +1/run，所以哨兵之后还要 clear_ro_cache）。
        set_app_dir(test_scratch_app_dir());
        crate::db::connection::clear_ro_cache();
        // 附属库那份复用池同一条命：句柄还握着的时候 Windows 的 remove_dir_all 会失败，
        // 每个用例每跑一次留一个目录（上面那段注释写的就是同一族泄漏）。
        crate::db::connection::clear_aux_cache();
        // 句柄释放有竞态（写线程先清 alive 标志、连接在其后析构）：remove
        // 撞上未释放的句柄会失败，重试几轮等它放干净；目录已经不在了就当成功。
        // 前 10 轮用普通路径，之后换成 `\\?\` 前缀再试 10 轮 —— 普通路径删不动
        // 超过 MAX_PATH 的树（%TEMP% 里那棵常驻的 `ff_gd_src_*` 就是：某版
        // `copy_data_tree` 还没闸自嵌套时建出来的 200 多层 `data/sub/data/sub/…`，
        // 5215 个条目，`rm -rf` 与 `remove_dir_all` 都吃不下，从此谁都删不掉它）。
        let mut last_err: Option<std::io::Error> = None;
        for attempt in 0..20 {
            let r = if attempt < 10 {
                std::fs::remove_dir_all(&self.dir)
            } else {
                remove_dir_all_long(&self.dir)
            };
            match r {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
        // 静默放弃过一次就被记成"账 33：那 1 项常驻"，查了两轮都没查出是谁留的。
        // 删不掉要说出来，哪怕说的只是"我自己也删不动"。
        if let Some(e) = last_err {
            tracing::warn!("测试临时目录没删掉，留在 {}: {e}", self.dir.display());
        }
    }
}

/// 与 `remove_dir_all` 同义，但先给路径挂上 `\\?\` 前缀 —— Windows 上绕开
/// MAX_PATH（260）唯一的办法。前缀路径要求绝对、反斜杠、不做规范化，
/// 所以这里先 `absolute` 再把 `/` 换掉。
///
/// cfg 必须盖住 `any(test, feature = "test-utils")`：唯一的调用方 `TestAppDir::drop`
/// 就带这个 cfg，只写 `windows` 会让普通 lib 构建报 `dead_code`。
#[cfg(all(windows, any(test, feature = "test-utils")))]
fn remove_dir_all_long(dir: &Path) -> std::io::Result<()> {
    let abs = std::path::absolute(dir)?;
    let s = abs.display().to_string().replace('/', "\\");
    let prefixed = if s.starts_with("\\\\?\\") {
        s
    } else {
        format!("\\\\?\\{s}")
    };
    std::fs::remove_dir_all(Path::new(&prefixed))
}

#[cfg(all(not(windows), any(test, feature = "test-utils")))]
fn remove_dir_all_long(dir: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(dir)
}

/// 建一个隔离的临时程序目录并切过去；返回值守着期间目录可用，离开作用域自动删除
/// （含 panic / 断言失败路径）。
///
/// 串行锁由它自己取、自己放（可重入）：调用方按惯例先取一次
/// [`test_app_dir_lock`]，这里再取一次只是加深度，不会死锁；反过来，调用方忘了取，
/// 也不会有第二个用例在这段时间里把全局 `app_dir` 换掉。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn test_app_dir(tag: &str) -> TestAppDir {
    let lock = test_app_dir_lock();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("ff_{tag}_{}_{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).expect("创建临时程序目录失败");
    set_app_dir(&dir);
    TestAppDir { dir, _lock: lock }
}

/// 把 `path` 那一格做成**自指目录 junction**：`std::fs::metadata` 与 `File::open` 在它上面
/// 都报 os error 1921（`FilesystemLoop`，本机现量）—— 既不是"在"也不是 `NotFound`，
/// 于是"这一次问不出"那一臂第一次有了真实系统调用下的形状（符号链接那条路要特权，
/// 本机实测 os error 1314 拒建，所以走 `mklink /J`，它不要管理员）。
///
/// 返回 `false` = 这台机器建不出这个夹具。调用方必须**出声跳过**，不许静默当绿：
/// 那样那些臂会重新变回没人守。收尾用 `std::fs::remove_dir` 摘掉链接本身
/// （`RemoveDirectoryW` 删的是重解析点，不跟着删进目标；`TestAppDir::drop` 也认得这个形状）。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn test_self_loop_junction(path: &Path) -> bool {
    #[cfg(windows)]
    {
        // `mklink` 是 cmd 内置，只吃反斜杠路径
        let link = path.to_string_lossy().replace('/', "\\");
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &link, &link])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// 用例收尾时把全局 `app_dir` 指到这里：**哨兵，不是数据目录**。
///
/// `set_app_dir` 是进程级全局，而 `stop()` 放弃等待之后仍可能有线程惰性去解析它；
/// 把它指向一个与任何用例都无关的路径，孤儿写入就不会落进下一个用例刚建好的目录。
///
/// 原先直接用 `%TEMP%/ff_restore_nonexistent`：名字虽固定，但 `accounting`/`pomodoro`/
/// `scheduler` 打开附属库时会 `create_dir_all(data_dir())`，于是这个"本不存在"的哨兵
/// 每轮真被建出来（实测 +1/轮），还成了一个谁也不删、又持续吸收孤儿写入的常驻目录。
/// 放 `target/` 下就对了：跨运行复用同一个、一次 `cargo clean` 带走，`%TEMP%` 不再增长。
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn test_scratch_app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ff_restore_sentinel")
}

/// 程序目录。
///
/// 优先级：`set_app_dir` 显式设置 > 环境变量 `FOCUSFLOW_APP_DIR` > exe 所在目录（release）> 当前工作目录。
///
/// release 下默认取 exe 所在目录：数据/配置固定跟程序走（README 承诺"数据存放在程序目录"），
/// 且不受快捷方式"起始位置"错误导致的静默数据写错目录影响。
/// debug（非测试）下保留当前工作目录（cargo run 的 cwd 即工程目录，便于开发调试）。
/// **测试构建例外**：忘了锚定时不许写到仓库里去，见下面那段注释与 `test_scratch_app_dir`。
pub fn app_dir() -> PathBuf {
    if let Some(dir) = app_dir_override()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return dir;
    }
    if let Ok(dir) = std::env::var("FOCUSFLOW_APP_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(not(debug_assertions))]
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.to_path_buf();
        }
    }
    // 测试构建里**不许**回落到当前工作目录：cargo 的 cwd 就是包目录（`crates/core`），
    // 于是一条忘了锚定的用例、或常驻线程的一次惰性解析，会把库与配置静默写进仓库 ——
    // 实测留下过 `crates/core/data/focusflow_2026.db`（.gitignore 挡住看不见），
    // 而它的下一次命中表现成隔壁用例 `UNIQUE constraint failed: daily_counts.date_key`：
    // 随机红，且 `--test-threads=1` 永远全绿。指到 `target/` 下那个哨兵：
    // 一次 `cargo clean` 带走，也不会谎称程序目录在仓库里。
    #[cfg(any(test, feature = "test-utils"))]
    return test_scratch_app_dir();
    #[cfg(not(any(test, feature = "test-utils")))]
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// 数据根目录：`data/` 与 `backup/` 挂在哪里，可由 `config.ini` 的
/// `[paths] data_home` 指到程序目录之外（不设 = 程序目录，与历史行为一致）。
///
/// 刻意**不读 `config::instance()`**，而是把 config.ini 当纯文本抠这一个键：
/// - 路径解析早于配置单例就绪（`config::load()` 自己结尾就要落盘，建库/备份都要用它），
///   拿单例取键会在其 `OnceLock` 的初始化闭包里再次进入它；
/// - 单例的 `path` 启动即钉死，本来就支撑不了"运行中换目录"的语义。
///
/// 也刻意**只在进程内解析一次**：换数据目录的流程是"拷贝 → 写配置 → 重启"，从写配置
/// 到进程真的退出之间，写线程与备份/采样这些常驻线程还在按老目录落库。若每次即时解析，
/// 那几秒里会有一半线程写旧目录、一半写新目录 —— 数据静默分裂比不切换更糟。
pub fn data_home() -> PathBuf {
    let app = app_dir();
    if let Some(dir) = data_home_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|cached| cached.app == app)
    {
        return dir.dir;
    }
    let dir = resolve_data_home_for(&app);
    *data_home_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(DataHomeCache {
        app,
        dir: dir.clone(),
    });
    dir
}

/// 把本进程的数据根**钉死**到指定目录（当前只有"迁移失败退回旧目录"这一条路用它）。
///
/// 与 [`set_app_dir`] 的区别：那个换的是程序目录（配置、日志、插件的所在），这个只换
/// 数据落在哪。刻意保留"一次运行只认一个数据目录"的不变量：这里直接写进缓存，
/// 而不是让后续解析再去看配置文件，否则常驻线程会在运行中改口、新旧目录一起被写。
pub fn force_data_home(dir: impl Into<PathBuf>) {
    let app = app_dir();
    *data_home_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(DataHomeCache {
        app,
        dir: dir.into(),
    });
    // 钉死之后生效的就是这一枚目录，"回落到程序目录"那句不再描述本进程。
    *data_home_fallback_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// 把配置里的目录展开成绝对路径：普通相对路径以 `app` 为基准；盘符相对 `C:foo`
/// 与根相对 `\foo` **不是**"相对路径"——`Path::join` 会把基准整段替换掉
/// （`C:foo` 还会按那台机器上 C 盘的当前目录落点，换一台机器/换一次 CWD 就换地方）。
///
/// 两者分别展开成 `C:\foo` 与程序目录所在盘的根：与用户写 `C:foo` 时想要的
/// `C:\foo` 一致，也让 [`resolve_data_home`] 与 `data_location::expand_data_home`
/// 两边比的是同一个绝对路径。
pub(crate) fn expand_configured_dir(configured: &str, app: &Path) -> PathBuf {
    use std::path::Component;
    let p = Path::new(configured);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let mut parts = p.components();
    match parts.next() {
        Some(Component::Prefix(prefix)) => {
            // `C:foo`：补上那个盘的根；`C:` 本身落成 `C:\`。
            let mut out = PathBuf::from(prefix.as_os_str());
            out.push(std::path::MAIN_SEPARATOR.to_string());
            for c in parts {
                out.push(c.as_os_str());
            }
            out
        }
        Some(Component::RootDir) => {
            // `\foo`：Windows 语义是"当前盘的根"，这里取程序目录所在那个盘。
            let mut out = PathBuf::new();
            if let Some(Component::Prefix(prefix)) = app.components().next() {
                out.push(prefix.as_os_str());
            }
            out.push(std::path::MAIN_SEPARATOR.to_string());
            for c in parts {
                out.push(c.as_os_str());
            }
            out
        }
        _ => app.join(p),
    }
}

/// 解析一次 [`data_home`]：读 `app` 目录下的 config.ini，取 `[paths] data_home`。
fn resolve_data_home_for(app: &Path) -> PathBuf {
    let config_path = app.join("config.ini");
    // `read_to_string(...).ok()` 把"读不出来"折成"没有配置文件"：整份配置里可能设过
    // `[paths] data_home`，那一刻本次运行会把程序目录当成数据根 —— 界面读的是一套空库
    // （全 0），写入也落在这套新目录里，与真实历史分裂；日志与启动状态行一个字都没有。
    // 只有 `NotFound` 才是"还没有配置文件"这个正常答案，其余错误必须说出来。
    let text = match std::fs::read_to_string(&config_path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            let note = format!(
                "配置读不出来（{}）: {e}；本次数据目录回落到程序目录 {} —— \
                 若配置里设过 [paths] data_home，真正的数据不在这里",
                config_path.display(),
                app.display(),
            );
            tracing::error!("{note}");
            *data_home_fallback_slot()
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(DataHomeFallback {
                app: app.to_path_buf(),
                note,
            });
            None
        }
    };
    let configured = text
        .and_then(|text| {
            crate::config::parse_ini(&text)
                .get("paths")
                .and_then(|s| s.get("data_home"))
                .cloned()
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let Some(configured) = configured else {
        return app.to_path_buf();
    };
    // 相对路径按程序目录展开：便携包里写 `data_home = D:\FocusData` 是绝对路径，
    // 而写 `..\Data` 这种相对形式的人也该有个明确的基准，不能取决于起始位置
    // （app_dir 的注释里就是为了防这个才在 release 下取 exe 目录的）。
    let candidate = expand_configured_dir(&configured, app);
    match prepare_data_home(&candidate) {
        Ok(()) => candidate,
        Err(e) => {
            // 配置指向的目录用不了（移动盘没插、OneDrive 占位、权限不足、同名普通文件）
            // 时不硬失败，回落程序目录继续跑：按键统计必须有个能写的地方，而"双击没反应、
            // 也没有任何报错"是 logger.rs 里已经避过一次的坑。回落的事实记进日志。
            let note = format!(
                "配置的数据目录不可用（{}）: {e}；本次回落到程序目录 {}",
                candidate.display(),
                app.display()
            );
            tracing::error!("{note}");
            // 光有日志那一行，用户看到的是"我的历史没了"而不知道库换到了哪。
            // 这句同时交给启动时那条状态行（`desktop-native` 的 boot 状态）显示。
            *data_home_fallback_slot()
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(DataHomeFallback {
                app: app.to_path_buf(),
                note,
            });
            app.to_path_buf()
        }
    }
}

/// 确认配置的数据目录不仅存在，而且真的能往里落文件。
///
/// `create_dir_all` 对**已经存在**的目录直接回 `Ok`：即使 ACL 拒绝写入、目录只读、
/// 或它其实是个同名普通文件被上层分支漏掉，也不会报错。只凭这一句接受目录，
/// 后面的年度库/备份/截图全都会写失败，而用户只会看到「历史怎么没了」。
/// 建一个唯一名字的临时文件来试写，成功即删；失败按不可用走回落与提示。
fn prepare_data_home(candidate: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(candidate)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = candidate.join(format!(
        ".focusflow-writable-probe-{}-{nonce}",
        std::process::id()
    ));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    drop(file);
    if let Err(e) = std::fs::remove_file(&probe) {
        // 删不掉不影响此目录能否使用；只是别静默留下一个看似用户文件的探针。
        tracing::warn!(
            "数据目录可写探测文件删不掉（{}）: {e} —— 目录仍按可用处理，可手动清理",
            probe.display()
        );
    }
    Ok(())
}

/// 本次进程有没有发生「配置的数据目录不可用、回落到程序目录」；有就说清换到了哪、为什么。
///
/// 与 [`data_home`] 同一个口径：一次解析、一次运行只认一个数据目录，所以这条事实也是
/// 进程级的，并且跟着那枚缓存一起作废（`None` = 当前生效的目录不是回落来的）。
pub fn data_home_fallback_notice() -> Option<String> {
    let app = app_dir();
    data_home_fallback_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|cached| cached.app == app)
        .map(|cached| cached.note)
}

/// 建目录；失败时把路径与原因说出来。
///
/// 这几个构造函数把路径交出去之后，调用方（设置页、写库、截图、备份）会把它当成
/// "位置就在这里"。原来一律 `create_dir_all(...).ok()`：目录建不出来时界面照旧
/// 显示那个位置，日志里也没有任何线索，直到写入失败才在别处冒出来。
/// 返回原路径，行为不变。
fn ensure_dir(dir: PathBuf) -> PathBuf {
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(
            "目录建不出来（{}）：{e} —— 设置页仍会显示这个位置，写入这里的文件会失败",
            dir.display()
        );
    }
    dir
}

/// `data/` 数据目录，不存在则创建。
pub fn data_dir() -> PathBuf {
    ensure_dir(data_home().join("data"))
}

/// `logs/` 日志目录，不存在则创建。
///
/// 跟着**程序目录**走而不是数据目录：`init_logging()` 在配置能否读上来之前就得装好
/// （今天两个入口都这样：CLI 一进来先调，原生端在 `desktop-native/src/collect.rs`
/// 起采集时调），让它依赖配置文件等于把日志系统架在配置能否读上来的赌注上。
pub fn log_dir() -> PathBuf {
    ensure_dir(app_dir().join("logs"))
}

/// `data/screenshots/` 截图目录，不存在则创建。
///
/// 位置不是随便挑的：搬家逻辑（`data_location.rs`）在四处硬编码只走 `data` 与 `backup`
/// 两棵子树 —— 复制 `:98`、逐字节核对 `:502`、删源 `:572`，而 `:67` 会把目标目录根下
/// 任何其它条目当成"陌生人"拒绝切换。所以截图放在 `data_home()/data/` **里面**，
/// 用户改数据文件夹时才会被现有递归 walk 一起带走；放在 `data_home` 根下则要么被落下、
/// 要么直接把"更改数据文件夹"这个功能挡住。
pub fn screenshots_dir() -> PathBuf {
    ensure_dir(data_home().join("data").join("screenshots"))
}

/// `backup/` 备份目录，不存在则创建。
pub fn backup_dir() -> PathBuf {
    ensure_dir(data_home().join("backup"))
}

/// `plugins/` 程序目录那一侧的根。
///
/// P5 之后没有任何代码再扫它：插件运行时已删，`data/plugins/` 只作为用户文件原样留着。
/// 它还留着是因为安装版把旧版本平铺的插件放在这里，卸载/迁移那几处要能说出这个路径。
/// 刻意**不建目录**：安装版落在 Program Files 时这里写不进去，而建一次目录没有任何收益。
pub fn plugins_dir() -> PathBuf {
    app_dir().join("plugins")
}

/// `plugins/builtin/`：随包发布的内置模块。程序的一部分，重装即可恢复，因此**只读、不进备份**。
///
/// 与 [`plugins_user_dir`] 分开是整套目录分离的地基：安装版落在 Program Files 时这一处
/// 用户写不进去（也不该写），而备份扫程序目录会把随包脚本当成用户数据一起轮转。
/// 插件的身份（内置还是用户装的）由**它出自哪一处目录**决定，不由脚本自己写的常量决定。
pub fn plugins_builtin_dir() -> PathBuf {
    app_dir().join("plugins").join("builtin")
}

/// 数据目录那一侧的插件根 `data/plugins/`：用户自己装的脚本插件，可写、跟着数据目录迁移与备份走。
///
/// 放在 `data_home()/data/` **里面**而不是 `data_home` 根下，跟 [`screenshots_dir`] 同一个理由：
/// 搬家逻辑（`data_location.rs`）只走 `data` 与 `backup` 两棵子树，而目标目录根下出现别的
/// 条目会被当成"陌生人"拒绝切换。
///
/// 它的子目录 `state/` 是插件运行时数据（[`plugin_state_dir`]），与插件包分居两处，
/// 所以算内容哈希时天然扫不到运行时文件。
pub fn plugins_user_dir() -> PathBuf {
    ensure_dir(data_dir().join("plugins"))
}

/// `stem` 能不能当一个状态目录名 —— 这条规则**只有这一份**。
///
/// 插件状态这一族有两个读者：[`plugin_state_dir`]（要不要落盘）与
/// `plugins::plugin_store`（要不要接受这次读写）。两处各写一遍的话，
///  store 那关放宽一寸，`../grants` 就又回到"能碰别人的授权文件"。
pub fn is_safe_state_stem(stem: &str) -> bool {
    // `:` 不是"名字里多个标点"这么轻：Windows 上 `C:evil` 带盘符前缀但无根，
    // `Path::join` 会**替换掉整段基路径** —— 落点从 `data/plugins/state/` 变成
    // 进程当前目录所在的盘（`C:evil/state.json`），与 `..` 是同一类越界。
    // `.` 则会算回 `state/` 根那一格，把某个插件的状态写进公共目录。
    // 结尾的点和空格同样不行：Windows 建目录时会把它们吞掉，`p.` 与 `p` 落到同一格
    // （`p..lua` 的 `file_stem()` 正是 `p.`）—— 两个插件共享状态与授权，隔离就失效了。
    let trimmed = stem.trim_end_matches([' ', '.']);
    !stem.is_empty()
        && stem == trimmed
        && stem != "."
        && stem != ".."
        && !stem.contains(['/', '\\', ':', '\0'])
}

/// 状态目录名的**碰撞键**：Windows 文件系统不区分大小写，且会吞掉结尾的点和空格。
///
/// 两个 stem 算出同一个键 ⇒ 在这台机器上落到同一格 `state/<stem>/`。只用于判重
/// （扫描时"后一处同名的不加载"），**不要拿它拼路径** —— 拼路径仍用原名，判据仍是
/// [`is_safe_state_stem`]。
pub fn state_stem_collision_key(stem: &str) -> String {
    stem.trim_end_matches([' ', '.']).to_lowercase()
}

/// 某个插件状态目录的**位置**，不建目录 —— 读一侧用它。
///
/// 把一次只读查询变成一次 `mkdir` 是副作用：开着插件页就会给每个插件（包括从来不存东西的）
/// 在数据目录里造出一格空目录。真要落盘的那一侧用 [`plugin_state_dir`]，它才建。
/// 路径公式只有这一处，越界与否由 [`is_safe_state_stem`] 判。
pub fn plugin_state_path(stem: &str) -> PathBuf {
    plugins_state_dir().join(stem)
}

/// 某个插件的私有运行时数据目录 `data/plugins/state/<stem>/`。
///
/// `stem` 必须是**插件文件名**（来自目录扫描，不是插件自己起的展示名，也不是 store 的键）：
/// 停用列表、授权、状态文件全按文件名走，插件改名不影响这些数据。
///
/// 这里对 `stem` 做分隔符检查，是因为它是这条路径上唯一可能被外部字符串喂到的一格：
/// store 落地之后，插件给的键、config.ini 里被人手改过的 `disabled` 项都会往这儿流。
/// 一个 `../grants` 就能把"插件私有"变成"碰别人的授权文件"。越界的名字不落盘、只出声。
pub fn plugin_state_dir(stem: &str) -> PathBuf {
    let safe = is_safe_state_stem(stem);
    if !safe {
        tracing::error!(
            "插件状态目录的名字不合法（{stem}）：只认插件文件名，不许带路径分隔、.. 或结尾的点/空格 —— \
             本次不落盘，别去 {} 底下找它",
            plugins_state_dir().display()
        );
        return plugins_state_dir();
    }
    ensure_dir(plugin_state_path(stem))
}

/// `config.ini` 配置文件路径。
pub fn config_path() -> PathBuf {
    app_dir().join("config.ini")
}

/// `window_state.ini` 窗口状态文件路径（易变状态独立存放，与 Python 版一致）。
pub fn window_state_path() -> PathBuf {
    app_dir().join("window_state.ini")
}

/// 所有插件运行时数据的根 `data/plugins/state/`（**不建目录**）。
///
/// 备份与体检扫这一棵子树用它（方案 3.8：范围只在数据目录）。刻意不调 `ensure_dir`：
/// 一次备份扫描不该在数据目录里凭空造出一格 `state/`，而程序目录那一侧
/// （`app_dir/plugins/builtin/`）**不在这里** —— 那是程序的一部分，重装即可恢复，没有备份价值。
pub fn plugins_state_dir() -> PathBuf {
    data_dir().join("plugins").join("state")
}

/// 指定年份的数据库文件路径：`data/focusflow_YYYY.db`。
pub fn year_db_path(year: i32) -> PathBuf {
    data_dir().join(format!("focusflow_{year}.db"))
}

/// 当前年份的数据库文件路径。
pub fn current_year_db_path() -> PathBuf {
    year_db_path(current_year())
}

/// 当前年份（本地时区）。
pub fn current_year() -> i32 {
    chrono::Local::now().year()
}

/// 年度库文件名能表示的年份下界（四位年份）：归档目标年不得低于它，
/// 否则会造出 `focusflow_999.db` 这种所有读取方都不认的库。
pub const MIN_YEAR_DB_YEAR: i32 = 1000;

/// 判断路径是否为年度数据库文件（`focusflow_<4位年份>.db`）。
///
/// 年份只认 1000..=9999（与 CLI `--stats-year` 同一把尺子）：四位数字里 `0000`/`0999`
/// 这种名字拼出的年份库没人生产过，而目录扫描（统计、迁移、备份、清理）会把它们当
/// 真年份库去开 —— 一个恰好叫 `focusflow_0000.db` 的陌生 SQLite 文件就会让面板长期
/// 报「这一轮没读全」。`focusflow_1969.db` 这类真实年份仍然认（跨年归档会生产它）。
pub fn is_year_db_file(path: &Path) -> Option<i32> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_prefix("focusflow_")?.strip_suffix(".db")?;
    if stem.len() != 4 || !stem.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    stem.parse::<i32>()
        .ok()
        .filter(|y| (MIN_YEAR_DB_YEAR..=9999).contains(y))
}

#[cfg(test)]
mod tests;
