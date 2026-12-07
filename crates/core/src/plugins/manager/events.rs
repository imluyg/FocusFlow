//! 插件事件入口：动作、按键批次、输入回写，以及已加载名单。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 调用插件按钮动作（动作后刷新视图缓存）。
    ///
    /// 返回值只表示**动作**成不成功：`on_action` 已经跑完（任务删了、记录写了）之后
    /// 才失败的 `get_view()`，不能报成"动作失败"—— 那正是 `set_enabled` 修过的同一类
    /// 谎报（插件页每点一次「停用」弹一条失败，可插件确实已经卸载）。刷新失败留一条
    /// warn，视图沿用上一份，下一次 `get_plugin_view` 会再试并把错误摊开。
    pub fn plugin_action(&mut self, name: &str, action_id: &str) -> Result<(), String> {
        let cfg = self.config;
        let info = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("插件不存在: {name}"))?;
        let lua = info
            .lua
            .as_ref()
            .ok_or_else(|| format!("插件未加载: {name}"))?;
        // 「没写」与「写了但不是函数」分开：后一种过去也念成"未定义"。
        match Self::take_hook(lua, "on_action")? {
            Some(on_action) => {
                Self::arm_instruction_budget(lua, cfg);
                let started = std::time::Instant::now();
                let outcome = on_action.call::<()>(action_id);
                self.note_hook_time(name, plugin_health::HookKind::Action, started.elapsed());
                if let Err(e) = outcome {
                    let msg = format!("on_action 失败: {e}");
                    if is_limit_error(&e) {
                        self.mark_plugin_error(name, msg.clone());
                    }
                    return Err(msg);
                }
                if let Err(e) = self.refresh_view(name) {
                    tracing::warn!("插件 {name} 动作已执行，但视图刷新失败: {e}");
                }
                Ok(())
            }
            None => Err("插件未定义 on_action".to_string()),
        }
    }

    /// 向插件投递**一批**按键：`key` 是键名，`count` 是这一批里它的增量。
    ///
    /// 为什么按批而不是逐键：mlua 的 `Lua` 不是 Send，插件的 VM 只能由 GUI 线程碰（模块顶部
    /// 那条设计约束），所以写线程那一侧只把增量并进取件口，真正进 Lua 的是取件的那一跳。
    /// 调用次数因此与"这 10 秒里出现过几种键"成正比，而不是按键次数 —— 逐键进 VM 等于把插件
    /// 钩子死循环这一族事故请回按键热路径（它炸过一次启动）。
    ///
    /// 这条是唯一一个**调用方看不见失败**的 Lua 入口：`on_action` 与 `set_field` 把原因
    /// `return Err` 给点的那个人，而这条的返回值是 `()`。
    /// 所以非限额的报错过去整包丢掉 —— 插件的 `record_key` 一抛错，按键数从这一次起
    /// 再也不涨，插件页却仍写着已加载、没有一行原因。
    pub fn plugin_key_event(&mut self, name: &str, key: &str, count: i64) {
        let cfg = self.config;
        let info = match self.plugins.get(name) {
            Some(i) => i,
            None => return,
        };
        let lua = match &info.lua {
            Some(l) => l,
            None => return,
        };
        // 按键这一路已经停过：不再进 Lua（插件的其余功能照常）。
        if info.key_route.stopped().is_some() {
            return;
        }
        // 「没定义这个钩子」是正常形态（多数插件不收按键），不许因此出声；
        // 但"有一个同名的东西、偏偏不是函数"是作者写错了，过去跟前者共用同一个静默出口。
        let hook = match lua.globals().get::<mlua::Value>("record_key") {
            Ok(mlua::Value::Function(f)) => f,
            Ok(mlua::Value::Nil) => return,
            Ok(_other) => {
                // 有个同名的东西、偏偏不是函数（写成字符串或表是作者最常见的笔误）
                self.note_key_hook_failure(name, "record_key 有值但不是函数".to_string());
                return;
            }
            Err(e) => {
                self.note_key_hook_failure(name, format!("读取 record_key 失败: {e}"));
                return;
            }
        };
        Self::arm_instruction_budget(lua, cfg);
        let key_started = std::time::Instant::now();
        // 两个参数：键名 + 这一批的增量。只声明一个形参的旧插件照旧能收（多给的参数被丢掉）。
        let outcome = hook.call::<()>((key, count.max(1)));
        self.note_hook_time(
            name,
            plugin_health::HookKind::KeyEvent,
            key_started.elapsed(),
        );
        if let Err(e) = outcome {
            if is_limit_error(&e) {
                // 跑飞了：这一类必须停用整个插件（原有口径，不许被下面那条弱化）
                self.mark_plugin_error(name, format!("record_key 失败: {e}"));
            } else {
                self.note_key_hook_failure(name, format!("record_key 抛错，按键数不再累计: {e}"));
            }
        } else if let Some(info) = self.plugins.get_mut(name) {
            info.key_route.record(false);
        }
    }

    /// 已加载（拿得出 VM）的插件名。攒批分发先问这一份，别每个键名都撞一遍全表。
    pub fn loaded_plugin_names(&self) -> Vec<String> {
        self.plugins
            .iter()
            .filter(|(_, info)| info.lua.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// 按键钩子出问题时"挂个原因"，但**不停用插件**、也**不每次按键都喊**。
    ///
    /// 为什么不复用 `mark_plugin_error`：那一条是给"这 Lua 环境已经不可信"（跑满指令上限）
    /// 用的，会卸实例、归还调度线程所有权；作者在一次按键的表达式里写错一个 nil，
    /// 不该没收整个面板。为什么不每轮 warn：这条是每个按键调一次，日志会被刷满，
    /// 而那一句真正要说的只有"从这一次起不再累计"。
    ///
    /// `error` 已有值时不覆盖：那是别处挂上的原因（例如热重载失败），这一行本来就红的。
    /// 代价是按键停摆这件事在那一行上被前一个原因挡住 —— 日志里那一句仍然只记一次，
    /// 而两种失败本来就要分开看。
    fn note_key_hook_failure(&mut self, name: &str, msg: String) {
        // 原因也要进历史：这一类不停用插件，页面上那行只留最后一次，而"从这一次起按键数
        // 不再涨"发生了几次、分别是因为什么，是排障要往回看的东西。
        self.note_hook_error(name, &msg);
        let tripped = self
            .plugins
            .get_mut(name)
            .map(|info| info.key_route.record(true))
            .unwrap_or(false);
        let Some(info) = self.plugins.get_mut(name) else {
            return;
        };
        if tripped {
            // 到阈值了：只停**按键这一路**。整个插件不卸 —— 视图、动作、定时器都还在，
            // 用户不会因为一次按键表达式写错就丢掉整块面板。
            let stop = format!(
                "按键采集已停：record_key 最近 {FAIL_WINDOW} 次里 {FAIL_TRIPS} 次失败（最后一次：{msg}）——修好后停用再启用"
            );
            info.key_route.stop_with(stop.clone());
            info.error = Some(stop.clone());
            tracing::warn!("插件 {name} {stop}");
            return;
        }
        if info.error.is_some() {
            return;
        }
        info.error = Some(msg.clone());
        tracing::warn!("插件 {name} 收按键失败：{msg}");
    }

    /// 调用插件 set_field(field, value)（输入框回传，随后刷新视图缓存）。
    pub fn plugin_set_field(&mut self, name: &str, field: &str, value: &str) -> Result<(), String> {
        let cfg = self.config;
        let info = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("插件不存在: {name}"))?;
        let lua = info
            .lua
            .as_ref()
            .ok_or_else(|| format!("插件未加载: {name}"))?;
        // 与 on_action 同一族：写了名字、但写的不是函数。
        match Self::take_hook(lua, "set_field")? {
            Some(set_field) => {
                Self::arm_instruction_budget(lua, cfg);
                let started = std::time::Instant::now();
                let outcome = set_field.call::<()>((field, value));
                self.note_hook_time(name, plugin_health::HookKind::Action, started.elapsed());
                if let Err(e) = outcome {
                    let msg = format!("set_field 失败: {e}");
                    if is_limit_error(&e) {
                        self.mark_plugin_error(name, msg.clone());
                    }
                    return Err(msg);
                }
                if let Err(e) = self.refresh_view(name) {
                    tracing::warn!("插件 {name} 输入已写入，但视图刷新失败: {e}");
                }
                Ok(())
            }
            None => Err("插件未定义 set_field".to_string()),
        }
    }
}
