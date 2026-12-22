//! 番茄工作法页面（原 `crates/core/plugins/pomodoro_plugin.lua`，260 行）。
//!
//! 一条文案都没改：控件顺序、状态/倒计时/今日汇总的读法、停止与跳过的五种结局、时长那 1..180 的
//! 边界口径都照抄。等价清单见 `docs/plugin-native-baseline.md` 第 3.1 节。
//!
//! 与 Edge 那一页同一个拆法：`PomoSnapshot::read` 碰计时器与库，`build_view` 只认数据；
//! 动作提示各自是一个纯函数，于是「没在计时时按停止该说什么」这种分支不用真起一条计时线程。

use crate::panels::Panel;
use crate::pomodoro::{self, PomodoroTimer, Session, Stopped};
use crate::ui_model::{PluginView, Widget};

/// 「面板已关闭」由前端在关闭路径上发来（Lua 版同样把提示与草稿清空）。
pub(crate) use super::PANEL_CLOSED;

/// 历史表一次取几条（Lua 版 `pomodoro_sessions(20)`）。
const HISTORY_LIMIT: i64 = 20;

/// 打开面板时的引导语（Lua 里 `local hint` 的初值）。
const OPEN_HINT: &str = "点击「开始工作」开始一个番茄钟";
const DURATIONS_REJECT: &str = "时长没改：工作/休息两个框都要填 1..180 之间的分钟数";

pub struct PomodoroPanel {
    /// 上一次动作的结果（空串 = 不显示）。
    hint: String,
    /// 时长草稿：两个输入框的当前值，点「应用时长」才写进计时器。
    d_work: String,
    d_brk: String,
}

impl PomodoroPanel {
    pub fn new() -> Self {
        Self {
            hint: OPEN_HINT.to_string(),
            d_work: String::new(),
            d_brk: String::new(),
        }
    }
}

impl Default for PomodoroPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// 这一帧要画的数据。
pub(crate) struct PomoSnapshot {
    /// 0 空闲 / 1 工作中 / 2 休息中
    pub(crate) state: i64,
    pub(crate) remaining: i64,
    pub(crate) key_count: i64,
    pub(crate) paused: bool,
    pub(crate) work_min: i64,
    pub(crate) brk_min: i64,
    /// 今日汇总：完成个数、键鼠数、没读全的原因（空串 = 读全了）。
    pub(crate) summary: (i64, i64, String),
    pub(crate) sessions: Vec<Session>,
    /// 历史没读全的原因（空串 = 读全了）。
    pub(crate) hist_gap: String,
    /// 最近一次落库失败的原因（空串 = 没有）。
    pub(crate) save_error: String,
}

impl PomoSnapshot {
    pub(crate) fn read(timer: &PomodoroTimer) -> Self {
        let info = timer.get_state_info();
        let get = |key: &str| info.get(key).copied().unwrap_or(0);
        // 库只在成功时才落闩；汇总与历史都要库，先各问一次同一道入口。
        pomodoro::runtime::ensure_db();
        let (count, keys, _secs, summary_gap) = pomodoro::today_summary();
        let (sessions, hist_gap) = pomodoro::get_recent_sessions(HISTORY_LIMIT);
        Self {
            state: get("state"),
            remaining: get("remaining"),
            key_count: get("key_count"),
            paused: get("paused") == 1,
            work_min: get("work_minutes"),
            brk_min: get("break_minutes"),
            summary: (count, keys, summary_gap),
            sessions,
            hist_gap,
            save_error: timer.last_save_error(),
        }
    }

    fn state_code(&self) -> i64 {
        self.state
    }
}

/// `%02d:%02d`（负数先夹到 0：倒计时不该出现 "-01:-5"）。
pub(crate) fn fmt_seconds(seconds: i64) -> String {
    let s = seconds.max(0);
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn state_text(code: i64, paused: bool) -> String {
    let base = match code {
        1 => "工作中",
        2 => "休息中",
        _ => "空闲",
    };
    if paused {
        format!("{base}（已暂停）")
    } else {
        base.to_string()
    }
}

/// 拼这一帧的视图（纯函数）。
pub(crate) fn build_view(snap: &PomoSnapshot, hint: &str, d_work: &str, d_brk: &str) -> PluginView {
    let (count, keys, ref summary_gap) = snap.summary;
    let mut widgets = vec![
        Widget::Heading("计时器".to_string()),
        Widget::KeyValue(
            "状态".to_string(),
            state_text(snap.state_code(), snap.paused),
        ),
        Widget::KeyValue("倒计时".to_string(), fmt_seconds(snap.remaining)),
        Widget::KeyValue("本阶段键鼠".to_string(), snap.key_count.to_string()),
        Widget::KeyValue(
            "今日完成（按开始日）".to_string(),
            format!("{count} 个"),
        ),
        Widget::KeyValue("今日键鼠".to_string(), keys.to_string()),
        Widget::Separator,
        Widget::Row {
            children: vec![
                button("start_work", "开始工作"),
                button("start_break", "开始休息"),
                button("toggle_pause", "暂停/继续"),
                button("stop", "停止（结束本段）"),
                button("skip", "跳过（作废这一段）"),
            ],
        },
        Widget::Label(
            "「停止」把已计到的时间落库：工作阶段按开始那天计入「今日完成」，休息阶段只落库不计数；「跳过」是作废这一段，既不落库也不计数。"
                .to_string(),
        ),
    ];
    if !hint.is_empty() {
        widgets.push(Widget::Label(hint.to_string()));
    }
    // 今日汇总没读全时，这一行必须跟在那两个 0 后面说：库打不开与「今天真没做过」在屏上
    // 长得一模一样，而用户会照这个读数决定要不要重来一段。
    if !summary_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "今日汇总这次没读全：{summary_gap}。上面那两个 0 是没读到，不等于今天没做过"
        )));
    }
    if !snap.save_error.is_empty() {
        widgets.push(Widget::Label(format!(
            "最近一次段落没能写进库：{}。这一段不在历史里，也没有计入「今日完成」",
            snap.save_error
        )));
    }
    widgets.push(Widget::Separator);
    widgets.push(Widget::KeyValue(
        "工作时长".to_string(),
        format!("{} 分钟", snap.work_min),
    ));
    widgets.push(Widget::KeyValue(
        "休息时长".to_string(),
        format!("{} 分钟", snap.brk_min),
    ));
    widgets.push(Widget::Row {
        children: vec![
            Widget::TextInput {
                field: "d_work".to_string(),
                label: "新工作分钟".to_string(),
                value: d_work.to_string(),
            },
            Widget::TextInput {
                field: "d_brk".to_string(),
                label: "新休息分钟".to_string(),
                value: d_brk.to_string(),
            },
            button("apply_durations", "应用时长"),
        ],
    });
    widgets.push(Widget::Label(
        "时长填 1..180 的分钟数，改完从下一个阶段开始倒数（config.ini 的 [pomodoro] 两键是启动时的默认值）。"
            .to_string(),
    ));
    widgets.push(Widget::Separator);
    widgets.push(Widget::Heading("历史记录（最近 20 条）".to_string()));
    let rows = snap
        .sessions
        .iter()
        .map(|s| {
            let kind = if s.rtype == "break" {
                "休息"
            } else {
                "工作"
            };
            vec![
                kind.to_string(),
                s.start_time.clone(),
                format!("{}s", s.actual_seconds),
                s.key_count.to_string(),
            ]
        })
        .collect();
    widgets.push(Widget::Table {
        headers: vec![
            "类型".to_string(),
            "开始时间".to_string(),
            "时长".to_string(),
            "键鼠数".to_string(),
        ],
        rows,
        ids: Vec::new(),
        actions: Vec::new(),
        group: String::new(),
        onselect: String::new(),
    });
    if !snap.hist_gap.is_empty() {
        widgets.push(Widget::Label(format!(
            "这份历史没读全：{}。表里缺的行不代表没有做过",
            snap.hist_gap
        )));
    }

    PluginView {
        title: "番茄工作法".to_string(),
        widgets,
    }
}

fn button(id: &str, text: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: None,
        sel: false,
        group: String::new(),
    }
}

// ---- 动作提示：每一支都是一个纯函数，于是分支文案能直接测 ----

pub(crate) fn start_work_hint(was_working: bool) -> String {
    if was_working {
        // 核心语义：已在工作阶段时 start_work 什么都不做（不重新倒数），
        // 所以提示要说的是「现在在工作」而不是「已重新开始」。
        "已经在工作阶段里了：要继续按「暂停」，要作废按「跳过」".to_string()
    } else {
        "已开始一个工作阶段".to_string()
    }
}

pub(crate) fn start_break_hint(was_breaking: bool) -> String {
    if was_breaking {
        "已经在休息阶段里了".to_string()
    } else {
        "已开始休息阶段".to_string()
    }
}

/// 「开始」被拒时说的话：旧面板无条件写成功提示，于是「计时线程起不来」被念成「已开始」。
/// 旧 Lua 那边宿主函数返回 Err 会让调用失败、`hint` 一个字都不赋值 —— 这一句补的就是那次沉默。
pub(crate) fn start_fail_hint(kind: &str, why: &str) -> String {
    format!("没能开始{kind}阶段：{why}")
}

/// 宿主给的是「切换之后是否处于暂停」，空闲时它恒为 false，只看返回值分不清
/// 「已继续」与「根本没在计时」，所以状态码要一起看。
pub(crate) fn toggle_pause_hint(state_code: i64, now_paused: bool) -> String {
    if state_code == 0 {
        "没有在计时的番茄钟：先点「开始工作」，暂停才有意义".to_string()
    } else if now_paused {
        "已暂停：倒计时与键鼠计数都停住，再点一次继续".to_string()
    } else {
        "已继续计时".to_string()
    }
}

/// 「停止」把结局交回面板：没在计时、一秒都没计到、写库没成、工作段/休息段落库，
/// 以及空闲停止时顺手补存此前失败的会话。每种情况的说法各不相同，不许合成一句「已停止」。
pub(crate) fn stop_hint(was_running: bool, stopped: &Stopped) -> String {
    if !was_running && !matches!(stopped, Stopped::Retried { .. }) {
        return "没有在计时的番茄钟：什么都没有结束，也没有落库".to_string();
    }
    match stopped {
        Stopped::Retried {
            saved,
            saved_work,
            saved_seconds,
            failed,
        } => {
            if *saved == 0 {
                return format!(
                    "已停止：此前没落库的 {failed} 段这次仍然没能写进库（库被占用或打不开），没有算作完成"
                );
            }
            let saved_break = saved.saturating_sub(*saved_work);
            let mut out = format!(
                "已停止：此前没落库的 {saved} 段已补存进库（共 {}）",
                fmt_seconds(*saved_seconds)
            );
            if *saved_work > 0 && saved_break > 0 {
                out.push_str("：工作段计入「今日完成」，休息段只进历史");
            } else if *saved_work > 0 {
                out.push_str("：工作段按完成计入「今日完成」");
            } else {
                out.push_str("：都是休息段，只进历史，「今日完成」只数工作阶段");
            }
            if *failed > 0 {
                out.push_str(&format!("；另有 {failed} 段仍没写进库"));
            }
            out
        }
        Stopped::Nothing => {
            "已停止：这一段一秒都没计到，没有落库，也不计入「今日完成」".to_string()
        }
        Stopped::SaveFailed { seconds, .. } => format!(
            "已停止：这一段（{}）没能写进库（库被占用或打不开），没有算作完成",
            fmt_seconds(*seconds)
        ),
        Stopped::Recorded { rtype, seconds } if rtype == "work" => format!(
            "已停止：这一段 {} 按完成落库，计入开始那天的「今日完成」",
            fmt_seconds(*seconds)
        ),
        Stopped::Recorded { seconds, .. } => format!(
            "已停止：这段休息 {} 落库了，但「今日完成」只数工作阶段",
            fmt_seconds(*seconds)
        ),
    }
}

/// 「跳过」是作废这一段：不落库、不计数。空闲时宿主是静默空操作，
/// 不许替没发生过的段落说「已作废」。
pub(crate) fn skip_hint(was_running: bool, elapsed: i64) -> String {
    if !was_running {
        "没有在计时的番茄钟：没有可作废的段落".to_string()
    } else if elapsed <= 0 {
        "已跳过：这一段一秒都没计到，什么也没有作废".to_string()
    } else {
        "已跳过：这一段作废，不落库、也不计入「今日完成」".to_string()
    }
}

pub(crate) fn durations_ok_hint(work_min: i64, brk_min: i64) -> String {
    format!("时长已设为 工作 {work_min} 分钟 / 休息 {brk_min} 分钟：从下一个阶段开始倒数")
}

/// 输入框里的分钟数：只认 1..180 的有限数字。
///
/// `f64::from_str` 收得下 `"inf"`/`"NaN"`/`"1e300"`，宿主的 `set_durations` 又在换成
/// i64 **之后**才夹 1..=180，所以这一道由面板自己把关（Lua 版同一个理由）。
pub(crate) fn parse_minutes(raw: &str) -> Option<i64> {
    let v: f64 = raw.trim().parse().ok()?;
    if v.is_finite() && (1.0..=180.0).contains(&v) {
        Some(v.floor() as i64)
    } else {
        None
    }
}

impl Panel for PomodoroPanel {
    fn id(&self) -> &'static str {
        "pomodoro"
    }

    fn title(&self) -> &'static str {
        "番茄工作法"
    }

    fn refresh_ms(&self) -> u32 {
        1000
    }

    fn view(&mut self) -> PluginView {
        let timer = pomodoro::runtime::timer();
        let snap = PomoSnapshot::read(&timer);
        build_view(&snap, &self.hint, &self.d_work, &self.d_brk)
    }

    fn action(&mut self, id: &str) {
        let timer = pomodoro::runtime::timer();
        let info = timer.get_state_info();
        let get = |key: &str| info.get(key).copied().unwrap_or(0);
        match id {
            PANEL_CLOSED => {
                self.hint.clear();
                self.d_work.clear();
                self.d_brk.clear();
            }
            "start_work" => {
                let was = get("state") == 1;
                self.hint = match timer.start_work() {
                    Ok(()) => start_work_hint(was),
                    Err(e) => {
                        tracing::error!("番茄钟开始工作被拒绝: {e}");
                        start_fail_hint("工作", &e)
                    }
                };
            }
            "start_break" => {
                let was = get("state") == 2;
                self.hint = match timer.start_break() {
                    Ok(()) => start_break_hint(was),
                    Err(e) => {
                        tracing::error!("番茄钟开始休息被拒绝: {e}");
                        start_fail_hint("休息", &e)
                    }
                };
            }
            "toggle_pause" => {
                let now_paused = timer.toggle_pause();
                let code = timer.get_state_info().get("state").copied().unwrap_or(0);
                self.hint = toggle_pause_hint(code, now_paused);
            }
            "stop" => {
                let was_running = get("state") != 0;
                let stopped = timer.stop();
                self.hint = stop_hint(was_running, &stopped);
            }
            "skip" => {
                let was_running = get("state") != 0;
                let elapsed = get("planned") - get("remaining");
                timer.skip();
                self.hint = skip_hint(was_running, elapsed);
            }
            "apply_durations" => match (parse_minutes(&self.d_work), parse_minutes(&self.d_brk)) {
                (Some(work), Some(brk)) => {
                    timer.set_durations(work, brk);
                    let after = timer.get_state_info();
                    let work = after.get("work_minutes").copied().unwrap_or(work);
                    let brk = after.get("break_minutes").copied().unwrap_or(brk);
                    self.hint = durations_ok_hint(work, brk);
                    self.d_work.clear();
                    self.d_brk.clear();
                }
                _ => self.hint = DURATIONS_REJECT.to_string(),
            },
            _ => {}
        }
    }

    fn set_field(&mut self, field: &str, value: &str) {
        if field == "d_work" {
            self.d_work = value.to_string();
        } else if field == "d_brk" {
            self.d_brk = value.to_string();
        }
    }
}
