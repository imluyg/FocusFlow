//! 定时任务页面（原 `crates/core/plugins/scheduler_plugin.lua`，317 行）。
//!
//! 清单、增删改、启停开关、编辑弹窗、以及两族「不许把读不出来说成没有」的提示都照抄原版；
//! 等价清单见 `docs/plugin-native-baseline.md` 第 3.2 节。
//!
//! 一处结构差异：Lua 版的调度线程生命周期挂在插件宿主的名册上（插件停用就回收）。
//! 这一页由程序自己常驻，所以它以固定 owner 名**登记一次**（`scheduler::runtime` 按持有者计数），
//! 线程与插件那一侧共用同一份 —— 不会出现两份线程各触发一次。

use crate::panels::Panel;
use crate::scheduler::{self, ScheduledTask};
use crate::ui_model::{FormField, PluginView, Widget};

/// 「面板已关闭」由前端在关闭路径上发来（Lua 版同样清掉提示与编辑态）。
pub(crate) use super::PANEL_CLOSED;

/// 这一页在调度线程名册上的固定名字（一个进程只有一份线程，见模块头）。
pub(crate) const OWNER: &str = "builtin_scheduler_page";

/// 示例任务的目标（与 Lua 版一字不差）。
const SAMPLE_TARGET: &str = "C:\\Windows\\notepad.exe";

const FAILED_HEAD: &str =
    "下面这些任务上一次没能启动（改好目标或时刻后会重新试；重启程序会重开这一轮退避）：";

pub struct SchedulerPanel {
    /// 上一次动作的结果（None = 不显示）。
    msg: Option<String>,
    /// 正在编辑的任务 id（-1 = 弹窗关着）。
    edit_id: i64,
    /// 编辑弹窗自己的错误行：保存被拒时弹窗还开着，页面上的 `msg` 会被遮罩盖住。
    edit_msg: String,
    ed_name: String,
    ed_target: String,
    ed_args: String,
    ed_type: String,
    ed_time: String,
    ed_enabled: String,
    /// 调度线程登记过了没有（第一次出图/动作时登记）。
    owner_acquired: bool,
}

impl SchedulerPanel {
    pub fn new() -> Self {
        Self {
            msg: None,
            edit_id: -1,
            edit_msg: String::new(),
            ed_name: String::new(),
            ed_target: String::new(),
            ed_args: String::new(),
            ed_type: "daily".to_string(),
            ed_time: String::new(),
            ed_enabled: "1".to_string(),
            owner_acquired: false,
        }
    }

    /// 第一次用到这一页时把调度线程起起来。
    ///
    /// 连「列出任务」也要先启动：程序重启后 UI 往往只是渲染列表，若读任务不启动调度器，
    /// 恢复上来的定时任务就永远不会被执行（Lua 版 `scheduler_tasks` 上那条注释同理）。
    fn ensure_owner(&mut self) {
        if !self.owner_acquired {
            scheduler::runtime::acquire(OWNER);
            self.owner_acquired = true;
        }
    }

    fn load_draft(&mut self, t: &ScheduledTask) {
        self.ed_name = t.name.clone();
        self.ed_target = t.target_path.clone();
        self.ed_args = t.args.clone();
        self.ed_type = t.schedule_type.clone();
        self.ed_time = t.schedule_time.clone();
        self.ed_enabled = if t.enabled { "1" } else { "0" }.to_string();
    }

    fn ui(&self) -> SchedUi<'_> {
        SchedUi {
            msg: self.msg.as_deref(),
            edit_id: self.edit_id,
            edit_msg: &self.edit_msg,
            ed_name: &self.ed_name,
            ed_target: &self.ed_target,
            ed_args: &self.ed_args,
            ed_type: &self.ed_type,
            ed_time: &self.ed_time,
            ed_enabled: &self.ed_enabled,
        }
    }
}

/// 应用启动时就登记调度线程（**不**依赖用户先打开这一页）。
///
/// 为什么必须有这一条：线程原先只在 `view()` / `action()` 里的 `ensure_owner()` 才登记 ——
/// 而旧版是插件加载时 `load_plugin → get_view()` 顺带把线程拉起来的。于是升级/重启之后
/// 只要用户没点开「定时任务」，每日/一次性/间隔任务就一次都不会触发：任务列表还在，
/// 到点什么都不发生，日志里也没有一句话。
///
/// 放在 core 而不是桌面端内联一句 `acquire`：登记的那一刻同时决定了线程只能有一份、
/// owner 名只有一个（`scheduler::runtime` 按持有者计数），这一页自己再登记一次是幂等的。
pub fn start_at_app_boot() {
    scheduler::runtime::acquire(OWNER);
}

impl Default for SchedulerPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// 这一帧的清单：任务 + 「这一轮没读全」的原因（空串 = 读全了）。
pub(crate) struct SchedSnapshot {
    pub(crate) tasks: Vec<ScheduledTask>,
    pub(crate) gap: String,
}

impl SchedSnapshot {
    pub(crate) fn read() -> Self {
        let (tasks, gap) = scheduler::all_tasks_read();
        Self { tasks, gap }
    }
}

/// 画这一帧要的草稿与提示（`build_view` 只认这几个读数）。
pub(crate) struct SchedUi<'a> {
    pub(crate) msg: Option<&'a str>,
    pub(crate) edit_id: i64,
    pub(crate) edit_msg: &'a str,
    pub(crate) ed_name: &'a str,
    pub(crate) ed_target: &'a str,
    pub(crate) ed_args: &'a str,
    pub(crate) ed_type: &'a str,
    pub(crate) ed_time: &'a str,
    pub(crate) ed_enabled: &'a str,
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

fn field(kind: &str, name: &str, label: &str, value: &str) -> FormField {
    FormField {
        kind: kind.to_string(),
        field: name.to_string(),
        label: label.to_string(),
        value: value.to_string(),
        options: Vec::new(),
        refresh: false,
    }
}

fn select_field(name: &str, label: &str, value: &str, options: &[(&str, &str)]) -> FormField {
    FormField {
        kind: "select".to_string(),
        field: name.to_string(),
        label: label.to_string(),
        value: value.to_string(),
        options: options
            .iter()
            .map(|(v, l)| (v.to_string(), l.to_string()))
            .collect(),
        refresh: false,
    }
}

/// 「上次执行」这一列：没跑过是「从未」，不是空串。
fn last_run_text(t: &ScheduledTask) -> String {
    match t.last_run.as_deref() {
        Some(s) if !s.is_empty() => match chrono::DateTime::parse_from_rfc3339(s) {
            // 库里新记录带**记录当时**的时区偏移（给 interval 算绝对间隔）；面板要按
            // **当前** Local 换算后再印 “YYYY-MM-DD HH:MM:SS”，与调度判定用的
            // last_run_wall_time 同一口径。用户改过时区/夏令时后，旧偏移的墙上时间
            // 直接印出来会与“今天跑没跑”的判定对不上，也会印成另一个时区的钟点。
            Ok(at) => at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            // 旧库里的定长本地时间原样显示。
            Err(_) => s.to_string(),
        },
        _ => "从未".to_string(),
    }
}

/// 拼这一帧的视图（纯函数）。
pub(crate) fn build_view(snap: &SchedSnapshot, ui: &SchedUi<'_>) -> PluginView {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for t in &snap.tasks {
        rows.push(vec![
            t.id.to_string(),
            t.name.clone(),
            scheduler::describe_schedule(&t.schedule_type, &t.schedule_time),
            last_run_text(t),
            if t.enabled { "启用" } else { "禁用" }.to_string(),
        ]);
        ids.push(t.id.to_string());
    }

    let mut widgets = vec![
        Widget::Heading("任务列表".to_string()),
        Widget::Row {
            children: vec![button("refresh", "刷新"), button("add", "添加示例任务")],
        },
        Widget::Separator,
        Widget::Table {
            headers: vec![
                "ID".to_string(),
                "名称".to_string(),
                "调度".to_string(),
                "上次执行".to_string(),
                "状态".to_string(),
                "操作".to_string(),
            ],
            rows,
            ids,
            actions: vec![
                ("toggle_".to_string(), "启用/禁用".to_string()),
                ("edit_".to_string(), "编辑".to_string()),
                ("del_".to_string(), "删除".to_string()),
            ],
            group: String::new(),
            onselect: String::new(),
        },
        Widget::ModalForm {
            id: "edit_modal".to_string(),
            title: if ui.edit_id >= 0 {
                format!(
                    "编辑任务 #{}{}",
                    ui.edit_id,
                    if ui.edit_msg.is_empty() {
                        ""
                    } else {
                        "（没保存）"
                    }
                )
            } else {
                "编辑任务".to_string()
            },
            submit: "save_edit".to_string(),
            submit_text: "保存".to_string(),
            cancel: "cancel_edit".to_string(),
            // 被拒时弹窗留着，原因必须写在弹窗里面；只写页面 `msg` 会被遮罩盖住。
            content: ui.edit_msg.to_string(),
            open: ui.edit_id >= 0,
            fields: vec![
                field("text", "ed_name", "名称", ui.ed_name),
                field("text", "ed_target", "目标程序", ui.ed_target),
                field("text", "ed_args", "参数", ui.ed_args),
                select_field(
                    "ed_type",
                    "调度类型",
                    ui.ed_type,
                    &[
                        ("daily", "每日"),
                        ("once", "一次性"),
                        ("interval", "间隔执行"),
                    ],
                ),
                field("text", "ed_time", "调度时刻", ui.ed_time),
                select_field(
                    "ed_enabled",
                    "状态",
                    ui.ed_enabled,
                    &[("1", "启用"), ("0", "禁用")],
                ),
            ],
            buttons: Vec::new(),
            widgets: Vec::new(),
        },
    ];

    // 清单没读全：这句话要跟着那张（可能是空的）表一起上屏，否则用户读到的是
    // 「一条任务都没建过」，而真话是「库这一轮读不出来、定时任务再也不会触发」。
    if !snap.gap.is_empty() {
        widgets.push(Widget::Separator);
        widgets.push(Widget::Label(format!("这份清单这次没读全：{}", snap.gap)));
    }
    let failed: Vec<&ScheduledTask> = snap
        .tasks
        .iter()
        .filter(|t| {
            t.last_error
                .as_deref()
                .map(|e| !e.is_empty())
                .unwrap_or(false)
        })
        .collect();
    if !failed.is_empty() {
        widgets.push(Widget::Separator);
        widgets.push(Widget::Label(FAILED_HEAD.to_string()));
        for t in failed {
            widgets.push(Widget::Label(format!(
                "任务 #{} 上次没启动成功：{}",
                t.id,
                t.last_error.clone().unwrap_or_default()
            )));
        }
    }
    if let Some(msg) = ui.msg {
        widgets.push(Widget::Separator);
        widgets.push(Widget::Label(msg.to_string()));
    }
    widgets.push(Widget::Separator);
    widgets.push(Widget::Label(
        "调度类型：daily=每日 / once=一次性 / interval=窗口间隔".to_string(),
    ));
    widgets.push(Widget::Label(
        "调度时刻：daily 写 HH:MM；once 写 YYYY-MM-DD HH:MM；interval 写 HH:MM-HH:MM|分钟数。改了时刻会连同「上次执行」一起重置。"
            .to_string(),
    ));
    widgets.push(Widget::Label(
        "示例任务固定启动记事本。要定时启动别的程序：目标写 .exe，或指向它的 .lnk（快捷方式会先解析成对应的 .exe），且必须位于系统安装目录（或写进 config.ini 的 [scheduler] allow_extra），参数不能是开关/URL 形态。"
            .to_string(),
    ));

    PluginView {
        title: "定时任务".to_string(),
        widgets,
    }
} // ---- 动作提示：每一句都是一个纯函数，于是分支文案能直接测 ----

/// 「这一问没在那份清单里」：清单空着有两种完全不同的原因 —— 一条任务都没建过，
/// 与这一轮库读不出来。后者撞上「先点刷新」是个死循环（刷新多少次都是空表），
/// 所以缺读的原因必须跟着这句话一起上屏。
pub(crate) fn not_in_list(tid: i64, gap: &str) -> String {
    let s = format!("任务 #{tid} 不在列表里");
    if gap.is_empty() {
        format!("{s}（先点刷新）")
    } else {
        format!("{s}（这份清单这次没读全：{gap}）")
    }
}

fn status_text(enabled: bool) -> &'static str {
    if enabled {
        "启用"
    } else {
        "禁用"
    }
}

pub(crate) fn toggle_ok_hint(tid: i64, enabled: bool) -> String {
    format!("任务 #{tid} 已{}", status_text(enabled))
}

/// 宿主给了原因就用它；没给才落到「没改成」这句兜底。
pub(crate) fn toggle_fail_hint(tid: i64, why: &str) -> String {
    if why.is_empty() {
        format!("切换失败：任务 #{tid} 没改成")
    } else {
        format!("切换失败：{why}")
    }
}

pub(crate) fn edit_fail_hint(tid: i64, gap: &str) -> String {
    format!("编辑失败：{}", not_in_list(tid, gap))
}

pub(crate) fn add_ok_hint(id: i64) -> String {
    format!("已添加任务 #{id}（每日 09:00 启动记事本）")
}

pub(crate) fn add_fail_hint(why: &str) -> String {
    format!("示例任务被拒绝：{why}")
}

pub(crate) fn save_ok_hint(id: i64, name: &str, enabled: bool) -> String {
    format!("已更新任务 #{id}：{name}（{}）", status_text(enabled))
}

pub(crate) fn save_fail_hint(id: i64, why: &str) -> String {
    if why.is_empty() {
        format!("更新失败：任务 #{id} 没改成")
    } else {
        format!("更新失败：{why}")
    }
}

pub(crate) fn del_ok_hint(id: i64) -> String {
    format!("已删除任务 #{id}")
}

pub(crate) fn del_fail_hint(id: i64, why: &str) -> String {
    if why.is_empty() {
        format!("删除失败：任务 #{id} 不存在")
    } else {
        format!("删除失败：{why}")
    }
}

/// 从 `edit_42` / `toggle_7` / `del_3` 里摘下那个 id。
fn tail_id(id: &str, prefix: &str) -> Option<i64> {
    id.strip_prefix(prefix)?.trim().parse().ok()
}

impl Panel for SchedulerPanel {
    fn id(&self) -> &'static str {
        "scheduler"
    }

    fn title(&self) -> &'static str {
        "定时任务"
    }

    fn refresh_ms(&self) -> u32 {
        1000
    }

    fn view(&mut self) -> PluginView {
        self.ensure_owner();
        let snap = SchedSnapshot::read();
        let ui = self.ui();
        build_view(&snap, &ui)
    }

    fn action(&mut self, id: &str) {
        self.ensure_owner();
        if id == PANEL_CLOSED {
            self.msg = None;
            self.edit_id = -1;
            self.edit_msg.clear();
            return;
        }
        if id == "refresh" {
            self.msg = None;
            return;
        }
        if id == "add" {
            self.msg = Some(
                match scheduler::add_task("新任务", SAMPLE_TARGET, "", "daily", "09:00", true) {
                    Ok(new_id) => {
                        tracing::info!("已添加任务 #{new_id}");
                        add_ok_hint(new_id)
                    }
                    Err(e) => {
                        tracing::info!("示例任务被拒绝：{e}");
                        add_fail_hint(&e.to_string())
                    }
                },
            );
            return;
        }
        if let Some(tid) = tail_id(id, "toggle_") {
            let (tasks, gap) = scheduler::all_tasks_read();
            let target = tasks.iter().find(|t| t.id == tid);
            self.msg = Some(match target {
                None => toggle_fail_hint(tid, &not_in_list(tid, &gap)),
                Some(t) => match scheduler::toggle_task(tid, !t.enabled) {
                    Ok(true) => toggle_ok_hint(tid, !t.enabled),
                    Ok(false) => {
                        toggle_fail_hint(tid, &format!("任务 #{tid} 不存在（可能已经被删掉了）"))
                    }
                    Err(e) => toggle_fail_hint(tid, &e.to_string()),
                },
            });
            return;
        }
        if let Some(tid) = tail_id(id, "edit_") {
            let (tasks, gap) = scheduler::all_tasks_read();
            match tasks.iter().find(|t| t.id == tid) {
                None => self.msg = Some(edit_fail_hint(tid, &gap)),
                Some(t) => {
                    let t = t.clone();
                    self.load_draft(&t);
                    self.edit_id = tid;
                    self.msg = None;
                    self.edit_msg.clear();
                }
            }
            return;
        }
        if id == "cancel_edit" {
            // 取消：只关弹窗，草稿留着下次编辑会重新装填。
            self.edit_id = -1;
            self.edit_msg.clear();
            return;
        }
        if id == "save_edit" {
            if self.edit_id < 0 {
                return;
            }
            let enabled = self.ed_enabled == "1";
            let r = scheduler::update_task(
                self.edit_id,
                Some(&self.ed_name),
                Some(&self.ed_target),
                Some(&self.ed_args),
                Some(&self.ed_type),
                Some(&self.ed_time),
                Some(enabled),
            );
            match r {
                Ok(()) => {
                    self.msg = Some(save_ok_hint(self.edit_id, &self.ed_name, enabled));
                    self.edit_id = -1;
                    self.edit_msg.clear();
                }
                Err(e) => {
                    // 被拒时**不关弹窗**：草稿还在，改完能立刻再保存。
                    // 弹窗正文与页面那一句用同一个句子（旧 Lua 的 `edit_msg = msg`）：
                    // 只写原因的话，弹窗里少了「更新失败：」这个前缀，读起来像一句配置说明。
                    let why = e.to_string();
                    let said = save_fail_hint(self.edit_id, &why);
                    self.msg = Some(said.clone());
                    self.edit_msg = said;
                }
            }
            return;
        }
        if let Some(tid) = tail_id(id, "del_") {
            self.msg = Some(match scheduler::delete_task(tid) {
                Ok(true) => {
                    if tid == self.edit_id {
                        self.edit_id = -1;
                    }
                    del_ok_hint(tid)
                }
                Ok(false) => del_fail_hint(tid, &format!("任务 #{tid} 不存在（可能已经被删掉了）")),
                Err(e) => del_fail_hint(tid, &e.to_string()),
            });
        }
    }

    fn set_field(&mut self, field: &str, value: &str) {
        // 一改字段，上一轮「没保存」就不再代表当前这份草稿了。
        if self.edit_id >= 0 && field.starts_with("ed_") {
            self.edit_msg.clear();
        }
        match field {
            "ed_name" => self.ed_name = value.to_string(),
            "ed_target" => self.ed_target = value.to_string(),
            "ed_args" => self.ed_args = value.to_string(),
            "ed_type" => self.ed_type = value.to_string(),
            "ed_time" => self.ed_time = value.to_string(),
            "ed_enabled" => self.ed_enabled = value.to_string(),
            _ => {}
        }
    }
}
