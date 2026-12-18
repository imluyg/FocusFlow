//! 内置页面的纯逻辑（插件原生化的落地层）。
//!
//! 目标形态见 `docs/plugin-native-migration-plan.md`：页面由 core 拼一棵控件树，桌面端只负责画。
//! 每个页面是一个 [`Panel`]：自己持有状态（相当于原来 Lua 里那份脚本状态），`view()` 出这一帧，
//! `action()` 派发动作，`set_field()` 收输入框回写。
//!
//! 为什么放 core 而不是 desktop：这些页面全是「读库 + 拼字符串」，放这里能直接跑单测
//! （与 `accounting::tests`、`scheduler` 同一套），比起一个窗口快一个量级。
//!
//! 与插件系统的关系：P5 之后 Lua 运行时已删除，内置页面全部由这里出图；`data/plugins` 只保留不读取。

use crate::ui_model::PluginView;

pub mod accounting;
pub mod edge;
pub mod hanzi;
pub mod pomodoro;
pub mod scheduler;
pub mod scripts;

/// 「面板已关闭」：前端在关闭路径上发给页面，让页面清掉上一次的提示与草稿。
///
/// 与插件的 `__panel_closed` 是同一个约定（迁移期两边并存），所以字面量必须一字不差。
pub const PANEL_CLOSED: &str = "__panel_closed";

/// 一个内置页面。
///
/// 口径与插件的三个入口逐一对应：`view` = `get_view`、`action` = `on_action`、`set_field` = `set_field`。
/// 差别只有一个：状态住在这个结构里，不再住在 Lua 虚拟机里。
pub trait Panel {
    /// 稳定 id（动作派发、同页多面板与测试都认它；不是画在标题上的名字）。
    fn id(&self) -> &'static str;
    /// 标题：画在卡片标题条上，与原来的 `PluginView::title` 同一处。
    fn title(&self) -> &'static str;
    /// 这一页是不是主界面顶部的一级页签（而不是内置页面清单里的一行）。
    /// 注册表仍保留它以便统一刷新与字段回写，但清单只列 `false` 的页面。
    fn top_level(&self) -> bool {
        false
    }
    /// 自刷间隔（毫秒，0 = 只在动作/字段变更后重画）。等价于插件的 `PLUGIN_REFRESH_MS`。
    fn refresh_ms(&self) -> u32;
    /// 出这一帧的视图。
    fn view(&mut self) -> PluginView;
    /// 派发一个动作 id（形如 `edit_42` 的拼接 id 也走这里）。
    fn action(&mut self, id: &str);
    /// 输入框回写（等价于插件的 `set_field`）。默认什么都不做。
    fn set_field(&mut self, _field: &str, _value: &str) {}
}

/// 注册表里一格的全部信息（清单要画它、点击要开它、隐藏 .lua 那一行要认 stem）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelEntry {
    pub id: &'static str,
    pub title: &'static str,
}

/// 页面注册表：启动时建一份，渲染与动作按 `id` 找回去。
///
/// 顺序就是内置清单的顺序（五页：番茄钟、定时任务、记账本、Edge 历史记录、脚本）；
/// 汉字统计也在这里持有状态与刷新节奏，但它 `top_level()`，直接画在主界面顶部页签。
pub struct Registry {
    panels: Vec<Box<dyn Panel>>,
}

impl Registry {
    /// 随程序发布的内置页面。
    pub fn builtin() -> Self {
        Self {
            panels: vec![
                Box::new(pomodoro::PomodoroPanel::new()),
                Box::new(scheduler::SchedulerPanel::new()),
                Box::new(accounting::AccountingPanel::new()),
                Box::new(edge::EdgePanel::new()),
                Box::new(scripts::ScriptsPanel::new()),
                Box::new(hanzi::HanziPanel::new()),
            ],
        }
    }

    /// 已注册页面的 id（顺序即展示顺序）。
    pub fn ids(&self) -> Vec<&'static str> {
        self.panels.iter().map(|p| p.id()).collect()
    }

    /// 清单要的那几格：顺序即展示顺序。
    /// 只列内置页面；顶级页（汉字统计）不占清单行。
    pub fn entries(&self) -> Vec<PanelEntry> {
        self.panels
            .iter()
            .filter(|p| !p.top_level())
            .map(|p| PanelEntry {
                id: p.id(),
                title: p.title(),
            })
            .collect()
    }

    /// 按用户保存的顺序出清单（`gui.panel_order`，逗号分隔的页面 id）。
    /// 不认识的 id、重复项一律忽略；清单里没写到的页面按注册顺序补在后面 ——
    /// 以后新增内置页时老配置不会把它藏掉。
    pub fn entries_with_order(&self, order: &str) -> Vec<PanelEntry> {
        let all = self.entries();
        let mut out: Vec<PanelEntry> = Vec::new();
        for id in order.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(entry) = all.iter().find(|e| e.id == id) {
                if !out.iter().any(|e| e.id == entry.id) {
                    out.push(*entry);
                }
            }
        }
        for entry in all {
            if !out.iter().any(|e| e.id == entry.id) {
                out.push(entry);
            }
        }
        out
    }

    /// 这个页面画在标题条上的名字；没注册过返回 None。
    ///
    /// 与 id 分开：id 是给动作分发与状态用的稳定键（pomodoro），标题是给人看的
    /// （番茄工作法）。把 id 漏到屏上就是「番茄钟页顶着一行 pomodoro」。
    pub fn title_of(&self, id: &str) -> Option<&'static str> {
        self.panels.iter().find(|p| p.id() == id).map(|p| p.title())
    }

    /// 这个页面的自刷间隔（毫秒）；没注册过返回 None。
    pub fn refresh_ms(&self, id: &str) -> Option<u32> {
        self.panels
            .iter()
            .find(|p| p.id() == id)
            .map(|p| p.refresh_ms())
    }

    /// 这个 id 注册过没有（渲染与动作分发都先问这一句）。
    pub fn has(&self, id: &str) -> bool {
        self.panels.iter().any(|p| p.id() == id)
    }

    /// 已注册页面的 (id, 标题)：页面选择区按这个顺序排。
    pub fn titles(&self) -> Vec<(&'static str, &'static str)> {
        self.panels.iter().map(|p| (p.id(), p.title())).collect()
    }

    /// 按 id 取页面。
    pub fn get(&mut self, id: &str) -> Option<&mut (dyn Panel + 'static)> {
        self.panels
            .iter_mut()
            .map(|p| p.as_mut())
            .find(|p| p.id() == id)
    }
}

#[cfg(test)]
mod tests;
