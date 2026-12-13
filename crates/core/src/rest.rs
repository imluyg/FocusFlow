//! 久坐提醒的纯判定（F-5）。
//!
//! 原生重写后这条功能一直没回来（`floating.rs` / `floating_render.rs` 头注释都记着），
//! 2026-11-01 连配置与设置页那六格也按"全仓零读点"收掉了。这一版按新口径重建：**只三键**
//! （`enabled` / `after_minutes` / `break_gap_minutes`），出口是悬浮卡片上一行不超过
//! 8 个汉字的短句（如「久坐 50 分」），不再画旧版那条 20 字横带 —— 那正是当年两种渲染器
//! 都读不全、最后被删掉的原因。
//!
//! 判定留在这里而不是画图线程里："连续使用""休息够久""暂停不算"三条规则都能在
//! `cargo test` 里用秒数造出来，不必真的坐五十分钟。画图那一侧只负责每拍报一次
//! "距上次键鼠输入多少秒"。

use crate::config::FocusFlowConfig;

/// 连续使用多久开始提醒（分钟）的默认值。
pub const DEFAULT_AFTER_MINUTES: i64 = 50;
/// 键鼠空闲多久算"休息过"（分钟）的默认值。
pub const DEFAULT_BREAK_GAP_MINUTES: i64 = 5;
/// 阈值的合法区间：0/负数会把"刚开机"念成"久坐"，上限防手改出一个永远不响的键。
const AFTER_RANGE: std::ops::RangeInclusive<i64> = 1..=720;
const BREAK_GAP_RANGE: std::ops::RangeInclusive<i64> = 1..=120;

/// 久坐提醒的三键（只从配置读一次形状，判定不再回头看配置）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestConfig {
    pub enabled: bool,
    pub after_secs: i64,
    pub break_gap_secs: i64,
}

impl RestConfig {
    /// 从配置读；越界的值退回默认（与 `snapshot_sleep_secs` 同一条口径：
    /// 笔误不许把提醒做成"永远不响"或"一开机就响"）。
    pub fn from_config(cfg: &FocusFlowConfig) -> Self {
        Self::from_values(
            cfg.get_bool("rest", "enabled", false),
            cfg.get_int("rest", "after_minutes", DEFAULT_AFTER_MINUTES),
            cfg.get_int("rest", "break_gap_minutes", DEFAULT_BREAK_GAP_MINUTES),
        )
    }

    pub fn from_values(enabled: bool, after_minutes: i64, break_gap_minutes: i64) -> Self {
        let after = if AFTER_RANGE.contains(&after_minutes) {
            after_minutes
        } else {
            DEFAULT_AFTER_MINUTES
        };
        let gap = if BREAK_GAP_RANGE.contains(&break_gap_minutes) {
            break_gap_minutes
        } else {
            DEFAULT_BREAK_GAP_MINUTES
        };
        Self {
            enabled,
            after_secs: after * 60,
            break_gap_secs: gap * 60,
        }
    }
}

/// 连续使用段的起点（单调秒）。
///
/// 只存一个起点："这一段从哪一刻开始算连续"。休息够久就把这一格清掉，下一拍重新起段；
/// 中间短暂停顿（< `break_gap`）不清 —— 起身五秒接杯水不该把已经坐下的五十分钟抹掉。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestTracker {
    session_start: Option<i64>,
}

impl RestTracker {
    /// 喂一拍读数：`now_secs` 是调用方的单调秒，`idle_secs` 是**距上一次键鼠输入**多少秒。
    ///
    /// 返回这一拍该显示在卡片上的久坐分钟数（`None` = 不提醒）。三个出口：
    /// - 功能关着 / 空闲已够 `break_gap` ⇒ 清段并返回 `None`（休息过）；
    /// - 本段还不够 `after_minutes` ⇒ `None`；
    /// - 够了 ⇒ 返回连续分钟数（1..=999，卡片那一行不许被一个四位数撑破）。
    pub fn observe(&mut self, now_secs: i64, idle_secs: i64, cfg: &RestConfig) -> Option<i64> {
        if !cfg.enabled || cfg.break_gap_secs <= 0 {
            self.session_start = None;
            return None;
        }
        if idle_secs >= cfg.break_gap_secs {
            self.session_start = None;
            return None;
        }
        // 段起点按"输入发生的那一刻"算，而不是按第一次被观察到的这一刻：
        // 卡片 500ms 才看一次，按观察时刻起段会把每一段都算短半秒，而阈值是分钟级。
        let start = *self
            .session_start
            .get_or_insert(now_secs.saturating_sub(idle_secs.max(0)));
        let continuous = now_secs.saturating_sub(start);
        if continuous >= cfg.after_secs {
            Some((continuous / 60).clamp(1, 999))
        } else {
            None
        }
    }

    /// 手动暂停采集 / 关掉功能时清零：暂停里的那段时间不是"坐着"。
    pub fn reset(&mut self) {
        self.session_start = None;
    }
}

#[cfg(test)]
mod tests;
