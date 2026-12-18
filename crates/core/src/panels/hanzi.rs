//! 内置页「汉字统计」：读取 `data/focusflow_hanzi.db`，出周期字数、趋势、时段与应用排行。
//!
//! 页面只读、只拼 `PluginView`；采集线程在 `crate::hanzi`。页面不自己建库/起线程：
//! `new()` 无副作用（构造时还没有 app_dir 夹具的单测也能用），真正查询时才按当前数据目录
//! 现算路径（测试可注入路径）。采集未生效/暂停时如实写状态，不拿 0 字冒充结果。

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{Duration, Local, NaiveDate};

use super::Panel;
use crate::hanzi::store::{self, PeriodStats};
use crate::hanzi::{capture_status, CaptureStatus};
use crate::ui_model::{PluginView, Widget};

/// 内置页 id。
pub const PANEL_ID: &str = "hanzi";
/// 标题条上的名字。
pub const PANEL_TITLE: &str = "汉字统计";
/// 应用排行最多取前几名（`query_period` 的 app_limit）。
const APP_LIMIT: usize = 12;
/// 图表最多几个点（与 `ui_model::MAX_CHART_POINTS` 同一把尺子，超出保留最近那段）。
const CHART_POINT_LIMIT: usize = 90;

/// 页面周期药丸（用 Select 选择；值是稳定的 ASCII 键，库里/配置里不落中文）。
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

    /// 周期的第一天；`All` 无固定起点（`None`）。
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
    /// 测试注入用库路径；`None` 时每次按当前数据目录现算。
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
        widgets.push(Widget::Select {
            field: "period".to_string(),
            label: "统计周期".to_string(),
            value: period.key().to_string(),
            options: Period::options(),
            refresh: true,
        });

        // 今日与历史累计：始终显示（周期选「近 7 天」时也能看到今天）。
        let today_totals = store::query_totals(&path, Some(&today_str), &today_str);
        let all_totals = store::query_totals(&path, None, &today_str);
        let mut read_error: Option<String> = None;
        let today_total = match &today_totals {
            Ok(v) => v.map(|(t, _)| t).unwrap_or(0),
            Err(e) => {
                read_error = Some(e.to_string());
                0
            }
        };
        let all_total = match &all_totals {
            Ok(v) => v.map(|(t, _)| t).unwrap_or(0),
            Err(e) => {
                if read_error.is_none() {
                    read_error = Some(e.to_string());
                }
                0
            }
        };
        let has_history = all_total > 0;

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

        if let Some(stats) = &stats {
            widgets.push(Widget::KeyValue(
                format!("{}字数", period.label()),
                count_text(stats.total, &status, has_history),
            ));
            widgets.push(Widget::KeyValue(
                "有记录天数".to_string(),
                days_text(stats.active_days, &status, has_history),
            ));
            widgets.push(Widget::KeyValue(
                "有记录日均".to_string(),
                avg_text(stats.total, stats.active_days),
            ));
        }
        widgets.push(Widget::KeyValue(
            "今日".to_string(),
            count_text(today_total, &status, has_history),
        ));
        widgets.push(Widget::KeyValue(
            "历史累计".to_string(),
            count_text(all_total, &status, has_history),
        ));

        if let Some(stats) = &stats {
            if stats.total > 0 {
                if period == Period::Today {
                    widgets.push(Widget::Separator);
                    widgets.push(Widget::Heading("今日各小时字数（0–23 时）".to_string()));
                    widgets.push(hour_chart(stats));
                } else {
                    widgets.push(Widget::Separator);
                    widgets.push(Widget::Heading(trend_heading(period)));
                    widgets.push(trend_chart(period, today, stats));
                    if period != Period::All {
                        // 近 7/30 天也给出所选周期的时段分布；「全部」不画 24 小时图避免整年混在一起失真。
                        widgets.push(Widget::Heading("时段分布（0–23 时）".to_string()));
                        widgets.push(hour_chart(stats));
                    }
                }
                if !stats.by_app.is_empty() {
                    widgets.push(Widget::Separator);
                    widgets.push(Widget::Heading(format!("{}应用排行", period.label())));
                    widgets.push(app_table(stats));
                }
            } else {
                widgets.push(Widget::Label(empty_note(period, &status)));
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

/// 为 0 时只有「采集确实在跑」或「库里已有历史」才敢显示 0 字；否则如实写状态占位。
fn count_text(total: u64, status: &CaptureStatus, has_history: bool) -> String {
    if total > 0 {
        format!("{} 字", thousands(total))
    } else if has_history || matches!(status, CaptureStatus::Active) {
        "0 字".to_string()
    } else {
        match status {
            CaptureStatus::Active => "0 字".to_string(),
            CaptureStatus::Paused => "暂无（采集中已暂停）".to_string(),
            CaptureStatus::NotStarted => "暂无（采集未启动）".to_string(),
            CaptureStatus::Unavailable(_) => "暂无（采集未生效）".to_string(),
        }
    }
}

fn days_text(days: u32, status: &CaptureStatus, has_history: bool) -> String {
    if days > 0 {
        format!("{days} 天")
    } else if has_history || matches!(status, CaptureStatus::Active) {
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

fn empty_note(period: Period, status: &CaptureStatus) -> String {
    match status {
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

fn trend_heading(period: Period) -> String {
    match period {
        Period::All => "全部逐月字数".to_string(),
        _ => format!("{}每日字数", period.label()),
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

/// 周期趋势柱状图：近 7/30 天逐日（缺日补 0），全部按月合计（只到当前月）。
fn trend_chart(period: Period, today: NaiveDate, stats: &PeriodStats) -> Widget {
    let (mut labels, mut points): (Vec<String>, Vec<i64>) = (Vec::new(), Vec::new());
    match period {
        Period::Last7 | Period::Last30 => {
            let days = if period == Period::Last7 { 7 } else { 30 };
            let start = today - Duration::days(days - 1);
            let map: HashMap<&str, u64> =
                stats.daily.iter().map(|(d, c)| (d.as_str(), *c)).collect();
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
        }
        Period::All | Period::Today => {
            let mut months: Vec<String> = Vec::new();
            let mut totals: HashMap<String, u64> = HashMap::new();
            for (day, count) in &stats.daily {
                // 日期串正常是采集侧生成的 YYYY-MM-DD；手改/损坏的行不能在这里
                // 按字节切到汉字中间（那会 panic 掉整个界面），形状不对就跳过。
                let Some(month) = month_key(day) else {
                    continue;
                };
                let month = month.to_string();
                if !totals.contains_key(&month) {
                    months.push(month.clone());
                }
                *totals.entry(month).or_insert(0) += *count;
            }
            months.sort();
            if months.len() > CHART_POINT_LIMIT {
                months = months.split_off(months.len() - CHART_POINT_LIMIT);
            }
            for month in months {
                let value = totals.get(&month).copied().unwrap_or(0);
                labels.push(month);
                points.push(value.min(i64::MAX as u64) as i64);
            }
        }
    }
    Widget::Chart {
        kind: "bar".to_string(),
        labels,
        points,
    }
}

/// `YYYY-MM-DD` 的前七位月份键；形状不是 ASCII 年月日时返回 None（不按字节硬切）。
fn month_key(day: &str) -> Option<&str> {
    let bytes = day.as_bytes();
    if bytes.len() < 7
        || !bytes[..4].iter().all(|b| b.is_ascii_digit())
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    day.get(..7)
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
