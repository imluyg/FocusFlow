//! Edge 历史页面（原 `crates/core/plugins/edge_history_plugin.lua`，123 行）。
//!
//! 搬的时候一条文案都没改：控件顺序、三态说法（数字 / 「—」/「读不出来」）、四种刷新状态的提示
//! 与底部那句行为说明都照抄。等价清单见 `docs/plugin-native-baseline.md` 第 3.3 节。
//!
//! 读数与拼图拆开：`EdgeSnapshot::read()` 碰库/碰线程，`build_view` 只认数据 —— 前者没法在单测里
//! 随便重放（后台刷新是真线程），后者能把每个分支都摆出来。

use crate::edge_history;
use crate::panels::Panel;
use crate::ui_model::{PluginView, Widget};

/// 「面板已关闭」由前端在关闭路径上发来（Lua 版同样用它清掉上一次的提示）。
pub(crate) use super::PANEL_CLOSED;

/// 这一页的提示语：`None` = 没有提示。
pub struct EdgePanel {
    hint: Option<String>,
}

impl EdgePanel {
    pub fn new() -> Self {
        Self { hint: None }
    }
}

impl Default for EdgePanel {
    fn default() -> Self {
        Self::new()
    }
}

/// 这一帧要画的数据。三态与 Lua 版一一对应：
///
/// - `Ok(Some(n))`：有数字；
/// - `Ok(None)`：确认从没刷新过，画「—」；
/// - `Err(why)`：这一问读不出来，画「读不出来」。
///
/// 三者并成两档就是本仓修过两轮的那个症状：把「读不出来」印成「从没刷过」，
/// 用户会一直点「刷新数据」，而真正的下一步是让统计目录可读。
pub(crate) struct EdgeSnapshot {
    pub(crate) today: Result<Option<i64>, String>,
    pub(crate) total: Result<Option<i64>, String>,
    pub(crate) counts: Result<Vec<(String, i64)>, String>,
    pub(crate) state: &'static str,
}

impl EdgeSnapshot {
    /// 渲染路径只读本地缓存库（上次后台刷新的结果），不碰 Edge 文件 —— 打开面板永远不卡。
    ///
    /// 也正因为只读，这里**不会**把空缓存库建出来：一次都没刷过的机器上不该凭空多一个空库。
    pub(crate) fn read() -> Self {
        Self {
            today: edge_history::get_edge_history_saved_today(),
            total: edge_history::get_edge_history_saved_total(),
            counts: edge_history::get_edge_history_counts(30),
            state: edge_history::refresh_state(),
        }
    }
}

/// 有数就画数；读不出来画「读不出来」；确认没刷过画「—」。
fn saved_display(value: &Result<Option<i64>, String>) -> String {
    match value {
        Ok(Some(n)) => n.to_string(),
        Ok(None) => "—".to_string(),
        Err(_) => "读不出来".to_string(),
    }
}

/// 拼这一帧的视图（纯函数：只读 `snap` 与 `hint`）。
pub(crate) fn build_view(snap: &EdgeSnapshot, hint: Option<&str>) -> PluginView {
    let today = saved_display(&snap.today);
    let total = saved_display(&snap.total);

    // 30 天趋势（本地缓存库，快）；日期从新到旧排列（近 → 远）。
    // 峰值与今日/总数同一口径：一次都没刷新过时是「—」，读不出来时是「读不出来」——
    // 0 在标题写着「近 30 天」的表里分不清是句真话还是没读到。
    let mut rows: Vec<Vec<String>> = Vec::new();
    let peak = match &snap.counts {
        Ok(counts) => {
            let mut max_count = 0i64;
            for (date, count) in counts.iter().rev() {
                max_count = max_count.max(*count);
                rows.push(vec![date.clone(), count.to_string()]);
            }
            if counts.is_empty() {
                "—".to_string()
            } else {
                max_count.to_string()
            }
        }
        Err(_) => "读不出来".to_string(),
    };

    let mut widgets = vec![
        Widget::Heading("概览".to_string()),
        Widget::KeyValue("今日记录数".to_string(), today),
        Widget::KeyValue("总记录数".to_string(), total),
        Widget::KeyValue("近30天峰值".to_string(), peak),
        Widget::Button {
            id: "refresh".to_string(),
            text: "刷新数据".to_string(),
            disabled: false,
            modal: None,
            sel: false,
            group: String::new(),
        },
    ];

    // 四种状态各说一句：让用户去关 Edge、还是让统计目录可写、还是去查 Profile 路径，
    // 是三条完全不同的下一步 —— 合成一句「读取失败」就是把用户支去干没用的事。
    let state_line = match snap.state {
        "running" => Some("⏳ 正在后台读取 Edge 历史（Edge 运行时会先复制一份快照）…"),
        "write_fail" => Some(
            "⚠ Edge 读到了，但本程序的统计目录写不进去（同步盘占位、只读移动盘或被杀软锁定），请让该目录可写后再刷新",
        ),
        "fail" => Some("⚠ 读取失败：Edge 历史库被占用或不可读（Edge 后台进程可能仍在运行），请稍后重试"),
        "no_source" => Some(
            "⚠ 没找到 Edge 的历史库（不在默认的 User Data\\Default 里）。没装 Edge、用的是别的 Profile（如 Profile 1）或便携版时就是这样 —— 这跟 Edge 开不开着没关系，具体路径写在日志里",
        ),
        _ => None,
    };
    if let Some(line) = state_line {
        widgets.push(Widget::Label(line.to_string()));
    }
    if let Some(hint) = hint {
        widgets.push(Widget::Label(hint.to_string()));
    }

    widgets.push(Widget::Separator);
    widgets.push(Widget::Heading("近 30 天趋势".to_string()));
    widgets.push(Widget::Table {
        headers: vec!["日期".to_string(), "记录数".to_string()],
        rows,
        ids: Vec::new(),
        actions: Vec::new(),
        group: String::new(),
        onselect: String::new(),
    });
    widgets.push(Widget::Separator);
    widgets.push(Widget::Label(
        "点击「刷新数据」在后台从 Edge 浏览器读取最新记录，不阻塞界面".to_string(),
    ));

    PluginView {
        title: "Edge 历史记录".to_string(),
        widgets,
    }
}

/// 点「刷新数据」之后那句提示：只有真启动了后台刷新才说「已启动」。
///
/// 三种结局各说各的：线程起不来（`ThreadFailed`）时槽位已经回滚为 idle、根本没有
/// 任何一轮在跑，不能和 `Busy` 共用一个「上一次读取还没结束」—— 那会让用户一直等
/// 一个不存在的轮次。
pub(crate) fn refresh_hint(outcome: &edge_history::RefreshStart) -> String {
    match outcome {
        edge_history::RefreshStart::Started => {
            "已启动后台读取，读完后这个面板的数值会自己更新（不用重开面板）".to_string()
        }
        edge_history::RefreshStart::Busy => "上一次读取还没结束，稍后再试".to_string(),
        edge_history::RefreshStart::ThreadFailed(why) => {
            format!("没能启动后台读取：{why}。上一次读取并没有在跑，稍后再试或重启程序")
        }
    }
}

impl Panel for EdgePanel {
    fn id(&self) -> &'static str {
        "edge_history"
    }

    fn title(&self) -> &'static str {
        "Edge 历史记录"
    }

    fn refresh_ms(&self) -> u32 {
        1000
    }

    fn view(&mut self) -> PluginView {
        let snap = EdgeSnapshot::read();
        build_view(&snap, self.hint.as_deref())
    }

    fn action(&mut self, id: &str) {
        if id == PANEL_CLOSED {
            self.hint = None;
        } else if id == "refresh" {
            // 只启动后台刷新：Edge 库读取可能要几百毫秒到数秒（被锁时还要复制整份快照），
            // 同步等会把整个界面冻住。
            let started = edge_history::spawn_update_today();
            self.hint = Some(refresh_hint(&started));
            if let Some(hint) = &self.hint {
                tracing::info!("{hint}");
            }
        }
    }
}
