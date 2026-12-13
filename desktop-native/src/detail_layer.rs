//! 设备详情弹层的文字与几何（从 `main.rs` 抽出，逻辑未改）。
//!
//! 弹层两个矩形、周期文案、均值的分母说明、目标点状态、空板那句话、键位种数说明、
//! 缺读年份最多念几个。画法仍在 `ui/views/detail.rs`。
use crate::data::Compare;
use crate::ui::widgets::{thousands, WEEKDAY_CN};
use crate::*;

// ===== 详情弹层：设备 / 应用 / 单日三页 =====

/// 详情弹窗里装的是哪一页。
///
/// 两个入口共用一个模态位（`App::detail`）：点击、滚轮、键盘、Esc 那一套「弹窗开着就
/// 只认弹窗」的判断只该有一份。并排存两个 `Option` 会立刻长出「只 check 了一个」的形状
/// （`top_owner(self.detail.is_some(), ..)` 这类判断是逐处手写的）。
pub(crate) enum DetailView {
    Device(focusflow_core::db::queries::DeviceDetail),
    App(focusflow_core::db::queries::AppDetail),
    /// 分析页日历里点中的那一天：四个读数各带缺读，页面只说这一天的账。
    Day(focusflow_core::db::queries::DayDetail),
}

impl DetailView {
    /// 这一页的对话框与关闭按钮：点击命中与画图读同一个来源，别各挑一套。
    pub(crate) fn rects(&self, w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F) {
        match self {
            Self::Device(_) => detail_rects(w, h),
            Self::App(_) => app_detail_rects(w, h),
            Self::Day(_) => day_detail_rects(w, h),
        }
    }
}

/// 应用详情弹窗的矩形：比设备那份矮一截（没有键名明细那张表），窄一档（名字短）。
///
/// 高度 470 的账：统计那六行到 top+250，底部那张近 30 天分布从 bottom-134 起、
/// 画出 86 px；矮屏按 `h - 40` 收，图自己缩。改布局时这三处要一起改。
pub(crate) fn app_detail_rects(w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F) {
    let dw = 520.0_f32.min(w - 40.0);
    let dh = 470.0_f32.min(h - 40.0);
    let dialog = rect((w - dw) / 2.0, (h - dh) / 2.0, dw, dh);
    let close = rect(dialog.right - 42.0, dialog.top + 12.0, 26.0, 26.0);
    (dialog, close)
}

/// 应用详情里那半句口径说明：时长与「活跃时长」同源，用户要知道这一页的数字站在哪把尺子上。
pub(crate) fn app_detail_sub() -> &'static str {
    "前台应用 · 与活跃时长同口径（键鼠事件间隔 ≤60 秒算连续）"
}

/// 秒数 → 这一页上那句时长。
///
/// 走 core 的 `fmt_compact_duration`（与卡片、应用排行同一档写法）：应用详情里四个窗口
/// 全是秒，若这里自己写 `{}h{}m`，同一个 5400 秒在两屏上会是两种写法。
pub(crate) fn app_duration(sec: i64) -> String {
    focusflow_core::format::fmt_compact_duration(sec.max(0))
}

/// 单日详情弹窗的矩形：比应用详情宽一档（左右两栏：键名榜 + 应用榜），
/// 高度与应用详情同一量级（底部那条 24 小时分布要留 64 px）。
pub(crate) fn day_detail_rects(w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F) {
    let dw = 640.0_f32.min(w - 40.0);
    let dh = 540.0_f32.min(h - 40.0);
    let dialog = rect((w - dw) / 2.0, (h - dh) / 2.0, dw, dh);
    let close = rect(dialog.right - 42.0, dialog.top + 12.0, 26.0, 26.0);
    (dialog, close)
}

/// 单日详情的标题那一行：2026-10-26 · 周一。
///
/// 日期串解析不了时交回原串 + “—”，不拿“周一”顶替 —— 那会把一个坏日期说成星期一。
pub(crate) fn day_title(d: &focusflow_core::db::queries::DayDetail) -> String {
    let wd = chrono::NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
        .ok()
        .map(|date| WEEKDAY_CN[chrono::Datelike::weekday(&date).num_days_from_monday() as usize])
        .unwrap_or("—");
    format!("{} · {}", d.date, wd)
}

/// 单日详情标题下面那句：次数、活跃时长与键鼠两侧。
///
/// 键鼠两侧的分母是**键名榜自己的合计**（key_total），不是 total：榜只汇总已落库的
/// 键名行，两者本来就会差一截。这里用“其中”两个字，免得读者以为它们加起来等于总数。
pub(crate) fn day_metric_line(d: &focusflow_core::db::queries::DayDetail) -> String {
    format!(
        "共 {} 次 · 活跃 {} · 其中 鼠标 {} / 键盘 {}",
        thousands(d.total.max(0) as u64),
        focusflow_core::format::fmt_compact_duration(d.seconds.max(0)),
        thousands(d.mouse_total.max(0) as u64),
        thousands(d.keyboard_total.max(0) as u64)
    )
}

// ===== 设备详情弹层 =====

/// 对话框与关闭按钮的位置：画图与命中测试共用。
pub(crate) fn detail_rects(w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F) {
    let dw = 540.0_f32.min(w - 40.0);
    // 560：统计那六行（96..244）+ 键名明细（252..bottom-100）+ 近 30 天分布
    // （标题 bottom-94、图 bottom-74）。矮屏按 h-40 收，键名明细自己会缩行数。
    let dh = 560.0_f32.min(h - 40.0);
    let dialog = rect((w - dw) / 2.0, (h - dh) / 2.0, dw, dh);
    let close = rect(dialog.right - 42.0, dialog.top + 12.0, 26.0, 26.0);
    (dialog, close)
}

/// 键名明细那一栏的上下边界（弹窗坐标）：统计区下面到趋势图标题上面。
///
/// 上界跟着统计那六行走（96 + 26×5 + 18 之后再留 8 px），下界让给底部那张近 30 天
/// 分布图（标题在 bottom - 94）—— 两处都是 `draw_detail` 里的既有常量，改布局必须两边一起改。
pub(crate) fn key_band(dialog: &D2D_RECT_F) -> (f32, f32) {
    (dialog.top + 252.0, dialog.bottom - 100.0)
}

/// 这一档弹窗能画几行键名（标题 22 px 不算行，一行 18 px，最多 10 行）。
///
/// 顶到上限就停：弹窗再高也不让这张表变成"一张要滚动的长表"（这里没有滚动）。
pub(crate) fn key_rows_that_fit(dialog: &D2D_RECT_F) -> usize {
    let (top, bottom) = key_band(dialog);
    (((bottom - top - 22.0) / 18.0).floor() as i32).clamp(0, 10) as usize
}

/// 实际画几行 + 有没有「其余 N 类」那一行。
///
/// 截断时最后一行让给汇总：没有滚动的前提下，那一行写在表尾才不会被边界吞掉。
pub(crate) fn key_table_plan(fit: usize, kinds: usize) -> (usize, bool) {
    if kinds == 0 || fit == 0 {
        (0, kinds > 0)
    } else if kinds <= fit {
        (kinds, false)
    } else {
        (fit - 1, true)
    }
}

pub(crate) fn period_text(period: i64) -> String {
    match period {
        -1 => "今日".into(),
        0 => "全部".into(),
        n => format!("近 {n} 天"),
    }
}

/// 「日均」那张卡下面的一行：说清这一格**除过去的是哪个天数**。
///
/// 从前这里无条件写「按周期窗口」，而「总计」那一档除的是全历史里记到过次数的天数
/// （见 `data::avg_divisor`，data.rs 那段注释自己就点了"卡片下面那句写的是按周期窗口"）。
/// 数额是修对过的，话没说对着 —— 屏上那句话正是用户判断"这个日均算的是什么"的唯一依据。
/// 分母与这句话读同一个 `snap.avg_days`，两处不许各写各的。
pub(crate) fn avg_sub(snap: &Snapshot) -> String {
    let days = snap.avg_days.max(1);
    if snap.period == 0 {
        format!("按全历史 {days} 天")
    } else {
        format!("按窗口 {days} 天")
    }
}

/// 统计卡角落那句「较上期 ±N%」（F-4）。`None` = 这一档本来就没有可比的上期（总计），
/// 或这一轮两段没读全 —— 两种情况都不许画成一个看起来像 0% 的东西。
///
/// 上期真的一次都没有（换了电脑、库刚建）时说「无数据」，**不许印 +100%**：那一段没有
/// 记录与“真的一次没按”在屏幕上不该得出同一个结论。百分比取整到个位，四舍五入到 0 的
/// 说「持平」—— 「+0%」比“持平”更像一个坏掉的读数。
pub(crate) fn compare_text(compare: Option<&Compare>) -> Option<String> {
    let c = compare?;
    let label = if c.same_hour {
        "较昨同期"
    } else {
        "较上期"
    };
    if c.prior <= 0 {
        return Some(format!("{label} 无数据"));
    }
    let pct = (((c.recent - c.prior) as f64 / c.prior as f64) * 100.0).round() as i64;
    if pct == 0 {
        Some(format!("{label} 持平"))
    } else {
        Some(format!("{label} {pct:+}%"))
    }
}

/// 打卡条那七个点的达标态：**只有末格（今天）改成屏上那份权威今日读数**，其余六格照旧吃
/// `goal_status` 算出来的（它们讲的是已经落库的日子，本来就该读库）。
///
/// 为什么要改这一格：`g.days` 末位是"库值 + 未落库增量"，而 `flush_pending` 把一批增量从
/// 内存取走、还没写进 SQLite 的那一瞬，两边都没有它 —— `collect::today_total` 的注释就记着
/// 这个空窗（实测 `today = 5 → 0 → 5`）。进度条与「今日 x / 目标 y」读的是那条权威值，
/// 于是同一页出现**绿条配灰点**：屏上自己跟自己对着说"今天到底达没达标"。
///
/// 改之前先确认末格真是今天：快照比屏幕慢一拍、正好跨过午夜时末格还是昨天，那就一个字都不改
/// （否则午夜后那几秒，昨天那一格会被今天的读数点亮）。
pub(crate) fn goal_dot_states(
    g: &focusflow_core::stats::GoalStatus,
    today_str: &str,
    today_met: bool,
) -> Vec<bool> {
    let mut out: Vec<bool> = g.days.iter().map(|(_, _, m)| *m).collect();
    if let (Some((key, _, _)), Some(slot)) = (g.days.last(), out.last_mut()) {
        if key == today_str {
            *slot = today_met;
        }
    }
    out
}

/// 排行榜/应用/设备三屏空榜时的那句话。
///
/// 三句从前都把窗口写死成「今日」，而这三屏读的是 `window_days(period)` 那一段
/// （「总计」那一档是**全历史**）：切到近 30 天看到空榜，屏上说"今日还没有记录"，
/// 用户就去翻今天的数据 —— 与它无关。措辞跟着 `period_text` 走，那一份就是榜与卡片
/// 共用的周期说法（导出行、设备详情弹窗也念它）。`pending` 那一臂讲的是"还没落库的
/// 今日增量"，与窗口无关，所以只有它保留「今日」的含义。
///
/// `gaps` 那一支排在最前：这一栏有年份读不出来时，空榜**不是**"没有记录"——
/// 卡片与悬浮窗早就不把读失败折成零，榜这里同样不许折成"空"。
pub(crate) fn empty_board_line(
    tab: usize,
    window: &str,
    pending: i64,
    flush_secs: i64,
    gaps: &[String],
    lane: &str,
) -> String {
    let years = gap_years(gaps, lane);
    if !years.is_empty() {
        return format!("{window}的数据没读全（{years}没读全）——不一定是没有记录");
    }
    match tab {
        1 => format!("{window}还没有应用时长（[app_stats] enabled 关着？）"),
        2 => format!("{window}还没有设备计数（[device_stats] enabled 关着？）"),
        _ if pending > 0 => format!(
            "已记录 {} 条，还没落库（写线程每 {} 秒写一次，落库后就出现在这里）",
            thousands(pending as u64),
            flush_secs.max(1)
        ),
        _ => format!("{window}还没有记录（数据目录见左下角）"),
    }
}

/// 「今日活跃」那张卡下面的一行：念的是这一轮里出现过的键名**种数**。
///
/// 为什么单独立一个函数：这里从前用的是榜的长度，而榜只为面板列行截到上限
/// （data.rs 那个 RANK_DISPLAY_MAX）—— 键名一多，屏上那句就永远念成上限那个数，
/// 而 CLI 同一件事念的是未截断的种数，两边对着骂架。两份读数的出处见 data.rs 的 rank_split。
pub(crate) fn kinds_sub(snap: &Snapshot) -> String {
    format!("本周期 {} 个键位", snap.rank_kinds)
}

/// 屏上那一格最多念几个缺读的年份，多出来的折成"等 N 年"。
pub(crate) const GAP_NOTE_YEARS: usize = 3;
