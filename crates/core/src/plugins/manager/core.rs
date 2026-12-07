//! 构造与沙箱：管理器初始化、Lua 沙箱与限额、指令预算、停用处理。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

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
    pub(super) fn create_sandboxed_lua() -> mlua::Result<Lua> {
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
    pub(super) fn apply_lua_limits(&self, lua: &Lua) {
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
    pub(super) fn arm_instruction_budget(lua: &Lua, cfg: &FocusFlowConfig) {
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
    pub(super) fn mark_plugin_error(&mut self, name: &str, msg: String) {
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
