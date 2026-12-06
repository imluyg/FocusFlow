//! 每插件一份 JSON KV 存储（方案 3.5）。
//!
//! 盘上的形状：`<data_dir>/plugins/state/<stem>/state.json` 一份文件，里面是一个 JSON 对象，
//! 插件给的键就是这个对象的键名。
//!
//! **两条硬约束，写在这里而不是写在文档里**：
//!
//! 1. **键绝不参与路径拼接**。物理路径固定为 `state.json` 这一格，任何键都只进对象内部。
//!    否则插件写一个 `../grants.json` 就能给自己授权 —— 这一条不是审美，是整套权限模型
//!    成立的前提。全模块只有 `state_file` 一处算路径，而它只吃 `stem`。
//! 2. **超限报错，不静默截断**。截断的症状是"插件少了几条数据而没人知道"；宁可这一次写不进去。
//!
//! 与主库分开的理由：主库是**年度分库**，插件状态跨年，不该混进 `focusflow_<年>.db`，
//! 也不参与年度统计与跨年归档（`DATA_TABLES` 因此不扩）。
//!
//! 落盘走「改内存 + 300ms 去抖 + tmp→rename 原子替换」（复用 [`crate::config::atomic_write`]，
//! 与配置、设备别名那两条写路径同一份实现）。去抖意味着"改完的那一刻盘上还没动"，
//! 所以 [`flush`] 与 [`last_error`] 必须存在：调用方要能当场问出结局，
//! 而不是拿一句恒 `Ok` 的返回当"写好了"（配置那一头为这件事已经红过一次）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

use crate::config::FocusFlowConfig;
use crate::paths;

/// 单插件容量默认值：1 MB（方案 3.5 的表）。
pub const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
/// 单插件键数默认值：2000。
pub const DEFAULT_MAX_KEYS: usize = 2000;
/// 连续写合并成一轮的窗口。与 config-saver 用同一个数：两处各定一把的话，
/// "什么时候落盘"就变成两件要记的事。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
/// `state.json` 的文件名：路径里唯一由本模块决定的一格，插件给的键永远进不了路径。
const STATE_FILE: &str = "state.json";

/// 一个插件的配额。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_keys: usize,
}

impl Limits {
    /// 从 `[plugins] store_max_bytes` / `store_max_keys` 读；写坏的值折回默认并出声。
    ///
    /// 每次改动都现读一遍（两条 `get_or`），不在进程里缓存：这样"改了 config 重启才对"
    /// 这一族问题不会出现在配额上，代价是两次字符串查表。
    pub fn from_config(config: &FocusFlowConfig) -> Self {
        fn one(config: &FocusFlowConfig, key: &str, def: usize) -> usize {
            let raw = config.get_or("plugins", key, "");
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return def;
            }
            match trimmed.parse::<i64>() {
                // 注意别写成 `n <= usize::MAX as i64`：那个 cast 在 64 位上是 -1，
                // 每一个正数都会被判成越界（同一个坑在本仓一天里踩过两次）。
                Ok(n) if n > 0 => match usize::try_from(n) {
                    Ok(v) => v,
                    Err(_) => {
                        tracing::warn!(
                            "[plugins] {key} = {n} 大到这台机器装不下，按默认值 {def} 走"
                        );
                        def
                    }
                },
                Ok(n) => {
                    tracing::warn!(
                        "[plugins] {key} = {n} 不是一个正整数，按默认值 {def} 走（超限报错那一句\
                         也跟着回到默认）"
                    );
                    def
                }
                Err(_) => {
                    tracing::warn!("[plugins] {key} =「{raw}」读不出数字，按默认值 {def} 走");
                    def
                }
            }
        }
        Limits {
            max_bytes: one(config, "store_max_bytes", DEFAULT_MAX_BYTES),
            max_keys: one(config, "store_max_keys", DEFAULT_MAX_KEYS),
        }
    }
}

/// 盘上那一份文件的位置：`data/plugins/state/<stem>/state.json`（**不建目录**）。
///
/// 名字越界的 `stem` 交 `None`（不落盘，由调用方说原因）：[`paths::plugin_state_dir`] 对
/// 越界名字交回的是**上一格**，直接 join 下去就会把某个插件的数据写进公共那格。
/// 合法性用 [`paths::is_safe_state_stem`] 那一把尺子判 —— 两处各写一遍的话，store 这关
/// 放宽一寸，`../grants` 就又变成"能碰别人的授权文件"。
///
/// 读的一侧走这里（不 mkdir）：开着插件页就给每个从不存东西的插件造一格空目录，
/// 是把只读查询做成了副作用。目录在**改动**这一刻才建（见 [`ensure_state_dir`]）。
fn state_file(stem: &str) -> Option<PathBuf> {
    if !paths::is_safe_state_stem(stem) {
        return None;
    }
    Some(paths::plugin_state_path(stem).join(STATE_FILE))
}

fn unsafe_stem_reason(stem: &str) -> String {
    format!(
        "插件名的这一格越界了（{stem}）：存储只认插件文件名，不许带路径分隔或 .. —— 本次没有落盘"
    )
}

/// 这一份 store 与盘的关系。
#[derive(Debug, Clone)]
enum Load {
    /// 还没碰过盘
    Untouched,
    /// 读过了（文件本来就不在 = 这个插件没写过东西，也是合法的空状态）
    Loaded,
    /// 读不动、或读出来不是合法 JSON：**这一格拒绝被写**，直到文件修好或进程重启。
    /// 折成"空的"再落盘，等于把用户插件的全部数据抹掉。
    Failed(String),
}

/// 一个插件的内存态。
#[derive(Clone)]
struct Cell {
    load: Load,
    data: BTreeMap<String, Value>,
    /// 内存与盘不一致（改过还没落，或落了失败）
    dirty: bool,
    /// 最近一次落盘失败的原因（插件页要说这一句）
    last_error: Option<String>,
}

impl Cell {
    fn new() -> Self {
        Cell {
            load: Load::Untouched,
            data: BTreeMap::new(),
            dirty: false,
            last_error: None,
        }
    }
}

pub(crate) struct StoreSnapshot {
    path: PathBuf,
    cell: Cell,
    disk: Option<Vec<u8>>,
}

pub(crate) fn snapshot_for_load(stem: &str) -> Result<StoreSnapshot, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    let disk = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{} 读不出来：{e}", path.display())),
    };
    Ok(StoreSnapshot {
        path,
        cell: guard.clone(),
        disk,
    })
}

impl StoreSnapshot {
    pub(crate) fn rollback(self) -> Result<(), String> {
        let cell = cell_for(&self.path);
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        *guard = self.cell;
        if let Some(bytes) = self.disk {
            let text = String::from_utf8(bytes)
                .map_err(|e| format!("{} 的旧内容不是 UTF-8：{e}", self.path.display()))?;
            crate::config::atomic_write(&self.path, &text)
                .map_err(|e| format!("恢复 {} 失败：{e}", self.path.display()))
        } else {
            match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("删掉本次新建的 {} 失败：{e}", self.path.display())),
            }
        }
    }
}

/// 进程内的登记表：按**状态文件的完整路径**分格。
///
/// 键用路径而不是 stem，是因为测试（以及"更改数据文件夹"之后）同一个 stem 会指向不同目录；
/// 按 stem 分格会让上一份数据串到下一个程序目录里。
type Registry = Mutex<HashMap<PathBuf, Arc<Mutex<Cell>>>>;

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cell_for(path: &Path) -> Arc<Mutex<Cell>> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(Cell::new())))
        .clone()
}

/// 丢掉这一格的内存态（**只给用例**：模拟"进程重启后从盘上读回"）。
///
/// 生产不需要这个入口 —— 进程收尾时内存本来就没了。但用例都在同一个进程里跑，
/// 而登记表是唯一持有那份内存的地方：不放掉它，`get` 拿回的还是刚写进去的那一份内存，
/// "重启后还在"这句话就永远碰不到盘。放掉之后下一次读走的是 `ensure_loaded` 的
/// `Untouched` 那一支 —— 与真启动的第一次读写同一条路。
#[cfg(test)]
pub(crate) fn forget_for_test(stem: &str) {
    let Some(path) = state_file(stem) else {
        return;
    };
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&path);
}

/// 保证内存那一份来自盘（只在第一次碰时读一次；失败就记着，既不重试也不假装是空的）。
fn ensure_loaded(cell: &mut Cell, path: &Path) -> Result<(), String> {
    match &cell.load {
        Load::Loaded => return Ok(()),
        Load::Failed(why) => return Err(why.clone()),
        Load::Untouched => {}
    }
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, Value>>(&bytes) {
            Ok(data) => {
                cell.data = data;
                cell.load = Load::Loaded;
                Ok(())
            }
            Err(e) => {
                let why = format!(
                    "存储文件读不出来（{}）：{e} —— 它可能只写了一半，或被人手工改坏；\
                     本进程不再往里写，以免覆盖还能看的旧内容",
                    path.display()
                );
                tracing::error!("{why}");
                cell.load = Load::Failed(why.clone());
                Err(why)
            }
        },
        Err(e) if path.exists() => {
            let why = format!(
                "存储文件打不开（{}）：{e} —— 这次没有读数，也没有把它当成空的",
                path.display()
            );
            tracing::error!("{why}");
            cell.load = Load::Failed(why.clone());
            Err(why)
        }
        Err(_) => {
            cell.load = Load::Loaded;
            Ok(())
        }
    }
}

/// 序列化这一格内存态（`BTreeMap` ⇒ 键有序，同一份内容每轮写出的字节相同）。
fn dump(data: &BTreeMap<String, Value>) -> Result<String, String> {
    serde_json::to_string(data).map_err(|e| format!("存储序列化失败：{e}"))
}

static SAVE_TX: OnceLock<mpsc::Sender<PathBuf>> = OnceLock::new();

/// 获取（必要时启动）去抖落盘线程的信号发送端。
fn saver_tx() -> &'static mpsc::Sender<PathBuf> {
    SAVE_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let spawn = std::thread::Builder::new()
            .name("plugin-store-saver".into())
            .spawn(move || {
                // 发送端被丢掉（进程收尾）时 `recv` 交 Err，这一轮循环自然结束
                while let Ok(first) = rx.recv() {
                    // 300ms 窗口里再来的都并进这一轮；同一份文件只重写一次
                    let mut batch: BTreeSet<PathBuf> = BTreeSet::new();
                    batch.insert(first);
                    while let Ok(more) = rx.recv_timeout(SAVE_DEBOUNCE) {
                        batch.insert(more);
                    }
                    for path in batch {
                        if let Err(e) = flush_path(&path) {
                            tracing::error!("插件存储落盘失败（{}）：{e}", path.display());
                        }
                    }
                }
            });
        if let Err(e) = spawn {
            tracing::error!(
                "插件存储的保存线程起不来（{e}）：本进程的插件数据不会自动落盘，\
                 flush 与插件页会各自问出这句话"
            );
        }
        tx
    })
}

/// 改完之后安排一次去抖落盘；交回"这一次没安排上"的原因。
///
/// **这里不许回头锁 `cell_for(path)`**：调用方 `set` / `delete` / `clear` 正持着同一把
/// `std::sync::Mutex`，线程再锁一次就是自死锁。保存线程起不来（spawn 失败 ⇒ 接收端当场
/// 被丢）那一档原先正是这么写的：第一次 `store.set` 就把界面冻死，而那句"本进程的插件
/// 数据不会自动落盘"永远说不出来。
fn schedule(path: &Path) -> Option<String> {
    schedule_via(saver_tx(), path)
}

/// [`schedule`] 的判定本体：发送端可注入，"收不到"那一档才能单测。
fn schedule_via(tx: &mpsc::Sender<PathBuf>, path: &Path) -> Option<String> {
    match tx.send(path.to_path_buf()) {
        Ok(()) => None,
        Err(e) => {
            // 线程收不到 ⇒ 这次改动只会停在内存里。原因交给调用方留在 last_error 上，
            // 让 flush / 插件页问得出。
            let why =
                format!("插件存储的保存线程收不到信号（{e}）：本次改动不会落盘，重启程序可恢复");
            tracing::error!("{why}");
            Some(why)
        }
    }
}

/// 真要往里存东西了，才把那一格建出来。
///
/// 放在**改动**这一侧而不是落盘那一侧：去抖线程晚 300ms 才动手，如果那之前数据目录被换走
/// 或被清理掉，落盘时再 `create_dir_all` 就等于把已经不存在的那一格重新造出来
/// （门禁的临时目录腿就是这么逮到一次的：测试目录删掉之后又被写回来了）。
/// 现在让它自然地失败 —— 待写标记保住、原因记进 `last_error`，与配置那一头同一口径。
fn ensure_state_dir(stem: &str) {
    let _ = paths::plugin_state_dir(stem);
}

/// 把内存那份原子写到盘上，并更新状态。`Err` 的原因已经同时记进 `last_error`。
fn write_out(cell: &mut Cell, path: &Path) -> Result<(), String> {
    let text = dump(&cell.data)?;
    match crate::config::atomic_write(path, &text) {
        Ok(()) => {
            cell.dirty = false;
            cell.last_error = None;
            Ok(())
        }
        Err(e) => {
            let why = format!("写盘失败（{}）：{e:#}", path.display());
            cell.last_error = Some(why.clone());
            // dirty 保持 true：下一次 flush（或退出前那一轮）还会再试
            Err(why)
        }
    }
}

/// 真正落一次盘：脏才写。`Ok(true)` = 重写了文件，`Ok(false)` = 没有待写的改动。
fn flush_path(path: &Path) -> Result<bool, String> {
    let cell = cell_for(path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    // 盘上那份还没读出来过 ⇒ 内存可能根本是空的，此刻写下去就是覆盖。
    if let Load::Failed(why) = &guard.load {
        return Err(why.clone());
    }
    if !guard.dirty {
        return Ok(false);
    }
    write_out(&mut guard, path)?;
    Ok(true)
}

/// 读一个键。`Ok(None)` 只有一种含义：**这一份读全了，而这个键没写过**。
pub fn get(stem: &str, key: &str) -> Result<Option<Value>, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    Ok(guard.data.get(key).cloned())
}

/// 写一个键。超限时报错并保持原样（不截断、不动已有的键）。
pub fn set(stem: &str, key: &str, value: Value, limits: &Limits) -> Result<(), String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    if key.is_empty() {
        return Err("存储的键不能是空串".to_string());
    }
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    // 先在副本上试：任何一项超限都交 Err，内存里那一份一个字都不动
    let mut trial = guard.data.clone();
    trial.insert(key.to_string(), value);
    let text = dump(&trial)?;
    if trial.len() > limits.max_keys {
        return Err(format!(
            "键数超限：这一份写出去会有 {} 个键，上限 {} 个（config 的 [plugins] store_max_keys）。 \
             本次没有写入，也没有截掉多出来的 —— 记录多了请换地方存",
            trial.len(),
            limits.max_keys
        ));
    }
    if text.len() > limits.max_bytes {
        return Err(format!(
            "容量超限：这一份写出去是 {} 字节，上限 {} 字节（config 的 [plugins] store_max_bytes）。 \
             本次没有写入，也没有截断 —— state.json 是整文件重写，不该用来堆几千条记录",
            text.len(),
            limits.max_bytes
        ));
    }
    guard.data = trial;
    ensure_state_dir(stem);
    guard.dirty = true;
    if let Some(why) = schedule(&path) {
        guard.last_error = Some(why);
    }
    Ok(())
}

/// 删一个键；返回"是不是真删掉了一个"（键不存在 = `false`，不是错误）。
pub fn delete(stem: &str, key: &str) -> Result<bool, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    let removed = guard.data.remove(key).is_some();
    if removed {
        ensure_state_dir(stem);
        guard.dirty = true;
        if let Some(why) = schedule(&path) {
            guard.last_error = Some(why);
        }
    }
    Ok(removed)
}

/// 列全部键值（键有序）。
pub fn list(stem: &str) -> Result<Vec<(String, Value)>, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    Ok(guard
        .data
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect())
}

/// 清空这一份；返回删掉了几个键。
pub fn clear(stem: &str) -> Result<usize, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut guard, &path)?;
    let n = guard.data.len();
    guard.data.clear();
    if n > 0 {
        ensure_state_dir(stem);
        guard.dirty = true;
        if let Some(why) = schedule(&path) {
            guard.last_error = Some(why);
        }
    }
    Ok(n)
}

/// 当场把这一格写到盘上，并交出结局（见模块顶部那句"结局要当场问得出"）。
pub fn flush(stem: &str) -> Result<bool, String> {
    let path = state_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    flush_path(&path)
}

/// 退出前把还有改动的都落一次；交回没写成的那些（调用方决定怎么说）。
pub fn flush_all() -> Vec<String> {
    let pending: Vec<PathBuf> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.iter()
            .filter(|(_, cell)| cell.lock().map(|c| c.dirty).unwrap_or(false))
            .map(|(path, _)| path.clone())
            .collect()
    };
    let mut failed = Vec::new();
    for path in pending {
        if let Err(e) = flush_path(&path) {
            failed.push(format!("{}：{e}", path.display()));
        }
    }
    failed
}

/// 最近一次落盘失败的原因（插件页那一格用）；写成功之后就清了。
pub fn last_error(stem: &str) -> Option<String> {
    let path = state_file(stem)?;
    cell_for(&path)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_error
        .clone()
}

/// 这一份要写出去是多少字节（插件页那一格「占用」）。
///
/// 两种情况交 `None`：读不出来的那格，以及**这个插件从来没写过东西**（文件不在、内存也空）。
/// 后者必须没有读数 —— 空清单序列化出来是 `{}` 两个字节，照实报就成了"它占了 2 B"，
/// 而屏上那一格的本意是"你有没有往里存过东西"（第一版就是这么画的，屏证里三个插件
/// 有两个显示「占用 2 B」，而它们一个字都没存过）。
pub fn used_bytes(stem: &str) -> Option<usize> {
    let path = state_file(stem)?;
    let cell = cell_for(&path);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    if ensure_loaded(&mut guard, &path).is_err() {
        return None;
    }
    if guard.data.is_empty() && !guard.dirty {
        return None;
    }
    Some(dump(&guard.data).unwrap_or_default().len())
}

#[cfg(test)]
mod tests;
