//! 插件管理器：扫描、加载、卸载、热重载。
//!
//! 设计约束：mlua 的 `Lua` 不是 Send（含 Rc），因此所有 Lua 操作必须在
//! 同一线程（GUI 主线程）执行。`PluginManager` 不跨线程共享，直接在
//! GUI 线程持有。热重载检测线程只扫描文件并发送"重载请求"到 channel，
//! 由 GUI 线程调用 `poll_reload_requests()` 实际执行重载。
//!
//! ⚠ 这半条链曾经**没人在生产里跑**：调用方原是旧桌面端的那条热重载，它随 WebView 一起
//! 删了，原生端到今天才接上（`desktop-native/src/main.rs`：管理器建起来时 `enable_hot_reload`，
//! 100ms 那一拍 `poll_reload_requests`）。接上之前的症状是改 `.lua` 要重启才生效、
//! 删 `.lua` 也要重启才停。
//!
//! 一条边界要说清：热重载只管**已经在跑的**那些。新扔进目录的 `.lua` 不在实例表里，
//! `reload_plugin` 找不到键就返回 false（见它的注释），所以它要等下一次进插件页或重启才加载 ——
//! 「自动把目录里每个陌生脚本装进 VM」不是这一条链的承诺。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::SystemTime;

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, VmState};

use crate::config::FocusFlowConfig;
use crate::db;
use crate::paths;
use crate::plugins::host;
use crate::plugins::package;
use crate::plugins::permissions;
use crate::plugins::plugin_events;
use crate::plugins::plugin_health;
use crate::plugins::plugin_refresh;
use crate::plugins::plugin_store;
use crate::plugins::plugin_timers;
use crate::plugins::resources;
use crate::plugins::PluginView;

/// 按键增量的取件口：写线程（或任何不能碰 Lua 的线程）只管往里并，GUI 线程一拍取一次。
///
/// 为什么要有这么一格：`Lua` 不是 Send，插件的 VM 只能在 GUI 线程上跑（模块顶部那条约束）。
/// 攒批那一头要"出锁再进 Lua"，唯一诚实的做法就是它只交出批，进 VM 的那一跳留在取件侧。
/// 尺寸上界是"这段时间里出现过几种键名"（同名相加），不是按键次数 —— 它不会随打字速度长。
static KEY_BATCH_QUEUE: std::sync::Mutex<Vec<(String, i64)>> = std::sync::Mutex::new(Vec::new());

/// 把一批按键增量并进取件口（同名相加，非正数的增量不算）。
pub fn queue_key_batch(pairs: Vec<(String, i64)>) {
    let mut q = KEY_BATCH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    for (name, n) in pairs {
        if n <= 0 {
            continue;
        }
        match q.iter_mut().find(|(k, _)| *k == name) {
            Some((_, have)) => *have += n,
            None => q.push((name, n)),
        }
    }
}

/// 取件：一次拿走全部。调用方（GUI 线程）负责在没人收的时候放回去。
pub fn take_key_batches() -> Vec<(String, i64)> {
    let mut q = KEY_BATCH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *q)
}

/// 加载时读到的插件元数据：清单 + 宿主要知道的两个钩子存在性。
struct PluginMeta {
    manifest: PluginManifest,
    has_init: bool,
    has_view: bool,
}

/// 插件信息。
/// 「坏」那一档的窗口：最近 50 次里 3 次失败 ⇒ 停掉**那一条路线**，不是整个插件。
///
/// 为什么按路线而不是整个插件：视图、按键批次、定时/事件三条路各有各的受害者。
/// 按键钩子每次都抛错时，把整个插件卸掉会连面板一起没收；只停按键那一路，
/// 用户还能看视图、点按钮，页面上也写着是哪一路停了。`on_action` / `set_field`
/// 是用户点出来的一次调用，失败当场返回给点它的那个人，不设窗口。
const FAIL_WINDOW: usize = 50;
const FAIL_TRIPS: usize = 3;

/// 一条路线的失败窗。`record` 在第 3 次失败落进来的那一刻交回 true（只交回一次）。
#[derive(Default)]
struct RouteBreaker {
    outcomes: std::collections::VecDeque<bool>,
    stopped: Option<String>,
}

impl RouteBreaker {
    fn record(&mut self, failed: bool) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        while self.outcomes.len() >= FAIL_WINDOW {
            self.outcomes.pop_front();
        }
        self.outcomes.push_back(failed);
        if self.outcomes.iter().filter(|failed| **failed).count() >= FAIL_TRIPS {
            // 先占位，调用方紧接着用 `stop_with` 填那句原因；中间没有可观察的窗口
            // （同一线程、同一次调用里）。
            self.stopped = Some(String::new());
            return true;
        }
        false
    }

    fn stop_with(&mut self, why: String) {
        self.stopped = Some(why);
    }

    fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }
}

pub struct PluginInfo {
    /// 脚本自己声明的那份清单（加载时经 `read_meta` 折叠）
    pub manifest: PluginManifest,
    pub file_path: PathBuf,
    pub file_mtime: Option<SystemTime>,
    pub loaded: bool,
    pub error: Option<String>,
    /// 这一条出自哪一处目录 = 它的身份，决定它看见哪一组宿主 API（3.4）。
    ///
    /// 也是热重载的必需项：重载走的是"按已加载的那份文件重读一遍"，手上只有展示名/文件名，
    /// 若不在这里留住来源，重载一次就把内置专属 API 还给用户插件 —— 屏上什么都正常，
    /// 而边界只在下一次重载之前有效。
    pub source: PluginSource,
    /// 授权这一头的结论（插件页念这一句，方案 3.7「未授权不是拒绝加载，而是照常加载」）
    pub authorization: permissions::Authorization,
    /// 运行时那道闸（免授权的那一档也有一份，只是恒放行）：
    /// 用户点「授权」要能**当场翻开**这一份，而不是要求重新加载一次插件。
    pub gate: Arc<permissions::Gate>,
    /// 插件 Lua 环境（仅 GUI 线程访问）
    pub lua: Option<Lua>,
    /// 插件声明的视图（get_view() 结果缓存）
    pub view: Option<PluginView>,
    /// 三条路线各自的失败窗（3.9「坏」那一档，按路线分开）。
    view_route: RouteBreaker,
    key_route: RouteBreaker,
    event_route: RouteBreaker,
}

/// 插件出自哪一处目录，即它的**身份**。
///
/// 身份由位置决定，不由脚本自己写的常量决定（见 `docs/plugin-system-rework-plan.md` 3.1）：
/// 允许脚本写 `PLUGIN_KIND = "builtin"` 来免授权，权限模型第一天就失效。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginSource {
    /// `app_dir/plugins/builtin/`：随包发布的内置模块。
    Builtin,
    /// `data_dir/plugins/`：用户自己装的脚本插件。
    User,
    /// `[plugins] legacy_layout = true` 那条回滚分支里唯一被扫的旧目录（平铺的 `app_dir/plugins/`）。
    /// 这个变体只服务回滚，开关删掉时一起删。
    Legacy,
}

impl PluginSource {
    /// 给日志用的一行名字（启动那一行要说清两处各拿到几个）。
    fn label(self) -> &'static str {
        match self {
            Self::Builtin => "内置",
            Self::User => "用户",
            Self::Legacy => "旧目录",
        }
    }
}

/// 一处目录里扫到的一个插件文件（[`PluginManager::discover`] 的返回项）。
#[derive(Debug)]
pub struct Discovered {
    pub path: PathBuf,
    pub source: PluginSource,
}

/// 插件活多久（方案 3.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PluginLifecycle {
    /// 缺省：只在面板被打开时用到它。
    #[default]
    Panel,
    /// 常驻：面板关了也要继续收宿主投递（内置模块全是这一档 —— 番茄钟靠按键批次累计键数，
    /// 随面板卸载就断统计）。
    Always,
}

impl PluginLifecycle {
    /// 脚本里写的那个词。
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Always => "always",
        }
    }

    /// 插件页那一格的话。
    pub fn label(self) -> &'static str {
        match self {
            Self::Panel => "面板",
            Self::Always => "常驻",
        }
    }

    /// 只认 `panel` / `always` 这两个词，拼错的折回缺省档并由调用方出声。
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "panel" => Some(Self::Panel),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// 清单里那几个字段的缺省值（方案 3.3：v1 老插件什么都不写也是这套）。
const DEFAULT_PLUGIN_API: u32 = 1;

/// 本宿主认得上去的最高能力版本（方案 3.10：宿主支持 `1..=2`）。
///
/// 两个读者念同一个数：加载侧 [`PluginManager::load_plugin`] 那一道门（比它高就在执行脚本之前拒绝，
/// 并把这句话留在插件页那一行）与校验器（[`super::validate`]，让作者不用跑到运行时才知道）。
/// 升版本时必须当场回答这两处各自要不要跟着动 —— 只动一处的症状是"校验器放行、加载拒绝"。
pub const MAX_SUPPORTED_PLUGIN_API: u32 = 3;

/// 同时加载的常驻插件上限（方案 3.11 那张表：128 MB 总账 ÷ 16 MB 单插件上限 = 8）。
///
/// 为什么是"按启用顺序取前 8 个、其余标待加载"而不是静默丢掉：常驻插件是一份 VM 加一条
/// 可能存在的后台线程，装十个就是十份。页面上要看得见是谁被挤掉、为什么，
/// 以及要给得出路（先停用别的常驻插件）。
pub const MAX_ALWAYS_PLUGINS: usize = 8;

/// `PLUGIN_MIN_APP` 门槛：当前版本是否满足要求。`None` = 这个值读不懂（按不限处理，
/// 由调用方出声）。
fn min_app_satisfied(required: &str, current: &str) -> Option<bool> {
    Some(parse_version_triplet(required)? <= parse_version_triplet(current)?)
}

/// 三段数字版本（`1` / `1.2` / `1.2.3`）；多一段或含非数字都算读不懂。
fn parse_version_triplet(raw: &str) -> Option<(u32, u32, u32)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// 这一条实际按哪一档活着。
///
/// 内置模块**由位置强制**常驻，用户装的认自己写的 `PLUGIN_LIFECYCLE`。两条都不看脚本里
/// 写的 `PLUGIN_KIND` —— 身份由位置说一次（3.1），这里只把那份身份翻译成存活档位。
/// 强制的那一半的理由：随包模块都靠宿主持续投递（番茄钟累计每个番茄的键数、定时任务到点
/// 触发），让脚本自己写 `panel` 就等于让一次升级把统计打断。
pub fn lifecycle_of(source: PluginSource, manifest: &PluginManifest) -> PluginLifecycle {
    if source == PluginSource::Builtin {
        PluginLifecycle::Always
    } else {
        manifest.lifecycle
    }
}

/// 一个脚本插件在文件顶层声明的清单（方案 3.3 的那 9 个字段）。
///
/// **两处生产、一份折叠**：`scan_meta_source`（纯文本，不执行代码）与 `read_meta`
/// （执行顶层代码后读全局）各自取到原始声明，折叠规则只在 `build_manifest` 一份。
/// 插件页那一行的身份来自前者，加载后的那一份来自后者；两边口径不同就是"同一个插件画出
/// 两张脸"—— 本文件对 `PLUGIN_NAME` 早就为这件事钉过判据（见 `scan_meta` 的说明），
/// 这 5 个新字段同理，所以合进同一个结构，让"两处等值"能整体断言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    /// 展示名（`PLUGIN_NAME`，缺省 = 文件名）
    pub name: String,
    /// 简介（`PLUGIN_DESC`，缺省空）
    pub desc: String,
    /// 版本（`PLUGIN_VERSION`，缺省 `1.0`）
    pub version: String,
    /// 作者（`PLUGIN_AUTHOR`，缺省空）
    pub author: String,
    /// 能力版本（`PLUGIN_API`，缺省 1）
    pub api: u32,
    /// 声明的能力名（`PLUGIN_PERMISSIONS`，已排序去重；将来授权哈希绑这一份）
    pub permissions: Vec<String>,
    /// 面板自刷间隔（`PLUGIN_REFRESH_MS`，缺省 0 = 只在动作后刷新）
    pub refresh_ms: u64,
    /// 存活档位（`PLUGIN_LIFECYCLE`，缺省 [`PluginLifecycle::Panel`]）
    pub lifecycle: PluginLifecycle,
    /// 要求的最低程序版本（`PLUGIN_MIN_APP`，缺省空 = 不限）
    pub min_app: String,
}

impl Default for PluginManifest {
    fn default() -> Self {
        PluginManifest {
            name: String::new(),
            desc: String::new(),
            version: "1.0".to_string(),
            author: String::new(),
            api: DEFAULT_PLUGIN_API,
            permissions: Vec::new(),
            refresh_ms: 0,
            lifecycle: PluginLifecycle::default(),
            min_app: String::new(),
        }
    }
}

/// 两侧各自的"原始声明读数"：取法不同（文本扫描 / Lua 全局），折叠前必须长得一样。
///
/// `None` = 脚本没声明这一项（折成缺省值），不是"声明了但读坏了"。
///
/// 这份原始读数对校验器（[`super::validate`]）也是输入：它要说的正是"写了但会被折掉"
/// 那一类，折叠之后就问不出来了。
#[derive(Debug, Clone)]
pub(crate) struct DeclaredFields {
    /// 展示名已经带上各自的缺省（文件名），因为两处缺省来源相同、不必再折一次
    pub(crate) name: String,
    pub(crate) desc: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) author: Option<String>,
    pub(crate) api: Option<i64>,
    pub(crate) permissions: Option<Vec<String>>,
    pub(crate) refresh_ms: Option<i64>,
    pub(crate) lifecycle: Option<String>,
    pub(crate) min_app: Option<String>,
    /// 出声时自报家门的那一句（「扫描 x.lua」/「加载 x.lua」），一条规则两处报
    pub(crate) where_: String,
}

/// 文本侧的原始声明读数：`scan_meta_source` 与校验器（[`super::validate`]）共用这一份取法。
///
/// 立它的原因是"复用同一套解析器"这句要求本身：校验器若自己再抄一遍"`KEY = 值` 怎么算
/// 顶层赋值"，两侧就会对同一份文件给出不同的读数 —— 作者按校验器的话改完，加载侧照旧折。
/// 抹注释、只认第 0 列、`local` 不算全局这些规矩全在 [`strip_lua_non_code`] 与
/// [`top_level_string_assign`] / [`top_level_int_assign`] / [`top_level_table_strings`] 里，
/// 这里只负责把它们按九个字段各调一次。
pub(crate) fn declared_fields(text: &str, stem: &str, where_: &str) -> DeclaredFields {
    let code = strip_lua_non_code(text);
    let field = |key: &str| -> Option<String> {
        code.lines()
            .find_map(|line| top_level_string_assign(line, key))
    };
    let number = |key: &str| -> Option<i64> {
        code.lines()
            .find_map(|line| top_level_int_assign(line, key))
    };
    DeclaredFields {
        name: field("PLUGIN_NAME").unwrap_or_else(|| stem.to_string()),
        desc: field("PLUGIN_DESC"),
        version: field("PLUGIN_VERSION"),
        author: field("PLUGIN_AUTHOR"),
        api: number("PLUGIN_API"),
        permissions: top_level_table_strings(&code, "PLUGIN_PERMISSIONS"),
        refresh_ms: number("PLUGIN_REFRESH_MS"),
        lifecycle: field("PLUGIN_LIFECYCLE"),
        min_app: field("PLUGIN_MIN_APP"),
        where_: where_.to_string(),
    }
}

/// 把原始声明折成一份清单：缺省值与非法值的折叠**只有这一份**。
///
/// 非法值（`PLUGIN_API = 0`、`PLUGIN_REFRESH_MS = -5`、`PLUGIN_LIFECYCLE = "Always"`）
/// 一律折回缺省档并出声一次：静默折叠的症状是"作者写了却像没写"，而这一族缺陷
/// 在本仓已经修过两次（把"读不出来"印成"没有"）。
pub(crate) fn build_manifest(raw: DeclaredFields) -> PluginManifest {
    let where_ = raw.where_.as_str();
    let api = match raw.api {
        Some(n) if (1..=u32::MAX as i64).contains(&n) => n as u32,
        Some(n) => {
            tracing::warn!(
                "{where_} 的 PLUGIN_API = {n} 不是一个正整数，按缺省 {DEFAULT_PLUGIN_API} 走"
            );
            DEFAULT_PLUGIN_API
        }
        None => DEFAULT_PLUGIN_API,
    };
    let refresh_ms = match raw.refresh_ms {
        // 非负就行：`u64::MAX as i64` 是 -1，拿它当上界会把每一个合法值都折回缺省
        // （第一版就是这么红的 —— 写夹具的人看不出错，只有断言看得出）。
        Some(n) if n >= 0 => n as u64,
        Some(n) => {
            tracing::warn!("{where_} 的 PLUGIN_REFRESH_MS = {n} 不是一个非负整数，按缺省 0（只在动作后刷新）走");
            0
        }
        None => 0,
    };
    let lifecycle = match raw.lifecycle.as_deref() {
        None => PluginLifecycle::default(),
        Some(word) => PluginLifecycle::parse(word).unwrap_or_else(|| {
            tracing::warn!(
                "{where_} 的 PLUGIN_LIFECYCLE = \"{word}\" 认不出来（只认 panel / always），\
                 按缺省 {} 走",
                PluginLifecycle::default().keyword()
            );
            PluginLifecycle::default()
        }),
    };
    let mut permissions = raw.permissions.unwrap_or_default();
    permissions.sort();
    permissions.dedup();
    PluginManifest {
        name: raw.name,
        desc: raw.desc.unwrap_or_default(),
        version: raw.version.unwrap_or_else(|| "1.0".to_string()),
        author: raw.author.unwrap_or_default(),
        api,
        permissions,
        refresh_ms,
        lifecycle,
        min_app: raw.min_app.unwrap_or_default().trim().to_string(),
    }
}

/// 目录中发现的插件（含已停用的），供插件管理页展示。
#[derive(Debug)]
pub struct DiscoveredPlugin {
    /// 清单：展示名、简介、版本、作者 + 方案 3.3 新加的 5 个声明字段。
    ///
    /// 已加载的取 `read_meta` 那一份，未加载的取 `scan_meta_source` 那一份 ——
    /// 两条路的折叠共用 `build_manifest`，所以同一份文件在两处只会有一张脸
    /// （`manifest_scan_and_load_agree_on_one_manifest` 钉这条）。
    pub manifest: PluginManifest,
    /// 文件名（不含扩展名）：启用状态的持久化标识，插件改名不影响配置
    pub file: String,
    pub enabled: bool,
    /// 当前是否已加载进内存
    pub loaded: bool,
    /// 加载错误信息（启用但加载失败时展示）
    pub error: Option<String>,
    /// 出自哪一处目录 = 它是内置模块还是用户装的插件。
    ///
    /// 今天的读者有两个：启动那一行日志（`load_all`）与插件页的两栏分组；
    /// [`Self::lifecycle`] 也按它决定内置要不要强制常驻。
    pub source: PluginSource,
    /// 授权这一头的结论（页面念这一句，并按它决定给不给「授权」那颗按钮）。
    ///
    /// 已加载的那一条取加载时算好的那一份，未加载的按同一份规则现读一次文件算 ——
    /// 两处必须同一句话，否则同一份文件在页面上会有两张脸（本仓为 `PLUGIN_NAME`
    /// 那件事钉过同一条判据）。
    pub authorization: permissions::Authorization,
    /// 这一格的面板是不是被降频了（方案 3.9：慢熔断之后页面要标「该插件较慢」）。
    ///
    /// 只有打开过面板、且攒够样本的那一份才可能是真；没加载的一律 `false`
    /// —— 「这一页从来没跑过」与「它跑得慢」是两种话，不许折成同一句。
    pub slow: bool,
    /// 这一格**为什么没活着**（`panel` 那一档在等面板打开、常驻额度已满时排在本轮之外）。
    ///
    /// 方案 16 那条底线：所有失败都要在插件页留下原因，不许出现"未加载而什么都没说"。
    /// 这一格与 `error` 分开的理由也一样：`error` 说的是"试过了、坏了"，而这里是"故意没试"。
    pub note: Option<String>,
}

impl DiscoveredPlugin {
    /// 这一条实际该按哪一档活着：内置模块**由位置强制**常驻，用户装的认自己写的。
    ///
    /// 为什么内置不许自己说不：随包的模块都靠宿主持续投递（番茄钟累计每个番茄的键数、
    /// 定时任务到点触发），将来「面板关掉就卸载」真落地时，让脚本自己写 `panel`
    /// 就等于让一次升级把统计打断。反过来，强制也不看脚本里写了什么 `PLUGIN_KIND`
    /// —— 身份由位置说一次（3.1），这里只是把那份身份翻译成存活档位。
    pub fn lifecycle(&self) -> PluginLifecycle {
        lifecycle_of(self.source, &self.manifest)
    }
}

/// 随包内置模块的文件名白名单。
///
/// 迁移旧平铺目录时用它把「随包的内置模块」与「用户自己装的第三方脚本」分开：白名单里的
/// 名字由 `plugins/builtin/` 那一份提供（随包发布、升级覆盖），旧目录里的同名残留**不搬进
/// 数据目录** —— 搬过去就变成两条同 stem 的清单条目，而"用户改过的内置脚本从此以用户插件
/// 的身份活着"也与「升级覆盖内置脚本」这条既有行为相反。
const BUILTIN_PLUGIN_STEMS: &[&str] = &[
    "accounting_plugin",
    "pomodoro_plugin",
    "scheduler_plugin",
    "edge_history_plugin",
    "stats_overview",
];

/// 迁移标记的文件名，落在数据目录那一侧（`data/plugins/.migrated`）。
const MIGRATION_MARKER: &str = ".migrated";

/// 「同一件事本进程只说一次」的登记处。
///
/// 为什么需要它：`discover()` 不是只在启动跑一次，插件页开着时每秒重扫一遍。迁移这件事
/// 里的冲突、失败、旧目录残留都是**盘上的稳定状态**，每秒说一次就把日志刷满，而一次说清
/// 才是有用的那条。按完整路径记，用例之间各用各的临时目录，互不吃对方的登记。
static NOTICED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// 这个键第一次出现时返回 `true`（该出声），之后返回 `false`（说过就别再刷）。
fn notice_once(key: &str) -> bool {
    let slot = NOTICED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    slot.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_string())
}

/// 旧平铺目录搬进数据目录的一轮结果（`migrate_legacy_plugins` 交回，由调用方决定怎么说）。
#[derive(Debug, Default, PartialEq, Eq)]
struct MigrationReport {
    /// 这一轮复制成功的文件名（不带 `.lua`）
    copied: Vec<String>,
    /// 数据目录已有同名文件 ⇒ 不动它，以数据目录那份为准
    conflicts: Vec<String>,
    /// 白名单里的内置名字：由 `plugins/builtin/` 提供，不搬
    builtin_kept: Vec<String>,
    /// 复制失败的文件名 + 原因
    failed: Vec<(String, String)>,
    /// 旧目录读不出来的原因（`None` = 读得动，含"目录本来就不存在"）
    unreadable: Option<String>,
}

/// 每个插件 VM 的内存上限（MB）。**唯一出处**：装载 VM 的那一处与插件页顶上那一行都读这里。
///
/// 上限要夹：`memory_limit_mb` 来自可以手改的 config.ini，天文数字会在
/// `* 1024 * 1024` 处溢出成 0（release 不做溢出检查），于是 `set_memory_limit(0)`
/// —— 每个插件立刻 MemoryError；0 或负数同样等于别的意思。4096 MB 之外没有合理用途。
/// 页面若自己 `parse` 原始值，就会出现"屏上说 999999 MB、VM 实际 4096"那种两套账。
pub fn memory_limit_mb(config: &FocusFlowConfig) -> usize {
    config
        .get_int("plugins", "memory_limit_mb", 16)
        .clamp(1, 4096) as usize
}

/// 插件管理器（GUI 线程专用，不跨线程共享）。
pub struct PluginManager {
    config: &'static FocusFlowConfig,
    db: Arc<db::Database>,
    plugins: HashMap<String, PluginInfo>,
    /// 热重载停止标志
    stop_event: Arc<AtomicBool>,
    /// 热重载检测线程句柄
    hot_reload_thread: Option<std::thread::JoinHandle<()>>,
    /// 加载失败过的插件（按文件名记下最后一次错误）：
    /// 失败的文件不在 `plugins` 里，不另记一笔的话插件页就只能显示"没加载、也没原因"。
    load_errors: HashMap<String, String>,
    /// 重载请求接收端（GUI 线程 poll）
    reload_rx: mpsc::Receiver<String>,
    /// 重载请求发送端（检测线程用）
    reload_tx: mpsc::Sender<String>,
    /// 每个**打开过面板**的插件一份刷新账本（键 = 展示名，与 `plugins` 同键）。
    ///
    /// 为什么按展示名而不是文件名：面板那侧唯一拿得到的就是名字（`open_plugin_view(name)`），
    /// 而这一格账本只为"这一页现在该不该重算"服务。
    plans: HashMap<String, plugin_refresh::Cadence>,
    /// 被分流出去、这一轮**故意没加载**的插件：文件名 → 那句原因。
    ///
    /// 两个来源：`panel` 那一档等面板打开、常驻额度满了的排在本轮之外。
    /// 这一格必须有，否则插件页上"已启用、未加载"与"加载失败"之外会多出第三种安静 ——
    /// 用户只能猜。它不参与判重，只给页面念一句话。
    pending: HashMap<String, String>,
}

impl Drop for PluginManager {
    fn drop(&mut self) {
        // 停止热重载线程，避免退出后仍扫描
        self.stop_event.store(true, Ordering::SeqCst);
        if let Some(handle) = self.hot_reload_thread.take() {
            let _ = handle.join();
        }
        // 卸载所有插件（调用 cleanup，释放 Lua 环境）
        let names: Vec<String> = self.plugins.keys().cloned().collect();
        for name in names {
            self.unload_plugin(&name);
        }
    }
}

/// `[plugins] instruction_limit` 没写或写成 0 时用的默认预算（条 Lua 指令 / 每次调用）。
const DEFAULT_INSTRUCTION_LIMIT: i64 = 10_000_000;

/// 上面那个默认值允许被配置抬到多高；再高就是笔误，按笔误处理（见
/// [`instruction_budget_from`]）。
const MAX_INSTRUCTION_LIMIT: i64 = 100_000_000;

/// `instruction_limit` 的取值口径：**笔误不许等于"没有上限"**。
///
/// 旧写法把配置值一律夹到 `u32::MAX` 封顶（0 到最大之间全收），于是多敲一个 0（
/// `instruction_limit = 999999999999`）被夹成 42.9 亿 —— 而 `every_nth_instruction` 的语义是"跑满这么多条
/// Lua 指令才查一次钩子"，一次 UI 调用里根本到不了第二次检查，
/// `while true do end` 照旧把主线程冻死；隔壁 `apply_lua_limits` 里那句
/// 「防 `while true do end` 冻结主线程」的注释就此变成一句空话。
/// 同一把尺子在 `memory_limit_mb` 那一处是**回落到默认值**（超出按笔误），
/// 这一处却往上夹到最大 —— 两处不同、而且错的偏偏是危险的那一边。
fn instruction_budget_from(cfg_value: i64) -> u32 {
    match cfg_value {
        v if v <= 0 => DEFAULT_INSTRUCTION_LIMIT as u32,
        v if v > MAX_INSTRUCTION_LIMIT => DEFAULT_INSTRUCTION_LIMIT as u32,
        v => v as u32,
    }
}

/// 控件表允许的最大嵌套层数（见 `parse_widget`）。
const MAX_WIDGET_DEPTH: u32 = 32;

/// 「这一轮没列出这个插件文件名」的两种原因要分开说。
///
/// 走到这里时目录已经**读全了**（`discover()` 读不出目录会直接交 Err，`set_enabled`
/// 在它那一步就返回，不会落到这句话），所以"列表里没有"只剩盘上真没有这个名字、
/// 或这一瞬间目录被换成另一份两种可能。带路径分隔或 `..` 的名字**不走存在性检查**：
/// 那是把这里变成"文件存在预言机"，而这个 crate 的插件表本就是外部数据
/// （沙箱那段的注释防的就是这类通道）。
///
/// `dirs` 是这一轮真正被扫的那几处（内置 + 数据目录，回滚开关打开时只有旧目录一处）：
/// 只问其中一处的话，另一处明明有这个名字的文件会被说成「插件文件不存在」。
fn missing_plugin_reason(dirs: &[PathBuf], stem: &str) -> String {
    let simple =
        !stem.is_empty() && !stem.contains('/') && !stem.contains('\\') && !stem.contains("..");
    if simple && dirs.iter().any(|d| d.join(format!("{stem}.lua")).is_file()) {
        return format!("插件目录这一轮没扫到 {stem}（目录被占用或正在整份替换），请再试一次");
    }
    format!("插件文件不存在: {stem}")
}

/// 把旧版平铺在 `app_dir/plugins/` 的用户插件搬进数据目录（runbook 12.2 的前三条）。
///
/// 四条纪律，一条都不能少：
/// · **只复制、不移动**：旧目录的原件全留。它是回滚的退路 —— `[plugins] legacy_layout = true`
///   只认旧目录，搬走等于把那条开关变成"请重新下载一遍插件"。
/// · **同名不覆盖**：数据目录那一份赢。用户已经在新目录放过同名文件，那才是他要跑的。
/// · **复制失败只记 error、不阻塞**：权限不足、文件被占用、磁盘满都只让那一个文件留在原地。
///   把"搬不动"变成"起不来"是不可逆操作里最糟的一种错法。
/// · 白名单里的内置名字不搬（见 [`BUILTIN_PLUGIN_STEMS`]），由 `plugins/builtin/` 那份提供。
///
/// 两个目录都是参数（不读进程全局）：用例按路径钉每一条纪律，别的用例换过一次 `app_dir`
/// 就不该影响这里。`NotFound` 算"旧目录里什么都没有"，与 [`list_plugin_files`] 同一个口径。
fn migrate_legacy_plugins(legacy_dir: &Path, user_dir: &Path) -> MigrationReport {
    let mut report = MigrationReport::default();
    let files = match list_plugin_files(legacy_dir) {
        Ok(files) => files,
        Err(e) => {
            report.unreadable = Some(e);
            return report;
        }
    };
    for path in files {
        let stem = PluginManager::stem_of(&path);
        if BUILTIN_PLUGIN_STEMS.contains(&stem.as_str()) {
            report.builtin_kept.push(stem);
            continue;
        }
        let dst = user_dir.join(path.file_name().unwrap_or_default());
        if dst.exists() {
            report.conflicts.push(stem);
            continue;
        }
        // 目标目录还没建（全新安装、或上一轮没走到这里）：建不出来的原因交给下面的 copy 报，
        // 不在这里单独分一支 —— 那一支的结局同样是"没搬动，只记 error"。
        match std::fs::copy(&path, &dst) {
            Ok(_) => report.copied.push(stem),
            Err(e) => report.failed.push((stem, e.to_string())),
        }
    }
    report
}

/// 跑一轮迁移并把结局说干净（`discover()` 的新布局分支调用；它自己不报错也不让谁报错）。
///
/// 标记（12.2 第 4 步）写在数据目录那一侧，语义是「已经搬过一轮」：搬成功之后不再重搬。
/// 这里刻意**照旧每轮读一次旧目录**，因为今天装插件的唯一办法就是往目录里扔文件 ——
/// 但标记存在时只**通报**"旧目录里有一份数据目录没有的名字"，不再复制：否则用户从数据目录
/// 删掉一个单文件插件（它没有卸载按钮），下一轮扫描就会被旧目录那份搬回来，删不掉。
fn run_legacy_migration(legacy_dir: &Path, user_dir: &Path) {
    let migrated = user_dir.join(MIGRATION_MARKER);
    let already = migrated.is_file();
    let report = if already {
        MigrationReport::default()
    } else {
        migrate_legacy_plugins(legacy_dir, user_dir)
    };

    if let Some(e) = &report.unreadable {
        // 旧目录读不出来不影响新布局：内置在程序目录、用户在数据目录，两处都不靠它。
        tracing::error!("{e}；旧目录这一轮搬不动也不影响加载（回滚开关才读它）");
        return;
    }
    for (stem, e) in &report.failed {
        tracing::error!(
            "旧插件没搬进数据目录（{stem}）：{e} —— 原件留在 {}，本次继续用数据目录那份清单，\
             不阻塞启动",
            legacy_dir.display()
        );
    }
    for stem in &report.conflicts {
        if notice_once(&format!("conflict:{}", stem)) {
            tracing::warn!(
                "旧目录与数据目录各有一份 {stem}：不动数据目录那份（以它为准），\
                 {} 里的同名原件保留不覆盖",
                legacy_dir.display()
            );
        }
    }
    for stem in &report.builtin_kept {
        if notice_once(&format!("builtin:{}", stem)) {
            tracing::info!(
                "{stem} 是内置模块，由 {} 那一份提供，不搬进数据目录",
                legacy_dir.display()
            );
        }
    }
    if !report.copied.is_empty() && !already {
        // 标记只在"这一轮真的搬了东西"之后写：一次都没搬成（全新安装、旧目录本来就空）
        // 留着它没有意义，下一次启动该照样看见用户新扔进来的文件。
        if let Err(e) = std::fs::write(&migrated, b"legacy plugins copied\n") {
            tracing::warn!(
                "迁移标记写不进去（{}）：{e} —— 下次启动会重搬一轮，同名不覆盖，无害",
                migrated.display()
            );
        }
        tracing::info!(
            "旧目录的 {} 个用户插件已复制到数据目录（原件没动）：{}",
            report.copied.len(),
            report.copied.join(", ")
        );
    }
    if already {
        // 搬过一轮之后，旧目录里再出现"数据目录没有的"名字 = 用户往一个不再被扫的目录里
        // 扔了文件。不说出来的话，症状就是"我放了插件但插件页没有"。
        let user_stems: Vec<String> = list_plugin_files(user_dir)
            .unwrap_or_default()
            .iter()
            .map(|p| PluginManager::stem_of(p))
            .collect();
        for stem in list_plugin_files(legacy_dir)
            .unwrap_or_default()
            .iter()
            .map(|p| PluginManager::stem_of(p))
            .filter(|s| !BUILTIN_PLUGIN_STEMS.contains(&s.as_str()))
            .filter(|s| !user_stems.iter().any(|u| u == s))
        {
            if notice_once(&format!("stale:{stem}")) {
                tracing::warn!(
                    "{stem}.lua 只在旧目录 {} 里，而迁移标记已在（不再重搬）：\
                     把它复制到 {}，或删掉 {} 让下次启动重搬一轮",
                    legacy_dir.display(),
                    user_dir.display(),
                    migrated.display()
                );
            }
        }
    }
}

/// 路径上最深的那一格存在、但它不是目录 ⇒ 这个"不存在"的目录是被**文件堵住**的。
///
/// `read_dir` 对两种情况都报 `NotFound`：父级整条不存在（全新安装，真的一个插件都没有），
/// 以及父级里有一格是普通文件（`app_dir/plugins` 被建成同名文件，它底下的 `builtin/`
/// 就取不到了）。后者的症状是"5 个插件全在盘上，插件页却写着暂无插件" ——
/// 把它折成空清单正是这套护栏当初要修的那件事。
fn blocked_by_a_file(dir: &Path) -> bool {
    dir.ancestors()
        .take_while(|p| p.parent().is_some())
        .find(|p| p.try_exists().unwrap_or(false))
        .map(|p| !p.is_dir())
        .unwrap_or(false)
}

/// 读一个插件目录，回 `(排序后的 .lua 清单)`，或者**这个目录读不出来的原因**。
///
/// 三种结局要分开：
/// · 读得动 ⇒ `Ok(清单)`，哪怕清单是空的（那就是"目录里真没有插件"）；
/// · `NotFound` 且路径上没有被文件堵住 ⇒ `Ok(空)`：整个目录不存在就是"一个插件都没有"，
///   全新安装是这个形状，把它报成错误会让第一次打开插件页的人看见一句红字"读不出来"；
/// · 其余错误码，或 `NotFound` 但被一格普通文件堵住 ⇒ `Err(带上路径与原因)`：
///   `plugins` 被建成同名文件、整份放在断线的网盘上、移动盘休眠、杀软首扫握着句柄、
///   构建脚本正在整份替换目录 —— 这些时候盘上**有**插件，
///   把它们折成空清单就是谎报"暂无插件"。
///
/// 单独收一个 `dir` 参数（而不是挂在 `&self` 上）是为了让三种结局都能被用例直接按路径钉住：
/// `plugins_dir()` 走的是进程全局的 app_dir，别的用例换过一次就会漂。
/// 插件目录里的源文件：单文件 `.lua` 与安装进来的 `.zip` 包都算（P2 第 16 步）。
///
/// 包里那份 `plugin.lua` 不在这一层展开：磁盘上的一格插件**就是一个文件**，
/// stem 仍然是文件名 —— 加载时才去包里取脚本（见 `package::read_script`）。
fn list_plugin_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => {
            let paths = entries.map(|entry| entry.map(|e| e.path()));
            match plugin_files_from_paths(paths) {
                Ok(files) => files,
                Err(why) => {
                    return Err(format!(
                        "插件目录（{}）：{why} —— 这不是「没有插件」，也不能据此判某个插件被删",
                        dir.display()
                    ))
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !blocked_by_a_file(dir) => {
            return Ok(Vec::new())
        }
        Err(e) => {
            return Err(format!(
                "插件目录读不出来（{}）：{e} —— 这不是「没有插件」",
                dir.display()
            ))
        }
    };
    files.sort();
    Ok(files)
}

/// 目录条目 → 插件源文件清单。**任何一条列不出来都让整份清单失败**。
///
/// 旧写法 `entries.flatten()` 把枚举错误静默跳过：清单少一项，管理器就会把那个
/// 插件判成「文件已删除」而卸载它，插件页也只是少一行 —— 与上面 `list_plugin_files`
/// 文档里"读不出来 ≠ 没有插件"同一条后果。做成收路径的纯函数，好让脚本化迭代器
/// 直接钉住那一支。
fn plugin_files_from_paths(
    entries: impl Iterator<Item = std::io::Result<PathBuf>>,
) -> Result<Vec<PathBuf>, String> {
    let (paths, unreadable, first_err) = crate::db::maintenance::collect_dir_entries(entries);
    if unreadable > 0 {
        return Err(format!(
            "枚举目录时 {unreadable} 个条目列不出来（第一个原因：{}）",
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        ));
    }
    Ok(paths
        .into_iter()
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "lua" || e.eq_ignore_ascii_case("zip"))
        })
        .collect())
}

/// 这一处目录里 `stem` 的源文件：单文件 `.lua` 排在包 `.zip` 之前。
///
/// 两个读者（热重载的"文件还在不在"、安装那一侧的同名检查）读同一把尺子：
/// 两处各判一遍的话，症状是包删掉了而热重载以为它还在、或者反过来。
fn plugin_file_for(dir: &Path, stem: &str) -> Option<PathBuf> {
    for ext in ["lua", "zip"] {
        let candidate = dir.join(format!("{stem}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

struct LoadTransaction {
    store: Option<plugin_store::StoreSnapshot>,
    scheduler: Option<host::SchedulerSnapshot>,
    committed: bool,
}

impl LoadTransaction {
    fn new(stem: &str) -> Result<Self, String> {
        let store = plugin_store::snapshot_for_load(stem)?;
        Ok(Self {
            store: Some(store),
            scheduler: Some(host::begin_scheduler_load()),
            committed: false,
        })
    }

    fn commit(mut self) {
        if let Some(snapshot) = self.scheduler.take() {
            host::commit_scheduler_load(snapshot);
        }
        self.store.take();
        self.committed = true;
    }
}

impl Drop for LoadTransaction {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(snapshot) = self.scheduler.take() {
            host::rollback_scheduler_load(snapshot);
        }
        if let Some(snapshot) = self.store.take() {
            if let Err(e) = snapshot.rollback() {
                tracing::error!("插件加载失败后的存储回滚也没成功：{e}");
            }
        }
    }
}

impl PluginManager {
    pub fn new(config: &'static FocusFlowConfig, db: Arc<db::Database>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            config,
            db,
            plugins: HashMap::new(),
            load_errors: HashMap::new(),
            stop_event: Arc::new(AtomicBool::new(false)),
            hot_reload_thread: None,
            reload_rx: rx,
            reload_tx: tx,
            plans: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    /// 创建沙箱化的 Lua 状态：
    /// - 剔除 `io` 库（任意文件读写）；
    /// - 移除 `os` 中可触达系统的高危函数（保留 date/time/clock 供插件使用）；
    /// - 不放行 `package` 库（`require` 的 Lua/C searcher 可读盘并加载 DLL）；
    /// - 摘掉 base 库的 `dofile`/`loadfile`（base 由 mlua 无条件打开，白名单挡不住）；
    /// - 不放行 `coroutine` 库（见下方 hook 说明）。
    ///
    /// 配合 `apply_lua_limits` 的内存/指令数限制构成完整沙箱。
    fn create_sandboxed_lua() -> mlua::Result<Lua> {
        // 显式白名单，不用 ALL_SAFE：后者含 io 库，且未来 mlua 加入新库时不会默默放行。
        //
        // 这里刻意没有 coroutine：Lua 的 debug hook 是 per-thread 的，
        // `set_hook` 只作用在主状态上，`coroutine.create` 出的线程不继承。
        // 于是 `coroutine.resume(coroutine.create(function() while true do end end))`
        // 能完整绕开指令数上限，而内存配额也拦不住不分配内存的死循环 ——
        // 所有 Lua 都跑在 Tauri 主线程上，这等价于永久冻死整个界面。
        // 与其去给新线程补 hook，不如关掉这个唯一的搬移入口（随附插件无一使用）。
        let libs = StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH | StdLib::OS;
        let lua = Lua::new_with(libs, LuaOptions::default())?;
        let globals = lua.globals();
        // base 库由 mlua 无条件打开（白名单里没有 BASE 也挡不住），所以按名字
        // 逐个摘掉能碰到磁盘的入口：随附插件没有一个用得到，留着只是多一条
        // "加载并执行任意路径下的 .lua" 的通道（跨插件代码混用、探测文件是否存在）。
        for name in ["dofile", "loadfile"] {
            globals.set(name, mlua::Value::Nil)?;
        }
        if let Ok(os) = globals.get::<mlua::Table>("os") {
            for name in [
                "execute",
                "exit",
                "getenv",
                "remove",
                "rename",
                "setlocale",
                "tmpname",
            ] {
                os.set(name, mlua::Value::Nil)?;
            }
        }
        Ok(lua)
    }

    /// 为 Lua 状态施加资源限制（防 `while true do end` 冻结主线程）：
    /// - 内存上限：超限触发 `Error::MemoryError`；
    /// - 指令数 hook：每 N 条指令检查一次，超限直接中断执行。
    ///
    /// 配置项：config.ini [plugins] memory_limit_mb（默认 16）/ instruction_limit（默认 1000 万）。
    /// Lua 状态创建后调用一次即可覆盖该状态后续所有执行路径。
    fn apply_lua_limits(&self, lua: &Lua) {
        let mem_mb = memory_limit_mb(self.config);
        if let Err(e) = lua.set_memory_limit(mem_mb * 1024 * 1024) {
            tracing::warn!("Lua 内存限制设置失败: {e}");
        }
        Self::arm_instruction_budget(lua, self.config);
    }

    /// 装（或**重新**装）一次指令钩子：把这一轮的预算重置为 N 条指令。
    ///
    /// 为什么要"每次进入插件代码之前重装"：Lua 的 count 计数器挂在 `lua_State` 上，
    /// 只有 `lua_sethook` 会把它复位，而回调是**无条件 Err** —— 所以"创建状态时装一次"
    /// 的真实语义是「这个状态**累计**跑满 N 条指令，就把当时那次调用掐死」，
    /// 而不是注释所写的「每次调用有 N 条预算」。
    ///
    /// 后果是可复现的：插件详情页每 2 秒渲染一次 `get_view()`，插件页挂着不动，
    /// 攒到 N 的那一刻一个完全正常的插件会被 `mark_plugin_error` 判成
    /// "疑似死循环"而停用 —— 界面停在旧数据、插件页一行红字，不重启（或停用再启用）
    /// 不自愈。本仓有用例把这条钉住：
    /// `crates/core/tests/plugin_lifecycle_test.rs::instruction_budget_is_per_call_not_per_state`
    /// （默认 1000 万条 + 记账那种规模的 get_view，几个小时到几天内必中一次）。
    ///
    /// 重装之后死循环仍然在**同一个调用**里被掐断（预算没变、只是不再跨调用累计）。
    /// `instruction_limit = 0`（有人当"不限制"写）以前被 `.clamp(1)` 变成 1 →
    /// 每条指令都超限、所有插件在第一条就中断，这里一并退回默认值。
    fn arm_instruction_budget(lua: &Lua, cfg: &FocusFlowConfig) {
        let instr = instruction_budget_from(cfg.get_int(
            "plugins",
            "instruction_limit",
            DEFAULT_INSTRUCTION_LIMIT,
        ));
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(instr),
            |_lua, _dbg| -> mlua::Result<VmState> {
                Err(mlua::Error::RuntimeError(
                    "插件执行超出指令数上限（疑似死循环），已中断".into(),
                ))
            },
        );
    }

    /// 将插件标记为错误并释放其 Lua 环境（保留条目供插件列表展示错误信息）。
    /// 超限后 Lua 状态不可信，跳过 cleanup 直接丢弃。
    fn mark_plugin_error(&mut self, name: &str, msg: String) {
        // owner = 插件文件名（见 `host::claim_scheduler`），要在置空 lua 之前取出来。
        // 必须在这里归还调度线程：Lua 侧唯一的归还入口是 `scheduler_shutdown()`，
        // 而它跟着 `info.lua = None` 一起消失了；`unload_plugin` 也救不回来
        //（它只在还有 lua 实例时才跑 cleanup）。不还不掉的后果不是"占点内存"：
        // 插件页显示这个面板已停用，`Scheduler` 线程却为整个进程续命，
        // 它登记的定时任务照旧到点 `CreateProcess` 启动程序 ——
        // `scheduler_plugin.lua` 的注释早就把这条语义写死了：
        // 「不叫这句，插件停用后定时任务仍会照常触发」。
        let owner = self
            .plugins
            .get(name)
            .map(|info| Self::stem_of(&info.file_path))
            .unwrap_or_default();
        // 停用那一刻的两件事都要留档：为什么（进错误历史）与第几次（计数），并当场落盘 ——
        // 用户重启之后还能在页面上查到"上次它是被什么打停的"。
        self.note_hook_error(name, &msg);
        if !owner.is_empty() {
            let board = plugin_health::board_for(&owner);
            board.lock().unwrap_or_else(|e| e.into_inner()).note_stop();
            if let Err(e) = plugin_health::flush(&owner) {
                tracing::warn!("插件 {owner} 停用时的台账落不下去: {e}");
            }
        }
        if let Some(info) = self.plugins.get_mut(name) {
            info.error = Some(msg.clone());
            info.lua = None;
            info.view = None;
            info.loaded = false;
        }
        if !owner.is_empty() {
            // 出错停用 = 这份实例已经不在了，它占着的每一份共享资源都按名册叫一遍归还
            // （方案 3.11）。从前这里是三行各叫各的（调度线程、番茄钟、定时器），
            // 而第四份资源加进来时早晚会有人只补两处。
            // 番茄钟那句要点名"进行中那一段已落库"：它按主人归还，不该把用户正在跑的
            // 番茄钟被别的插件超限打断这件事说成一条普通的回收。
            for label in resources::release_all(&owner) {
                let tail = if label == resources::POMODORO {
                    "（进行中那一段已落库）"
                } else {
                    ""
                };
                tracing::warn!("{label}随插件 {name} 一起回收{tail}");
            }
        }
        tracing::error!("插件已停用: {name}: {msg}");
    }
}

mod auth;
mod discover;
mod events;
mod hooks;
mod hot_reload;
mod hotctrl;
mod lifecycle;
mod lua_parse;
mod view;
mod view_cadence;

// 抽到 `lua_parse` 的两个 `pub(crate)` 助手：`validate.rs` 仍按 `crate::plugins::manager::<名>` 取用。
use hot_reload::*;
use lua_parse::*;
pub(crate) use lua_parse::{field_line, strip_lua_non_code};

#[cfg(test)]
mod tests;
