//! 钩子与排程回调：一拍里的投递（`pump_timers`/`fire_hook`）、耗时与错误记账、通用钩子入口。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 跑一遍到期的定时器与事件回调（GUI 那一拍调用，方案 3.6 的实现要点）。
    ///
    /// 与按键攒批同一个模型：排程表是进程级的（后台线程也能投请求），但进 Lua 的这一跳
    /// 必须留在调用它的那一根线程上 —— `Lua` 不是 `Send`。回调函数从插件自己那一格
    /// `_ff_timers[句柄]` 取，所以插件被卸载或被停用之后这里必然取不到东西（那张表跟着
    /// VM 一起没了），而排程那一格也在 `unload_plugin` / `mark_plugin_error` 里销掉了。
    ///
    /// 交回「插件名 → 这一拍跑了几格」是一份**可观察量**：只说"函数跑过了"盯不住
    /// 验收 4 那句「停用后回调次数不再增长」—— 那条要有数得出来才能比。
    pub fn pump_timers(&mut self) -> Vec<(String, usize)> {
        let cfg = self.config;
        let (minute_key, day_key) = plugin_timers::wall_buckets(&chrono::Local::now());
        let now = std::time::Instant::now();
        let mut ran: Vec<(String, usize)> = Vec::new();
        // 先把名字取出来：跑回调会要 `&mut self`（超限那条会停用插件）
        let loaded: Vec<(String, String)> = self
            .plugins
            .values()
            .filter(|p| p.lua.is_some())
            .map(|p| (p.manifest.name.clone(), Self::stem_of(&p.file_path)))
            .collect();
        // app_change 的载荷从件口取**一次**就够：它是"此刻前台是谁"这一个事实，
        // 每个插件的每一格订阅者拿同一份，而"这一格见过谁"记在各自的排程表上。
        let app = plugin_events::take_app_change();
        // 剪贴板件口取一次：这一拍里入过库的每一条文本，每个订阅者都要各收到一条。
        let clip_items = plugin_events::take_clipboard_texts();
        for (name, stem) in loaded {
            // 事件/定时这一路已经停过：不再投（其余两路照常）。
            if self
                .plugins
                .get(&name)
                .map(|p| p.event_route.stopped().is_some())
                .unwrap_or(false)
            {
                continue;
            }
            let board = plugin_timers::board_for(&stem);
            let due = {
                let mut guard = board.lock().unwrap_or_else(|e| e.into_inner());
                guard.collect_due(now, minute_key, day_key)
            };
            let event_due: Vec<u64> = match app.as_deref() {
                Some(a) => {
                    let mut guard = board.lock().unwrap_or_else(|e| e.into_inner());
                    guard.collect_app_change(a)
                }
                None => Vec::new(),
            };
            let clip_due: Vec<u64> = if clip_items.is_empty() {
                Vec::new()
            } else {
                let mut guard = board.lock().unwrap_or_else(|e| e.into_inner());
                guard.collect_clipboard()
            };
            if due.is_empty() && event_due.is_empty() && clip_due.is_empty() {
                continue;
            }
            // 墙钟那一轮先跑、事件那一轮后跑：顺序固定，插件挂多格时"这一拍先跑谁"可预期
            let mut queue: Vec<(u64, Option<String>, &'static str)> = Vec::new();
            queue.extend(due.into_iter().map(|h| (h, None, "定时器")));
            queue.extend(event_due.into_iter().map(|h| (h, app.clone(), "事件")));
            for text in &clip_items {
                for handle in &clip_due {
                    queue.push((*handle, Some(text.clone()), "事件"));
                }
            }
            let mut fired = 0usize;
            for (handle, payload, which) in queue {
                let outcome = {
                    let Some(info) = self.plugins.get(&name) else {
                        break;
                    };
                    let Some(lua) = info.lua.as_ref() else {
                        break;
                    };
                    Self::fire_hook(lua, cfg, &stem, handle, payload.as_deref())
                };
                match outcome {
                    Ok(()) => {
                        fired += 1;
                        // 一次性（`after`）跑完就从 Lua 那张回调表里摘掉：Rust 侧的排程格
                        // 已经由 `collect_due` 删了，而 `_ff_timers[h]` 还攥着闭包与它的
                        // upvalue —— 插件每次 `after` 都排一个的话，这张表只增不减。
                        // 周期/事件那几格仍在排程表里（`is_armed`），不许清。
                        let still_armed = board
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_armed(handle);
                        if !still_armed {
                            if let Some(info) = self.plugins.get(&name) {
                                if let Some(lua) = info.lua.as_ref() {
                                    if let Ok(t) = lua.globals().get::<mlua::Table>("_ff_timers") {
                                        let _ = t.set(handle, mlua::Value::Nil);
                                    }
                                }
                            }
                        }
                        if let Some(info) = self.plugins.get_mut(&name) {
                            info.event_route.record(false);
                        }
                    }
                    Err(e) => {
                        let msg = format!("{}回调（句柄 {handle}）失败: {e}", which);
                        tracing::error!("插件 {name} {msg}");
                        if is_limit_error(&e) {
                            // 死循环的那一类交给既有的熔断：停用、销表、插件页留原因
                            self.mark_plugin_error(&name, msg);
                            break;
                        }
                        // 与视图那一路同一条：进错误历史，停了就不再记。
                        self.note_hook_error(&name, &msg);
                        let tripped = self
                            .plugins
                            .get_mut(&name)
                            .map(|info| info.event_route.record(true))
                            .unwrap_or(false);
                        if tripped {
                            let stop = format!(
                                "定时/事件回调已停：最近 {FAIL_WINDOW} 次里 {FAIL_TRIPS} 次失败（最后一次：{msg}）——修好后停用再启用"
                            );
                            if let Some(info) = self.plugins.get_mut(&name) {
                                info.event_route.stop_with(stop.clone());
                                if info.error.is_none() {
                                    info.error = Some(stop.clone());
                                }
                            }
                            tracing::warn!("插件 {name} {stop}");
                            // 这一拍剩下的句柄也不再跑：路已经停了，再跑只是重复同一句错。
                            break;
                        }
                    }
                }
            }
            if fired > 0 {
                ran.push((name, fired));
            }
        }
        ran
    }

    /// 从插件那一格 Lua 里取出回调跑一次。
    ///
    /// 载荷那一格只有事件那一路用得上（app_change 要把应用名字交回给插件），定时器传
    /// None = 一个参数都不带 —— 这两条不许折成一条：给定时器回调多塞一个参数，插件里
    /// 写 function() ... end 的那些人看不见任何异常，但 select 数参数那类写法会开始数出东西来。
    ///
    /// 指令预算在**每一次调用之前**重新上：它是"这一格回调最多烧多少"的闸，共用一次
    /// 上过的预算会让第二格跑完也无人拦。
    fn fire_hook(
        lua: &Lua,
        cfg: &'static FocusFlowConfig,
        stem: &str,
        handle: u64,
        payload: Option<&str>,
    ) -> Result<(), mlua::Error> {
        let cb: Option<mlua::Function> = lua
            .globals()
            .get::<mlua::Table>("_ff_timers")
            .ok()
            .and_then(|t| t.get(handle).ok());
        match cb {
            Some(f) => {
                Self::arm_instruction_budget(lua, cfg);
                plugin_timers::note_fire_thread(stem);
                let started = std::time::Instant::now();
                let outcome = match payload {
                    Some(name) => f.call::<()>(name.to_string()),
                    None => f.call::<()>(()),
                };
                // 排程表与事件回调走的是同一次投递（`pump_timers` 那一拍），所以这一档
                // 一起算进「事件回调」：预算表那一行说的是"回调"，不是某个 Lua 名字。
                let board = plugin_health::board_for(stem);
                board
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(plugin_health::HookKind::Event, started.elapsed());
                outcome
            }
            None => Err(mlua::Error::RuntimeError(format!(
                "句柄 {handle} 在 _ff_timers 里没有对应的函数"
            ))),
        }
    }

    /// 把一次钩子的耗时记进台账（预算表那四类的落点都走这一处 —— 尺子只有一份）。
    ///
    /// 四类各有各的预算，比的是 `plugin_health` 那一侧按档取的数；这里只回答
    /// "哪一类、跑了多久"。超预算那句走 debug：按键那一路每批都可能超，warn 会把日志刷满。
    pub(super) fn note_hook_time(
        &self,
        name: &str,
        kind: plugin_health::HookKind,
        elapsed: std::time::Duration,
    ) {
        let Some(stem) = self.plugins.get(name).map(|i| Self::stem_of(&i.file_path)) else {
            return;
        };
        let board = plugin_health::board_for(&stem);
        let over = {
            let mut guard = board.lock().unwrap_or_else(|e| e.into_inner());
            guard.record(kind, elapsed)
        };
        if over {
            tracing::debug!(
                "插件 {name} 的{}用了 {:.1} ms，超过本档预算",
                kind.label(),
                elapsed.as_micros() as f64 / 1000.0
            );
        }
    }

    /// 把一条失败原因记进错误历史。**墙钟时间戳由这一侧给** ——
    /// 台账那一侧不读钟，判据才能拿固定的时刻串测"重启后还在不在"。
    pub(super) fn note_hook_error(&self, name: &str, msg: &str) {
        let Some(stem) = self.plugins.get(name).map(|i| Self::stem_of(&i.file_path)) else {
            return;
        };
        if stem.is_empty() {
            return;
        }
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let board = plugin_health::board_for(&stem);
        board
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_error(&at, msg);
    }

    /// 调用插件函数（GUI 线程）。
    /// 返回是否成功（函数存在且执行无错）。
    pub fn call_plugin_fn<R>(
        &mut self,
        name: &str,
        fn_name: &str,
        args: mlua::MultiValue,
    ) -> Result<R, String>
    where
        R: mlua::FromLua + mlua::IntoLua,
    {
        let info = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("插件不存在: {name}"))?;
        let lua = info
            .lua
            .as_ref()
            .ok_or_else(|| format!("插件未加载: {name}"))?;
        let f: mlua::Function = lua
            .globals()
            .get(fn_name)
            .map_err(|e| format!("获取 {fn_name} 失败: {e}"))?;
        let ret: R = match f.call(args) {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("调用 {fn_name} 失败: {e}");
                if is_limit_error(&e) {
                    self.mark_plugin_error(name, msg.clone());
                }
                return Err(msg);
            }
        };
        Ok(ret)
    }

    /// 取一个全局钩子，把「没写」「写成了函数」「写了名字但不是函数」分开交回。
    ///
    /// `on_action = "handle_click"`（把函数名当字符串赋给钩子，或 `on_action = handler`
    /// 写在 `local handler` 之前）是这一族最常见的作者笔误，而
    /// `globals().get::<mlua::Function>(key)` 对 nil 和对一张表报的是同一个错，
    /// 于是每一处都把它念成「插件未定义 on_action」—— 作者照那句话去找一个他明明写了的东西。
    /// `record_key` 那一处已经分开（见 `plugin_key_event`），这条补齐同一族剩下的入口。
    ///
    /// `Ok(None)` = 真没写，是多数插件的正常形态，调用方不许为它出声。
    pub(super) fn take_hook(lua: &Lua, key: &str) -> Result<Option<mlua::Function>, String> {
        let value = match lua.globals().get::<mlua::Value>(key) {
            Ok(v) => v,
            Err(e) => return Err(format!("读取 {key} 失败: {e}")),
        };
        match value {
            mlua::Value::Function(f) => Ok(Some(f)),
            mlua::Value::Nil => Ok(None),
            _ => Err(format!(
                "插件的 {key} 有值但不是函数（钩子要写函数本体，别写函数名的字符串）"
            )),
        }
    }
}
