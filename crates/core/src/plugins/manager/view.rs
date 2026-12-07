//! 面板视图的读取、刷新、失败熔断与关闭收尾。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。
//! 刷新节奏的另一半（该不该重算、耗时回填）在 `view_cadence.rs`。

use super::*;

impl PluginManager {
    /// 从插件 Lua 环境读取 get_view() 返回值（声明式 UI 表）。
    pub(super) fn read_view(lua: &Lua) -> mlua::Result<PluginView> {
        let get_view: mlua::Function = lua.globals().get("get_view")?;
        let view_val: mlua::Value = get_view.call(())?;
        let mut view = PluginView::default();
        if let mlua::Value::Table(t) = view_val {
            if let Ok(title) = t.get::<String>("title") {
                view.title = title;
            }
            if let Ok(widgets) = t.get::<mlua::Table>("widgets") {
                for (i, (_, w)) in widgets
                    .pairs::<mlua::Value, mlua::Table>()
                    .flatten()
                    .enumerate()
                {
                    match parse_widget(&w, 0, &format!("w{i}")) {
                        Ok(widget) => view.widgets.push(widget),
                        // 认不出来的控件以前是**静默丢掉**的：`type` 打错一个字母、
                        // headers 里混进一个数字，界面上就是少一块，而插件行不报红、
                        // 日志里一个字都没有 —— 这一类"看不见"正是上面那些契约问题
                        // 能藏很久的原因。仍然跳过（不能让一个坏控件毁掉整页），
                        // 但要留下为什么。
                        Err(e) => tracing::warn!("跳过无法解析的控件: {e}"),
                    }
                }
            }
        }
        Ok(view)
    }

    /// 重新执行 get_view() 并更新视图缓存。
    /// 动作/输入回写会改变插件状态，前端拿到的视图必须是新鲜的，
    /// 否则会出现"点了没反应"（如分页不切换）。
    pub fn refresh_view(&mut self, name: &str) -> Result<(), String> {
        let cfg = self.config;
        // 这一条路已经停过：不再进 Lua，把那句原因原样交回（面板上看得见）。
        if let Some(why) = self
            .plugins
            .get(name)
            .and_then(|i| i.view_route.stopped())
            .map(str::to_string)
        {
            return Err(why);
        }
        let info = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("插件不存在: {name}"))?;
        let lua = info
            .lua
            .as_ref()
            .ok_or_else(|| format!("插件未加载: {name}"))?;
        // 无 get_view 的插件没有视图，跳过；写了名字却不是函数的那一种要报错，
        // 不能捏成「这插件没有面板」—— 界面上只会少一张卡片，而原因在他自己写的文件里。
        match Self::take_hook(lua, "get_view") {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(e) => {
                let stop = self.note_view_failure(name, &e);
                return Err(stop.unwrap_or(e));
            }
        }
        Self::arm_instruction_budget(lua, cfg);
        let view_started = std::time::Instant::now();
        let view = Self::read_view(lua);
        // 失败的那一次也要进台账：它确实跑过，耗时也真花掉了。只记成功那一刻的话，
        // 详情页的「视图重建」会把一个一直失败的插件念成「没跑过」（与"这一类没接线"
        // 是同一句话），p95 也只统计跑成功的那几次 —— 看上去比实际快。
        self.note_hook_time(name, plugin_health::HookKind::View, view_started.elapsed());
        let view = match view {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("get_view() 失败: {e}");
                if is_limit_error(&e) {
                    self.mark_plugin_error(name, msg.clone());
                    return Err(msg);
                }
                // 跨过阈值的那一次就把"这一路停了"交回去：调用方（面板/页面）
                // 看到的应该是最新的结论，而不是刚才那条还会被重试的错误。
                return Err(self.note_view_failure(name, &msg).unwrap_or(msg));
            }
        };
        if let Some(p) = self.plugins.get_mut(name) {
            p.view_route.record(false);
            p.view = Some(view);
        }
        Ok(())
    }

    /// 视图那一路的一次失败：攒到窗口阈值就停刷新，**不卸插件**（按键/动作还能用）。
    /// 跨过阈值的那一次交回那句"这一路停了"，其余时候交回 `None`。
    fn note_view_failure(&mut self, name: &str, last: &str) -> Option<String> {
        // 进详情页的错误历史：路一停就不再记了（最多三条），不会把历史刷满。
        self.note_hook_error(name, last);
        let info = self.plugins.get_mut(name)?;
        if !info.view_route.record(true) {
            return None;
        }
        let stop = format!(
            "视图刷新已停：最近 {FAIL_WINDOW} 次里 {FAIL_TRIPS} 次失败（最后一次：{last}）——修好后停用再启用"
        );
        info.view_route.stop_with(stop.clone());
        if info.error.is_none() {
            info.error = Some(stop.clone());
        }
        tracing::warn!("插件 {name} {stop}");
        Some(stop)
    }

    /// 面板关闭/切走：给仍加载着的插件一次收尾机会（`__panel_closed` 约定动作）。
    ///
    /// 这不是卸载：`always` 档的内置模块不卸 VM，而它们把"上一次的提示、草稿、编辑态"
    /// 存在 Lua 局部量里。之前只有测试手动发这个动作，生产侧从没发过 —— 关掉再打开面板，
    /// 上一次那句「已停止：…按完成落库」会被当成刚发生的结果再显示一遍。
    ///
    /// 与 [`Self::plugin_action`] 的差别只有一处：**不刷新视图** —— 那一页已经不在屏上了，
    /// 再跑一遍 `get_view()` 只是白读一次库。
    pub fn notify_panel_closed(&mut self, name: &str) {
        let cfg = self.config;
        let Some(info) = self.plugins.get(name) else {
            return;
        };
        let Some(lua) = info.lua.as_ref() else {
            return;
        };
        match Self::take_hook(lua, "on_action") {
            Ok(Some(on_action)) => {
                Self::arm_instruction_budget(lua, cfg);
                let started = std::time::Instant::now();
                let outcome = on_action.call::<()>("__panel_closed");
                self.note_hook_time(name, plugin_health::HookKind::Action, started.elapsed());
                if let Err(e) = outcome {
                    tracing::warn!("插件 {name} 的面板关闭收尾没跑成: {e}");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("插件 {name} 的 on_action 取不出来: {e}"),
        }
    }
}
