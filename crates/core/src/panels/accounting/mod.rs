//! 记账本页面（原 `crates/core/plugins/accounting_plugin.lua`，2,377 行）。
//!
//! 五个内置页里最大的一页：主列表（筛选/排序/分页/合计/增删改）+ 五个子页
//! （统计 / 盈亏 / 预算 / 模板 / 分类管理）。搬法与其他页一致：Lua 只负责「拼控件树 + 拿宿主 API」，
//! 读数本来就在 `accounting::*`；这里把那层壳换成 Rust 状态机，文案逐字照抄
//! （等价清单见 `docs/plugin-native-baseline.md` 第 3.4 节，拆分见
//! `docs/plugin-native-accounting-plan.md`）。
//!
//! 状态分两类：瞬时态（弹窗、草稿、子页、结果文本）住在本结构里，关面板只清瞬时态、
//! 保留筛选与页码（与 Lua 的 `reset_transient_state` 同一口径）；跨会话偏好住
//! `accounting::prefs`（`data/accounting_prefs.json`，首次启动从插件 `state.json` 迁移）。

use crate::accounting::prefs::Prefs;
use crate::panels::{Panel, PANEL_CLOSED};
use crate::ui_model::{PluginView, Widget};

pub(crate) mod budget;
pub(crate) mod manage;
pub(crate) mod profit;
pub(crate) mod query;
pub(crate) mod quick;
pub(crate) mod stats;

/// 列表每页条数（Lua 的 `PAGE_SIZE`）。
pub(crate) const PAGE_SIZE: i64 = 10;

/// 「未分类」在筛选栏里是一个常驻选项：SQL 侧那一档是 `COALESCE(NULLIF(category,''), '(未分类)')`。
pub(crate) const UNCLASSIFIED: &str = "(未分类)";

/// 日期范围下拉的两个特殊档：默认与「自定义」（弹窗里用日期选择器挑起止）。
pub(crate) const RANGE_ALL: &str = "全部时间";
pub(crate) const RANGE_CUSTOM: &str = "自定义日期…";

/// 弹窗草稿：新增与编辑共用（Lua 的 `draft`）。
#[derive(Debug, Clone)]
pub(crate) struct Draft {
    /// 「支出」/「收入」。
    pub(crate) rtype: String,
    pub(crate) item: String,
    pub(crate) store: String,
    pub(crate) amount: String,
    pub(crate) category: String,
    pub(crate) subcategory: String,
    pub(crate) date: String,
    pub(crate) note: String,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            rtype: "支出".to_string(),
            item: String::new(),
            store: String::new(),
            amount: String::new(),
            category: String::new(),
            subcategory: String::new(),
            date: String::new(),
            note: String::new(),
        }
    }
}

/// 「删除分类」的待确认（Lua 的 `pending_cat_del`）：这个分类下有几条账要先决定怎么处理。
#[derive(Clone)]
pub(crate) struct PendingCatDel {
    pub(crate) name: String,
    pub(crate) count: i64,
}

/// 「确认删除」待确认的那一批（Lua 的 `pending_del`）。
pub(crate) struct PendingDel {
    pub(crate) ids: Vec<i64>,
    pub(crate) sum: f64,
    /// 这一批里读不到的条数（可能已被别处删掉），删的时候会照实报出来。
    pub(crate) missing: usize,
}

/// 记账本页面。
pub struct AccountingPanel {
    pub(crate) prefs: Prefs,
    /// 第一帧才读盘（Lua 的 `ensure_defaults`）：打开面板之前不碰偏好文件。
    pub(crate) prefs_loaded: bool,
    /// 记账库建好没有：**只在成功时落闩**，失败下一帧重试（与宿主 `ensure_accounting_db` 同一条）。
    pub(crate) db_ready: bool,
    pub(crate) draft: Draft,
    /// 非 nil 时编辑弹窗打开。
    pub(crate) editing_id: Option<i64>,
    pub(crate) f_cat: String,
    pub(crate) f_sub: String,
    pub(crate) f_type: String,
    pub(crate) f_sort: String,
    pub(crate) f_kw: String,
    pub(crate) f_from: String,
    pub(crate) f_to: String,
    /// 日期范围下拉当前选中的那一项（展示文字，同时是下拉选项的 value）。
    pub(crate) f_range: String,
    /// 自定义日期范围弹窗开着没有。
    pub(crate) range_custom_open: bool,
    /// 打开自定义弹窗前选中的范围，取消时还原。
    pub(crate) range_prev: String,
    /// 自定义弹窗里的草稿：点「确定」才写进 f_from/f_to。
    pub(crate) r_from: String,
    pub(crate) r_to: String,
    pub(crate) page: i64,
    /// 上一次动作的结果（成功与被拒都要有一句，见 Lua 顶部那段注释）。
    pub(crate) list_msg: String,
    /// 编辑弹窗自己的错误行（失败时弹窗盖在页面上，原因必须写在里面）。
    pub(crate) edit_msg: String,
    pub(crate) pending_del: Option<PendingDel>,
    pub(crate) q_input: String,
    /// 结果弹窗（月度汇总 / 距今多久）。
    pub(crate) result_text: String,
    pub(crate) result_title: String,
    // ===== 分类管理（以弹窗盖在主列表上）=====
    pub(crate) manage_open: bool,
    pub(crate) m_cat: String,
    /// 「添加分类」的草稿：与下面的编辑分类草稿分开，避免改完一个分类后
    /// 新增弹窗沿用它的名字/类型，把新分类悄悄落成上一个分类的类型。
    pub(crate) m_add_name: String,
    pub(crate) m_add_type: String,
    /// 「修改分类」的草稿。
    pub(crate) m_name: String,
    pub(crate) m_type: String,
    /// 这一轮读不出选中分类的类型：保存只改名、不动类型（见 Lua 同名字段那段注释）。
    pub(crate) m_type_unknown: bool,
    pub(crate) m_sub_name: String,
    pub(crate) m_edit_old: String,
    pub(crate) m_edit_open: bool,
    pub(crate) m_sub_edit_old: String,
    pub(crate) m_sub_edit_open: bool,
    pub(crate) pending_cat_del: Option<PendingCatDel>,
    pub(crate) m_del_mode: String,
    pub(crate) m_del_target: String,
    // ===== 盈亏表子页 =====
    pub(crate) pl_open: bool,
    pub(crate) pl_from: String,
    pub(crate) pl_to: String,
    /// 下钻出去的那个分类（空串 = 全部分类）。
    pub(crate) pl_scope: String,
    pub(crate) pl_msg: String,
    // ===== 统计子页 =====
    pub(crate) stats_open: bool,
    pub(crate) stat_month: String,
    // ===== 模板子页 =====
    pub(crate) tpl_open: bool,
    pub(crate) tpl_sel: String,
    pub(crate) tpl_msg: String,
    pub(crate) tpl_name: String,
    pub(crate) tpl_syntax: String,
    // ===== 预算子页 =====
    /// 关面板时**刻意不清**（与 Lua 一致：`budget_open` 不在 `reset_transient_state` 里）。
    pub(crate) budget_open: bool,
    pub(crate) bud_total_input: String,
    pub(crate) bud_sel: String,
    pub(crate) bud_amount: String,
    pub(crate) bud_msg: String,
}

impl AccountingPanel {
    pub fn new() -> Self {
        Self {
            prefs: Prefs::default(),
            prefs_loaded: false,
            db_ready: false,
            draft: Draft::default(),
            editing_id: None,
            f_cat: "全部".to_string(),
            f_sub: "全部".to_string(),
            f_type: "全部".to_string(),
            f_sort: "date_desc".to_string(),
            f_kw: String::new(),
            f_from: String::new(),
            f_to: String::new(),
            f_range: RANGE_ALL.to_string(),
            range_custom_open: false,
            range_prev: RANGE_ALL.to_string(),
            r_from: String::new(),
            r_to: String::new(),
            page: 1,
            list_msg: String::new(),
            edit_msg: String::new(),
            pending_del: None,
            q_input: String::new(),
            result_text: String::new(),
            result_title: "统计结果".to_string(),
            manage_open: false,
            m_cat: String::new(),
            m_add_name: String::new(),
            m_add_type: "both".to_string(),
            m_name: String::new(),
            m_type: "both".to_string(),
            m_type_unknown: false,
            m_sub_name: String::new(),
            m_edit_old: String::new(),
            m_edit_open: false,
            m_sub_edit_old: String::new(),
            m_sub_edit_open: false,
            pending_cat_del: None,
            m_del_mode: "keep".to_string(),
            m_del_target: String::new(),
            pl_open: false,
            pl_from: String::new(),
            pl_to: String::new(),
            pl_scope: String::new(),
            pl_msg: String::new(),
            stats_open: false,
            stat_month: stats::this_month(),
            tpl_open: false,
            tpl_sel: String::new(),
            tpl_msg: String::new(),
            tpl_name: String::new(),
            tpl_syntax: String::new(),
            budget_open: false,
            bud_total_input: String::new(),
            bud_sel: String::new(),
            bud_amount: String::new(),
            bud_msg: String::new(),
        }
    }
}

impl AccountingPanel {
    /// 记账库惰性建库：打开面板之前不碰这个文件（与番茄钟/调度那边同一口径）。
    fn ensure_db(&mut self) {
        if self.db_ready {
            return;
        }
        match crate::accounting::init_db() {
            Ok(()) => self.db_ready = true,
            Err(e) => tracing::error!("记账库初始化失败，下次打开会重试: {e}"),
        }
    }
}

impl Default for AccountingPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel for AccountingPanel {
    fn id(&self) -> &'static str {
        "accounting"
    }

    fn title(&self) -> &'static str {
        "记账本"
    }

    fn refresh_ms(&self) -> u32 {
        // 与 `PLUGIN_REFRESH_MS` 同一数：这一页每次重算要问三趟库，是五本里最重的一页。
        5000
    }

    fn view(&mut self) -> PluginView {
        // 这一页以前靠宿主那层 Lua API 惰性建库（`ensure_accounting_db`）；改成原生之后
        // 没有任何人替它建库了 —— 干净目录上会退回「no such table」，所以由页面自己补上。
        self.ensure_db();
        // 与 Lua 的 `get_view` 同一条：先 `ensure_defaults()`（第一帧读偏好），再按子页分派。
        query::ensure_defaults(self);
        if self.pl_open {
            return profit::profit_view(self);
        }
        if self.budget_open {
            return budget::budget_view(self);
        }
        if self.stats_open {
            return stats::stats_view(self);
        }
        if self.tpl_open {
            return quick::templates_view(self);
        }
        query::build_view(self)
    }

    fn action(&mut self, id: &str) {
        if id == PANEL_CLOSED {
            reset_transient(self);
            return;
        }
        // 除了删除这一族，任何动作都取消「待确认删除」：用户去点了别的，
        // 就不该还把上一次的删除意图挂在屏上（Lua 在 on_action 顶部做同一件事）。
        if !id.starts_with("del_") {
            self.pending_del = None;
        }
        if quick::handles(id) {
            quick::on_action(self, id);
            return;
        }
        if budget::handles(id) {
            budget::on_action(self, id);
            return;
        }
        if stats::handles(id) {
            stats::on_action(self, id);
            return;
        }
        if profit::handles(id) {
            profit::on_action(self, id);
            return;
        }
        if manage::handles(id) {
            manage::on_action(self, id);
            return;
        }
        query::on_action(self, id);
    }

    fn set_field(&mut self, field: &str, value: &str) {
        if quick::field_handled(field) {
            quick::set_field(self, field, value);
            return;
        }
        if budget::field_handled(field) {
            budget::set_field(self, field, value);
            return;
        }
        if stats::field_handled(field) {
            stats::set_field(self, field, value);
            return;
        }
        if profit::field_handled(field) {
            profit::set_field(self, field, value);
            return;
        }
        if manage::field_handled(field) {
            manage::set_field(self, field, value);
            return;
        }
        query::set_field(self, field, value);
    }
}

// ===== 共用小件 =====

/// 今天（`YYYY-MM-DD`）。
pub(crate) fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 日期筛选的规范化：与宿主 `accounting::normalize_date_filter` 同一把尺子
/// （`2026-9-1` / `2026/09/01` / `20260901` 都收成补零形态）。
pub(crate) fn norm_date(raw: &str) -> Option<String> {
    crate::accounting::normalize_date_filter(raw)
}

/// 金额统一两位小数（Lua 的 `fmt2`）。
pub(crate) fn fmt2(v: f64) -> String {
    format!("{:.2}", to_cents_value(v))
}

/// 展示用的金额／净额统一先四舍五入到分，再格式化。
///
/// 汇总 SQL 用 `ROUND(amount * 100)` 转整数分；只靠 `{:.2}` 的十进制格式对
/// 0.015、2.675 这些值会与 SQL 舍向不同一边。写成整数分再除回去，既消掉
/// 0.1+0.2-0.3 这种分以下噪声（不能印出 "-0.00"），也保证旧库里已有的
/// 分以下金额在明细与合计之间仍是同一分钱。
fn to_cents_value(v: f64) -> f64 {
    let cents = (v * 100.0).round();
    if cents == 0.0 {
        0.0
    } else {
        cents / 100.0
    }
}

/// 净额：正数带 `+` 号（Lua 的 `fmt_net`）。
pub(crate) fn fmt_net(v: f64) -> String {
    // 与 fmt2 同一条：数学上为 0 的净额（浮点求和可能留下 ±1e-16）不许显示 ±0.00。
    let v = to_cents_value(v);
    if v > 0.0 {
        format!("+{v:.2}")
    } else {
        format!("{v:.2}")
    }
}

/// 分类清单 + 这一轮有没有读全（空串 = 每行都读出来了）。
pub(crate) fn cats_readout() -> (Vec<String>, String) {
    let (list, why) = crate::accounting::get_all_categories();
    (list.into_iter().map(|c| c.name).collect(), why)
}

/// 子分类清单 + 这一轮没答上来的原因（空串 = 答上了）。
pub(crate) fn subs_readout(cat: &str) -> (Vec<String>, String) {
    if cat.is_empty() || cat == "全部" {
        return (Vec::new(), String::new());
    }
    crate::accounting::subcategories_readout(cat)
}

pub(crate) fn btn(id: &str, text: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: None,
        sel: false,
        group: String::new(),
    }
}

pub(crate) fn modal_btn(id: &str, text: &str, modal: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: Some(modal.to_string()),
        sel: false,
        group: String::new(),
    }
}

pub(crate) fn sel_btn(id: &str, text: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: text.to_string(),
        disabled: false,
        modal: None,
        sel: true,
        group: String::new(),
    }
}

/// `YYYY-MM` → 这个月第一天/最后一天；认不出来交两个空串（Lua 的 `month_bounds`）。
pub(crate) fn month_bounds(ym: &str) -> (String, String) {
    let Some((y, m)) = parse_month(ym) else {
        return (String::new(), String::new());
    };
    let first = format!("{y:04}-{m:02}-01");
    // 9999-12 的下个月是 10000-01，NaiveDate 解析不出来；旧写法会退成 first，
    // 把整月月末算成 1 号（整月筛选只剩当天）。上限年份的最后一天直接写 12-31。
    if y == 9999 && m == 12 {
        return (first, format!("{y:04}-12-31"));
    }
    let next = if m == 12 {
        format!("{:04}-01-01", y + 1)
    } else {
        format!("{y:04}-{:02}-01", m + 1)
    };
    let last = chrono::NaiveDate::parse_from_str(&next, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.pred_opt())
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or(first.clone());
    (first, last)
}

/// 月份前/后若干个月，夹到 1970-01…9999-12（Lua 的 `shift_month`）。
pub(crate) fn shift_month(ym: &str, delta: i32) -> String {
    let Some((y, m)) = parse_month(ym) else {
        return ym.to_string();
    };
    let total = y * 12 + (m as i32 - 1) + delta;
    let (mut y, mut m) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
    if y < 1970 {
        y = 1970;
        m = 1;
    }
    if y > 9999 {
        y = 9999;
        m = 12;
    }
    format!("{y:04}-{m:02}")
}

fn parse_month(ym: &str) -> Option<(i32, u32)> {
    let (ys, ms) = ym.split_once('-')?;
    let y: i32 = ys.parse().ok()?;
    let m: u32 = ms.parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    Some((y, m))
}

/// `YYYY-MM-DD` 加减天数：纯日历算法（不借 86400 秒，避开时区/夏令时）。
pub(crate) fn date_add(day: &str, delta: i64) -> String {
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_add_signed(chrono::Duration::days(delta)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| day.to_string())
}

/// 总预算那一句进度话；预算没设就交空串（调用方据此不摆那一行）。
pub(crate) fn budget_progress_text(total: f64, used: f64) -> String {
    if total <= 0.0 {
        return String::new();
    }
    let pct = used / total * 100.0;
    if used > total {
        format!(
            "预算 {}：已用 {}（{pct:.1}%），已超支 {}",
            fmt2(total),
            fmt2(used),
            fmt2(used - total)
        )
    } else {
        format!(
            "预算 {}：已用 {}（{pct:.1}%），还剩 {}",
            fmt2(total),
            fmt2(used),
            fmt2(total - used)
        )
    }
}

/// 关面板时清掉的瞬时态（Lua 的 `reset_transient_state`）。
///
/// 刻意**保留**筛选条件与页码：那是用户选的「看哪一批」，不是一次性状态（要清有「重置」按钮）。
/// 预算子页那几项也刻意保留 —— Lua 的 `reset_transient_state` 就没清它们（关面板再开会落回预算页），
/// 属于既成行为，P4 不顺手改。
pub(crate) fn reset_transient(p: &mut AccountingPanel) {
    p.editing_id = None;
    p.draft.rtype = p.prefs.last_type.clone();
    p.draft.item.clear();
    p.draft.store = p.prefs.last_store.clone();
    p.draft.amount.clear();
    p.draft.category = p.prefs.last_cat.clone();
    p.draft.subcategory = p.prefs.last_sub.clone();
    p.draft.date.clear();
    p.draft.note.clear();
    p.result_text.clear();
    p.result_title = "统计结果".to_string();
    p.list_msg.clear();
    p.edit_msg.clear();
    p.pending_del = None;
    // 「删除分类」的确认框也是弹窗态：只关 manage_open 而把它留到下回，
    // 重开分类管理时旧确认框会带着上次选好的处理方式直接再弹出来。
    p.pending_cat_del = None;
    p.m_del_mode = "keep".to_string();
    p.m_del_target.clear();
    p.q_input.clear();
    p.manage_open = false;
    p.m_cat.clear();
    p.m_add_name.clear();
    p.m_add_type = "both".to_string();
    p.m_name.clear();
    p.m_sub_name.clear();
    p.m_edit_old.clear();
    p.m_edit_open = false;
    p.m_type_unknown = false;
    p.m_sub_edit_old.clear();
    p.m_sub_edit_open = false;
    p.pl_open = false;
    p.pl_from.clear();
    p.pl_to.clear();
    p.pl_scope.clear();
    p.pl_msg.clear();
    p.stats_open = false;
    p.stat_month = stats::this_month();
    p.tpl_open = false;
    p.tpl_sel.clear();
    p.tpl_msg.clear();
    p.tpl_name.clear();
    p.tpl_syntax.clear();
    // 自定义日期弹窗还开着（尚未确认/取消）就关面板：下拉已经切到「自定义」，但
    // f_from/f_to 还是打开前那一档的日期。这里必须像 cancel_range 一样把档位还原，
    // 否则重开面板看到的是「自定义」配着本月/近 7 天的实际筛选。
    if p.range_custom_open && p.f_range == RANGE_CUSTOM {
        p.f_range = p.range_prev.clone();
    }
    p.range_custom_open = false;
    p.r_from.clear();
    p.r_to.clear();
}

/// 分类/子分类被改名或删除之后，筛选条件与草稿里存的还是老名字：校正回来。
///
/// 规矩（Lua 的 `reset_stale_filters`）：**清单没读全就一个字都不改** —— 一次瞬时读不动
/// 就把用户手选的筛选清零，比留着那个「也许已经不存在的名字」更难解释；
/// 界面上另有一行说明这次没读全。
pub(crate) fn reset_stale_filters(p: &mut AccountingPanel) {
    let (all, why) = cats_readout();
    if !why.is_empty() {
        return;
    }
    let mut sub_of: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for c in &all {
        let (list, sub_why) = subs_readout(c);
        if !sub_why.is_empty() {
            return;
        }
        sub_of.insert(c.clone(), list);
    }
    let valid = |name: &str| all.iter().any(|c| c == name);
    if p.f_cat != "全部" && p.f_cat != UNCLASSIFIED && !valid(&p.f_cat) {
        p.f_cat = "全部".to_string();
        p.f_sub = "全部".to_string();
        p.page = 1;
    } else if p.f_cat != UNCLASSIFIED
        && p.f_sub != "全部"
        && !sub_of
            .get(&p.f_cat)
            .is_some_and(|list| list.contains(&p.f_sub))
    {
        p.f_sub = "全部".to_string();
        p.page = 1;
    }
    // 盈亏子页下钻的那个分类被删了：退回「全部分类」，别拿一张空表冒充「这个分类没有账」。
    if !p.pl_scope.is_empty() && p.pl_scope != UNCLASSIFIED && !valid(&p.pl_scope) {
        p.pl_scope.clear();
    }
    if !p.draft.category.is_empty() && !valid(&p.draft.category) {
        p.draft.category.clear();
        p.draft.subcategory.clear();
    }
    if !p.m_cat.is_empty() && !valid(&p.m_cat) {
        p.m_cat.clear();
    }
    if !p.prefs.last_cat.is_empty() && !valid(&p.prefs.last_cat) {
        p.prefs.last_cat.clear();
        p.prefs.last_sub.clear();
    }
    // 分类本身还在，不代表它下面的那个子分类还在：刚在分类管理里把「午餐」改名或删掉，
    // 草稿与上次记住的那一套仍拿着旧名。下一笔新账会把它原样写回 expenses，于是已删/
    // 已改名的子分类又以「记录里独有」的身份回到清单里。与 ensure_defaults 同一把尺子：
    // 分类为空或旧名已不在该分类的合并清单里，就清掉这个子分类。
    let sub_exists = |cat: &str, sub: &str| {
        sub.is_empty()
            || (!cat.is_empty()
                && sub_of
                    .get(cat)
                    .is_some_and(|list| list.iter().any(|s| s == sub)))
    };
    if !sub_exists(&p.draft.category, &p.draft.subcategory) {
        p.draft.subcategory.clear();
    }
    if !sub_exists(&p.prefs.last_cat, &p.prefs.last_sub) {
        p.prefs.last_sub.clear();
    }
}

/// 把「上次那一套」写回偏好文件（Lua 的 `save_defaults`）。
///
/// 失败只记日志、不挡记账：这是便利功能；而且失败的原因已经由 prefs 侧交回，
/// 页面上再插一句多半只是噪声（Lua 也是这么处理的）。
pub(crate) fn save_last(p: &mut AccountingPanel) {
    // 分类属于类型（食品饮料是支出分类、工资收入是收入分类）。类型变了而这次没写分类时，
    // 旧分类必须一起清掉，否则重开面板会预填「收入 + 食品饮料」这种错配 ——
    // 快速记账那一路已在 `quick.rs` 按同一规则清（d02f3c4），表单/编辑走这里同样清。
    let type_changed = p.prefs.last_type != p.draft.rtype;
    p.prefs.last_type = p.draft.rtype.clone();
    // 分类/子分类只在**真有分类**时更新（旧 Lua 的 `if draft.category ~= "" then`）：
    // 保存一条「（无）」的记录不该把记住的上次分类清空 —— 下次记一笔是常态，
    // 而"这次没分类"几乎是刻意的一次性选择。**类型没变时**照此保留；
    // 类型切换又没写分类则属于上一条错配，不能沿用。类型与渠道照旧无条件更新。
    if !p.draft.category.is_empty() {
        p.prefs.last_cat = p.draft.category.clone();
        p.prefs.last_sub = p.draft.subcategory.clone();
    } else if type_changed {
        p.prefs.last_cat.clear();
        p.prefs.last_sub.clear();
    }
    p.prefs.last_store = p.draft.store.clone();
    if let Err(e) = p.prefs.save() {
        tracing::warn!("记账：上次分类/渠道没存下来（不影响记账）：{e}");
    }
}

#[cfg(test)]
mod tests;
