//! 内置页「汉字统计」：读取 data/focusflow_hanzi.db，出今日/累计/日均/连续/最高单日读数、
//! 近 12 个月日历热力图，以及所选周期内的字数、时段与应用排行。
//!
//! 页面只读、只拼 PluginView；采集线程在 crate::hanzi。页面不自己建库/起线程：
//! new() 无副作用（构造时还没有 app_dir 夹具的单测也能用），真正查询时才按当前数据目录
//! 现算路径（测试可注入路径）。采集未生效/暂停时如实写状态，不拿 0 字冒充结果。

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{Datelike, Duration, Local, NaiveDate};

use super::Panel;
use crate::hanzi::store::{self, PeriodStats};
use crate::hanzi::{capture_health, capture_status, CaptureHealth, CaptureSkip, CaptureStatus};
use crate::ui_model::{HeatCell, HeatGrid, HeatMonth, PluginView, StatCard, Widget};

/// 内置页 id。
pub const PANEL_ID: &str = "hanzi";
/// 标题条上的名字。
pub const PANEL_TITLE: &str = "汉字统计";
/// 应用排行最多取前几名（query_period 的 app_limit）。
const APP_LIMIT: usize = 12;
/// 热力图的周列数：53 列 = 本周往前推 52 周，约合近 12 个月（GitHub 贡献图同款口径）。
const HEAT_WEEKS: usize = 53;
/// 采集线程心跳超过这么久没刷新，就在页面上说「可能卡住」，不再把旧读数当实时的。
const HEARTBEAT_STALE_MS: u64 = 2_000;
/// 悬停读数里的星期名：下标 0 = 周一 … 6 = 周日（与热力图的行顺序一致）。
const WEEKDAY_CN: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

/// 页面周期（用 Select 选择；值是稳定的 ASCII 键，库里/配置里不落中文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Period {
    #[default]
    Today,
    Last7,
    Last30,
    All,
}

impl Period {
    fn key(self) -> &'static str {
        match self {
            Period::Today => "today",
            Period::Last7 => "last7",
            Period::Last30 => "last30",
            Period::All => "all",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Period::Today => "今日",
            Period::Last7 => "近 7 天",
            Period::Last30 => "近 30 天",
            Period::All => "全部",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "today" => Some(Period::Today),
            "last7" => Some(Period::Last7),
            "last30" => Some(Period::Last30),
            "all" => Some(Period::All),
            _ => None,
        }
    }

    fn options() -> Vec<(String, String)> {
        [Period::Today, Period::Last7, Period::Last30, Period::All]
            .into_iter()
            .map(|p| (p.key().to_string(), p.label().to_string()))
            .collect()
    }

    /// 周期的第一天；All 无固定起点（None）。
    fn start_day(self, today: NaiveDate) -> Option<NaiveDate> {
        match self {
            Period::Today => Some(today),
            Period::Last7 => Some(today - Duration::days(6)),
            Period::Last30 => Some(today - Duration::days(29)),
            Period::All => None,
        }
    }
}

/// 汉字统计页状态。
pub struct HanziPanel {
    period: Period,
    /// 测试注入用库路径；None 时每次按当前数据目录现算。
    db_path: Option<PathBuf>,
}

impl Default for HanziPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl HanziPanel {
    pub fn new() -> Self {
        Self {
            period: Period::Today,
            db_path: None,
        }
    }

    /// 指定统计库路径（测试/嵌入用），不依赖全局 data_dir，也不碰别的库。
    pub fn with_db_path(path: PathBuf) -> Self {
        Self {
            db_path: Some(path),
            period: Period::Today,
        }
    }

    fn path(&self) -> PathBuf {
        self.db_path.clone().unwrap_or_else(store::db_path)
    }
}

impl Panel for HanziPanel {
    fn id(&self) -> &'static str {
        PANEL_ID
    }

    fn title(&self) -> &'static str {
        PANEL_TITLE
    }

    fn top_level(&self) -> bool {
        true
    }

    fn refresh_ms(&self) -> u32 {
        1000
    }

    fn view(&mut self) -> PluginView {
        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let period = self.period;
        let path = self.path();
        let status = capture_status();
        let health = capture_health();
        let now_ms = crate::hanzi::input::now_ms();
        let mut widgets: Vec<Widget> = Vec::new();

        widgets.push(Widget::Label(
            "只统计用键盘打出并上屏的汉字（Unicode Han）；语音输入、粘贴、标点、空格与英文数字不算。"
                .to_string(),
        ));
        widgets.push(Widget::Label(
            "只存每日每小时的计数与所属应用，不保存任何文字内容。".to_string(),
        ));
        widgets.push(Widget::KeyValue(
            "采集状态".to_string(),
            status_text(&status),
        ));
        if let CaptureStatus::Unavailable(why) = &status {
            widgets.push(Widget::Label(format!(
                "汉字采集未生效：{why}。这段时间不会计数，下面的历史数字仍可读。"
            )));
        }
        if let Some(line) = health_line(&status, &health, now_ms) {
            widgets.push(Widget::Label(line));
        }

        let mut read_error: Option<String> = None;
        let today_total = match store::query_totals(&path, Some(&today_str), &today_str) {
            Ok(v) => v.map(|(t, _)| t).unwrap_or(0),
            Err(e) => {
                read_error = Some(e.to_string());
                0
            }
        };
        // 总览（今日/累计/日均/连续/最高单日 + 热力图）与上方周期药丸无关：它始终看全量记录。
        let overview = if read_error.is_some() {
            None
        } else {
            match store::query_period(&path, None, &today_str, 0) {
                Ok(v) => v,
                Err(e) => {
                    read_error = Some(e.to_string());
                    None
                }
            }
        };

        // 库还没生成时也出五张卡与一张空热力图，热力图全 0 档；读库失败（read_error）才整块不出。
        // 已入库的正数是确定的历史记录，照常显示；但「今天 0」只有在采集此刻确实在跑、
        // 心跳新鲜且成功读到过焦点文本时才算实测读数。有历史并不等于今天还在观察——
        // 采集暂停/未启动/未生效时，0 只代表库里没有记录，不代表用户今天没打字。
        let observed = capture_observed(&status, &health, now_ms);
        let hint = capture_hint(&status, &health, now_ms);
        if read_error.is_none() {
            let all = overview.clone().unwrap_or_default();
            widgets.push(Widget::StatCards {
                cards: overview_cards(today, today_total, &all, observed, &hint),
            });
            widgets.push(Widget::Heatmap(build_heatmap(today, &all.daily)));
        }

        let from_day = period.start_day(today);
        let from_str = from_day.map(|d| d.format("%Y-%m-%d").to_string());
        let stats = if read_error.is_some() {
            None
        } else {
            match store::query_period(&path, from_str.as_deref(), &today_str, APP_LIMIT) {
                Ok(v) => v,
                Err(e) => {
                    read_error = Some(e.to_string());
                    None
                }
            }
        };
        if let Some(err) = &read_error {
            widgets.push(Widget::Label(format!(
                "读取汉字统计库失败：{err}。请稍后重试；若持续失败请看日志。"
            )));
        }

        widgets.push(Widget::Separator);
        widgets.push(Widget::Select {
            field: "period".to_string(),
            label: "统计周期".to_string(),
            value: period.key().to_string(),
            options: Period::options(),
            refresh: true,
        });

        // 库还没生成时（query_period 返回 Ok(None)）也按一份全 0 的统计出占位行：
        // 「暂无（采集未启动）」比整块消失更能说明当前状态。读库失败才不画明细。
        let empty = PeriodStats::default();
        let shown = if read_error.is_none() {
            Some(stats.as_ref().unwrap_or(&empty))
        } else {
            None
        };
        if let Some(stats) = shown {
            widgets.push(Widget::KeyValue(
                format!("{}字数", period.label()),
                count_text(stats.total, observed, &hint),
            ));
            widgets.push(Widget::KeyValue(
                "有记录天数".to_string(),
                days_text(stats.active_days, observed),
            ));
            widgets.push(Widget::KeyValue(
                "有记录日均".to_string(),
                avg_text(stats.total, stats.active_days),
            ));
            if stats.total > 0 {
                // 「全部逐月字数」已经退役：长周期看上面的日历热力图；这里只留真正的分布。
                match period {
                    Period::Today => {
                        widgets.push(Widget::Separator);
                        widgets.push(Widget::Heading(hour_heading(period)));
                        widgets.push(hour_chart(stats));
                    }
                    Period::Last7 | Period::Last30 => {
                        widgets.push(Widget::Separator);
                        widgets.push(Widget::Heading(format!("{}每日字数", period.label())));
                        widgets.push(daily_chart(period, today, stats));
                        widgets.push(Widget::Heading(hour_heading(period)));
                        widgets.push(hour_chart(stats));
                    }
                    Period::All => {
                        widgets.push(Widget::Separator);
                        widgets.push(Widget::Heading(hour_heading(period)));
                        widgets.push(hour_chart(stats));
                    }
                }
                if !stats.by_app.is_empty() {
                    widgets.push(Widget::Separator);
                    widgets.push(Widget::Heading(format!("{}应用排行", period.label())));
                    widgets.push(app_table(stats));
                }
            } else {
                widgets.push(Widget::Label(empty_note(period, &status, observed, &hint)));
            }
        }

        PluginView {
            title: PANEL_TITLE.to_string(),
            widgets,
        }
    }

    fn action(&mut self, _id: &str) {
        // 目前没有按钮动作；周期由 Select 的 set_field 回写。关闭提示（PANEL_CLOSED）下
        // 本页没有需要清的草稿/提示，忽略即可。
    }

    fn set_field(&mut self, field: &str, value: &str) {
        if field == "period" {
            if let Some(p) = Period::from_key(value.trim()) {
                self.period = p;
            }
        }
    }
}

/// 采集状态那一行的人话。
fn status_text(status: &CaptureStatus) -> String {
    match status {
        CaptureStatus::Active => "运行中（只记计数与所属应用）".to_string(),
        CaptureStatus::Paused => "已暂停（暂停期间不计入，恢复键鼠采集后继续）".to_string(),
        CaptureStatus::NotStarted => "尚未启动（打开键鼠采集后才会开始计数）".to_string(),
        CaptureStatus::Unavailable(_) => "未生效".to_string(),
    }
}

/// 心跳是否还新鲜：线程活着（Active）且最近一次心跳在阈值内。
/// 没有心跳却自称 Active 只能是刚置位/状态残留，同样不算可信。
fn heartbeat_ok(health: &CaptureHealth, now_ms: u64) -> bool {
    health
        .last_heartbeat_ms
        .is_some_and(|hb| now_ms.saturating_sub(hb) <= HEARTBEAT_STALE_MS)
}

/// 此刻是否正在实测：采集在跑、心跳新鲜、当前这一拍没有跳过原因，且至少成功读到过一段焦点文本。
/// 只有这时页面才把 0 当读数。历史库里已经存下的正数不受影响，照常显示，
/// 不因当前暂停/心跳超时而被抹掉；但历史不能为当前的「0」作证。
pub(crate) fn capture_observed(
    status: &CaptureStatus,
    health: &CaptureHealth,
    now_ms: u64,
) -> bool {
    matches!(status, CaptureStatus::Active)
        && heartbeat_ok(health, now_ms)
        && health.last_read_ok_ms.is_some()
        && health.last_skip.is_none()
}

/// 没有可信读数时卡片上那句简短原因（不拿 0 字冒充读数）。
pub(crate) fn capture_hint(status: &CaptureStatus, health: &CaptureHealth, now_ms: u64) -> String {
    match status {
        CaptureStatus::Active if !heartbeat_ok(health, now_ms) => {
            "采集线程没有响应，暂无可信读数".to_string()
        }
        CaptureStatus::Active => match health.last_skip {
            Some(CaptureSkip::ExcludedApp) => "当前应用在排除名单中，未读取也未计数".to_string(),
            Some(CaptureSkip::PasswordField) => "当前焦点是密码框，未读取也未计数".to_string(),
            Some(CaptureSkip::UnsupportedControl) if health.ime_supplement => {
                "当前控件不支持文本读取；已启用输入法统计增补（仅限已配置输入法提交的汉字）"
                    .to_string()
            }
            Some(CaptureSkip::UnsupportedControl) => {
                "当前控件不支持文本读取，这个应用不会计数".to_string()
            }
            Some(CaptureSkip::ParagraphTooLong) => "当前段落超过读取上限，这一拍未计数".to_string(),
            Some(CaptureSkip::UiaError) => "读取焦点文本失败，这一拍未计数".to_string(),
            None if health.last_read_ok_ms.is_some() => String::new(),
            None => "尚未成功读取到可统计的文本".to_string(),
        },
        CaptureStatus::Paused => "采集已暂停，暂无记录".to_string(),
        CaptureStatus::NotStarted => "采集未启动，暂无记录".to_string(),
        CaptureStatus::Unavailable(_) => "采集未生效，暂无记录".to_string(),
    }
}

/// 从某个单调时刻到现在的人话：刚刚 / N 秒前 / N 分钟前 / N 小时前。
fn ago_text(now_ms: u64, at_ms: u64) -> String {
    let secs = now_ms.saturating_sub(at_ms) / 1000;
    if secs == 0 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs} 秒前")
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else {
        format!("{} 小时前", secs / 3600)
    }
}

/// 「采集状态」下面那行健康说明；只在运行中（Active）给出，其余状态已由状态行/未生效行说清。
///
/// 只描述采集侧的事实：当前被跳过的原因、最近一次成功读取与计数、或线程卡住。
pub(crate) fn health_line(
    status: &CaptureStatus,
    health: &CaptureHealth,
    now_ms: u64,
) -> Option<String> {
    if !matches!(status, CaptureStatus::Active) {
        return None;
    }
    if !heartbeat_ok(health, now_ms) {
        return Some(match health.last_heartbeat_ms {
            Some(hb) => format!(
                "采集线程已 {} 秒没有响应，当前数字可能不是最新；若持续如此请看日志。",
                now_ms.saturating_sub(hb) / 1000
            ),
            None => "采集线程尚未上报心跳，当前数字可能不是最新。".to_string(),
        });
    }
    match health.last_skip {
        Some(CaptureSkip::ExcludedApp) => Some(
            "当前焦点应用在 [app_stats] exclude 排除名单中：不读取文本、不计数。".to_string(),
        ),
        Some(CaptureSkip::PasswordField) => {
            Some("当前焦点是密码框：不读取、不计数。".to_string())
        }
        Some(CaptureSkip::UnsupportedControl) if health.ime_supplement => {
            let tail = health
                .last_ime_counted_ms
                .map(|t| format!("最近一次增补计数：{}。", ago_text(now_ms, t)))
                .unwrap_or_else(|| "本轮还没有得到增补计数。".to_string());
            Some(format!(
                "当前焦点控件不提供 UI Automation 文本读取；已启用输入法统计增补（只接收水杉已聚合的汉字数，不读原文）：{tail}"
            ))
        }
        Some(CaptureSkip::UnsupportedControl) => Some(
            "当前焦点控件不提供可读文本（不支持 UI Automation 文本读取）：这个应用不会计数，不是 0 字。"
                .to_string(),
        ),
        Some(CaptureSkip::ParagraphTooLong) => Some(
            "当前段落超过 32768 个 UTF-16 码元：这一拍跳过、不计数。".to_string(),
        ),
        Some(CaptureSkip::UiaError) => Some(
            "最近一次读取焦点文本失败（UIA 调用出错）：这一拍不计数，若持续出现请看日志。"
                .to_string(),
        ),
        None => {
            let read = health.last_read_ok_ms.map(|t| ago_text(now_ms, t));
            let counted = health.last_counted_ms.map(|t| ago_text(now_ms, t));
            match (read, counted) {
                (Some(r), Some(c)) => Some(format!(
                    "最近一次成功读取：{r}；最近一次计数：{c}。"
                )),
                (Some(r), None) => Some(format!("最近一次成功读取：{r}；还没有计到过汉字。")),
                (None, _) => Some("已开始运行，尚未成功读取到焦点文本。".to_string()),
            }
        }
    }
}

/// 总览五张卡：今日输入 / 累计输入 / 日均输入 / 连续输入 / 最高单日。
///
/// 口径：
/// * 日均输入 = 累计字数 ÷ 有记录天数（与旧「有记录日均」同一个除法，不按自然日摊薄）；
/// * 连续输入 = 从今天（今天还没记就退到昨天）往前连着有记录的天数；跨过没记录的那天就断；
/// * 最高单日 = 单日字数最大的一天（并列取较早那天）。
///
/// 已入库的正数照常显示；只有「0」需要实测作证——没在实测时主读数画「—」，
/// 副说明写清是未启动/已暂停/未生效，不把「没在观察」写成「今天没有记录」。
pub(crate) fn overview_cards(
    today: NaiveDate,
    today_total: u64,
    all: &PeriodStats,
    observed: bool,
    hint: &str,
) -> Vec<StatCard> {
    // 只认形状正确的日期：手改/损坏的行不能把连续天数或最高日算到一句乱码上。
    let mut valid: Vec<(NaiveDate, u64)> = all
        .daily
        .iter()
        .filter_map(|(d, c)| {
            NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .ok()
                .map(|dt| (dt, *c))
        })
        .filter(|(_, c)| *c > 0)
        .collect();
    valid.sort_by_key(|(d, _)| *d);
    let first_day = valid.first().map(|(d, _)| *d);
    let peak = valid
        .iter()
        .fold(None::<(NaiveDate, u64)>, |best, &(d, c)| match best {
            Some((_, bc)) if bc >= c => best,
            _ => Some((d, c)),
        });
    let (streak_now, streak_best) = streaks(today, &valid);
    let avg = if all.active_days > 0 {
        all.total / u64::from(all.active_days)
    } else {
        0
    };

    // 今日输入：主读数是今天的字数，副说明拿它跟有记录日均比一句。
    let (today_value, today_unit, today_sub) = if today_total > 0 {
        let sub = if all.active_days == 0 {
            "今天起开始记录".to_string()
        } else if today_total > avg {
            format!("高于日均 {} 字", thousands(today_total - avg))
        } else if today_total < avg {
            format!("低于日均 {} 字", thousands(avg - today_total))
        } else {
            "与日均持平".to_string()
        };
        (thousands(today_total), "字", sub)
    } else if observed {
        ("0".to_string(), "字", "今天还没有记录".to_string())
    } else {
        ("—".to_string(), "", hint.to_string())
    };

    // 累计输入：副说明是「有记录天数 · 起始日」。
    let (total_value, total_unit, total_sub) = if all.total > 0 {
        let sub = match first_day {
            Some(d) => format!("{} 天 · 自 {}", all.active_days, d.format("%Y-%m-%d")),
            None => "记录日期无法识别".to_string(),
        };
        (thousands(all.total), "字", sub)
    } else if observed {
        ("0".to_string(), "字", "还没有记录".to_string())
    } else {
        ("—".to_string(), "", hint.to_string())
    };

    // 日均输入：口径写在副说明里，避免被读成「按自然日摊」。
    let (avg_value, avg_unit, avg_sub) = if all.active_days > 0 {
        (
            thousands(avg),
            "字/天",
            format!("按 {} 个有记录日", all.active_days),
        )
    } else if observed {
        ("0".to_string(), "字/天", "还没有可平均的记录".to_string())
    } else {
        ("—".to_string(), "", hint.to_string())
    };

    // 连续输入：当前连续天数，副说明给历史最长。
    let (streak_value, streak_unit, streak_sub) = if observed || streak_now > 0 {
        (
            streak_now.to_string(),
            "天",
            format!("历史最长 {streak_best} 天"),
        )
    } else {
        ("—".to_string(), "", hint.to_string())
    };

    // 最高单日：副说明是那一天。
    let (peak_value, peak_unit, peak_sub) = if let Some((d, c)) = peak {
        (thousands(c), "字", d.format("%Y-%m-%d").to_string())
    } else if all.total > 0 {
        ("—".to_string(), "", "记录日期无法识别".to_string())
    } else if observed {
        ("0".to_string(), "字", "还没有记录".to_string())
    } else {
        ("—".to_string(), "", hint.to_string())
    };

    vec![
        stat("今日输入", today_value, today_unit, today_sub),
        stat("累计输入", total_value, total_unit, total_sub),
        stat("日均输入", avg_value, avg_unit, avg_sub),
        stat("连续输入", streak_value, streak_unit, streak_sub),
        stat("最高单日", peak_value, peak_unit, peak_sub),
    ]
}

fn stat(label: &str, value: impl Into<String>, unit: &str, sub: impl Into<String>) -> StatCard {
    StatCard {
        label: label.to_string(),
        value: value.into(),
        unit: unit.to_string(),
        sub: sub.into(),
    }
}

/// 连续有记录的天数：返回（当前连续，历史最长）。
///
/// 当前连续从今天往前数；今天还没记（一天还没过完）不算断，退到昨天接着数。
/// 昨天也没有就是 0。days 需按日期升序、已去重。
pub(crate) fn streaks(today: NaiveDate, days: &[(NaiveDate, u64)]) -> (u32, u32) {
    let dates: Vec<NaiveDate> = days.iter().map(|(d, _)| *d).collect();
    if dates.is_empty() {
        return (0, 0);
    }
    let mut longest = 0u32;
    let mut run = 0u32;
    let mut prev: Option<NaiveDate> = None;
    for &d in &dates {
        run = match prev {
            Some(p) if d == p + Duration::days(1) => run + 1,
            _ => 1,
        };
        longest = longest.max(run);
        prev = Some(d);
    }
    let mut cursor = if dates.binary_search(&today).is_ok() {
        Some(today)
    } else {
        today.checked_sub_signed(Duration::days(1))
    };
    let mut current = 0u32;
    while let Some(d) = cursor {
        if dates.binary_search(&d).is_err() {
            break;
        }
        current += 1;
        cursor = d.checked_sub_signed(Duration::days(1));
    }
    (current, longest)
}

/// 近 12 个月热力图：53 列（周）× 7 行（周一..周日），最后一列是本周。
///
/// 起点是本周一往前推 52 周；今天之后的格子是 None（不画）。只含形状正确的本地日期，
/// 窗口外的旧记录不进热力图。强度按「当日字数 ÷ 窗口内最高单日」四等分向上取整到 1..=4 档：
/// 只要当天有字就至少 1 档，越接近最高日越深。
fn build_heatmap(today: NaiveDate, daily: &[(String, u64)]) -> HeatGrid {
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let start = monday - Duration::days(((HEAT_WEEKS as i64) - 1) * 7);
    let mut counts: HashMap<NaiveDate, u64> = HashMap::new();
    for (day, count) in daily {
        let Ok(d) = NaiveDate::parse_from_str(day, "%Y-%m-%d") else {
            continue;
        };
        if d >= start && d <= today {
            *counts.entry(d).or_insert(0) += *count;
        }
    }
    let max = counts.values().copied().max().unwrap_or(0);

    let mut columns: Vec<[Option<HeatCell>; 7]> = Vec::with_capacity(HEAT_WEEKS);
    let mut months: Vec<((i32, u32), HeatMonth)> = Vec::new();
    for col in 0..HEAT_WEEKS {
        let mut week: [Option<HeatCell>; 7] = std::array::from_fn(|_| None);
        for (row, slot) in week.iter_mut().enumerate() {
            let d = start + Duration::days((col * 7 + row) as i64);
            if d > today {
                continue;
            }
            let count = counts.get(&d).copied().unwrap_or(0);
            *slot = Some(HeatCell {
                level: heat_level(count, max),
                tip: heat_tip(d, count),
            });
            let key = (d.year(), d.month());
            match months.last_mut() {
                Some((k, m)) if *k == key => m.last_col = col,
                _ => months.push((
                    key,
                    HeatMonth {
                        first_col: col,
                        last_col: col,
                        label: format!("{}月", d.month()),
                    },
                )),
            }
        }
        columns.push(week);
    }
    // 相邻两个月几乎总在同一个周列里交接（每月 1 号多半落在周中）：原始累计下
    // 两边的 `[first_col, last_col]` 会共用那一列，渲染按区间中点居中画刻度时，
    // 相邻月份标签会挤在一起（某个月只剩一列时更会叠成一团）。共享列只分给一家：
    // - 首个边界共享时留给窗口首月（它可能只剩这一列）；
    // - 其余边界（含末尾的当月）归新月，上月止于前一列。
    // 这样每个月份区间非空且严格互斥，刻度中点各自落在自己的列段里。
    for i in 1..months.len() {
        if months[i].1.first_col <= months[i - 1].1.last_col {
            let shared = months[i].1.first_col;
            if i == 1 {
                months[i].1.first_col = shared + 1;
            } else {
                months[i - 1].1.last_col = shared.saturating_sub(1);
            }
        }
    }
    let months: Vec<HeatMonth> = months.into_iter().map(|(_, m)| m).collect();
    let window_total: u64 = counts.values().copied().sum();
    let window_days = counts.values().filter(|c| **c > 0).count();
    HeatGrid {
        columns,
        months,
        note: "近 12 个月，颜色越深输入越多".to_string(),
        summary: format!(
            "近 12 个月 {} 字 · {} 天有记录",
            thousands(window_total),
            window_days
        ),
    }
}

/// 单日字数 → 强度档 0..=4：0 字 = 0 档；有字按最高单日的四等分向上取整（1..=4）。
pub(crate) fn heat_level(count: u64, max: u64) -> u8 {
    if count == 0 || max == 0 {
        return 0;
    }
    let scaled = (u128::from(count) * 4).div_ceil(u128::from(max));
    scaled.clamp(1, 4) as u8
}

/// 悬停读数：「2026-12-19 周六 · 552 字」/「… · 无记录」。
fn heat_tip(day: NaiveDate, count: u64) -> String {
    let wd = WEEKDAY_CN[day.weekday().num_days_from_monday() as usize];
    if count > 0 {
        format!(
            "{} {} · {} 字",
            day.format("%Y-%m-%d"),
            wd,
            thousands(count)
        )
    } else {
        format!("{} {} · 无记录", day.format("%Y-%m-%d"), wd)
    }
}

/// 为 0 时只有此刻确实在实测（采集在跑且读到过文本）才显示 0 字；已入库的正数照常显示。
/// 没在实测的空周期写「暂无」并带上和卡片同一个原因，不把「没读到/被跳过」写成 0 字。
pub(crate) fn count_text(total: u64, observed: bool, hint: &str) -> String {
    if total > 0 {
        format!("{} 字", thousands(total))
    } else if observed {
        "0 字".to_string()
    } else if hint.is_empty() {
        "暂无".to_string()
    } else {
        format!("暂无（{}）", hint.trim_end_matches('。'))
    }
}

fn days_text(days: u32, observed: bool) -> String {
    if days > 0 {
        format!("{days} 天")
    } else if observed {
        "0 天".to_string()
    } else {
        "—".to_string()
    }
}

fn avg_text(total: u64, days: u32) -> String {
    if days == 0 {
        return "—".to_string();
    }
    format!("{} 字/天", thousands(total / u64::from(days)))
}

fn empty_note(period: Period, status: &CaptureStatus, observed: bool, hint: &str) -> String {
    match status {
        CaptureStatus::Active if !observed => {
            format!(
                "{}暂无记录；{}。",
                period.label(),
                hint.trim_end_matches('。')
            )
        }
        CaptureStatus::Active => format!(
            "{}还没有记录。在支持文本读取的编辑框里用键盘输入中文，上屏后会计入；\
             语音输入和粘贴不会计入。",
            period.label()
        ),
        CaptureStatus::Paused => format!(
            "{}暂无记录；汉字采集当前已暂停，恢复后继续计数。",
            period.label()
        ),
        CaptureStatus::NotStarted => format!(
            "{}暂无记录；汉字采集尚未启动，打开键鼠采集后才会开始计数。",
            period.label()
        ),
        CaptureStatus::Unavailable(_) => {
            format!("{}暂无记录；汉字采集当前未生效。", period.label())
        }
    }
}

/// 时段分布图的小标题：三个口径分开说清（今日 / 所选周期 / 全部累计）。
fn hour_heading(period: Period) -> String {
    match period {
        Period::Today => "今日各小时字数（0–23 时）".to_string(),
        Period::All => "全部时段分布（0–23 时，累计）".to_string(),
        _ => "时段分布（0–23 时）".to_string(),
    }
}

/// 24 小时分布柱状图（0–23 时，没数据的小时补 0）。
fn hour_chart(stats: &PeriodStats) -> Widget {
    Widget::Chart {
        kind: "bar".to_string(),
        labels: (0..24).map(|h| format!("{h}时")).collect(),
        points: stats
            .by_hour
            .iter()
            .map(|&v| v.min(i64::MAX as u64) as i64)
            .collect(),
    }
}

/// 近 7 / 近 30 天的逐日柱状图（缺日补 0）。「全部」不再出逐月图 —— 长周期交给热力图。
fn daily_chart(period: Period, today: NaiveDate, stats: &PeriodStats) -> Widget {
    let days = if period == Period::Last7 { 7 } else { 30 };
    let start = today - Duration::days(days - 1);
    let map: HashMap<&str, u64> = stats.daily.iter().map(|(d, c)| (d.as_str(), *c)).collect();
    let (mut labels, mut points): (Vec<String>, Vec<i64>) = (Vec::new(), Vec::new());
    let mut day = start;
    while day <= today {
        let key = day.format("%Y-%m-%d").to_string();
        labels.push(day.format("%m-%d").to_string());
        points.push(
            map.get(key.as_str())
                .copied()
                .unwrap_or(0)
                .min(i64::MAX as u64) as i64,
        );
        day += Duration::days(1);
    }
    Widget::Chart {
        kind: "bar".to_string(),
        labels,
        points,
    }
}

/// 应用排行表：应用 / 字数 / 占比。只读表（无行内动作）。
fn app_table(stats: &PeriodStats) -> Widget {
    let rows: Vec<Vec<String>> = stats
        .by_app
        .iter()
        .map(|(app, count)| {
            let pct = if stats.total > 0 {
                (*count as f64) * 100.0 / (stats.total as f64)
            } else {
                0.0
            };
            vec![app.clone(), thousands(*count), format!("{pct:.1}%")]
        })
        .collect();
    Widget::Table {
        headers: vec!["应用".to_string(), "字数".to_string(), "占比".to_string()],
        rows,
        ids: Vec::new(),
        actions: Vec::new(),
        group: String::new(),
        onselect: String::new(),
    }
}

/// 千分位整数（不依赖系统区域设置）。
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod month_tick_tests {
    use super::*;

    fn assert_disjoint(today: NaiveDate) {
        let grid = build_heatmap(today, &[]);
        assert!(!grid.months.is_empty(), "{today}: 53 周窗口至少有一个月");
        assert_eq!(grid.months[0].first_col, 0, "{today}: 首个刻度从第一列起");
        assert_eq!(
            grid.months.last().unwrap().label,
            format!("{}月", chrono::Datelike::month(&today)),
            "{today}: 最后一个刻度就是当月"
        );
        for m in &grid.months {
            assert!(m.first_col <= m.last_col, "{today}: 空月份区间 {m:?}");
            assert!(m.last_col < HEAT_WEEKS, "{today}: 越界 {m:?}");
        }
        for pair in grid.months.windows(2) {
            assert!(
                pair[0].last_col < pair[1].first_col,
                "{today}: 相邻月份共用了列（刻度会挤在一起）: {:?} / {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    /// 月首落在周中（2026-12-01 周二）与窗口从年末那几天开始（2026-01-02 周五，
    /// 首周同时跨 12 月与 1 月）两处旧实现都让相邻月份共用一列；固定日期不跟
    /// Local::now() 走，免得只有某些日子能复现。
    #[test]
    fn month_ticks_never_share_a_column() {
        for today in [
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 19).unwrap(),
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(),
        ] {
            assert_disjoint(today);
        }
    }
}
