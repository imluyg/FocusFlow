//! 前台应用识别（反作弊安全设计）。
//!
//! 三条硬约束（docs/optimization-plan.md 批次六）：
//! 1. 绝不对其他进程调用 OpenProcess / ReadProcessMemory / WriteProcessMemory：
//!    PID→进程名解析只用 `CreateToolhelp32Snapshot` 全量快照（任务管理器同款 API），
//!    定时重建并缓存，采集时不打开任何游戏进程句柄；
//! 2. 只记进程名，不读窗口标题（反作弊会枚举窗口标题，我们不沾；也是隐私保护）；
//! 3. config.ini `[app_stats]` `exclude` 命中的进程**不参与归属**（隐私保险丝）：
//!    它当前台期间一条前台时长都不记（`current_app` 置空，见下面 `is_recordable` 那一支）。
//!    ⚠ 这道闸**不挡键鼠计数**：在它前台期间按下的键仍然进当天的汇总 —— 那记的是
//!    「那天按了多少次」，不含进程名也不含时刻（逐键原始表 `key_log` 运行期不写，
//!    只在导入旧库时按需临时存在，见 `db::connection` 模块头）。
//!    要不要让计数也一起停掉是产品语义决定（代价是今日总数随之变小），
//!    没定下来之前，别把这条写成"完全不记录"。
//!    **汉字上屏统计例外**（2026-12-19 起）：`crate::hanzi` 在读取焦点文本之前就用
//!    同一个 `exclude` 名单判断，命中的进程不读文本、不计数、不写应用排行；
//!    `is_name_excluded` 是那道闸的唯一入口。
//!
//! 职责边界：本线程**只回答「此刻前台是哪个进程」**，把结果写进写线程的 `current_app`。
//! 「用了多久」不在这里算 —— 时长由 `record` 在键鼠事件发生时按下一条
//! （`apps.entry(...) += 距上一事件的间隔`），与应用活跃时长共用 ACTIVE_GAP_SECS 门限。
//!
//! 为什么不再用「采样窗口累计」：那样必须先判断窗口是否落在活跃区间内，
//! 而活跃区间的上界是「最后一个键鼠事件」——于是只有覆盖到该事件的采样窗口才计秒，
//! 间隔 2~60 秒的静默期（看屏幕、思考）会被整段丢掉，应用总时长只剩活跃时长的四成。
//! 归属改到事件侧后，两者同源同门限：应用总时长恒 ≤ 今日活跃时长，
//! 差额只剩「当时没有已知前台应用」的时段（启动初期 / exclude 命中 / 采集瞬时失败）。
//!
//! 「恒」只对 2026-09-13 之后记的数据成立：这张表 09-12 才建（`0a317b3`），
//! 头两天换过两次口径（采样窗口 → 活跃窗口 `3fd42d2` → 事件侧 `403653d`），
//! 所以**历史库里 09-12 那天会出现 app_usage 合计 > daily_counts.seconds**
//! （采样窗口口径本来就把挂机时间算进去）。那是口径迁移的痕迹，不是有人在只让
//! `apps` 单独多写 —— 查这一族的差异前先对一下日期，别把它当数据损坏。

use std::sync::Arc;
use std::time::Duration;

use crate::config::FocusFlowConfig;
use crate::db::DbWriter;

/// 前台窗口采样周期（秒）。
///
/// 采样只做「取前台窗口 + PID 查快照」，成本极低，故取较密的 1 秒：
/// 切换应用后最多 1 秒就被感知，缩短「切过去就打字」时的归属错位窗口。
const SAMPLE_INTERVAL_SECS: u64 = 1;
/// 进程名快照刷新周期（秒）。
const SNAPSHOT_REFRESH_SECS: u64 = 30;
/// 快照「未命中后立即重建」的最小间隔（秒）。
///
/// 必须明显大于采样周期：采样每 1 秒一次，若这里也写 1，未命中期间每一拍都会满足
/// 条件（重建前已把 `at` 刷成 now），全量进程枚举就退化成每秒一次，与"防止异常 PID
/// 造成高频重建"的初衷正好相反。5 秒既压住异常 PID，又让刚启动的应用最多晚 5 秒
/// 拿到名字（换窗那一路另有 `force_refresh`，不受这个节流限制）。
const SNAPSHOT_FORCE_MIN_SECS: u64 = 5;

/// 读取 [app_stats] 配置：enabled（默认 true）+ exclude（逗号分隔的进程名清单）。
fn load_config(config: &FocusFlowConfig) -> (bool, Vec<String>) {
    (
        config.get_bool("app_stats", "enabled", true),
        parse_exclude(&config.get_or("app_stats", "exclude", "")).0,
    )
}

/// `exclude` 原始串 → 小写进程名清单（去空白、去空项）+ 被补全的项。
///
/// exclude 是 config.ini 里手写的隐私保险丝（设置页没有入口），比对对象是
/// `CreateToolhelp32Snapshot` 交回来的进程文件名。旧口径只精确匹配小写全名，
/// 于是少写后缀的项**静默不生效**：密码管理器全程被记录、一行提示都没有。
/// 现在缺扩展名就补 `.exe`，并把补过的项交回调用方 warn 一条 —— 保险丝要么生效，
/// 要么明确说出它被补全过，不许静默。
///
/// 补后缀只对**一个扩展名都没有**的项生效，这条限制不是洁癖：这台机器真实库里就有三个
/// 不带 `.exe` 的前台进程名（`asktao.mod`、`UninstallTool_x64.dat`、`_unins.tmp`，
/// 2026-09-27 实测 `dist/FocusFlow/123/data/focusflow_2026.db`）。凡是已经带扩展名的
/// 一律原样比对 —— 给 `asktao.mod` 再添个 `.exe` 就等于把保险丝换成永远拉不断的那根。
pub(crate) fn parse_exclude(raw: &str) -> (Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut widened = Vec::new();
    // 分隔符把中文标点也算上：只认 ASCII 逗号时，`1Password，Bitwarden` 会变成
    // 一个永远匹配不上的名字 —— 隐私保险丝静默失效，而屏上看着像是配好了。
    for item in raw.split([',', '，', ';', '；', '、']).map(str::trim) {
        if item.is_empty() {
            continue;
        }
        // Unicode 小写，不是 `to_ascii_lowercase`：Windows 文件名允许非 ASCII（中文 /
        // 西里尔…），只折 ASCII 会让「СПРАВКА.EXE」与清单里的「справка.exe」永远不相等 ——
        // 隐私保险丝看着配好了、实际一条都不拦。
        let lower = item.to_lowercase();
        if lower.contains('.') {
            names.push(lower);
        } else {
            names.push(format!("{lower}.exe"));
            widened.push(item.to_string());
        }
    }
    (names, widened)
}

/// 该前台应用是否可归属：exclude 命中的进程**不记归属、也不记它的前台时长**。
///
/// 「不记录」只覆盖归属这一半：键鼠计数不吃这道闸，边界写在模块头第 3 条。
/// 把它念成"这个进程的活动一条都不落库"会说反 —— 而这是用户拿来当隐私保险丝用的开关。
pub(crate) fn is_recordable(name: &str, exclude: &[String]) -> bool {
    // 与 `parse_exclude` 同一把尺子（Unicode 小写）：两边各用一种折叠就等于不匹配。
    !exclude.contains(&name.to_lowercase())
}

/// 汉字上屏统计等旁路用的隐私闸：这个已解析的进程名是否命中当前 `[app_stats] exclude`。
///
/// 只看排除名单，不看 `enabled`：排除名单是隐私保险丝，与前台时长采样是否开启无关。
/// 每次都从当前配置现算名单，用户改完 `config.ini` 下一拍就生效，不用重启。
pub(crate) fn is_name_excluded(name: &str) -> bool {
    let (_, exclude) = load_config(crate::config::instance());
    !is_recordable(name, &exclude)
}

/// 窗口所属进程的 exe 文件名（不读窗口标题，也不读前台窗口）。
///
/// 剪贴板模块要的是"剪贴板所有者是谁"，不是"此刻谁在前台"：后台复制或热键复制时，
/// 前台窗口往往已经换人了，拿前台窗口当来源会把数据记到错误的应用上。
/// 自身进程返回 `None` —— 程序自己写进剪贴板的文本不该被记成一条用户复制。
#[cfg(windows)]
pub(crate) fn window_process_name(hwnd: isize) -> Option<String> {
    let pid = window_process_id(hwnd)?;
    if pid == std::process::id() {
        return None;
    }
    // 必须带 `force_refresh`：PID 会被系统回收后分配给新进程，30 秒缓存里的
    // 同一个 PID 可能已经是另一个进程。来源名同时是剪贴板 `exclude` 隐私闸的
    // 判据，旧名字会把本应排除的新进程放进去。复制不是高频事件，现查一次快照
    // 的代价远小于隐私保险丝被绕过。
    collect::pid_to_name(pid, true)
}

/// 窗口所属进程的 PID。剪贴板模块用它区分"所有者是我们自己"与"认不出来"：
/// 前者整条丢掉，后者才落一个空来源。
#[cfg(windows)]
pub(crate) fn window_process_id(hwnd: isize) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    if hwnd == 0 {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut core::ffi::c_void), Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

/// PID→进程名快照缓存（采样线程线程本地）。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Default)]
pub(super) struct SnapshotCache {
    /// 上一次建立快照的时刻。`None` = 尚未建立（不能用 `Instant::now() - Duration`
    /// 伪造过去时刻：系统开机时间短于该 Duration 时 Instant 减法会下溢 panic）。
    at: Option<std::time::Instant>,
    names: std::collections::HashMap<u32, String>,
    /// 连续「快照取空」次数，0 = 上一次成功。用于只在本轮**第一次**失败时留痕。
    failures: u64,
    /// 最近一次失败的原因（`apply_snapshot` 的 `Err` 侧带回来的）。
    last_reason: &'static str,
}

/// 把一次进程快照的结果并进缓存。返回 `true` = **本轮第一次失败**（调用方据此 warn 一条）。
///
/// 快照取空只可能是 WinAPI 失败（`CreateToolhelp32Snapshot` 拿不到句柄、
/// `Process32FirstW` 起不来、内存/句柄压力），不存在"这台机器一个进程都没有"。
/// 旧写法是 `cache.1 = take_process_snapshot()` —— 一次瞬时失败就把整张
/// PID→名字表换成空 map，于是每个前台进程都查不到名字，应用排行长期空白，
/// 而它与「用户真的没在用任何应用」在界面上完全不可区分，错误本身一个字没露
/// （§二 B15「必须留痕」同族）。现在：旧表原样留着（名字稍旧好过全空），
/// 失败计数，并在第一次失败时 warn 一条带原因的。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn apply_snapshot(
    cache: &mut SnapshotCache,
    fresh: Result<std::collections::HashMap<u32, String>, &'static str>,
) -> bool {
    match fresh {
        Ok(map) if !map.is_empty() => {
            cache.names = map;
            cache.failures = 0;
            false
        }
        Ok(_) => register_failure(cache, "快照里没有任何进程"),
        Err(reason) => register_failure(cache, reason),
    }
}

fn register_failure(cache: &mut SnapshotCache, reason: &'static str) -> bool {
    cache.failures += 1;
    cache.last_reason = reason;
    // 连续第 2、3… 次不再返回 true：持久失败时采样每轮都跑，
    // 逐条 warn 会把日志刷满，而情况本身并没有变化。
    cache.failures == 1
}

/// 给汉字上屏统计（`crate::hanzi`）复用同一个「进程 → exe 名」入口：
/// UIA 焦点元素自带 PID，直接归属到那个进程比事后再取 `GetForegroundWindow()` 更准
/// （用户在 UIA 读文本期间切窗也不会记到新窗口头上）。名称与主应用统计同源同写法。
pub fn process_name(pid: u32, force_refresh: bool) -> Option<String> {
    collect::process_name(pid, force_refresh)
}

/// 焦点元素的 PID 取不到时的兜底：按前台窗口归属（与主应用统计同一入口）。
pub fn foreground_app(last_hwnd: isize) -> Option<(isize, String)> {
    collect::foreground_app(last_hwnd)
}

/// 启动前台应用识别线程（非 Windows 平台恒返回 None，等同于不归属）。
///
/// 返回自检结论（B15）：线程创建失败（机器长时间运行、句柄压力）只该少掉
/// 「应用归属」这一项，不该让整个程序在启动路上死掉 —— release 是
/// panic = "abort"，一条 expect 就是"双击没反应"。但**必须留痕**：
/// 原来结论吞在自己函数里，只有翻日志才知道应用统计悄悄没了。
pub fn start_sampler(writer: Arc<DbWriter>) -> crate::startup::CheckResult {
    let step = "前台应用采样线程";
    let (enabled, exclude) = load_config(crate::config::instance());
    if !enabled {
        tracing::info!("前台应用统计未启用（[app_stats] enabled=false），线程仍会起来等它被打开");
    }
    match std::thread::Builder::new()
        .name("app-usage-sampler".into())
        .spawn(move || {
            tracing::info!(
                "前台应用识别已启动（每 {SAMPLE_INTERVAL_SECS} 秒采样，进程快照每 {SNAPSHOT_REFRESH_SECS} 秒刷新）"
            );
            let mut exclude = exclude;
            let mut cached_raw = String::new();
            let mut was_enabled = enabled;
            let mut last_hwnd: isize = 0;
            if !was_enabled {
                writer.set_current_app(None);
            }
            loop {
                std::thread::sleep(Duration::from_secs(SAMPLE_INTERVAL_SECS));
                let config = crate::config::instance();
                // 每一轮都重读 `[app_stats]`。以前这两项只在 spawn 之前读一次，于是：
                // ① 事后把 `keepassxc.exe` 加进 exclude 完全不生效 —— 那款软件会继续
                //    被记录，而 exclude 的语义是"完全不记录"；一条隐私保险丝静默失效，
                //    日志里连"要重启"都不会提示；② 事后 enabled=false 也停不下来。
                // 配置是内存快照 + 去抖落盘，每秒读一次的成本可忽略；原始串没变就
                // 不必重复 split/分配。
                let raw = config.get_or("app_stats", "exclude", "");
                if raw != cached_raw {
                    let (names, widened) = parse_exclude(&raw);
                    // 只在原始串真的变过时 warn：每轮都 warn 就是一秒一条刷屏
                    if !widened.is_empty() {
                        tracing::warn!(
                            "[app_stats] exclude 里这些项没写扩展名，已按进程名补 .exe 后生效：{}",
                            widened.join(", ")
                        );
                    }
                    exclude = names;
                    cached_raw = raw;
                }
                let enabled_now = config.get_bool("app_stats", "enabled", true);
                if enabled_now != was_enabled {
                    tracing::info!(
                        "前台应用统计已切换为 {}",
                        if enabled_now { "启用" } else { "停用" }
                    );
                    was_enabled = enabled_now;
                }
                if !enabled_now {
                    // 停用的当下就清掉归属，否则这段时长会记到上一个应用头上
                    writer.set_current_app(None);
                    continue;
                }
                match collect::foreground_app(last_hwnd) {
                    Some((hwnd, n)) => {
                        // 窗口换了就重建一次进程快照：PID 会被系统回收复用，缓存里同一个
                        // PID 可能已经是另一个进程，继续用旧名字会把前台时长记到刚关掉的
                        // 应用上（最多错挂到下一次 30 秒刷新）。只在切窗时多付一次枚举。
                        last_hwnd = hwnd;
                        if is_recordable(&n, &exclude) {
                            writer.set_current_app(Some(&n));
                        } else {
                            // exclude 命中：按其语义「完全不记录」，
                            // 同时清空归属，避免这段时长被记到上一个应用头上
                            writer.set_current_app(None);
                        }
                    }
                    // 采集失败（锁屏、窗口切换瞬间、进程名暂未解析）：同样清空归属。
                    // 宁可少记也不张冠李戴，差额会体现为「应用总时长 < 活跃时长」。
                    None => writer.set_current_app(None),
                }
            }
        })
    {
        Ok(_handle) => crate::startup::CheckResult::ok(
            step,
            if enabled {
                "已启动"
            } else {
                "未启用（[app_stats] enabled=false），线程在等它被打开"
            },
        ),
        Err(e) => {
            // 线程创建失败（机器长时间运行、句柄压力）只该少掉「应用归属」这一项，
            // 不该让整个程序在启动路上死掉 —— release 是 panic = "abort"，
            // 一条 expect 就是"双击没反应"。
            tracing::error!(
                "前台应用采样线程启动失败（{e}）：本次运行不再统计应用归属，键鼠统计不受影响"
            );
            crate::startup::CheckResult::fail(step, format!("{e}"))
        }
    }
}

/// Toolhelp 遍历的收尾判据：这个 HRESULT 是不是「条目走到头了」。
///
/// 只有 `ERROR_NO_MORE_FILES`（Win32 18 ⇒ `HRESULT_FROM_WIN32` 后是 `0x80070012`）
/// 才是正常结束。旧写法把 `Process32NextW` 的**任何**错误都当结束并交回 `Ok(部分表)`，
/// 于是遍历被拖断时，采集侧拿一份缺了一批进程的快照去换掉上一张完整的 ——
/// 症状是应用榜凭空少一批、前台应用「查不到名字」，而唯一那条留痕（`warn_once`）
/// 也不会响，因为它看见的是 Ok。
fn toolhelp_next_is_end(code: u32) -> bool {
    code == 0x8007_0012
}

/// 前台进程名采集（平台相关）。
mod collect {
    use super::{
        apply_snapshot, toolhelp_next_is_end, SnapshotCache, SNAPSHOT_FORCE_MIN_SECS,
        SNAPSHOT_REFRESH_SECS,
    };
    use std::time::Duration;

    /// 前台窗口所属进程的 exe 文件名（不读窗口标题），连同窗口句柄一起交回。
    ///
    /// `last_hwnd` 是上一次成功解析时的窗口句柄：变了就强制重建一次进程快照，
    /// 否则 PID 复用后缓存里的旧名字会一直用到下一次定期刷新。
    #[cfg(windows)]
    pub fn foreground_app(last_hwnd: isize) -> Option<(isize, String)> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        unsafe {
            let hwnd: HWND = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let hwnd_id = hwnd.0 as isize;
            let name = pid_to_name(pid, hwnd_id != last_hwnd)?;
            Some((hwnd_id, name))
        }
    }

    /// PID→进程名，走线程本地的快照缓存。
    ///
    /// 缓存未命中时立即重建一次快照再查：快照每 30 秒才刷新一次，而窗口进程
    /// 常常是刚启动的（新开的窗口、UWP 的 ApplicationFrameHost 子进程），
    /// 只靠定期刷新会让这些应用在前 30 秒里查不到名字、整段不归属。
    #[cfg(windows)]
    pub(crate) fn pid_to_name(pid: u32, force_refresh: bool) -> Option<String> {
        use std::cell::RefCell;
        thread_local! {
            static SNAPSHOT: RefCell<SnapshotCache> = RefCell::new(SnapshotCache::default());
        }
        SNAPSHOT.with(|slot| {
            let mut cache = slot.borrow_mut();
            pid_to_name_with(
                &mut cache,
                pid,
                force_refresh,
                std::time::Instant::now(),
                take_process_snapshot,
            )
        })
    }

    /// 对外只暴露查询，不暴露线程本地缓存本体。
    #[cfg(windows)]
    pub fn process_name(pid: u32, force_refresh: bool) -> Option<String> {
        pid_to_name(pid, force_refresh)
    }

    /// 解析决策本体（快照来源可注入，便于钉住"窗口变了必须重建"这条）。
    #[cfg(windows)]
    pub(super) fn pid_to_name_with<F>(
        cache: &mut SnapshotCache,
        pid: u32,
        force_refresh: bool,
        now: std::time::Instant,
        mut take_snapshot: F,
    ) -> Option<String>
    where
        F: FnMut() -> Result<std::collections::HashMap<u32, String>, &'static str>,
    {
        let stale = force_refresh
            || cache
                .at
                .map(|t| now.duration_since(t) >= Duration::from_secs(SNAPSHOT_REFRESH_SECS))
                .unwrap_or(true);
        if stale {
            cache.at = Some(now);
            let first_failure = apply_snapshot(cache, take_snapshot());
            warn_once(cache, first_failure);
            // 强制刷新（换窗 / 剪贴板来源查询）失败时旧名字已经不可信：PID 可能被
            // 新进程复用，旧表兜底会把新进程认成旧进程，直接绕过 exclude 隐私闸。
            // 只有按龄定期刷新才保留「名字稍旧好过全空」的原设计。
            if force_refresh && cache.failures > 0 {
                return None;
            }
        }
        if let Some(name) = cache.names.get(&pid) {
            return Some(name.clone());
        }
        // 未命中 → 立即重建再查一次；带最小间隔节流，
        // 避免「PID 查不到」持续存在时每次都做一遍全进程遍历。
        let can_force = cache
            .at
            .map(|t| now.duration_since(t) >= Duration::from_secs(SNAPSHOT_FORCE_MIN_SECS))
            .unwrap_or(true);
        if !can_force {
            return None;
        }
        cache.at = Some(now);
        let first_failure = apply_snapshot(cache, take_snapshot());
        warn_once(cache, first_failure);
        cache.names.get(&pid).cloned()
    }

    /// 采集侧唯一的留痕出口：只在连续失败的第一次 warn，之后由清零收尾。
    #[cfg(windows)]
    fn warn_once(cache: &SnapshotCache, first_failure: bool) {
        if first_failure {
            tracing::warn!(
                "进程名快照取空（{}）：定期刷新暂沿用上一张表，强制刷新按未知处理，键鼠统计不受影响",
                cache.last_reason
            );
        }
    }

    /// 全量进程快照（CreateToolhelp32Snapshot，任务管理器同款 API，
    /// 不对任何进程 OpenProcess 开句柄）。
    ///
    /// 失败侧要把原因交出去：`if let Ok(..)` / `.is_ok()` 那种写法两个错误变量都
    /// 不接名字，外面只看得见"查不到名字"，看不见是快照句柄没拿到还是遍历没起来。
    #[cfg(windows)]
    fn take_process_snapshot() -> Result<std::collections::HashMap<u32, String>, &'static str> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut map = std::collections::HashMap::new();
        unsafe {
            let Ok(handle) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return Err("CreateToolhelp32Snapshot 失败");
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(handle, &mut entry).is_err() {
                let _ = CloseHandle(handle);
                return Err("Process32FirstW 失败");
            }
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if !name.is_empty() {
                    map.insert(entry.th32ProcessID, name);
                }
                if let Err(e) = Process32NextW(handle, &mut entry) {
                    // 只有"没有更多条目"才是走完；其它错误说明这张表被截断了，
                    // 交回 Ok 会让调用方拿它换掉上一张完整的（见 `toolhelp_next_is_end`）。
                    if toolhelp_next_is_end(e.code().0 as u32) {
                        break;
                    }
                    let _ = CloseHandle(handle);
                    return Err("Process32NextW 遍历中断");
                }
            }
            let _ = CloseHandle(handle);
        }
        Ok(map)
    }

    /// 非 Windows 平台：没有进程名快照，无法归属。
    #[cfg(not(windows))]
    pub fn process_name(_pid: u32, _force_refresh: bool) -> Option<String> {
        None
    }

    /// 非 Windows 平台：暂不支持前台应用统计。
    #[cfg(not(windows))]
    pub fn foreground_app(_last_hwnd: isize) -> Option<(isize, String)> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::collect::pid_to_name_with;
    use super::{
        apply_snapshot, is_recordable, parse_exclude, toolhelp_next_is_end, SnapshotCache,
    };
    use std::collections::HashMap;

    /// Toolhelp 遍历只有撞上 `ERROR_NO_MORE_FILES` 才算走到头。
    ///
    /// 旧写法把 `Process32NextW` 的**任何**错误都 `break` 掉再交回 `Ok(部分表)`：
    /// 遍历被拖断时，采集侧会用一份缺了一批进程的快照去换掉上一张完整的，
    /// 而那条"沿用上一张表"的留痕（`warn_once`）根本不会响 —— 它看见的是 Ok。
    #[test]
    fn only_no_more_files_ends_a_toolhelp_walk() {
        assert!(
            toolhelp_next_is_end(0x8007_0012),
            "ERROR_NO_MORE_FILES 才是正常结束"
        );
        assert!(
            !toolhelp_next_is_end(0x8007_0008),
            "内存不足不是结束，那张表是截断的"
        );
        assert!(!toolhelp_next_is_end(0x8000_4005), "E_UNEXPECTED 不是结束");
        assert!(!toolhelp_next_is_end(0), "S_OK 不该被当成结束码");

        // 字面量与 API 常量必须是同一个码：写错一位就是"永远判成截断"或
        // "永远判成结束"，而这两种都只在真出事的机器上才看得出来。
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::ERROR_NO_MORE_FILES;
            let code = ERROR_NO_MORE_FILES.to_hresult().0 as u32;
            assert!(
                toolhelp_next_is_end(code),
                "API 给的错误码 {code:#010x} 必须被认成结束"
            );
        }
    }

    /// exclude 命中即不归属，且大小写不敏感。
    #[test]
    fn exclude_blocks_matching_process() {
        let exclude = vec!["keepassxc.exe".to_string(), "taskmgr.exe".to_string()];
        assert!(is_recordable("Obsidian.exe", &exclude));
        assert!(!is_recordable("KeePassXC.exe", &exclude));
        assert!(!is_recordable("KEEPASSXC.EXE", &exclude));
        assert!(!is_recordable("taskmgr.exe", &exclude));

        // 非 ASCII 文件名（Windows 允许中文/西里尔字母的 exe 名）：只折 ASCII 的话
        // 这两条永远匹配不上，隐私保险丝静默失效。
        let unicode = parse_exclude("СПРАВКА.EXE, 微信.EXE").0;
        assert_eq!(
            unicode,
            vec!["справка.exe".to_string(), "微信.exe".to_string()]
        );
        assert!(!is_recordable("СПРАВКА.EXE", &unicode));
        assert!(!is_recordable("微信.EXE", &unicode));
        assert!(is_recordable("其他.EXE", &unicode));
    }

    /// exclude 清单的解析口径：逗号分隔、去空白、统一小写、忽略空项。
    ///
    /// 采样循环现在每一轮都会重读这个串（隐私保险丝必须当场生效），所以解析这步
    /// 得自己站得住。
    #[test]
    fn parse_exclude_normalizes_entries() {
        let (ex, widened) = parse_exclude("KeePassXC.exe, taskmgr.exe");
        assert_eq!(
            ex,
            vec!["keepassxc.exe".to_string(), "taskmgr.exe".to_string()]
        );
        assert!(widened.is_empty(), "写全了后缀的项不该被报成补过");
        assert!(parse_exclude("").0.is_empty());
        assert!(parse_exclude(" , , ").0.is_empty());
        let ex = parse_exclude("  KEEPASSXC.EXE  ").0;
        assert!(!is_recordable("keepassxc.exe", &ex));
    }

    /// 中文标点也要当分隔符：只认 ASCII 逗号时，一条中英混排的清单会变成
    /// 一个永远匹配不上的名字 —— 保险丝看着配好了、实际什么都没拦。
    #[test]
    fn exclude_entries_accept_chinese_separators() {
        let (ex, widened) = parse_exclude("1Password，Bitwarden；KeePass、obsidian");
        assert_eq!(
            ex,
            vec![
                "1password.exe".to_string(),
                "bitwarden.exe".to_string(),
                "keepass.exe".to_string(),
                "obsidian.exe".to_string()
            ],
            "中文逗号/分号/顿号都要切开"
        );
        assert_eq!(widened.len(), 4, "四条都缺后缀，都要进补全报告");
        for name in [
            "1Password.exe",
            "Bitwarden.exe",
            "KeePass.exe",
            "obsidian.exe",
        ] {
            assert!(!is_recordable(name, &ex), "{name} 应当被拦住");
        }
    }

    /// 少写 `.exe` 曾经是**静默**不生效（密码管理器全程被记录、零提示）：
    /// 现在补全后缀，并把补过的项交回调用方 warn 一条。
    #[test]
    fn exclude_entry_without_exe_suffix_is_widened_and_reported() {
        let (ex, widened) = parse_exclude("KeePassXC, taskmgr.exe , obsidian");
        assert_eq!(
            ex,
            vec![
                "keepassxc.exe".to_string(),
                "taskmgr.exe".to_string(),
                "obsidian.exe".to_string()
            ]
        );
        assert_eq!(
            widened,
            vec!["KeePassXC".to_string(), "obsidian".to_string()],
            "只有真的补过后缀的项进报告"
        );
        assert!(!is_recordable("KeePassXC.exe", &ex), "补全后必须真的拦住");
        assert!(
            is_recordable("keepass.exe", &ex),
            "补后缀不能顺手扩大命中面（前缀匹配会误伤同类进程）"
        );
    }

    /// 空 exclude（默认配置）时全部可归属。
    #[test]
    fn empty_exclude_allows_everything() {
        let exclude: Vec<String> = Vec::new();
        assert!(is_recordable("msedge.exe", &exclude));
    }

    /// **已经带扩展名的项必须原样比对**（2026-09-27 用他的运行时库实测出来的回归）：
    /// 真实库里就有三个不带 `.exe` 的前台进程名 —— `asktao.mod`、`UninstallTool_x64.dat`、
    /// `_unins.tmp`。上一轮那条"缺后缀就补 `.exe`"的规则若按后缀名判断，会把
    /// `asktao.mod` 改成 `asktao.mod.exe`：一个不存在的进程名，于是那根保险丝
    /// 变成永远拉不断的那根，而且比改之前更难发现（配置里看着是写了的）。
    #[test]
    fn exclude_entry_with_other_extension_is_matched_verbatim() {
        let (ex, widened) = parse_exclude("asktao.mod, UninstallTool_x64.dat");
        assert_eq!(
            ex,
            vec![
                "asktao.mod".to_string(),
                "uninstalltool_x64.dat".to_string()
            ]
        );
        assert!(widened.is_empty(), "已经带扩展名的项不该被补成 .exe");
        assert!(!is_recordable("asktao.mod", &ex), "原样名字必须真的拦得住");
        assert!(
            is_recordable("asktao.mod.exe", &ex),
            "补后缀会造出一个不存在的进程名，等于换了个命中面"
        );
    }

    /// 快照取空 = WinAPI 失败，绝不能把整张 PID→名字表换空：一次瞬时失败会让
    /// 应用排行长期空白，且与「用户真的没在用任何应用」不可区分（B15 同族）。
    #[test]
    fn empty_snapshot_keeps_previous_names_and_warns_once() {
        let mut cache = SnapshotCache::default();
        let mut base = HashMap::new();
        base.insert(1u32, "KeePassXC.exe".to_string());
        base.insert(2u32, "notepad.exe".to_string());
        assert!(!apply_snapshot(&mut cache, Ok(base.clone())));
        assert_eq!(cache.names.len(), 2);

        // 第一次失败：报出去（调用方据此 warn 一条），旧表原样留着
        assert!(apply_snapshot(
            &mut cache,
            Err("CreateToolhelp32Snapshot 失败")
        ));
        assert_eq!(cache.names, base, "取空不得清空上一张表");
        assert_eq!(cache.last_reason, "CreateToolhelp32Snapshot 失败");

        // 连续失败只计数，不再重复报：采样每轮都跑，逐条 warn 会把日志刷满
        assert!(!apply_snapshot(&mut cache, Err("Process32FirstW 失败")));
        assert_eq!(cache.failures, 2);
        assert_eq!(cache.names, base);

        // 恢复：换上新表、计数清零
        let mut fresh = HashMap::new();
        fresh.insert(7u32, "obsidian.exe".to_string());
        assert!(!apply_snapshot(&mut cache, Ok(fresh)));
        assert_eq!(cache.failures, 0);
        assert_eq!(cache.names.get(&1), None);
        assert_eq!(
            cache.names.get(&7).map(String::as_str),
            Some("obsidian.exe")
        );

        // Ok 但是空 map 同样按失败处理：机器上不可能一个进程都没有
        let mut cold = SnapshotCache::default();
        assert!(apply_snapshot(&mut cold, Ok(HashMap::new())));
        assert!(cold.names.is_empty(), "还没建立过表时缓存保持为空");
    }

    /// 窗口换了必须重建快照：PID 会被 Windows 回收复用，缓存里同名 PID 可能
    /// 已经是另一个进程（前台时长会记到刚关掉的应用上）。
    ///
    /// 不换窗的那一腿是旧行为的对照：命中缓存一次快照都不做 —— 正是错挂的来源。
    #[cfg(windows)]
    #[test]
    fn a_forced_refresh_rebinds_a_reused_pid_to_the_new_process() {
        use std::time::Instant;
        let mut cache = SnapshotCache::default();
        cache.names.insert(42, "old.exe".to_string());
        cache.at = Some(Instant::now());

        let mut calls = 0;
        let hit = pid_to_name_with(&mut cache, 42, false, Instant::now(), || {
            calls += 1;
            Ok(HashMap::new())
        });
        assert_eq!(hit.as_deref(), Some("old.exe"), "未换窗时用缓存");
        assert_eq!(calls, 0, "未换窗不该重建快照");

        let mut fresh = HashMap::new();
        fresh.insert(42u32, "new.exe".to_string());
        let rebound = pid_to_name_with(&mut cache, 42, true, Instant::now(), || {
            calls += 1;
            Ok(fresh.clone())
        });
        assert_eq!(
            rebound.as_deref(),
            Some("new.exe"),
            "窗口换了、PID 被复用后必须改用新进程名"
        );
        assert_eq!(calls, 1, "换窗那一腿必须真的重建一次快照");
    }

    /// 强制刷新（换窗、剪贴板来源查询）失败时绝不能再拿旧 PID 名：旧 PID 可能
    /// 已被另一个进程复用，把新进程认成旧进程会让 `exclude` 隐私闸与来源归属一起失效。
    /// 非强制刷新失败时保留旧表的兜底语义不变。
    #[cfg(windows)]
    #[test]
    fn a_failed_forced_refresh_never_reuses_a_stale_pid_name() {
        use std::time::Instant;
        let mut cache = SnapshotCache::default();
        cache.names.insert(42, "old.exe".to_string());
        cache.at = Some(Instant::now());

        let failed = pid_to_name_with(&mut cache, 42, true, Instant::now(), || {
            Err("CreateToolhelp32Snapshot 失败")
        });
        assert_eq!(
            failed, None,
            "强制刷新失败时必须交回「不知道」，不能复用旧 PID 名"
        );
        assert_eq!(
            cache.names.get(&42).map(String::as_str),
            Some("old.exe"),
            "旧表仍留给非强制刷新兜底"
        );

        // 非强制、尚未过期：仍按原设计沿用旧表，不因这次收紧把应用排行清空。
        let cached = pid_to_name_with(&mut cache, 42, false, Instant::now(), || {
            panic!("未过期不该重建快照")
        });
        assert_eq!(cached.as_deref(), Some("old.exe"));

        // 强制刷新取到空表同样算失败：机器上不可能一个进程都没有。
        let empty = pid_to_name_with(&mut cache, 42, true, Instant::now(), || Ok(HashMap::new()));
        assert_eq!(empty, None, "强制刷新取空也不能回退旧 PID 名");

        // 快照成功时仍绑定到新进程名。
        let mut fresh = HashMap::new();
        fresh.insert(42u32, "new.exe".to_string());
        let rebound = pid_to_name_with(&mut cache, 42, true, Instant::now(), || Ok(fresh.clone()));
        assert_eq!(rebound.as_deref(), Some("new.exe"));
    }

    /// 剪贴板来源查询必须强制重建快照：它没有“换窗”这个信号可依托，来源名又直接
    /// 决定 `exclude` 隐私闸放不放行；沿用 30 秒缓存会把复用同一 PID 的新进程当成
    /// 旧进程，旧名不在排除名单时，新进程的剪贴板就被收进来了。
    #[test]
    fn clipboard_source_lookup_forces_a_fresh_process_snapshot() {
        let src = include_str!("app_stats.rs").replace("\r\n", "\n");
        let start = src
            .find("pub(crate) fn window_process_name(")
            .expect("window_process_name 不见了");
        let body = &src[start..start + src[start..].find("\n}").expect("函数体没收尾")];
        assert!(
            body.contains("collect::pid_to_name(pid, true)"),
            "剪贴板来源查询不能走缓存：PID 复用后旧进程名会让排除名单失效"
        );
    }

    /// PID 持续查不到（受保护进程、窗口所属进程刚退出）时，"未命中立即重建"也要节流。
    ///
    /// 旧口径把最小间隔设成 1 秒、与采样周期相等，而重建前就把 `cache.at` 刷成 now：
    /// 未命中期间每一拍都满足条件，全量进程枚举退化成每秒一次。
    #[cfg(windows)]
    #[test]
    fn repeated_misses_do_not_enumerate_all_processes_every_second() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut cache = SnapshotCache::default();
        let mut calls = 0usize;
        for secs in [0u64, 1, 2, 3, 4] {
            let got = pid_to_name_with(
                &mut cache,
                777,
                false,
                t0 + Duration::from_secs(secs),
                || {
                    calls += 1;
                    Ok(HashMap::new())
                },
            );
            assert_eq!(got, None, "查不到的 PID 不该凭空出现名字");
        }
        assert_eq!(
            calls, 1,
            "首次建表后，最小间隔内不许每秒重跑全量枚举，实测 {calls} 次"
        );

        // 到点必须再给一次机会：刚启动的进程名字要能补上。
        let later = t0 + Duration::from_secs(super::SNAPSHOT_FORCE_MIN_SECS);
        let mut fresh = HashMap::new();
        fresh.insert(777u32, "late.exe".to_string());
        let got = pid_to_name_with(&mut cache, 777, false, later, || {
            calls += 1;
            Ok(fresh.clone())
        });
        assert_eq!(got.as_deref(), Some("late.exe"));
        assert_eq!(calls, 2, "跨过最小间隔必须真的重试一次");
    }
}
