//! 每类钩子的耗时台账、慢预算计数与错误历史（方案 3.12 那张预算表 + 3.9 那句"记录写进 health.json"）。
//!
//! 这一格要治的两件事，都是屏上看得见的：
//! · **只测 `get_view` 会漏掉最要命的一类。** `record_key` 每 10 秒被投递一批，它慢会拖住
//!   攒批的那条路径；`on_action` 慢一下是用户点下去那一下的卡顿。四类各有一份预算，
//!   各自的窗口自己数（3.12 那张表把四个数写死了：2 ms / 5 ms / 0.2 ms / 2 ms）。
//! · **账本重启清零。** 今天"降了几次频、为什么被停用"只活在内存里，用户重启就查不到，
//!   而这三样正是详情页与排障要念的那几句。所以台账能折成一份 `health.json` 落盘、
//!   再在加载时读回来。
//!
//! 三条分工纪律：
//! · 时间由调用方注入（`Duration` 与一个给人看的时刻串），本模块**不读墙钟** ——
//!   否则判据只能靠真等，而"等了多久"在测试机上是不定的；
//! · 窗口那份数复用 [`crate::plugins::plugin_refresh::SAMPLE_WINDOW`]，不在这里另抄一个 20；
//! · 每一格的物理路径只由 stem 决定，消息正文一律截断 —— 这一份文件不该长成第二个 `state.json`。

use crate::paths;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// 预算：四类钩子各一个数，单位微秒（0.2 ms 那一档用毫秒会写成 0）。
///
/// 这四个数是"插件慢不慢"的唯一尺子（方案第 15 节自己这么说的），改动必须是有意的一次。
pub const BUDGET_VIEW_US: u64 = 2_000;
pub const BUDGET_ACTION_US: u64 = 5_000;
pub const BUDGET_KEY_US: u64 = 200;
pub const BUDGET_EVENT_US: u64 = 2_000;

/// 错误历史留几条。窗口与慢熔断那个 20 是同一族，但语义不同：那一份数的是样本，
/// 这一份数的是"用户往回能看到几条红字"。
pub const ERROR_HISTORY: usize = 20;

/// 一条错误消息最多留多少字符（截断处补 `…`）。
pub const ERROR_MSG_MAX_CHARS: usize = 200;

/// 落盘那份文档的格式版本（读的时候只认现有的一档，认不得的不猜）。
pub const HEALTH_DOC_VERSION: u32 = 1;

const HEALTH_FILE: &str = "health.json";

/// 页面那一行的汇总最多多少个字符。
///
/// 这一页的字体全是 `NO_WRAP`，而 `DrawText` 不按矩形裁切 —— 一句没有上界的动态文本会一路
/// 画到窗口外（本仓为同一件事改过"两条长路径拼进一句"那一处）。行上那格的宽度是个固定
/// 表达式，所以"反正会被夹掉"不算保护：夹在哪一处由读的人决定，不如写的人自己停在界上。
pub const SUMMARY_MAX_CHARS: usize = 88;

/// 四类钩子。方案 3.12 那张表里的四行，一行一档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    /// 面板重建那一次 `get_view()`
    View,
    /// `on_action(id)` 与 `set_field(k, v)` 共用一档（表里写在同一行）
    Action,
    /// `record_key(k, n)`，按**批**计时而不是按单键
    KeyEvent,
    /// `on("tick")` / `on("day_change")` / `on("app_change")` 的回调
    Event,
}

impl HookKind {
    /// 这一档的预算（微秒）。
    pub fn budget_us(self) -> u64 {
        match self {
            HookKind::View => BUDGET_VIEW_US,
            HookKind::Action => BUDGET_ACTION_US,
            HookKind::KeyEvent => BUDGET_KEY_US,
            HookKind::Event => BUDGET_EVENT_US,
        }
    }

    /// 落盘与命令行用的那个稳定名（不是给人看的那一句）。
    pub fn keyword(self) -> &'static str {
        match self {
            HookKind::View => "view",
            HookKind::Action => "action",
            HookKind::KeyEvent => "key_event",
            HookKind::Event => "event",
        }
    }

    /// 给人看的那一句（页面上与工具输出用）。
    pub fn label(self) -> &'static str {
        match self {
            HookKind::View => "视图重建",
            HookKind::Action => "动作与字段",
            HookKind::KeyEvent => "按键批次",
            HookKind::Event => "事件回调",
        }
    }

    /// 四类都在这一份里 —— 详情页与落盘都按这一份走，不各抄一份清单。
    pub const ALL: [HookKind; 4] = [
        HookKind::View,
        HookKind::Action,
        HookKind::KeyEvent,
        HookKind::Event,
    ];

    fn from_keyword(word: &str) -> Option<Self> {
        HookKind::ALL.into_iter().find(|k| k.keyword() == word)
    }
}

/// 一类钩子的样本窗口。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Samples {
    /// 最近 N 次的耗时（微秒），新的在尾巴上
    #[serde(default)]
    recent: VecDeque<u64>,
    /// 窗口里超预算的那几次
    #[serde(default)]
    over_budget: usize,
    /// 一共跑过多少次（不被窗口挤掉的那部分账）
    #[serde(default)]
    calls: u64,
}

impl Samples {
    /// 记一次耗时，回一句"这一次超了本档的预算没有"。
    pub fn record(&mut self, elapsed: Duration, budget_us: u64) -> bool {
        let micros = micros_of(elapsed);
        self.calls += 1;
        if self.recent.len() >= crate::plugins::plugin_refresh::SAMPLE_WINDOW {
            // 挤掉最旧那一条时，它的"超预算"账也要一起挤掉：窗口滚掉了，标记就该滚掉
            // （慢熔断那一档自己会解除，理由同一条用例里写着）。
            if let Some(old) = self.recent.pop_front() {
                if old > budget_us {
                    self.over_budget = self.over_budget.saturating_sub(1);
                }
            }
        }
        self.recent.push_back(micros);
        let over = micros > budget_us;
        if over {
            self.over_budget += 1;
        }
        over
    }

    pub fn last_us(&self) -> Option<u64> {
        self.recent.back().copied()
    }

    /// 窗口里的 p95（样本不足一档时给出的是"最多 95% 位置"那一个，方案第 15 节
    /// 本来就把这几个数标成待标定 —— 这里不假装它是统计学意义上的 p95）。
    pub fn p95_us(&self) -> Option<u64> {
        if self.recent.is_empty() {
            return None;
        }
        let mut sorted: Vec<u64> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64 - 1.0) * 0.95).round() as usize;
        sorted.get(idx.min(sorted.len() - 1)).copied()
    }

    pub fn over_budget(&self) -> usize {
        self.over_budget
    }

    pub fn calls(&self) -> u64 {
        self.calls
    }

    pub fn len(&self) -> usize {
        self.recent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recent.is_empty()
    }
}

/// 一条错误/停用记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorNote {
    /// 给人看的时刻串（由调用方给，本模块不读墙钟）
    pub at: String,
    /// 原因（写入前按 [`ERROR_MSG_MAX_CHARS`] 截断）
    pub msg: String,
}

/// 一个插件的台账。
#[derive(Debug, Default, Clone)]
pub struct Health {
    per_kind: HashMap<HookKind, Samples>,
    errors: VecDeque<ErrorNote>,
    /// 被降频的那几次（每次从"正常"翻到"慢"算一次）
    throttle_flips: u32,
    /// 被停用的那几次（`mark_plugin_error` 那一路）
    stops: u32,
    /// 这一跑的起点：`health.json` 读不出来时的那句原因。
    ///
    /// 采集那一路必须继续（一个坏文件不该让插件的耗时统计整体停摆），但**页面不许**
    /// 把"读不出来"念成"没有记录" —— 本仓在 store / 安装记录上都修过同一族。这句只活在
    /// 本进程：成功落一次盘之后就清掉（那一刻盘上是新写的、可读的一份）。
    load_error: Option<String>,
}

impl Health {
    /// 记一次某类钩子的耗时，回"这一次超预算没有"。
    pub fn record(&mut self, kind: HookKind, elapsed: Duration) -> bool {
        self.per_kind
            .entry(kind)
            .or_default()
            .record(elapsed, kind.budget_us())
    }

    /// 记一条错误/停用原因（新的在尾巴上，超过 [`ERROR_HISTORY`] 挤掉最旧那一条）。
    pub fn note_error(&mut self, at: &str, msg: &str) {
        if self.errors.len() >= ERROR_HISTORY {
            self.errors.pop_front();
        }
        self.errors.push_back(ErrorNote {
            at: at.to_string(),
            msg: truncate_chars(msg, ERROR_MSG_MAX_CHARS),
        });
    }

    /// 记一次"被停用"（与那条错误各记各的：停用是动作，原因是话）。
    pub fn note_stop(&mut self) {
        self.stops += 1;
    }

    pub fn note_throttle(&mut self) {
        self.throttle_flips += 1;
    }

    pub fn samples(&self, kind: HookKind) -> Option<&Samples> {
        self.per_kind.get(&kind)
    }

    pub fn errors(&self) -> Vec<&ErrorNote> {
        self.errors.iter().collect()
    }

    pub fn throttle_flips(&self) -> u32 {
        self.throttle_flips
    }

    pub fn stops(&self) -> u32 {
        self.stops
    }

    /// 折成落盘那一份。四类**一律写出来**（没跑过的那一档写 0 次而不是省掉那一格）：
    /// 读的一侧要能区分"这一类没跑过"与"这一类没登记"。
    pub fn to_doc(&self) -> HealthDoc {
        let mut hooks = Vec::new();
        for kind in HookKind::ALL {
            let s = self.per_kind.get(&kind).cloned().unwrap_or_default();
            hooks.push(HookDoc {
                kind: kind.keyword().to_string(),
                calls: s.calls,
                last_us: s.last_us().unwrap_or(0),
                p95_us: s.p95_us().unwrap_or(0),
                over_budget: s.over_budget() as u64,
                recent_us: s.recent.iter().copied().collect(),
            });
        }
        HealthDoc {
            version: HEALTH_DOC_VERSION,
            hooks,
            errors: self.errors.iter().cloned().collect(),
            throttle_flips: self.throttle_flips,
            stops: self.stops,
        }
    }

    /// 从落盘那一份读回来（重启后账不清零就靠这一步）。
    pub fn from_doc(doc: &HealthDoc) -> Health {
        let mut health = Health {
            throttle_flips: doc.throttle_flips,
            stops: doc.stops,
            ..Default::default()
        };
        for h in &doc.hooks {
            if let Some(kind) = HookKind::from_keyword(&h.kind) {
                // 新文件带着整窗样本：原样恢复，`over_budget` 才能跟着窗口一起滚掉。
                // 老文件只有 last/p95：用这两个数重建（页面够说话），并把计数夹到
                // "这两个样本里真有几次超预算" —— 保留一个减不掉的计数就是假读数。
                // **顺序是 p95 在前、last 在后**：`last_us()` 读的是窗口尾巴，反过来排的
                // 话重启之后「最近一次」会念成 p95（那是窗口里最慢的一档，不是最后一次）。
                let legacy = h.recent_us.is_empty() && h.calls > 0;
                let mut recent: VecDeque<u64> = if legacy {
                    VecDeque::from([h.p95_us, h.last_us])
                } else {
                    h.recent_us.iter().copied().collect()
                };
                while recent.len() > crate::plugins::plugin_refresh::SAMPLE_WINDOW {
                    recent.pop_front();
                }
                let over_budget = if legacy {
                    recent
                        .iter()
                        .filter(|micros| **micros > kind.budget_us())
                        .count()
                } else {
                    h.over_budget as usize
                };
                health.per_kind.insert(
                    kind,
                    Samples {
                        recent,
                        over_budget,
                        calls: h.calls,
                    },
                );
            }
        }
        health.errors = doc.errors.iter().cloned().collect();
        health
    }
}

/// 落盘的一份文档。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthDoc {
    pub version: u32,
    pub hooks: Vec<HookDoc>,
    pub errors: Vec<ErrorNote>,
    pub throttle_flips: u32,
    pub stops: u32,
}

/// 一类钩子的落盘读数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookDoc {
    pub kind: String,
    pub calls: u64,
    pub last_us: u64,
    pub p95_us: u64,
    pub over_budget: u64,
    /// 窗口里的逐条耗时（微秒，旧 → 新）。
    ///
    /// 为什么落整窗而不是只落 last/p95：`over_budget` 是**窗口内**的计数，而它是随着
    /// 样本被顶出去一条条减的。只恢复两个读数时，若超预算的那几次不在窗口尾巴上，
    /// 这个计数就再也减不掉 —— 重启之后最后 20 次全是快样本，页面上仍写着"超预算 2 次"。
    /// `#[serde(default)]`：老文件没有这一格，读回时退回 last/p95 两个样本并把计数
    /// 夹到"这两个样本里真有几次超预算"。
    #[serde(default)]
    pub recent_us: Vec<u64>,
}

impl Default for HealthDoc {
    fn default() -> Self {
        Self {
            version: HEALTH_DOC_VERSION,
            hooks: Vec::new(),
            errors: Vec::new(),
            throttle_flips: 0,
            stops: 0,
        }
    }
}

impl HealthDoc {
    pub fn hook(&self, kind: HookKind) -> Option<&HookDoc> {
        self.hooks.iter().find(|h| h.kind == kind.keyword())
    }

    /// 这一份账有没有可说的：任何一类跑过、被降过频、被停用过，或留着错误历史。
    ///
    /// 「有没有东西可说」这条判断只许有这一份出处 —— 页面那一格与 `summary_for` 各写一个
    /// 空判据，迟早一边把"只有停用记录"当成有话、另一边当成没话。
    pub fn has_anything(&self) -> bool {
        self.hooks.iter().any(|h| h.calls > 0)
            || self.throttle_flips > 0
            || self.stops > 0
            || !self.errors.is_empty()
    }
}

/// 插件页那一行要念的那一句；**没可说的时回 `None`**。
///
/// 页面上不该为了一句"这一格还没有记录"给每个插件多占一格 —— 那正是"没有"与
/// "还没轮到它跑"混成同一句的那类噪声（本仓在打卡条与周报上修过同源的两处）。
/// 有内容时交回 [`summary_line`] 那一份，句子只有一处写法。
pub fn summary_for(stem: &str) -> Option<String> {
    let board = board_for(stem);
    let guard = board.lock().unwrap_or_else(|e| e.into_inner());
    if guard.load_error.is_some() {
        // 行上只放一句短的；原因正文归详情页的错误历史（那一栏本来就有红色那一行）。
        // 不许回 `None`：那与"这一格还没有记录"在屏上是同一句话。
        return Some("台账读不出来（详情页看原因）".to_string());
    }
    let doc = guard.to_doc();
    if doc.has_anything() {
        Some(summary_line(&doc))
    } else {
        None
    }
}

/// 页面与工具念的那一句。四类都没跑过、也没错误时给的是"没有记录"，
/// 不是空串——空串在屏上与"这一格没接上"分不开。
pub fn summary_line(doc: &HealthDoc) -> String {
    if !doc.has_anything() {
        return "这一格还没有记录".to_string();
    }
    // 先"要动它的那半句"，再读数：一句被夹在界上时，留下的应该是让人知道下一步做什么的那部分。
    // 原因正文不在这一行里 —— 行上只报**几条**，具体那几句话属于详情页（那里列错误历史）。
    let head = head_pieces(doc);
    let mut body: Vec<String> = Vec::new();
    for kind in HookKind::ALL {
        let Some(h) = doc.hook(kind) else { continue };
        if h.calls == 0 {
            continue;
        }
        if h.over_budget > 0 {
            body.push(format!(
                "{}超预算 {} 次（p95 {}）",
                kind.label(),
                h.over_budget,
                ms_text(h.p95_us)
            ));
        } else {
            body.push(format!("{} p95 {}", kind.label(), ms_text(h.p95_us)));
        }
    }
    let all: Vec<&String> = head.iter().chain(body.iter()).collect();
    let joined = all
        .into_iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    let chars: Vec<char> = joined.chars().collect();
    if chars.len() <= SUMMARY_MAX_CHARS {
        return joined;
    }
    // 自己停在界上，而不是让 DrawText 夹出去：夹出去的那一半是谁都猜不到的
    let mut clipped: String = chars.iter().take(SUMMARY_MAX_CHARS - 1).collect();
    clipped.push('…');
    clipped
}

/// 一格里的毫秒读数。**排版口径只有一份**：行上那句与详情页那张表若各写一遍
/// `{:.1}`，同一份账在两处就会念成两个数。
fn ms_text(us: u64) -> String {
    format!("{:.1} ms", us as f64 / 1000.0)
}

/// 详情页里一格的上界（字符）。这一页的字体全是 `NO_WRAP`、`DrawText` 不按矩形裁切，
/// 所以每一格自己停得住；数字本身有界，真正会长的是时刻串与原因串。
pub const DETAIL_CELL_MAX_CHARS: usize = 24;

/// 详情页里一条错误历史的上界（字符）。原因在落盘前已按 [`ERROR_MSG_MAX_CHARS`] 截过，
/// 那一档说的是"存多少"，这一档说的是"画得下多少"，两把尺子各管各的。
pub const DETAIL_ERROR_MAX_CHARS: usize = 112;

/// 详情页那张表里的一行 = 一类钩子。
///
/// 六格全是**已经排好的字符串**：页面只做排版，不读数字、不判"算不算慢"。
/// 让页面自己把微秒换算成毫秒，就会出现"台账说超了、屏上看着没超"那一类落差。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRow {
    /// 这一档的名字（[`HookKind::label`]，四档各一个）
    pub label: String,
    /// 「共跑过多少次」
    pub calls: String,
    /// 「最近一次多久」——没跑过是 `—`，不是 `0.0 ms`（那是"跑过且刚好零"的读法）
    pub last: String,
    /// 「窗口里的 p95」
    pub p95: String,
    /// 「窗口里超预算的次数」
    pub over: String,
    /// 这一档的预算（同一个 `HookKind` 的常量，读的是 [`HookKind::budget_us`]）
    pub budget: String,
    /// 这一档要不要画成坏消息：窗口里有过超预算的那几次
    pub over_flag: bool,
}

/// 详情页那一屏读到的东西。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PluginDetail {
    /// 顶上那句：失败/停用/降频的**计数**。正文属于 [`Self::errors`]，不在这一句里。
    pub note: String,
    /// 「超预算」那一列按哪扇窗口算（数字出自 `plugin_refresh::SAMPLE_WINDOW`，页面不抄第二遍）
    pub window_note: String,
    /// 四类钩子**恒四行**，顺序就是 [`HookKind::ALL`]：少画一档会让"这一类没接线"读成"这一类没跑过"
    pub hooks: Vec<HookRow>,
    /// 错误历史，**新的在最上面**（作者进这一页是想看"上一次为什么坏了"）
    pub errors: Vec<String>,
    /// 这一格有没有被停用过/降过频之外的坏消息：页面用它决定要不要写"没有错误记录"
    pub has_errors: bool,
    /// 顶上那句里有没有坏消息（失败 / 停用 / 降频）。
    ///
    /// 页面用它决定那一行画成红的还是灰的。判断收在 core 是因为"哪几种算坏消息"
    /// 就是顶上那三档计数（失败 / 停用 / 降频）—— 让页面去比串（`note != "没有失败…"`）的话，
    /// 改一句文案就会把颜色改错，而那两处又不会一起红。
    pub has_trouble: bool,
}

/// 台账折成详情页那一份。
///
/// 纯函数（不读墙钟、不碰文件）：判据能拿一份手搓的 `HealthDoc` 把四档、上下界、
/// 历史顺序一次测完，不必为每一次改动重启一次宿主。
pub fn detail_from(doc: &HealthDoc) -> PluginDetail {
    let mut hooks = Vec::with_capacity(HookKind::ALL.len());
    for kind in HookKind::ALL {
        let h = doc.hook(kind);
        let ran = h.map(|d| d.calls > 0).unwrap_or(false);
        let over = h.map(|d| d.over_budget).unwrap_or(0);
        hooks.push(HookRow {
            label: clip_chars(kind.label(), DETAIL_CELL_MAX_CHARS),
            calls: if ran {
                bounded_count(h.map(|d| d.calls).unwrap_or(0))
            } else {
                "没跑过".to_string()
            },
            last: match (ran, h.map(|d| d.last_us).unwrap_or(0)) {
                (true, us) => clip_chars(&ms_text(us), DETAIL_CELL_MAX_CHARS),
                (false, _) => "—".to_string(),
            },
            p95: match (ran, h.map(|d| d.p95_us).unwrap_or(0)) {
                (true, us) => clip_chars(&ms_text(us), DETAIL_CELL_MAX_CHARS),
                (false, _) => "—".to_string(),
            },
            over: clip_chars(&format!("{over} 次"), DETAIL_CELL_MAX_CHARS),
            budget: clip_chars(&ms_text(kind.budget_us()), DETAIL_CELL_MAX_CHARS),
            over_flag: over > 0,
        });
    }
    // 与行上那句同一份出处：两处各数一遍迟早一个说"3 条失败"、另一个说"3 条"
    let head = head_pieces(doc);
    let note = clip_chars(
        &if head.is_empty() {
            "没有失败、停用或降频的记录".to_string()
        } else {
            head.join(" · ")
        },
        SUMMARY_MAX_CHARS,
    );
    PluginDetail {
        note,
        window_note: format!(
            "超预算按最近 {} 次这一扇窗口算",
            crate::plugins::plugin_refresh::SAMPLE_WINDOW
        ),
        hooks,
        errors: doc
            .errors
            .iter()
            .rev()
            .map(|e| clip_chars(&format!("{} · {}", e.at, e.msg), DETAIL_ERROR_MAX_CHARS))
            .collect(),
        has_errors: !doc.errors.is_empty(),
        has_trouble: !head.is_empty(),
    }
}

/// 行上那句与详情页顶上那句**共用**的那几段计数。
fn head_pieces(doc: &HealthDoc) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if !doc.errors.is_empty() {
        out.push(format!("失败记录 {} 条", doc.errors.len()));
    }
    if doc.stops > 0 {
        out.push(format!("停用 {} 次", doc.stops));
    }
    if doc.throttle_flips > 0 {
        out.push(format!("降频 {} 次", doc.throttle_flips));
    }
    out
}

/// 次数那一格：数字本身没有上界（`calls` 是 `u64`），所以过一遍 [`truncate_chars`]。
fn bounded_count(n: u64) -> String {
    clip_chars(&format!("{n} 次"), DETAIL_CELL_MAX_CHARS)
}

/// 详情页要的那一屏（内存里那格，第一次问时才读盘 —— 与行上那句同一把尺子）。
pub fn detail_for(stem: &str) -> PluginDetail {
    let board = board_for(stem);
    let guard = board.lock().unwrap_or_else(|e| e.into_inner());
    let mut detail = detail_from(&guard.to_doc());
    if let Some(e) = &guard.load_error {
        // 顶上那句也要改口：空台账会把它写成"没有失败、停用或降频的记录"，
        // 而这一份账根本没读进来 —— 那句"没有"是我们不知道，不是它没发生。
        detail.note = "台账读不出来：这一跑的计数从零开始（原因见错误历史）".to_string();
        detail.has_trouble = true;
        // 排在历史最前面：它不是"某一次跑坏了"，是"这一份账根本没读进来"。
        detail.errors.insert(
            0,
            clip_chars(&format!("台账读不出来：{e}"), DETAIL_ERROR_MAX_CHARS),
        );
        detail.has_errors = true;
    }
    detail
}

/// 时长转微秒：亚微秒的那一段折成 0（预算最小的那一档也有 200 µs，不会把"刚好"折成"超"）。
fn micros_of(elapsed: Duration) -> u64 {
    elapsed.as_micros().min(u64::MAX as u128) as u64
}

/// 按**字符**截断（不是按字节 —— 中文原因按字节切会切在字符中间，那是 panic 的写法）。
fn truncate_chars(msg: &str, max: usize) -> String {
    let chars: Vec<char> = msg.chars().collect();
    if chars.len() <= max {
        return msg.to_string();
    }
    let mut out: String = chars.iter().take(max).collect();
    out.push('…');
    out
}

/// 停在 `max` 个字符**之内**（省略号算在这一格裡）。
///
/// 与 [`truncate_chars`] 是两个口径：那一把管"落盘的原因存多少"（省略号是白送的额外一格），
/// 这一把管"页面上的一格画得下多少"——画得下多少就得连省略号一起算，否则越界的那一个字符
/// 正是 `NO_WRAP` 字体画到窗口外的那一个。
fn clip_chars(msg: &str, max: usize) -> String {
    let chars: Vec<char> = msg.chars().collect();
    if chars.len() <= max {
        return msg.to_string();
    }
    let mut out: String = chars.iter().take(max - 1).collect();
    out.push('…');
    out
}

type Registry = HashMap<String, Arc<Mutex<Health>>>;

static BOARDS: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    BOARDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 这一份插件的台账（没有就建一格；**新建那一格会先读盘**）。
///
/// 键是文件名 stem，与定时器、存储、授权同一族设计：展示名会撞、句柄会换。
///
/// 读盘只发生在"本进程第一次碰这一格"那一次：账要能跨过重启还在（这一格存在的理由），
/// 又不能每问一次都读一次文件。所以本进程里已经建起来的，绝不重新从盘上盖一遍 ——
/// 盖一次的后果是这一跑新记的那几条没了。
pub fn board_for(stem: &str) -> Arc<Mutex<Health>> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = reg.get(stem) {
        return found.clone();
    }
    let seeded = match read(stem) {
        Ok(Some(doc)) => Health::from_doc(&doc),
        // 读不出来（坏文件、版本认不得）不许让采集这一路失败，也不许把"读不出来"
        // 折成"没有记录"：本进程从空的一格开始记，但把原因带在台账上，页面那一行与
        // 详情页会说出去（成功落一次盘之后清掉 —— 那一刻盘上是新写的、可读的一份）。
        Ok(None) => Health::default(),
        Err(e) => {
            tracing::warn!("插件 {stem} 的 health.json 读不回来，这一跑从空台账开始记：{e}");
            Health {
                load_error: Some(e),
                ..Default::default()
            }
        }
    };
    let cell = Arc::new(Mutex::new(seeded));
    reg.insert(stem.to_string(), cell.clone());
    cell
}

/// 把这一格的账落到盘上（不摘格子）。停用、卸载、面板关闭那三条路都要先叫这一句。
///
/// 空台账不落盘：页面问过一次就会建起空的一格，而加载路径上"先落再摘"跟着就会叫
/// 这里 —— 照落的话一个从没跑过的插件也会被造出 `plugins/state/<stem>/health.json`，
/// 卸载时"这一格没有状态"因此变成"有"。例外是上一跑读盘失败过的那一格：写一份可读的
/// 空台账才算把坏文件修掉、把那句"读不回来"收回（[`flush_all`] 那边选择不碰旧文件）。
pub fn flush(stem: &str) -> Result<(), String> {
    let board = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.get(stem).cloned()
    };
    let Some(board) = board else {
        return Ok(()); // 这一格没被碰过 = 没有要落的东西
    };
    let (doc, unreadable) = {
        let guard = board.lock().unwrap_or_else(|e| e.into_inner());
        (guard.to_doc(), guard.load_error.is_some())
    };
    if !doc.has_anything() && !unreadable {
        return Ok(()); // 一条都没记 = 没有要落的东西
    }
    write(stem, &doc)?;
    // 盘上已经是刚写的一份：那句"读不回来"从这一刻起不再描述现状。
    board.lock().unwrap_or_else(|e| e.into_inner()).load_error = None;
    Ok(())
}

/// 落盘并摘掉这一格（卸载、停用那两条路）。
///
/// 先落再摘：摘了之后这一跑的账就再也写不出去了，而"重启后还在"靠的正是这一笔。
/// 落失败要说一句（不是Err：账没了不该让卸载失败）。
pub fn forget(stem: &str) -> bool {
    if let Err(e) = flush(stem) {
        tracing::warn!("插件 {stem} 的台账落不下去: {e}");
        return false;
    }
    discard(stem)
}

/// 摘掉这一格，**一个字都不写**（插件文件已经没了的那些路用它）。
///
/// `forget` 那一笔落盘会把 `plugins/state/<stem>/` 建出来 —— 用户刚在卸载确认框里
/// 选了「删除设置」、或者自己把插件文件删了的时候，这一写等于把刚清掉的那一格又建回来
/// （症状：包没了，`state` 目录还在，里面只有一份 health.json）。所以"文件还在"才落盘，
/// "文件没了"只摘格子。
pub fn discard(stem: &str) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(stem)
        .is_some()
}

/// 把每一格**有内容**的账落到盘上（退出那一条路用）。
///
/// 常驻插件在退出时不会走 `unload_plugin`（没有哪一处会替它们卸载），而 `health.json`
/// 存在的理由就是"重启之后还查得到"。少了这一问，只有面板插件与出错停用过的那些格子
/// 能跨过重启，其余的耗时、错误历史与降频次数在退出那一刻清零。
///
/// 没跑过也没错误的格不写（写出去只会给每个插件造一份空台账，还会让卸载时的
/// "这一格没有状态"变成"有"）。但**这一跑读盘失败过、又确实记了东西的格要写**：
/// 跳过的话这一场的耗时、错误历史与降频次数在退出那一刻全丢，而盘上那份坏文件
/// 一个字都读不出来 —— "可能还能救"在这条链路上没有任何一处真去救它。
pub fn flush_all() -> Vec<String> {
    let cells: Vec<(String, Arc<Mutex<Health>>)> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let mut failed = Vec::new();
    for (stem, board) in cells {
        if stem.is_empty() {
            continue;
        }
        let doc = board.lock().unwrap_or_else(|e| e.into_inner()).to_doc();
        if !doc.has_anything() {
            continue;
        }
        match write(&stem, &doc) {
            // 盘上已经是刚写的一份：那句"读不回来"从这一刻起不再描述现状。
            Ok(()) => board.lock().unwrap_or_else(|e| e.into_inner()).load_error = None,
            Err(e) => failed.push(format!("{stem}：{e}")),
        }
    }
    failed
}

/// 落盘的那份文件在哪：`plugins/state/<stem>/health.json`（与 grants/state 同一格）。
///
/// 名字越界的 stem 交 `None`（不落盘也不读）：与 `plugin_store` / `permissions`
/// 同一把尺子。两处各写一遍的话，store 那关放宽一寸，`../config` 就能碰到别家的文件。
fn health_file(stem: &str) -> Option<PathBuf> {
    if !paths::is_safe_state_stem(stem) {
        return None;
    }
    Some(paths::plugin_state_path(stem).join(HEALTH_FILE))
}

fn unsafe_stem_reason(stem: &str) -> String {
    format!(
        "插件名的这一格越界了（{stem}）：台账只认插件文件名，不许带路径分隔或 .. —— 本次没有读写"
    )
}

/// 写一份台账。原子替换（`tmp` → `rename`），与 `plugin_store` 同一条写法：
/// 半截的 health.json 比没有更糟 —— 读的一侧会把"上次崩在这儿"读成别的话。
pub fn write(stem: &str, doc: &HealthDoc) -> Result<(), String> {
    let path = health_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("{} 建不出来: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(doc).map_err(|e| format!("台账排不出 JSON: {e}"))?;
    crate::config::atomic_write(&path, &json)
        .map_err(|e| format!("{} 写不出去: {e:#}", path.display()))
}

/// 读回一份台账。读不出来分两档说：没这份文件（`Ok(None)`，新插件的正常样子）与
/// 有文件但读不出（`Err`，那一格不能被当成"没有记录"）。
pub fn read(stem: &str) -> Result<Option<HealthDoc>, String> {
    let path = health_file(stem).ok_or_else(|| unsafe_stem_reason(stem))?;
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} 读不出来: {e}", path.display())),
        Ok(bytes) => {
            let doc: HealthDoc = serde_json::from_slice(&bytes)
                .map_err(|e| format!("{} 不是合法的台账: {e}", path.display()))?;
            if doc.version != HEALTH_DOC_VERSION {
                return Err(format!(
                    "{} 的格式版本是 {}，本宿主只认 {HEALTH_DOC_VERSION}（不猜旧格式）",
                    path.display(),
                    doc.version
                ));
            }
            Ok(Some(doc))
        }
    }
}

use std::path::PathBuf;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod detail_tests;
