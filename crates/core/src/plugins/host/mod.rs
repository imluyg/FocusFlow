//! 插件宿主 API：将核心功能注册为 Lua 全局表 `focusflow`。
//!
//! 插件通过 `focusflow.*` 访问：
//! - `focusflow.stats(period)` -> total, keys 表
//! - `focusflow.today_count()` -> 今日计数
//! - `focusflow.now()` -> Unix 秒
//! - `focusflow.log(msg)` -> 日志
//! - `focusflow.daily_counts(days)` -> 每日统计
//! - `focusflow.available_years()` -> 年份列表
//! - `focusflow.config_get("section.key")` -> 配置值
//! - `focusflow.store.get/set/delete/list/clear/flush` -> 这个插件自己的 KV（`state.json`）

use std::sync::Arc;

use mlua::{Lua, Table};

use crate::accounting;
use crate::config::FocusFlowConfig;
use crate::db;
use crate::edge_history;
use crate::plugins::plugin_store;
use crate::plugins::resources;
use crate::pomodoro;
use crate::scheduler;

// 番茄钟 / 调度线程的进程级单例在 `singletons.rs`。
mod singletons;
pub(crate) use singletons::{
    begin_scheduler_load, claim_pomodoro, claim_scheduler, commit_scheduler_load,
    record_pomodoro_key, release_scheduler_checked, rollback_scheduler_load, SchedulerSnapshot,
};
use singletons::{ensure_pomodoro_db, pomodoro_timer};
#[cfg(any(test, feature = "test-utils"))]
pub use singletons::{
    pomodoro_owner_for_test, reset_pomodoro_for_test, scheduler_has_owner_for_test,
    scheduler_state_for_test, set_pomodoro_for_test,
};
pub use singletons::{release_scheduler, shutdown_pomodoro, shutdown_pomodoro_if_owned_by};

// 插件 API 的归属/版本收口（内置专属前缀、剪贴板版本闸）在 `api_gate.rs`。
mod api_gate;
pub use api_gate::{
    hide_builtin_only_api, hide_clipboard_api, is_builtin_only_api, BUILTIN_ONLY_API_PREFIXES,
    CLIPBOARD_MIN_PLUGIN_API, EXTENSION_API_NAMES,
};

// 权限闸的装配（Lua 壳 + 问 Gate）在 `permission_guard.rs`。
mod permission_guard;
pub use permission_guard::install_permission_guard;

// `every`/`after`/`on`/`off`/`cancel`/`timers` 的装配在 `timer_api.rs`。
mod timer_api;
pub use timer_api::{install_timer_api, install_timer_api_with_board};

/// 注册宿主 API 到 Lua 全局表 `focusflow`，返回该表。
///
/// `owner` 是调用方的插件文件名（stem）：调度线程按持有者计数，
/// 所以每个会用到它的闭包都要知道自己代表哪个插件。
///
/// 这里注册的是**全量视图**（内置模块与 `[plugins] legacy_layout` 回滚分支）。
/// 用户装的脚本插件要在拿到表之后再过一道 [`hide_builtin_only_api`]，由
/// `PluginManager::load_plugin` 按来源决定 —— 身份由位置决定，不由脚本自己写什么决定（3.1）。
pub fn register_host_api(
    lua: &Lua,
    config: &'static FocusFlowConfig,
    database: Arc<db::Database>,
    owner: &str,
) -> mlua::Result<Table> {
    let host = lua.create_table()?;
    let owner = owner.to_string();

    // 统计查询：period = -1 今日, 0 总计, N 天数。
    // 返回 (total, **按次数降序**的 `{name=,count=}` 数组, 键鼠种类数, 这次没读全的原因)。
    //
    // 为什么由 Rust 排序、且返回数组而不是"名字->次数"的表：`get_stats` 里是
    // `HashMap`，SQL 那句 `ORDER BY cnt DESC` 在返回之前就被抹平了，而插件用
    // `pairs()` 遍历取前十 —— 于是「键鼠排行（Top 10）」其实是**任意十个键**
    // （他机器上不同键名有一百多个，空格这种高频键可能整周都不上榜）。
    // 第三个返回值是真实种类数：以前插件把"榜单行数"当种类数，永远显示 10。
    let stats_fn = lua.create_function(move |lua, period: i64| {
        // 读的是带 `unreadable` 的那一份：从前走 `get_stats*` 那两条二元组口子，
        // 它们把"哪一年没答上来"丢掉了（`queries.rs` 的 ⚠ 就写着这件事），于是移动盘没醒、
        // `-wal` 被握着那一轮，面板把**下界**念成完整答案 —— 而界面那一头早有
        // 「这次没读全」的分栏可以说这句话（`Snapshot::gaps`）。
        // 第四个返回值形状照本文件 `accounting_categories` 的 `(清单, 原因)`：
        // 空串 = 读全了；多一个返回值对旧脚本无害（Lua 取不到就多 `nil`）。
        let totals = match period {
            -1 => db::stats_totals_on(chrono::Local::now().date_naive()),
            0 => db::stats_totals(None, None),
            n if crate::db::queries::is_valid_period(n) => db::stats_totals(Some(n), None),
            // 不合法的周期不许折成"一天"：CLI 那条入口早就用 `is_valid_period` 拦过，
            // 而这里从前是 `-1 / 0 / 其余` 三分 —— `-2` 掉进 `Some(-2)`，`clamp_query_days`
            // 把它抬成 1 ⇒ 面板拿到的是一个**看起来干净**的一日数，`gap` 还是空串。
            n => {
                let gap = format!(
                    "focusflow.stats 收到不合法的周期 {n}（可用：-1 今日 / 0 总计 / 正整数天数）：\
                     这次没有查库"
                );
                tracing::warn!("{gap}");
                let rows = lua.create_table()?;
                return Ok((0i64, rows, 0usize, gap));
            }
        };
        let total = totals.total;
        let gap = totals.unreadable.join("；");
        let key_stats = totals.rows;
        let distinct = key_stats.len();
        let mut ordered: Vec<(&String, &i64)> = key_stats.iter().collect();
        // 排名尺子只许有全仓那一份（`format::cmp_rank_desc`）：插件榜与面板/CLI 的
        // "次数降序、同分按名字"必须是同一把尺子。手抄一份今天逐字等价，但两把尺子
        // 改一漏一正是本仓产出最高的缺陷形状（见 `format.rs` 模块注释里那三次事故）。
        ordered.sort_by(|a, b| crate::format::cmp_rank_desc(a.0.as_str(), a.1, b.0.as_str(), b.1));
        let rows = lua.create_table()?;
        for (idx, (name, count)) in ordered.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("name", name.as_str())?;
            row.set("count", **count)?;
            rows.set(idx + 1, row)?;
        }
        Ok((total, rows, distinct, gap))
    })?;
    host.set("stats", stats_fn)?;

    // 今日计数：交回 (数量, 读不出来的原因)。第二个值是空串 = 读全了 —— 与
    // `stats` / `edge_saved_*` 那一族同形；老脚本只取第一个值照样能用。
    let db_today = Arc::clone(&database);
    let today_fn = lua.create_function(move |_, ()| {
        let (n, why) = db::get_today_count(db_today.writer().map(|w| w.as_ref()));
        Ok((n, why.unwrap_or_default()))
    })?;
    host.set("today_count", today_fn)?;

    // 当前 Unix 秒
    let now_fn = lua.create_function(|_, ()| Ok(chrono::Utc::now().timestamp()))?;
    host.set("now", now_fn)?;

    // 日志
    let log_fn = lua.create_function(|_, msg: String| {
        tracing::info!("[plugin] {msg}");
        Ok(())
    })?;
    host.set("log", log_fn)?;

    // 每日统计（趋势）：第二个返回值是"这次没读全"的原因（空串 = 读全了），
    // 与上面 `stats` 同一形状 —— `get_daily_counts` 那条二元组口子同样丢掉了 `unreadable`。
    //
    // 天数也走 `stats` 那道入口闸：`days.max(1)` 只管下界，`0`（插件作者从 `stats`
    // 那边抄来的「总计」写法）与 `-5` 都会被抬成一天，交回一段**看起来干净**的稠密序列、
    // 原因还是空串。上限在这里也不是"炸不了"就算过关 —— 传 40 000 会被悄悄折成
    // `MAX_QUERY_DAYS`，趋势图上那一段到底覆盖了几天，插件自己说不上来。
    let daily_fn = lua.create_function(|lua, days: i64| {
        if !(1..=crate::db::queries::MAX_QUERY_DAYS).contains(&days) {
            let gap = format!(
                "focusflow.daily_counts 收到不合法的天数 {days}（可用：1..{} 的整数；\
                 本接口没有「今日/总计」这两档，要今日请传 1）：这次没有查库",
                crate::db::queries::MAX_QUERY_DAYS
            );
            tracing::warn!("{gap}");
            let rows = lua.create_table()?;
            return Ok((rows, gap));
        }
        let read = db::daily_counts_totals(days, None);
        let t = lua.create_table()?;
        for (i, (date, count)) in read.series.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("date", date.as_str())?;
            row.set("count", *count)?;
            t.set(i + 1, row)?;
        }
        Ok((t, read.unreadable.join("；")))
    })?;
    host.set("daily_counts", daily_fn)?;

    // 可用年份
    let years_fn = lua.create_function(|_, ()| Ok(db::available_years()))?;
    host.set("available_years", years_fn)?;

    // 配置读取：key = "section.key"
    let cfg_fn = lua.create_function(move |_, key: String| {
        let (section, key) = key.split_once('.').unwrap_or(("", &key));
        let v = config.get(section, key);
        Ok(v)
    })?;
    host.set("config_get", cfg_fn)?;

    // 调试：返回环境信息
    let info_fn = lua.create_function(|_, ()| {
        Ok(format!(
            "FocusFlow {} · {}",
            crate::paths::product_version(),
            crate::paths::app_dir().display()
        ))
    })?;
    host.set("app_info", info_fn)?;

    // ---- 番茄钟 API ----
    // 共享番茄钟实例（进程级单例，见模块顶部），**惰性初始化**：
    // 只有插件真正调用番茄钟 API 时才建库、才起计时线程。早前这里是
    // 「注册即 init_db + spawn」，于是启用任意插件（哪怕与番茄钟无关）
    // 都会把 focusflow_pomodoro.db 建出来，番茄钟插件的停用开关形同虚设。

    let pomo_state_fn = lua.create_function(|lua, ()| {
        let info = pomodoro_timer().get_state_info();
        let t = lua.create_table()?;
        for (k, v) in &info {
            t.set(k.as_str(), *v)?;
        }
        Ok(t)
    })?;
    host.set("pomodoro_state", pomo_state_fn)?;

    let work_owner = owner.clone();
    host.set(
        "pomodoro_start_work",
        lua.create_function(move |_, ()| {
            let t = pomodoro_timer();
            t.start_work().map_err(mlua::Error::RuntimeError)?;
            resources::acquire(resources::POMODORO, &work_owner);
            Ok(())
        })?,
    )?;

    let break_owner = owner.clone();
    host.set(
        "pomodoro_start_break",
        lua.create_function(move |_, ()| {
            let t = pomodoro_timer();
            t.start_break().map_err(mlua::Error::RuntimeError)?;
            resources::acquire(resources::POMODORO, &break_owner);
            Ok(())
        })?,
    )?;

    host.set(
        "pomodoro_toggle_pause",
        lua.create_function(|_, ()| Ok(pomodoro_timer().toggle_pause()))?,
    )?;

    // 「停止」把结局交回面板：`(阶段类型或 nil, 实际秒数, 有没有落库)`。
    // 面板原先无条件说「这一段按完成落库，会算进今日完成」，而没在计时、一秒都没计到、
    // 写库没成这三种情况下它都不成立；休息那半段落了库也不计入今日完成，所以类型也交出。
    let pomo_stop = lua.create_function(|_, ()| {
        let out = match pomodoro_timer().stop() {
            pomodoro::Stopped::Nothing => (None, 0i64, false),
            pomodoro::Stopped::Recorded { rtype, seconds } => (Some(rtype), seconds, true),
            pomodoro::Stopped::SaveFailed { rtype, seconds } => (Some(rtype), seconds, false),
        };
        Ok(out)
    })?;
    host.set("pomodoro_stop", pomo_stop)?;

    // 与 pomodoro_stop 的区别：stop 只结束当前番茄会话、线程继续跑；
    // 这个是插件停用/卸载时在 cleanup 里回收计时线程用。
    host.set(
        "pomodoro_shutdown",
        lua.create_function(|_, ()| {
            shutdown_pomodoro();
            Ok(())
        })?,
    )?;

    // 语义与 pomodoro_stop 不同：skip 是"这段作废"，当前阶段不落库、不计入今日番茄数。
    host.set(
        "pomodoro_skip",
        lua.create_function(|_, ()| {
            pomodoro_timer().skip();
            Ok(())
        })?,
    )?;

    host.set(
        "pomodoro_set_durations",
        lua.create_function(|_, (work, brk): (i64, i64)| {
            pomodoro_timer().set_durations(work, brk);
            Ok(())
        })?,
    )?;

    // 番茄钟历史
    let sessions_fn = lua.create_function(|lua, limit: i64| {
        ensure_pomodoro_db();
        // 第二个返回值是"这一轮没读全"的原因（空串 = 读全了）：从前库打不开也回一张空表，
        // 面板就在「历史记录（最近 20 条）」下面什么都不念 —— 与真的一条没做过长得一样。
        let (sessions, gap) = pomodoro::get_recent_sessions(limit.clamp(1, 100));
        let t = lua.create_table()?;
        for (i, s) in sessions.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("id", s.id)?;
            row.set("type", s.rtype.as_str())?;
            row.set("start", s.start_time.as_str())?;
            row.set("end", s.end_time.as_str())?;
            row.set("actual", s.actual_seconds)?;
            row.set("keys", s.key_count)?;
            t.set(i + 1, row)?;
        }
        Ok((t, gap))
    })?;
    host.set("pomodoro_sessions", sessions_fn)?;

    let summary_fn = lua.create_function(|_, ()| {
        ensure_pomodoro_db();
        // 第四个返回值同上（只取前三个的旧脚本一字不改照样拿到数）
        let (count, keys, secs, gap) = pomodoro::today_summary();
        Ok((count, keys, secs, gap))
    })?;
    host.set("pomodoro_summary", summary_fn)?;

    // 最近一次落库失败的原因（空串 = 没有）。自动走完的阶段没人点按钮，失败只写日志
    // 等于没说；面板每次渲染都读它，直到下一次落库成功。
    host.set(
        "pomodoro_last_save_error",
        lua.create_function(|_, ()| Ok(pomodoro_timer().last_save_error()))?,
    )?;

    // ---- 定时任务 API ----
    // 调度器（进程级单例，见模块顶部），**惰性初始化**：
    // `Scheduler::start` 会 spawn 一个常驻线程并建库，早前在注册时就执行，
    // 于是日程插件被禁用时线程照跑、focusflow_scheduler.db 照样生成。
    // 现在改成首次调用任一日程 API 时才启动，停用插件时经 scheduler_shutdown 回收。
    //
    // 注意连「列出任务」也要先启动：程序重启后 UI 往往只是渲染任务列表，
    // 若读任务不启动调度器，恢复上来的定时任务就永远不会被执行。

    let tasks_owner = owner.clone();
    let tasks_fn = lua.create_function(move |lua, ()| {
        resources::acquire(resources::SCHEDULER, &tasks_owner);
        // 第二个返回值 = 这一轮没读全的原因（空串 = 读全了）。只回清单的话，库打不开时
        // 面板拿到的是一张空表，而"没建过任务"与"读不出来"在界面上长得一模一样。
        let (tasks, gap) = scheduler::all_tasks_read();
        let t = lua.create_table()?;
        for (i, task) in tasks.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("id", task.id)?;
            row.set("name", task.name.as_str())?;
            row.set("target", task.target_path.as_str())?;
            row.set("args", task.args.as_str())?;
            row.set("type", task.schedule_type.as_str())?;
            row.set("time", task.schedule_time.as_str())?;
            row.set("enabled", task.enabled)?;
            row.set("last_run", task.last_run.clone().unwrap_or_default())?;
            // 上一次没启动成功的原因（空串 = 没有）：目标被卸载、白名单拒绝、
            // 调度解不开原先只进日志，面板照旧显示"启用 / 上次执行：从未"。
            row.set("last_error", task.last_error.clone().unwrap_or_default())?;
            row.set(
                "desc",
                scheduler::describe_schedule(&task.schedule_type, &task.schedule_time),
            )?;
            t.set(i + 1, row)?;
        }
        Ok((t, gap))
    })?;
    host.set("scheduler_tasks", tasks_fn)?;

    // 添加：返回 (id, 失败原因)。只回 -1 的话，第三方插件拿到的就是"没成功也没解释"，
    // 而目标被白名单拒 / 调度格式无效 / 库写不进去是三件完全不同的事。
    let add_owner = owner.clone();
    let add_fn = lua.create_function(
        move |_,
              (name, target, args, stype, stime, enabled): (
            String,
            String,
            String,
            String,
            String,
            bool,
        )| {
            resources::acquire(resources::SCHEDULER, &add_owner);
            match scheduler::add_task(&name, &target, &args, &stype, &stime, enabled) {
                Ok(id) => Ok((id, String::new())),
                Err(e) => Ok((-1i64, e.to_string())),
            }
        },
    )?;
    host.set("scheduler_add", add_fn)?;

    // 预检目标 + 参数：返回 (是否可用, 被拒原因)。
    // 让界面能把「为什么点添加没反应」说清楚，而不是只写进日志。
    let check_fn = lua.create_function(|_, (target, args): (String, String)| {
        Ok(match scheduler::check_target(&target, &args) {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e),
        })
    })?;
    host.set("scheduler_check_target", check_fn)?;

    let update_owner = owner.clone();
    let update_fn = lua.create_function(
        move |_,
              (id, name, target, args, stype, stime, enabled): (
            i64,
            String,
            String,
            String,
            String,
            String,
            bool,
        )| {
            resources::acquire(resources::SCHEDULER, &update_owner);
            let r = scheduler::update_task(
                id,
                Some(&name),
                Some(&target),
                Some(&args),
                Some(&stype),
                Some(&stime),
                Some(enabled),
            );
            match r {
                Ok(()) => Ok((true, String::new())),
                Err(e) => Ok((false, e.to_string())),
            }
        },
    )?;
    host.set("scheduler_update", update_fn)?;

    let delete_owner = owner.clone();
    // 与 scheduler_update 同形状：返回 (是否删到, 没删到的原因)。
    // 以前只有一个 bool，"库里读不出来"也会被插件说成"任务不存在"。
    let delete_fn = lua.create_function(move |_, id: i64| {
        resources::acquire(resources::SCHEDULER, &delete_owner);
        let reason = match scheduler::delete_task(id) {
            Ok(true) => String::new(),
            Ok(false) => format!("任务 #{id} 不存在（可能已经被删掉了）"),
            Err(e) => e.to_string(),
        };
        Ok((reason.is_empty(), reason))
    })?;
    host.set("scheduler_delete", delete_fn)?;

    let toggle_owner = owner.clone();
    // 与 scheduler_delete 同形状：返回 (是否改成, 没改成的原因)。
    // 以前这个闭包恒回 Ok(())，"库里没这条"和"库被占住写不进去"都被插件说成"已启用"。
    let toggle_fn = lua.create_function(move |_, (id, enabled): (i64, bool)| {
        resources::acquire(resources::SCHEDULER, &toggle_owner);
        let reason = match scheduler::toggle_task(id, enabled) {
            Ok(true) => String::new(),
            Ok(false) => format!("任务 #{id} 不存在（可能已经被删掉了）"),
            Err(e) => e.to_string(),
        };
        Ok((reason.is_empty(), reason))
    })?;
    host.set("scheduler_toggle", toggle_fn)?;

    // 纯格式校验：不需要库、也不需要调度线程，保持惰性
    let validate_fn = lua.create_function(|_, (stype, stime): (String, String)| {
        let (ok, msg) = scheduler::validate_schedule(&stype, &stime);
        Ok((ok, msg))
    })?;
    host.set("scheduler_validate", validate_fn)?;

    // 插件停用/卸载时在 cleanup 里回收调度线程，否则定时任务会在插件
    // 显示为「已停用」的状态下继续触发。重新启用插件时首次调用任一日程
    // API 会经 claim_scheduler 再把线程起回来。
    // 只回收**本插件**那一份：还有别的插件在用就不停（见 `SchedulerSlot`）。
    let shutdown_owner = owner.clone();
    host.set(
        "scheduler_shutdown",
        lua.create_function(move |_, ()| {
            resources::release(resources::SCHEDULER, &shutdown_owner);
            Ok(())
        })?,
    )?;

    // ---- 记账本 API ----
    // 与番茄钟同理：记账库也改成惰性建库，禁用记账插件时不再碰它的文件。
    //
    // 而且**只在 init_db 成功时才落闩**（同 `ensure_pomodoro_db`）：原来这里是
    // `get_or_init(|| { let _ = accounting::init_db(); })`，闭包永远返回 ()，
    // 所以哪怕一次 `CREATE TABLE` 失败（24 小时在线备份线程正持着库、杀软占着
    // `-wal`、第二个实例正在退出），闩也照样落下、schema 永不重试 —— 之后整个
    // 进程里每次 `accounting_add` 都是 "no such table"，界面却照样回一个 id，
    // 他不重启的话表现是"这几周的账一条都没存下"。
    static ACCOUNTING_DB: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    fn ensure_accounting_db() {
        if ACCOUNTING_DB.get().is_some() {
            return;
        }
        match accounting::init_db() {
            Ok(()) => {
                let _ = ACCOUNTING_DB.set(());
            }
            Err(e) => tracing::error!("记账库初始化失败，下次调用会重试: {e}"),
        }
    }

    /// 把 Lua 交来的筛选表读成 `[accounting::PageQuery]`（缺键走默认）。
    ///
    /// 不认识的排序当日期倒序走，并留一行日志：排序是宿主白名单里的一条，
    /// 面板只会送这四档；**不进 gap** —— gap 说的是"这一页没读全"，一页明明读全了
    /// 却因为排序写法被藏起来比"按日期排"更糟。
    fn page_query_from_lua(spec: &Table) -> accounting::PageQuery {
        let num = |key: &str, default: i64| -> i64 {
            match spec.get::<mlua::Value>(key) {
                Ok(mlua::Value::Integer(i)) => i,
                Ok(mlua::Value::Number(f)) if f.is_finite() => f as i64,
                Ok(mlua::Value::String(s)) => {
                    s.to_string_lossy().trim().parse::<i64>().unwrap_or(default)
                }
                _ => default,
            }
        };
        let text = |key: &str| -> Option<String> {
            match spec.get::<mlua::Value>(key) {
                Ok(mlua::Value::String(s)) => {
                    let t = s.to_string_lossy().trim().to_string();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t)
                    }
                }
                _ => None,
            }
        };
        let sort_raw = text("sort").unwrap_or_default();
        let sort = match accounting::Sort::parse(&sort_raw) {
            Some(s) => s,
            None => {
                tracing::warn!("记账列表的排序方式「{sort_raw}」不认识，这一次按日期倒序");
                accounting::Sort::DateDesc
            }
        };
        accounting::PageQuery {
            page: num("page", 1),
            page_size: num("size", 10),
            category: text("category"),
            subcategory: text("subcategory"),
            keyword: text("keyword"),
            date_from: text("from"),
            date_to: text("to"),
            rtype: text("type"),
            sort,
        }
    }

    let acc_add = lua.create_function(
        |_,
         (rtype, item, store, date, amount, cat, sub, note): (
            String,
            String,
            String,
            String,
            f64,
            String,
            String,
            String,
        )| {
            ensure_accounting_db();
            // 交回 (新行 id 或 -1, 为什么没写进去)：面板以前对 `-1` 只会念「库正被占用或
            // 打不开」，而日期不认、类型不合法也走同一个码 —— 填了 `2026-13-01` 的人
            // 被告知去查数据库。
            Ok(
                match accounting::add_expense_outcome(
                    &rtype,
                    &item,
                    if store.is_empty() {
                        None
                    } else {
                        Some(store.as_str())
                    },
                    &date,
                    amount,
                    if cat.is_empty() {
                        None
                    } else {
                        Some(cat.as_str())
                    },
                    if sub.is_empty() {
                        None
                    } else {
                        Some(sub.as_str())
                    },
                    if note.is_empty() {
                        None
                    } else {
                        Some(note.as_str())
                    },
                ) {
                    Ok(id) => (id, String::new()),
                    Err(why) => (-1i64, why),
                },
            )
        },
    )?;
    host.set("accounting_add", acc_add)?;

    // 分页 + 筛选查询（结构化入参）：返回 (records, total, gap)。
    // 第三个值是"这一份读数完整吗"：空串 = 读全了；非空 = 库打不开/条数或明细读不出来，
    // 或者某个筛选条件没被认出来（排序/类型写了个不认识的值）。少了它，面板会把
    // "读不出来"画成"共 0 条"，而库里的记录一条都没少。
    let acc_query = lua.create_function(|lua, spec: Table| {
        ensure_accounting_db();
        let q = page_query_from_lua(&spec);
        let (records, total, gap) = accounting::get_expenses_page_q(&q);
        let t = lua.create_table()?;
        for (i, e) in records.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("id", e.id)?;
            row.set("type", e.rtype.as_str())?;
            row.set("item", e.item_name.as_str())?;
            row.set("store", e.store.clone().unwrap_or_default())?;
            row.set("date", e.purchase_date.as_str())?;
            row.set("amount", e.amount)?;
            row.set("category", e.category.clone().unwrap_or_default())?;
            row.set("subcategory", e.subcategory.clone().unwrap_or_default())?;
            row.set("note", e.note.clone().unwrap_or_default())?;
            t.set(i + 1, row)?;
        }
        Ok((t, total, gap))
    })?;
    host.set("accounting_query_page", acc_query)?;

    // 同一份筛选的合计：与列表共用同一个 WHERE 构造器（`accounting::build_filters`），
    // 面板上那句「本筛选共 N 条：支出 X · 收入 Y」就是这一条。
    let acc_totals = lua.create_function(|_, spec: Table| {
        ensure_accounting_db();
        let q = page_query_from_lua(&spec);
        let (expense, income, count, gap) = accounting::filter_totals(&q);
        Ok((expense, income, count, gap))
    })?;
    host.set("accounting_filter_totals", acc_totals)?;

    // 统计概览：`(表 | nil, 没读全的原因)`。一次给齐本月合计、最大一笔、近 N 个月序列、
    // 本月分类排行 —— 面板的统计子页不该为四样东西各挖一趟库。
    let acc_overview = lua.create_function(|lua, (ym, months): (String, i64)| {
        ensure_accounting_db();
        let (ov, gap) = accounting::overview(&ym, months);
        let Some(ov) = ov else {
            return Ok((mlua::Value::Nil, gap));
        };
        let t = lua.create_table()?;
        t.set("month", ov.ym.as_str())?;
        t.set("expense", ov.expense)?;
        t.set("income", ov.income)?;
        t.set("count", ov.count)?;
        t.set("days", ov.days)?;
        t.set("month_days", ov.month_days)?;
        match &ov.max_expense {
            Some(m) => {
                t.set("max_item", m.item.as_str())?;
                t.set("max_amount", m.amount)?;
                t.set("max_date", m.date.as_str())?;
            }
            None => {
                t.set("max_item", mlua::Value::Nil)?;
                t.set("max_amount", mlua::Value::Nil)?;
                t.set("max_date", mlua::Value::Nil)?;
            }
        }
        let ms = lua.create_table()?;
        for (i, m) in ov.months.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("ym", m.ym.as_str())?;
            row.set("expense", m.expense)?;
            row.set("income", m.income)?;
            ms.set(i + 1, row)?;
        }
        t.set("months", ms)?;
        let cs = lua.create_table()?;
        for (i, c) in ov.cats.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("category", c.category.as_str())?;
            row.set("expense", c.expense)?;
            row.set("income", c.income)?;
            row.set("count", c.count)?;
            cs.set(i + 1, row)?;
        }
        t.set("cats", cs)?;
        Ok((mlua::Value::Table(t), gap))
    })?;
    host.set("accounting_overview", acc_overview)?;

    // 分类列表：`(名字数组, 这次没读全的原因)`，原因空串 = 读全了。
    // 第二个值必须交出去：面板拿这份清单去过「用户筛的分类还在不在」，
    // 读不动的那一轮清单是残缺的，据它下结论会把用户的筛选条件当成悬空清掉。
    let acc_cats = lua.create_function(|lua, ()| {
        ensure_accounting_db();
        let (cats, why) = accounting::get_all_categories();
        let t = lua.create_table()?;
        for (i, c) in cats.iter().enumerate() {
            t.set(i + 1, c.name.as_str())?;
        }
        Ok((t, why))
    })?;
    host.set("accounting_categories", acc_cats)?;

    // 分类管理：添加分类（返回 (id, 失败原因)；成功时 id > 0、原因为空串）
    let acc_cat_add = lua.create_function(|_, (name, ctype): (String, String)| {
        ensure_accounting_db();
        let id = accounting::add_category(&name, &ctype, &[]);
        // 面板读的是 `local ok, msg = focusflow.accounting_category_add(...)`，而这里
        // 原来只回一个 id ⇒ msg 恒为 nil，界面只能说"添加分类失败："四个字。
        let trimmed = name.trim();
        let msg = if id >= 0 {
            String::new()
        } else if trimmed.is_empty() {
            "分类名不能是空的（也别只打空格）".to_string()
        } else {
            // 这一问只是给"为什么没写进去"挑话说法，本身不改变结果：
            // 读不出来的时候**两种说法都不许说** —— 既不能说"已经存在"（那是假的可能让人去改类型），
            // 也不能把原因全推给"写入失败"而不交代这一轮连查重都没做成。
            match accounting::category_type(trimmed) {
                accounting::CategoryType::Value(_) => {
                    format!("分类 [{trimmed}] 已经存在，要改类型请用「修改分类」")
                }
                accounting::CategoryType::Absent => {
                    "记账库没打开或写入失败（详见日志）".to_string()
                }
                accounting::CategoryType::Unreadable(why) => {
                    format!("写入失败，而这一轮说不出它是否已存在：{why}")
                }
            }
        };
        Ok((id, msg))
    })?;
    host.set("accounting_category_add", acc_cat_add)?;

    // 重命名分类（同步历史记录）：(ok, msg)；第三个参数修改类型，空串表示保持原类型
    let acc_cat_rename =
        lua.create_function(|_, (old_name, new_name, ctype): (String, String, String)| {
            ensure_accounting_db();
            let ctype = if ctype.is_empty() {
                None
            } else {
                Some(ctype.as_str())
            };
            Ok(accounting::update_category(&old_name, &new_name, ctype))
        })?;
    host.set("accounting_category_rename", acc_cat_rename)?;

    // 删除分类：(ok, msg)。第二/第三个可选参数决定该分类下**已有记录**的去向
    // （缺省 `keep` = 老行为；`unclassified` = 改成未分类；`move` + 目标分类名）。
    let acc_cat_del = lua.create_function(
        |_, (name, mode, target): (String, Option<String>, Option<String>)| {
            ensure_accounting_db();
            let mode = mode.unwrap_or_default();
            let target = target.unwrap_or_default();
            match accounting::CategoryDeleteMode::parse(&mode, &target) {
                Ok(m) => Ok(accounting::delete_category_with(&name, m)),
                Err(why) => Ok((false, why)),
            }
        },
    )?;
    host.set("accounting_category_delete", acc_cat_del)?;

    // 删除分类前先数一下：这个分类下有几条记录，返回 (条数, 读不出来的原因)。
    // 面板据它决定"直接删"还是"先问这批记录怎么办"。
    let acc_cat_count = lua.create_function(|_, name: String| {
        ensure_accounting_db();
        Ok(accounting::category_record_count(&name))
    })?;
    host.set("accounting_category_record_count", acc_cat_count)?;

    // 查询分类类型（expense/income/both），返回 `(类型, 没答上的原因)`：
    // 原样只回一个字符串时，「这个分类没设类型」与「这一轮读不出来」在插件里是同一个空串，
    // 分类表那一格于是被印成「双向」，而「修改分类」弹窗会留着上一个分类的类型显示、
    // 用户按保存就把旧值写进去。第二个值空串 = 这一轮答上了。
    //
    // 注意：这里曾同时注册过一个「修改分类类型」的同名写接口，被本块覆盖成
    // 不可达死代码 —— 而 Lua 插件按注释把它当读接口用（返回值是类型字符串，
    // 解包成 `(ok, msg)` 会误判成功）。修改类型现由
    // `accounting_category_rename(old, new, ctype)` 的第三个参数承担。
    //
    // ensure 不可省：category_type 内部走 accounting::open()，而它是
    // Connection::open —— 库文件不存在时会顺手建出一个没有任何表的空库。
    let acc_cat_type = lua.create_function(|_, name: String| {
        ensure_accounting_db();
        Ok(match accounting::category_type(&name) {
            accounting::CategoryType::Value(v) => (v, String::new()),
            accounting::CategoryType::Absent => (String::new(), String::new()),
            accounting::CategoryType::Unreadable(why) => (String::new(), why),
        })
    })?;
    host.set("accounting_category_type", acc_cat_type)?;

    // 添加子分类：(ok, msg)
    let acc_sub_add = lua.create_function(|_, (cat, sub): (String, String)| {
        ensure_accounting_db();
        Ok(accounting::add_subcategory(&cat, &sub))
    })?;
    host.set("accounting_subcategory_add", acc_sub_add)?;

    // 重命名子分类：(ok, msg)
    let acc_sub_rename =
        lua.create_function(|_, (cat, old_sub, new_sub): (String, String, String)| {
            ensure_accounting_db();
            Ok(accounting::update_subcategory(&cat, &old_sub, &new_sub))
        })?;
    host.set("accounting_subcategory_rename", acc_sub_rename)?;

    // 删除子分类：(ok, msg)
    let acc_sub_del = lua.create_function(|_, (cat, sub): (String, String)| {
        ensure_accounting_db();
        Ok(accounting::delete_subcategory(&cat, &sub))
    })?;
    host.set("accounting_subcategory_delete", acc_sub_del)?;

    // 子分类列表：`(名字数组, 这一轮没答上来的原因)`，与上面 accounting_categories 同形状。
    // 第二个值必须交出去：面板的下拉框与「分类管理」右侧那张表只有这一份清单可看，
    // 读不动的那一轮交回的是**残缺**清单，据它印"这个分类没有子分类"就是假读数。
    let acc_subs = lua.create_function(|lua, cat: String| {
        ensure_accounting_db();
        let (subs, why) = accounting::subcategories_readout(&cat);
        let t = lua.create_table()?;
        for (i, s) in subs.iter().enumerate() {
            t.set(i + 1, s.as_str())?;
        }
        Ok((t, why))
    })?;
    host.set("accounting_subcategories", acc_subs)?;

    // 按 id 查询：`(记录 | nil, 这一条为什么没答上)`。第二个值必须交出去 ——
    // 「没有这一条」与「读不出来」在面板上长得一模一样（编辑按钮都什么都不做）。
    let acc_get = lua.create_function(|lua, id: i64| {
        ensure_accounting_db();
        let (found, why) = accounting::get_expense_readout(id);
        let Some(e) = found else {
            return Ok((mlua::Value::Nil, why));
        };
        let row = lua.create_table()?;
        row.set("id", e.id)?;
        row.set("type", e.rtype.as_str())?;
        row.set("item", e.item_name.as_str())?;
        row.set("store", e.store.clone().unwrap_or_default())?;
        row.set("date", e.purchase_date.as_str())?;
        row.set("amount", e.amount)?;
        row.set("category", e.category.clone().unwrap_or_default())?;
        row.set("subcategory", e.subcategory.clone().unwrap_or_default())?;
        row.set("note", e.note.clone().unwrap_or_default())?;
        Ok((mlua::Value::Table(row), why))
    })?;
    host.set("accounting_get", acc_get)?;

    // 更新记录（含渠道/子分类/备注）
    let acc_update = lua.create_function(
        |_,
         (id, rtype, item, store, date, amount, cat, sub, note): (
            i64,
            String,
            String,
            String,
            String,
            f64,
            String,
            String,
            String,
        )| {
            ensure_accounting_db();
            let e = accounting::Expense {
                id,
                rtype,
                item_name: item,
                store: if store.is_empty() { None } else { Some(store) },
                purchase_date: date,
                amount,
                category: if cat.is_empty() { None } else { Some(cat) },
                subcategory: if sub.is_empty() { None } else { Some(sub) },
                delivery_date: None,
                record_time: String::new(),
                note: if note.is_empty() { None } else { Some(note) },
            };
            // 与 `accounting_add` 同形状：第二个返回值是「哪条规则拒的」，空串才算改成
            // 了。只回一个 bool 时面板把「日期不认」「类型不合法」「这条已经不在」
            // 「库打不开」念成同一句，而第一种是用户自己改一个字就能好的。
            Ok(match accounting::update_expense_outcome(id, &e) {
                Ok(()) => (true, String::new()),
                Err(why) => (false, why),
            })
        },
    )?;
    host.set("accounting_update", acc_update)?;

    // 月度汇总（含分类明细）：返回 (支出, 收入, 条数, [{category, net}], 没读全的原因)。
    // 最后那个值空串才许面板把这几个数当成这个月的结论 —— 读不出来的账不能印成
    // 「总支出 0.00 / 记录数 0 /（本月暂无分类明细）」。
    let acc_monthly = lua.create_function(|lua, ym: String| {
        ensure_accounting_db();
        let (expense, income, count, cat_stats, gap) = accounting::monthly_summary_detail(&ym);
        let t = lua.create_table()?;
        for (i, (cat, net)) in cat_stats.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("category", cat.as_str())?;
            row.set("net", *net)?;
            t.set(i + 1, row)?;
        }
        Ok((expense, income, count, t, gap))
    })?;
    host.set("accounting_monthly_detail", acc_monthly)?;

    // 分类盈亏：返回 ([{category, invested, earned, count}], 没读全的原因)
    // 两个可选参数是日期范围（两端都含，`YYYY-MM-DD`，缺省 = 全时段）：零参调用照旧。
    let acc_cat_profit =
        lua.create_function(|lua, (from, to): (Option<String>, Option<String>)| {
            ensure_accounting_db();
            let (data, gap) = accounting::category_profit_loss_range(
                from.as_deref().unwrap_or(""),
                to.as_deref().unwrap_or(""),
            );
            let t = lua.create_table()?;
            for (i, (cat, inv, earn, cnt)) in data.iter().enumerate() {
                let row = lua.create_table()?;
                row.set("category", cat.as_str())?;
                row.set("invested", *inv)?;
                row.set("earned", *earn)?;
                row.set("count", *cnt)?;
                t.set(i + 1, row)?;
            }
            Ok((t, gap))
        })?;
    host.set("accounting_category_profit", acc_cat_profit)?;

    // 细分盈亏：返回 ([{subcategory, invested, earned, count}], 没读全的原因)
    // 第三个/第四个参数是可选日期范围（同上）；分类按展示表达式匹配，于是「(未分类)」也能下钻。
    let acc_sub_profit = lua.create_function(
        |lua, (cat, from, to): (String, Option<String>, Option<String>)| {
            ensure_accounting_db();
            let (data, gap) = accounting::subcategory_profit_loss_range(
                &cat,
                from.as_deref().unwrap_or(""),
                to.as_deref().unwrap_or(""),
            );
            let t = lua.create_table()?;
            for (i, (sub, inv, earn, cnt)) in data.iter().enumerate() {
                let row = lua.create_table()?;
                row.set("subcategory", sub.as_str())?;
                row.set("invested", *inv)?;
                row.set("earned", *earn)?;
                row.set("count", *cnt)?;
                t.set(i + 1, row)?;
            }
            Ok((t, gap))
        },
    )?;
    host.set("accounting_subcategory_profit", acc_sub_profit)?;

    // 距今多久：入参 id 数组，返回 ([{id, years, days}], [「哪一条没答上、为什么」])。
    // 第二个值必须有：面板原先在没命中时连结果弹窗都不开，"没填日期"与"库被占住"
    // 与"这条已被删掉"全是同一个"按钮按了没反应"。
    let acc_days_ago = lua.create_function(|lua, ids: Vec<i64>| {
        ensure_accounting_db();
        let (data, misses) = accounting::days_ago(&ids);
        let t = lua.create_table()?;
        for (i, (id, years, days)) in data.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("id", *id)?;
            row.set("years", *years)?;
            row.set("days", *days)?;
            t.set(i + 1, row)?;
        }
        Ok((t, misses))
    })?;
    host.set("accounting_days_ago", acc_days_ago)?;

    let acc_list = lua.create_function(|lua, limit: i64| {
        ensure_accounting_db();
        // 上限放宽到 10000：记账本分页/查询需要全量记录（Lua 侧过滤 + 分页）
        let expenses = accounting::get_all_expenses(limit.clamp(1, 10000));
        let t = lua.create_table()?;
        for (i, e) in expenses.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("id", e.id)?;
            row.set("type", e.rtype.as_str())?;
            row.set("item", e.item_name.as_str())?;
            row.set("date", e.purchase_date.as_str())?;
            row.set("amount", e.amount)?;
            row.set("category", e.category.clone().unwrap_or_default())?;
            row.set("subcategory", e.subcategory.clone().unwrap_or_default())?;
            t.set(i + 1, row)?;
        }
        Ok(t)
    })?;
    host.set("accounting_list", acc_list)?;

    let acc_delete = lua.create_function(|_, id: i64| {
        ensure_accounting_db();
        Ok(accounting::delete_expense(id))
    })?;
    host.set("accounting_delete", acc_delete)?;

    let acc_summary = lua.create_function(|_, ym: String| {
        ensure_accounting_db();
        let (expense, income) = accounting::monthly_summary(&ym);
        Ok((expense, income))
    })?;
    host.set("accounting_summary", acc_summary)?;

    // ---- Edge 历史 API ----
    // 插件跑在主线程（Lua 状态机非 Send），而 Edge 库一次同步读取最坏要等
    // 300ms busy 超时 + 三轮 ≤100MB 整文件复制，会把界面整个冻住。
    // 因此 edge_update_today 只**启动**后台刷新并返回是否启动成功；
    // 结果落在本地缓存库，渲染时用 edge_saved_today / edge_saved_total 取。
    let edge_update = lua.create_function(|_, ()| Ok(edge_history::spawn_update_today()))?;
    host.set("edge_update_today", edge_update)?;

    // 后台刷新状态："idle" | "running" | "ok" | "fail"
    let edge_state = lua.create_function(|_, ()| Ok(edge_history::refresh_state()))?;
    host.set("edge_refresh_state", edge_state)?;

    let edge_counts = lua.create_function(|lua, days: i64| {
        // 读不出本地缓存与"从没刷过"对第三方仍是同一张空表（签名不动），但**第二个返回值**
        // 交出原因：内置挂件据此把峰值画成"读不出来"而不是 "—"。日志照旧要出声，
        // 因为第三方脚本只看第一个值，它拿到空表时不会知道自己问不出结果。
        let (data, why) = match edge_history::get_edge_history_counts(days.clamp(1, 90)) {
            Ok(rows) => (rows, None::<String>),
            Err(e) => {
                tracing::error!("Edge 趋势读不出来: {e}");
                (Vec::new(), Some(e))
            }
        };
        let t = lua.create_table()?;
        for (i, (date, count)) in data.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("date", date.as_str())?;
            row.set("count", *count)?;
            t.set(i + 1, row)?;
        }
        Ok((t, why))
    })?;
    host.set("edge_counts", edge_counts)?;

    // 今日数 / 总数也取自本地缓存库：这两个名字是早先的直接读 Edge 版本，第三方
    // 脚本在用，所以保留签名（永远返回整数、没刷新过就是 0），但绝不碰 Edge 文件。
    // 否则插件一调它们，就把 ea7b2d3 刚修掉的主线程卡顿（300ms busy + 三轮
    // ≤100MB 复制）原样请回来。
    //
    // 「问不出来」也只会交回 0（签名不许动），所以那一支必须同时**出声**：
    // 否则日志里一个字没有，而面板上是一个看着像真话的 0。
    let edge_today = lua.create_function(|_, ()| {
        let saved = match edge_history::get_edge_history_saved_today() {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("Edge 今日数读不出来（这个通道只会交回 0）: {e}");
                None
            }
        };
        Ok(saved.unwrap_or(0))
    })?;
    host.set("edge_today_count", edge_today)?;

    let edge_total = lua.create_function(|_, ()| {
        let saved = match edge_history::get_edge_history_saved_total() {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("Edge 总数读不出来（这个通道只会交回 0）: {e}");
                None
            }
        };
        Ok(saved.unwrap_or(0))
    })?;
    host.set("edge_total_count", edge_total)?;

    // 本地缓存（上次刷新保存的值），插件重启后恢复显示。
    //
    // 这里多交回**第二个值**（说不出时的原因）：Lua 的 `local x = f()` 只取第一个返回值，
    // 第三方脚本一字不改照样拿到数值或 nil；内置挂件读第二个值，才画得出"读不出来"
    // 与"从没刷过"这两种不同结局。
    let edge_saved_today =
        lua.create_function(|_, ()| match edge_history::get_edge_history_saved_today() {
            Ok(v) => Ok((v, None::<String>)),
            Err(e) => Ok((None::<i64>, Some(e))),
        })?;
    host.set("edge_saved_today", edge_saved_today)?;

    let edge_saved_total =
        lua.create_function(|_, ()| match edge_history::get_edge_history_saved_total() {
            Ok(v) => Ok((v, None::<String>)),
            Err(e) => Ok((None::<i64>, Some(e))),
        })?;
    host.set("edge_saved_total", edge_saved_total)?;

    // ---- 通用存储 `focusflow.store.*`（方案 3.5）----
    //
    // 六个函数都交 `(结果, 原因?)`：第二个值是"读不出来 / 写不进去"这句话，
    // 与上面 `edge_saved_today` 一族同一个口径。老脚本只取第一个返回值照样能用，
    // 而**三态分得开**：`get` 交回 `(nil, nil)` 是"这个键没写过"，`(nil, "…")` 是
    // "这份存储读不出来" —— 把后者画成前者，就是本仓修过两轮的那个症状（把"读不出来"
    // 印成"没有"）。
    //
    // 键在这里只是一个字符串参数，进 `plugin_store` 之后只当 JSON 的键名用；
    // 路径那一头永远固定为 `state.json`，插件给什么都拼不出第二格（3.5 的硬约束）。
    let store = lua.create_table()?;
    let owner_for_get = owner.clone();
    store.set(
        "get",
        lua.create_function(move |lua, key: String| {
            let owner = owner_for_get.clone();
            match plugin_store::get(&owner, &key) {
                Ok(Some(v)) => Ok((json_to_lua(lua, &v)?, None::<String>)),
                Ok(None) => Ok((mlua::Value::Nil, None::<String>)),
                Err(e) => Ok((mlua::Value::Nil, Some(e))),
            }
        })?,
    )?;
    let owner_for_set = owner.clone();
    let set_config: &'static FocusFlowConfig = config;
    store.set(
        "set",
        lua.create_function(move |_, (key, value): (String, mlua::Value)| {
            let owner = owner_for_set.clone();
            let limits = plugin_store::Limits::from_config(set_config);
            let json = match lua_to_json(value, 0) {
                Ok(v) => v,
                // 转不动的值（函数、userdata、NaN）算**这次没写**，并把原因说清；
                // 悄悄写成 null 的话，插件下次读回来只会看到一个说不清的假值。
                Err(e) => return Ok((false, Some(e))),
            };
            match plugin_store::set(&owner, &key, json, &limits) {
                Ok(()) => Ok((true, None::<String>)),
                Err(e) => Ok((false, Some(e))),
            }
        })?,
    )?;
    let owner_for_del = owner.clone();
    store.set(
        "delete",
        lua.create_function(move |_, key: String| {
            let owner = owner_for_del.clone();
            match plugin_store::delete(&owner, &key) {
                Ok(removed) => Ok((removed, None::<String>)),
                Err(e) => Ok((false, Some(e))),
            }
        })?,
    )?;
    let owner_for_list = owner.clone();
    store.set(
        "list",
        lua.create_function(move |lua, ()| {
            let owner = owner_for_list.clone();
            match plugin_store::list(&owner) {
                Ok(pairs) => {
                    let t = lua.create_table()?;
                    for (k, v) in pairs {
                        t.set(k.as_str(), json_to_lua(lua, &v)?)?;
                    }
                    Ok((t, None::<String>))
                }
                Err(e) => Ok((lua.create_table()?, Some(e))),
            }
        })?,
    )?;
    let owner_for_clear = owner.clone();
    store.set(
        "clear",
        lua.create_function(move |_, ()| {
            let owner = owner_for_clear.clone();
            match plugin_store::clear(&owner) {
                Ok(n) => Ok((n as i64, None::<String>)),
                Err(e) => Ok((0i64, Some(e))),
            }
        })?,
    )?;
    // 第六个：当场问一次落盘的结局。去抖意味着 `set` 返回时盘上还没动，
    // 少了这一条，"写好了"这句话在插件作者那一头就永远没有证据（配置那一头红过一次）。
    let owner_for_flush = owner.clone();
    store.set(
        "flush",
        lua.create_function(move |_, ()| {
            let owner = owner_for_flush.clone();
            match plugin_store::flush(&owner) {
                Ok(wrote) => Ok((wrote, None::<String>)),
                Err(e) => Ok((false, Some(e))),
            }
        })?,
    )?;
    host.set("store", store)?;

    // 剪贴板（v2 / `PLUGIN_API = 3`）：只文本。读是"最近一条文本"，写走与界面同一条
    // `clipboard::write_text`（自写抑制、重试都在那一头，插件不能绕开）。
    // 上限沿用它：16 KB。读超限不截断、带着原因回来；写超限直接拒。
    // 权限在动词上：`clipboard.read` / `clipboard.write`，由 `install_permission_guard` 装壳。
    let clip = lua.create_table()?;
    clip.set(
        "read_text",
        lua.create_function(|_, ()| {
            match crate::clipboard::latest_text(crate::clipboard::DEFAULT_MAX_TEXT_BYTES) {
                Ok(Some(text)) => Ok((Some(text), None::<String>)),
                Ok(None) => Ok((None, None::<String>)),
                Err(e) => Ok((None, Some(e))),
            }
        })?,
    )?;
    clip.set(
        "write_text",
        lua.create_function(|_, text: String| {
            let limit = crate::clipboard::DEFAULT_MAX_TEXT_BYTES;
            if text.len() > limit {
                return Ok((
                    false,
                    Some(format!("文本有 {} 字节，超过上限 {limit} 字节", text.len())),
                ));
            }
            match crate::clipboard::write_text(&text) {
                Ok(()) => Ok((true, None::<String>)),
                Err(e) => Ok((false, Some(e))),
            }
        })?,
    )?;
    host.set("clipboard", clip)?;

    // 通用的一问（方案 3.4 / 9.1）：`focusflow.query{ from=, to=, group_by=, metric=, limit= }`。
    //
    // 这一格是把 `stats` / `daily_counts` 那几条各自为政的读法收成一个入口，
    // 而它**不写自己的 SQL**：全部走 `db::queries::query_range`，与看板页、活跃分析同一批读手。
    // 交回 `(行数组, 原因)` 两值，与 `stats` 那条同一形状：读不出来的那一半必须能说出来，
    // 不许折成"榜是空的"。
    let query_fn = lua.create_function(|lua, spec: mlua::Value| {
        use crate::db::queries::{self, GroupBy, Metric};
        let empty = lua.create_table()?;
        let mlua::Value::Table(table) = spec else {
            return Ok((
                empty,
                Some(
                    "focusflow.query 要一张参数表，例如 { from=\"2026-10-01\", to=\"2026-11-03\", \
                     group_by=\"day\", metric=\"count\" }"
                        .to_string(),
                ),
            ));
        };
        let text = |key: &str| -> Option<String> {
            match table.get::<mlua::Value>(key) {
                Ok(mlua::Value::String(s)) => Some(s.to_string_lossy()),
                Ok(mlua::Value::Integer(n)) => Some(n.to_string()),
                _ => None,
            }
        };
        let group = match text("group_by").as_deref() {
            None => GroupBy::Day,
            Some(raw) => match GroupBy::parse(raw) {
                Some(g) => g,
                None => {
                    return Ok((
                        empty,
                        Some(format!(
                            "group_by=「{raw}」认不得：可写 day / hour / app / device / key"
                        )),
                    ));
                }
            },
        };
        let metric = match text("metric").as_deref() {
            None => Metric::Count,
            Some(raw) => match Metric::parse(raw) {
                Some(m) => m,
                None => {
                    return Ok((
                        empty,
                        Some(format!("metric=「{raw}」认不得：可写 count / seconds")),
                    ));
                }
            },
        };
        // 区间：`days = N`（含今天往回数 N 天）与 `from`/`to` 二选一，两个都给不许猜哪一个
        let today = chrono::Local::now().date_naive();
        let span = match (text("days"), text("from")) {
            (Some(_), Some(_)) => {
                return Ok((
                    empty,
                    Some(
                        "focusflow.query 的 days 与 from 只能给一个：一个说「含今天往回数几天」，\
                         一个说「从哪一天起」"
                            .to_string(),
                    ),
                ))
            }
            // `days` 已经决定了区间的**两端**（今天往回数 N 天），再给一个 `to` 只有两种
            // 处理法：拒绝，或悄悄丢掉 —— 后者返回的窗口不按作者写的结束日，而 `gap` 还是
            // 空串、图照画，作者没有任何办法看出那个 `to` 没被采纳。
            (Some(_), None) if text("to").is_some() => return Ok((
                empty,
                Some(
                    "focusflow.query 的 days 与 to 只能给一个：days 说的是「含今天往回数几天」，\
                         结束日已经定在今天了 —— 要点名结束日请改用 from/to"
                        .to_string(),
                ),
            )),
            (Some(raw), None) => match raw.parse::<i64>() {
                Ok(n) if (1..=crate::db::queries::MAX_QUERY_DAYS).contains(&n) => {
                    // `n` 已经夹在 1..=上限里；`date_minus_days` 只在减穿历元时才交 None
                    let from = crate::db::queries::date_minus_days(today, n - 1).unwrap_or(today);
                    (from, today)
                }
                Ok(n) => {
                    return Ok((
                        empty,
                        Some(format!(
                            "days={n} 不在 1..={} 天里：这一问不查库（要全部历史请用 stats(0)）",
                            crate::db::queries::MAX_QUERY_DAYS
                        )),
                    ))
                }
                Err(_) => {
                    return Ok((empty, Some(format!("days=「{raw}」读不出天数：要写正整数"))))
                }
            },
            (None, Some(raw)) => match chrono::NaiveDate::parse_from_str(&raw, "%Y-%m-%d") {
                Ok(from) => {
                    let to = match text("to") {
                        Some(t) => match chrono::NaiveDate::parse_from_str(&t, "%Y-%m-%d") {
                            Ok(d) => d,
                            Err(e) => {
                                return Ok((
                                    empty,
                                    Some(format!("to=「{t}」不是 YYYY-MM-DD（{e}）：这一问不查库")),
                                ))
                            }
                        },
                        None => today,
                    };
                    // 反着写的窗口不猜：`query_range` 会把两端对调，作者拿到的是
                    // `[to, from]` 那一段，而 `gap` 空着、图和列表照画 —— 与 days 那两条
                    // 冲突同一族（看着对、其实不是他写的那一问）。这里当场拒绝并点名。
                    if from > to {
                        return Ok((
                            empty,
                            Some(format!(
                                "focusflow.query 的区间反了：from={from} 晚于 to={to} —— \
                                 依次写 from（起点）与 to（终点）"
                            )),
                        ));
                    }
                    (from, to)
                }
                Err(e) => {
                    return Ok((
                        empty,
                        Some(format!(
                            "from=「{raw}」不是 YYYY-MM-DD（{e}）：这一问不查库"
                        )),
                    ))
                }
            },
            (None, None) => {
                return Ok((
                    empty,
                    Some(
                        "focusflow.query 没给区间：请写 days = N，或 from = \"YYYY-MM-DD\" \
                         （to 可以省，省了就是今天）"
                            .to_string(),
                    ),
                ))
            }
        };
        let (from, to) = span;
        // `query_range` 的文档把"跨度上限由调用方先判"写在这一层，而从前只有 `days`
        // 走过那道闸：`from`/`to` 可以写成 0001..9999，按日那一支会为**每一天**建一格
        // （三百多万格、三百多万个标签串），前面还要按年份逐个探库 —— 一次调用就能把
        // 界面线程钉住，插件的错不该表现成整个应用卡死。这里补上同一道上限。
        let span_days = (to - from).num_days() + 1;
        if span_days > crate::db::queries::MAX_QUERY_DAYS {
            return Ok((
                empty,
                Some(format!(
                    "focusflow.query 的区间有 {span_days} 天，超过 {} 天上限：请缩小 from/to \
                     （要全部历史请用 stats(0)）",
                    crate::db::queries::MAX_QUERY_DAYS
                )),
            ));
        }
        let limit = match text("limit") {
            Some(raw) => match raw.parse::<i64>() {
                Ok(n) if n >= 0 => n as usize,
                Ok(n) => {
                    return Ok((
                        empty,
                        Some(format!("limit={n} 是负数：要 0（不截）或正整数")),
                    ))
                }
                Err(_) => {
                    return Ok((
                        empty,
                        Some(format!("limit=「{raw}」读不出整数：要 0（不截）或正整数")),
                    ))
                }
            },
            None => 0,
        };
        // limit 的三种口径见 query_range 的文档：榜取前 N 行、按日取最近 N 天、
        // 按小时不生效（这一句从前没有写明，插件作者只能靠猜）
        let rows = queries::query_range(group, metric, from, to, limit);
        let out = lua.create_table()?;
        for (idx, (label, value)) in rows.rows.iter().enumerate() {
            let row = lua.create_table()?;
            row.set("label", label.as_str())?;
            row.set("value", *value)?;
            out.set(idx + 1, row)?;
        }
        out.set("total", rows.total)?;
        // 缺读那句原样交回：非空 ⇒ 上面所有数只是**已读部分**
        let gap = if rows.unreadable.is_empty() {
            None
        } else {
            Some(rows.unreadable.join("；"))
        };
        Ok((out, gap))
    })?;
    host.set("query", query_fn)?;

    // `focusflow.invalidate()`（方案 3.9）：插件自己说"我改了，下一次该重算这一格"。
    //
    // 只往件口里放一个文件名，不在这里碰账本：账本（`Cadence`）住在管理器上，而那是
    // GUI 线程专用的。与按键攒批同一形状 —— 投递方永远不需要跨线程碰 VM。
    let invalidate_owner = owner.clone();
    host.set(
        "invalidate",
        lua.create_function(move |_lua, ()| {
            crate::plugins::plugin_refresh::mark_dirty(&invalidate_owner);
            Ok(true)
        })?,
    )?;

    // 注册为全局 `focusflow`
    lua.globals().set("focusflow", host.clone())?;
    Ok(host)
}

// Lua ↔ JSON 适配（嵌套层数 / 单层条目配额）在 `json.rs`。
mod json;
use json::{json_to_lua, lua_to_json};

#[cfg(test)]
mod tests;
