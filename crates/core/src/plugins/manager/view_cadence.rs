//! 面板刷新节奏的账本：该不该重算、耗时回填、慢熔断判定、实际刷新毫秒数。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 打开着的那一页现在该不该重算（方案 3.9 的节奏，判断全在 `plugin_refresh`）。
    ///
    /// 每一拍先取一次 `invalidate` 的件口：投递方是插件自己（宿主闭包），它碰不到账本。
    /// 声明变了（作者改了 `PLUGIN_REFRESH_MS` 又存盘）换一份新账本 —— 旧样本压着新声明，
    /// 症状是"改成了 0 还在每秒刷"。
    pub fn view_due(&mut self, name: &str, now: std::time::Instant) -> bool {
        for stem in plugin_refresh::take_dirty() {
            if let Some(info) = self
                .plugins
                .values()
                .find(|p| Self::stem_of(&p.file_path) == stem)
            {
                let display = info.manifest.name.clone();
                let declared = info.manifest.refresh_ms;
                self.plans
                    .entry(display)
                    .or_insert_with(|| plugin_refresh::Cadence::new(declared))
                    .invalidate();
            }
        }
        let declared = match self.plugins.get(name) {
            Some(info) => info.manifest.refresh_ms,
            None => return false,
        };
        let plan = self
            .plans
            .entry(name.to_string())
            .or_insert_with(|| plugin_refresh::Cadence::new(declared));
        if !plan.declared_is(declared) {
            *plan = plugin_refresh::Cadence::new(declared);
            plan.invalidate();
        }
        plan.due(now)
    }

    /// 真的重算完之后交回耗时：这一格是慢熔断的样本来源。
    ///
    /// 只有跑完才记，跑失败也要记（一次失败的 `get_view()` 通常不比成功快）；
    /// 时间戳也在这一推进，所以调用顺序必须是"问 `view_due` → 跑 → 记"，
    /// 反过来（先记再跑）就出现了"刷失败但下一拍不再试"那一族缺陷。
    ///
    /// 从"正常"翻进"慢"的那一次还要进台账：插件页与详情页念的「降频 N 次」只有
    /// `note_throttle` 一个写手，而它原先只在台账自己的用例里被叫过 —— 生产里那一格
    /// 永远是 0，页面上一句"该插件较慢"与"降频 0 次"同屏，读起来就是两条账。
    pub fn note_view_refreshed(
        &mut self,
        name: &str,
        now: std::time::Instant,
        elapsed: std::time::Duration,
    ) {
        let declared = self
            .plugins
            .get(name)
            .map(|p| p.manifest.refresh_ms)
            .unwrap_or(plugin_refresh::DEFAULT_REFRESH_MS);
        let plan = self
            .plans
            .entry(name.to_string())
            .or_insert_with(|| plugin_refresh::Cadence::new(declared));
        let was_slow = plan.is_slow();
        plan.record(now, elapsed);
        if was_slow || !plan.is_slow() {
            return;
        }
        let Some(stem) = self.plugins.get(name).map(|p| Self::stem_of(&p.file_path)) else {
            return;
        };
        plugin_health::board_for(&stem)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_throttle();
    }

    /// 这一页现在被降频了吗（插件页那格要说「该插件较慢」，方案 3.9 那一列）。
    pub fn view_is_slow(&self, name: &str) -> bool {
        self.plans.get(name).map(|p| p.is_slow()).unwrap_or(false)
    }

    /// 这一页实际按多少毫秒自刷（诊断与用例的观察量）。
    pub fn view_interval_ms(&self, name: &str) -> u64 {
        self.plans
            .get(name)
            .map(|p| p.interval_ms())
            .unwrap_or(plugin_refresh::DEFAULT_REFRESH_MS)
    }
}
