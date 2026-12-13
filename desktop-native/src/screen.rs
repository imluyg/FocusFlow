//! 一屏内容：视图常量、卡片几何与两张大画面的绘制入口（从 `main.rs` 抽出，逻辑未改）。
//!
//! `ViewState` 与 `V_*` 是页签口径，`content_card`/`left_card`/`win_buttons`/`period_pills` 是版面，
//! `draw_screen`/`draw_dashboard` 是「一屏」的绘制入口 —— 四个视图的具体画法在 `ui/views/`。
use crate::app_actions::{RestorePlan, ShotCleanupPlan};
use crate::*;

// ===== 一屏内容 =====

/// 一屏里会变的交互状态。画图和命中测试必须读同一份。
#[derive(Clone, Copy, Default)]
pub(crate) struct ViewState {
    pub(crate) view: usize,
    /// 看板页签这一帧出不出（App 里的运行时镜像；画页签与命中同一份）。
    pub(crate) board_on: bool,
    pub(crate) atab: usize,
    pub(crate) rank_tab: usize,
    pub(crate) rank_filter: usize,
    pub(crate) scroll: usize,
    pub(crate) period: i64,
    pub(crate) hover: Option<usize>,
    /// 指针下的控件（悬停底色读它；与 `App::ctl` 同一份）。
    pub(crate) ctl: Option<Ctl>,
    /// 插件视图里指针压着的那一格（行 / 控件）。
    pub(crate) pv_hover: Option<PvTarget>,
    /// 键盘焦点要画的框（None = 没有焦点或这一帧没算）。
    pub(crate) kbd_focus: Option<D2D_RECT_F>,
    /// 指针位置（DIP）与"这一拍该不该出 tooltip"。
    pub(crate) ptr: (f32, f32),
    pub(crate) tooltip: bool,
    pub(crate) sel: Option<usize>,
    pub(crate) editing: Option<usize>,
    /// 按下录入开着的那条热键（`settings` 下标）；那一行的值框要改成"请按下组合…"。
    pub(crate) capturing: Option<usize>,
    pub(crate) heat_hover: Option<usize>,
    pub(crate) chart_hover: Option<usize>,
    /// 全局热键此刻是否真的注册着（不是配置键，是运行时状态）。
    pub(crate) hotkey_on: bool,
    /// 各条绑定各自注册上了没有，顺序同 `COMBO_KEYS`
    /// （0 唤出 / 1 松手即存 / 2 并贴图 / 3 进标注 / 4 剪贴板）。
    pub(crate) hotkey_live: [bool; 5],
    /// 悬浮窗此刻是否真的显示着（同上：读运行时状态，不读配置键 ——
    /// 手改 `[floating] enabled` 并不会让卡片出现或消失）。
    pub(crate) floating_on: bool,
    /// 桌面上现在开着几张贴图（设置页那一行显示的就是这个数）。
    pub(crate) pin_count: usize,
    /// 当前主题是不是深色（设置页那一行显示"深色/浅色"）。
    pub(crate) dark: bool,
    /// 窗口现在是不是最大化（右上角那颗按钮画"最大化"还是"还原"）。
    pub(crate) zoomed: bool,
    /// 设置页那个搜索框（原生 EDIT）此刻有没有焦点。父窗只在它**没有**焦点时往框里写提示
    /// 文案 —— 有焦点时那块矩形归控件画，两边同时写就是"字体闪烁"（见 `SEARCH_CUE`）。
    pub(crate) search_focused: bool,
    /// 剪贴板管理页的搜索框此刻有没有焦点（同上：有焦点时提示文案不归父窗画）。
    pub(crate) clip_search_focused: bool,
    /// 采集真的起来了没有 / 是不是暂停着 / 最近 60 秒的次数。
    pub(crate) collector_on: bool,
    pub(crate) collector_paused: bool,
    pub(crate) cpm: i64,
    /// 设置页左侧选中的分类。
    pub(crate) settings_cat: usize,
}

// 视图下标：画、命中、键盘与快捷键共用的唯一一份，顺序就是顶部页签从左到右。
pub(crate) const V_BOARD: usize = 0;
pub(crate) const V_KEYS: usize = 1;
pub(crate) const V_APPS: usize = 2;
pub(crate) const V_DEVICES: usize = 3;
pub(crate) const V_ANALYTICS: usize = 4;
pub(crate) const V_CLIPBOARD: usize = 5;
pub(crate) const V_PLUGINS: usize = 6;
pub(crate) const V_SETTINGS: usize = 7;

/// 看板页开不开（`[gui] show_board`）。默认关：新装用户第一屏落在键鼠排行。
pub(crate) fn board_on_cfg() -> bool {
    focusflow_core::config::instance().get_bool("gui", "show_board", false)
}

/// 页签那一排的顶边。所有页面同一位置：统计卡只在部分页出现，页签不跟着上下跳。
pub(crate) const TAB_ROW_TOP: f32 = 84.0;
/// 五张统计卡的顶边与高度（120..198），只在排行与活跃分析页画。
pub(crate) const STATS_CARD_TOP: f32 = 120.0;
pub(crate) const STATS_CARD_H: f32 = 78.0;
/// 正文卡片顶边：有统计卡的页面从卡下开始，没有的页面直接从页签下方开始。
pub(crate) const CONTENT_TOP_RANK: f32 = 208.0;
pub(crate) const CONTENT_TOP_BARE: f32 = 120.0;

pub(crate) fn cards_shown(view: usize) -> bool {
    matches!(view, V_KEYS..=V_ANALYTICS)
}

pub(crate) fn content_top(view: usize) -> f32 {
    if cards_shown(view) {
        CONTENT_TOP_RANK
    } else {
        CONTENT_TOP_BARE
    }
}

pub(crate) fn content_card(w: f32, h: f32, top: f32) -> D2D_RECT_F {
    rect(16.0, top, w - 32.0, h - top - 16.0)
}

/// 左表格卡片的矩形：画图与命中测试共用。
pub(crate) fn left_card(w: f32, h: f32) -> D2D_RECT_F {
    let m = 16.0;
    let top = CONTENT_TOP_RANK;
    let body_h = h - top - m;
    let left_w = (w - m * 2.0 - 12.0) * 0.6;
    rect(m, top, left_w, body_h)
}

/// 自绘标题栏的高度 = 现有顶栏那一条（应用名 + 右侧三颗窗口按钮）。
///
/// 为什么不在内容区上面另起一条：原生标题条一拆，客户区就从窗口顶边开始。
/// 把现有顶栏当标题栏用，所有版面（页签 y=84、统计卡 y=120…）与验收脚本的客户区坐标
/// 都从这一条起算 —— 代价是"标题栏"比系统那条高，视觉上更像一个应用头部。
pub(crate) const TITLEBAR_H: f32 = 44.0;
/// 窗口按钮的宽高（DIP）。46 是 Windows 11 标题栏按钮的常见宽度。
pub(crate) const WIN_BTN_W: f32 = 46.0;
pub(crate) const WIN_BTN_H: f32 = 40.0;
/// 主窗的用户可调下限（DIP）。高度从 640 降到 480：1366×768@125% 的工作区
/// 只有约 582 DIP 高，旧下限 640 会让底部状态行永远在屏外。480 这一档由
/// 看板紧凑档、分析页图表卡与插件详情的矮窗分支共同撑住。
pub(crate) const MAIN_MIN_W: f32 = 960.0;
pub(crate) const MAIN_MIN_H: f32 = 480.0;

/// 右上角三颗窗口按钮：最小化 / 最大化-还原 / 关闭。画图、命中、点击读同一份，
/// `Ctl::WinBtn(i)` 的下标就是这个顺序。
pub(crate) fn win_buttons(w: f32) -> [D2D_RECT_F; 3] {
    let x = w - WIN_BTN_W * 3.0;
    [
        rect(x, 0.0, WIN_BTN_W, WIN_BTN_H),
        rect(x + WIN_BTN_W, 0.0, WIN_BTN_W, WIN_BTN_H),
        rect(x + WIN_BTN_W * 2.0, 0.0, WIN_BTN_W, WIN_BTN_H),
    ]
}

/// 这一点压在哪个窗口按钮上（客户区 DIP）。
pub(crate) fn win_button_at(w: f32, x: f32, y: f32) -> Option<u8> {
    win_buttons(w)
        .iter()
        .position(|r| hit(*r, x, y))
        .map(|i| i as u8)
}

/// 客户区最上面一层归谁。
///
/// 原生标题条拆掉之后，"窗口级动作"也搬到客户区里来了，它必须排在页面模态之前：
/// 设备详情弹窗把整屏吞掉时，右上角三颗照样要点得动（拆条之前它们本来就在窗口外）。
/// 顺序写在这个函数里，画图、悬停、点击三条路读同一份判断。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TopOwner {
    WinBtn(u8),
    DetailModal,
    Page,
}

pub(crate) fn top_owner(detail_open: bool, w: f32, x: f32, y: f32) -> TopOwner {
    if let Some(i) = win_button_at(w, x, y) {
        return TopOwner::WinBtn(i);
    }
    if detail_open {
        return TopOwner::DetailModal;
    }
    TopOwner::Page
}

/// 非客户区命中：边框带 → 窗口按钮 → 标题带 → 客户区，返回 `HT*` 码。
///
/// 边框带排在按钮之前：三颗按钮画到窗口右沿，右上角那一格本来归缩放与贴角，
/// 让按钮先吃就等于把角弄死（看得见却拖不动，原生标题条时代是系统给的优先级）。
/// 顺序写在这一个纯函数里，屏上能不能拖动能在单测里算出来。
pub(crate) fn nc_hit_code(zoomed: bool, cw: f32, ch: f32, bx: f32, by: f32, x: f32, y: f32) -> u32 {
    if !zoomed {
        let (left, right) = (x < bx, x >= cw - bx);
        let (top, bottom) = (y < by, y >= ch - by);
        let code = match (left, right, top, bottom) {
            (true, _, true, _) => HTTOPLEFT,
            (_, true, true, _) => HTTOPRIGHT,
            (true, _, _, true) => HTBOTTOMLEFT,
            (_, true, _, true) => HTBOTTOMRIGHT,
            (true, _, _, _) => HTLEFT,
            (_, true, _, _) => HTRIGHT,
            (_, _, true, _) => HTTOP,
            (_, _, _, true) => HTBOTTOM,
            _ => HTCLIENT,
        };
        if code != HTCLIENT {
            return code;
        }
    }
    // 三颗窗口按钮必须回 HTCLIENT 才收得到 WM_LBUTTONDOWN（悬停底色与点击都在客户区那套里）。
    if win_button_at(cw, x, y).is_some() {
        return HTCLIENT;
    }
    // 标题带 = 拖窗、双击最大化、贴边分屏，全交给系统的非客户区逻辑。
    if y < TITLEBAR_H {
        return HTCAPTION;
    }
    HTCLIENT
}

/// 周期药丸的位置：画图与命中测试共用。
pub(crate) fn period_pills() -> [(i64, D2D_RECT_F); 6] {
    let mut out = [(0i64, rect(0.0, 0.0, 0.0, 0.0)); 6];
    for (i, (p, _)) in PERIODS.iter().enumerate() {
        out[i] = (*p, rect(16.0 + 66.0 + i as f32 * 60.0, 48.0, 54.0, 26.0));
    }
    out
}

/// 全局周期药丸只在真正读它的页面上出现。
///
/// 排行、活跃分析与看板都读当前周期；插件/设置/剪贴板页根本没有周期数据。
/// 把它们也画出来，点下去只会让这一排高亮、页面数字一动不动。
pub(crate) fn period_pills_visible(view: usize) -> bool {
    matches!(view, V_BOARD..=V_ANALYTICS)
}

/// 键盘焦点表里该出现的周期药丸：画与点击都不接的页面，焦点也不许停过去。
///
/// 只按 `period_pills()` 铺满整排会让剪贴板/插件/设置三页的 Tab 先经过 6 个空白格：
/// 焦点框浮在没画药丸的位置，Enter 也没有去处 —— 正是 `kbd_items` 注释要挡的假反馈。
pub(crate) fn nav_period_pills(view: usize) -> Vec<(i64, D2D_RECT_F)> {
    if period_pills_visible(view) {
        period_pills().to_vec()
    } else {
        Vec::new()
    }
}

/// 第 4 个页签上该画哪一张。
///
/// 三张共用一个页签（清单 / 视图 / 详情），而"画哪一张"与"点哪儿有用"必须读同一份判断：
/// 各写一套的症状是屏上画着详情、点击却按清单走（本仓在"画在 A、命中在 B"上踩过好几次）。
#[derive(Clone, Copy, Debug)]
pub(crate) enum PluginPage<'a> {
    /// 某个插件的视图（VM 交回的控件）
    View(&'a str, &'a focusflow_core::ui_model::PluginView),
    /// 某一格的详情；行取自清单，找不到就退回清单
    Detail(&'a PluginRow),
    List,
}

/// 视图 > 详情 > 清单。
///
/// 详情那一格按 **stem** 找回行：那一行若已经从清单里消失（文件被删/改名），
/// 就画清单 —— 否则屏上会停在一张再也退不出去的页上（它的「返回」不会出现，
/// 因为清单里已经没有它）。
pub(crate) fn plugin_page_of<'a>(
    view: Option<(&'a str, &'a focusflow_core::ui_model::PluginView)>,
    detail: Option<&'a str>,
    rows: &'a [PluginRow],
) -> PluginPage<'a> {
    if let Some((name, view)) = view {
        return PluginPage::View(name, view);
    }
    if let Some(stem) = detail {
        if let Some(row) = rows.iter().find(|r| r.stem == stem) {
            return PluginPage::Detail(row);
        }
    }
    PluginPage::List
}

#[allow(clippy::too_many_arguments)] // 主区各视图共用这一个入口：拆开传会在每个调用点重排一遍同样的参数
pub(crate) fn draw_screen(
    p: &P<'_>,
    w: f32,
    h: f32,
    snap: &Snapshot,
    // 剪贴板管理页的状态（列表/模式/多选都在这一份里）
    clip: &clipboard_page::ClipPage,
    vs: ViewState,
    detail: Option<&DetailView>,
    status: Option<&str>,
    busy: bool,
    filter: &str,
    plugins: &[PluginRow],
    panel_entries: &[focusflow_core::panels::PanelEntry],
    plugin_err: Option<&str>,
    // 详情页开着时的那一格（按 stem 找行；找不到就退回清单）
    plugin_detail: Option<&str>,
    plugin_detail_source: Option<&str>,
    plugin_detail_installed: bool,
    uninstall: Option<&UninstallPrompt>,
    cleanup_confirm: bool,
    // 「清理 90 天前截图…」的预演结果（`Some` = 确认框开着，里面带着将删张数与字节）。
    shot_cleanup: Option<&ShotCleanupPlan>,
    // 「从备份恢复…」的预演结果（Some = 确认框开着）。
    restore_confirm: Option<&RestorePlan>,
    plugin_view: Option<(&str, &focusflow_core::ui_model::PluginView)>,
    pv_scroll: i32,
    pv_select: Option<&PvSelect>,
    pv_modal: Option<&str>,
    // 插件表格各分组当前选中的记录 id（选中行高亮与 `sel` 按钮都读它）。
    plugin_sel: &HashMap<String, Vec<String>>,
    // 画的时候顺手记下"指针压着哪个被截断的格子"：提示框与右键复制同源。
    tip: &mut Option<(String, D2D_RECT_F)>,
    // 应用归类菜单（F-3）：开着时压在正文上，点哪一项由点击分发读同一份几何。
    cat_menu: Option<&CatMenu>,
) {
    let m = 16.0;

    // --- 顶栏 ---
    p.text("FocusFlow", rect(m, 8.0, 160.0, 30.0), &p.fmt.h1, &p.br.fg);
    p.text(
        "效率追踪器",
        rect(m + 112.0, 18.0, 120.0, 20.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    // 右上角三颗窗口按钮（标题栏就是这一条：原生标题条已经拆掉了）。
    draw_window_buttons(p, w, vs);
    // 插件页的回执（安装 / 卸载 / 动作失败）只写在 `status` 里，而那一页的正文没有
    // 画它的地方 —— 从前坏包点下去、插件动作抛错都表现成"点了没反应"。
    if let Some((line, warn, r)) = topbar_status_line(vs.view, status, w) {
        let fmt = &p.fmt.caption;
        p.text(
            &p.clip(&line, fmt, r.right - r.left),
            r,
            fmt,
            if warn { &p.br.danger } else { &p.br.muted },
        );
    }

    // --- 周期页签 ---
    if period_pills_visible(vs.view) {
        p.text(
            "统计周期",
            rect(m, 50.0, 60.0, 24.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        for (i, (period, label)) in PERIODS.iter().enumerate() {
            let active = vs.period == *period;
            let r = period_pills()[i].1;
            if active {
                p.round(r, R_CONTROL, &p.br.accent, None);
            } else {
                p.round(r, R_CONTROL, &p.br.card, Some(&p.br.border));
                // 悬停只叠一层淡色：白底、卡片底、主色底上都成立，所以三组药丸共用一个画法。
                if vs.ctl == Some(Ctl::Period(i as u8)) {
                    p.round(r, R_CONTROL, &p.br.hover, None);
                }
            }
            p.text(
                label,
                rect(r.left, r.top, r.right - r.left, r.bottom - r.top),
                &p.fmt.tab,
                if active { &p.br.white } else { &p.br.muted },
            );
        }
    }

    // --- 五张统计卡（真数据）：只在排行与活跃分析页画 ---
    if cards_shown(vs.view) {
        let max_day = snap.max_day.clone().unwrap_or_else(|| ("—".to_string(), 0));
        // 「当前速度」有三种状态：没开采集（只读）、开着但暂停、正在采集。
        // 没数据时不写内部代号，也不留一个看起来只是暂时没数的空位。
        let (speed_value, speed_sub) = if !vs.collector_on {
            ("—".to_string(), "本端只读 · 未接采集".to_string())
        } else if vs.collector_paused {
            ("—".to_string(), "采集已暂停".to_string())
        } else {
            (
                thousands(vs.cpm.max(0) as u64),
                "次/分 · 近 60 秒".to_string(),
            )
        };
        let cards: Vec<(String, String, String, Option<String>)> = vec![
            (
                "今日活跃".into(),
                thousands(snap.today.max(0) as u64),
                kinds_sub(snap),
                None,
            ),
            ("当前速度".into(), speed_value, speed_sub, None),
            // 只有「总计」卡挂「较上期」：它数的就是当前周期那一段，涨跌说的是同一件事；
            // 「日均」在有限窗口里与它同乘同除，同样的百分比画两遍只是噪音。
            (
                "总计".into(),
                thousands(snap.period_total.max(0) as u64),
                if snap.period == 0 {
                    "全部历史".into()
                } else {
                    "当前周期".into()
                },
                compare_text(snap.compare.as_ref()),
            ),
            (
                "日均".into(),
                thousands(snap.avg.max(0) as u64),
                avg_sub(snap),
                None,
            ),
            (
                "最高单日".into(),
                thousands(max_day.1.max(0) as u64),
                max_day.0.clone(),
                None,
            ),
        ];
        let gap = 10.0;
        let cw = (w - m * 2.0 - gap * 4.0) / 5.0;
        for (i, (label, value, sub, compare)) in cards.iter().enumerate() {
            let cx = m + i as f32 * (cw + gap);
            let r = rect(cx, STATS_CARD_TOP, cw, STATS_CARD_H);
            p.card(r, R_CARD);
            p.text(
                label,
                rect(cx + 12.0, r.top + 10.0, cw - 24.0, 16.0),
                &p.fmt.caption,
                &p.br.muted,
            );
            // 「较上期」与标题同一行、右对齐：它是个二级读数，不该跟主数字抢位置；
            // 预算按标题实测宽度扣掉，两个都带长度上界（本仓那句动态文本的老规矩）。
            if let Some(c) = compare {
                let label_w = p.measure(label, &p.fmt.caption).unwrap_or(0.0);
                let budget = cw - 24.0 - label_w - 8.0;
                if budget > 0.0 {
                    let c = p.clip(c, &p.fmt.caption, budget);
                    p.text(
                        &c,
                        rect(cx + 12.0, r.top + 10.0, cw - 24.0, 16.0),
                        &p.fmt.caption_right,
                        &p.br.muted,
                    );
                }
            }
            // 主数字与下面那行副标题同一条尺子：都是 `NO_WRAP` 的 DrawText，窗口拖窄时不会
            // 自己省略，而是照画到隔壁那张卡上（本仓那句"动态文本必须自己带长度上界"）。
            // 看板那四格 KPI 一直是这么夹的，这五张卡的主数字从前漏了 —— 数字是这一屏里
            // 唯一能长到十几位的东西（`thousands` 带千分位逗号）。预算与画它的矩形取同一个
            // 宽度表达式 `cw - 24.0`，两处不许各写各的数。
            p.text(
                &p.clip(value, &p.fmt.value, cw - 24.0),
                rect(cx + 12.0, r.top + 26.0, cw - 24.0, 30.0),
                &p.fmt.value,
                &p.br.fg,
            );
            if !sub.is_empty() {
                // 卡片下面那一行同样是 `NO_WRAP` 的 DrawText：窗口拖窄时它不会自己省略，
                // 而是照画到卡外（本仓那句"动态文本必须自己带长度上界"）。预算与画它的
                // 矩形取同一个宽度表达式 `cw - 24.0`，两处不许各写各的数。
                let sub = p.clip(sub, &p.fmt.caption, cw - 24.0);
                p.text(
                    &sub,
                    rect(cx + 12.0, r.top + 58.0, cw - 24.0, 16.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
            }
        }
    }

    // --- 视图页签 ---
    for (view, r) in visible_tabs(vs.board_on) {
        let label = VIEWS[view];
        let active = vs.view == view;
        let hot = vs.ctl == Some(Ctl::ViewTab(view as u8));
        p.text(
            label,
            rect(r.left, r.top, r.right - r.left, r.bottom - r.top),
            &p.fmt.body,
            if active || hot { &p.br.fg } else { &p.br.muted },
        );
        if active || hot {
            // 下划线跟着文字走：固定 52px 时，"设置"（两个字）和"键鼠排行"（四个字）
            // 下面挂的是同一条线，看着像随手画的。量不出来就退回旧值。
            let tw = p
                .measure(label, &p.fmt.body)
                .unwrap_or(52.0)
                .clamp(24.0, r.right - r.left);
            p.round(
                rect(r.left, r.bottom + 2.0, tw, 2.0),
                R_MICRO,
                if active { &p.br.accent } else { &p.br.grid },
                None,
            );
        }
    }

    match vs.view {
        V_BOARD => draw_board_page(p, w, h, snap, vs),
        V_KEYS..=V_DEVICES => draw_dashboard(p, w, h, snap, vs, tip),
        V_ANALYTICS => draw_analytics(p, w, h, snap, vs),
        // 视图 > 详情 > 清单，判断只有一份（[`plugin_page_of`]）。
        V_PLUGINS => match plugin_page_of(plugin_view, plugin_detail, plugins) {
            PluginPage::View(name, view) => {
                draw_plugin_view(p, w, h, name, view, pv_scroll, plugin_sel, vs, tip);
            }
            PluginPage::Detail(row) => {
                let detail = focusflow_core::plugins::plugin_health::detail_for(&row.stem);
                draw_plugin_detail(
                    p,
                    w,
                    h,
                    row,
                    plugin_detail_source,
                    plugin_detail_installed,
                    &detail,
                );
            }
            PluginPage::List => draw_plugins(p, w, h, panel_entries, plugins, plugin_err, vs, tip),
        },
        V_SETTINGS => draw_settings(p, w, h, snap, vs, status, busy, filter),
        V_CLIPBOARD => draw_clipboard_page(p, w, h, clip, vs),
        v => draw_placeholder(p, w, h, v),
    }

    // 插件弹窗/下拉压在正文上面：弹窗先画，下拉再压在弹窗上面（模态里的 select 要用）。
    if let Some((name, view)) = plugin_view {
        if let Some(m) = find_modal(view, pv_modal) {
            draw_plugin_modal(p, w, h, &m);
        }
        if let Some(sel) = pv_select.filter(|s| s.plugin == name) {
            draw_select_menu(p, w, h, sel);
        }
    }

    // 卸载确认框也压在正文上：它开着时点击只认那三颗按钮。
    if let Some(prompt) = uninstall {
        draw_uninstall_prompt(p, w, h, prompt);
    }
    if cleanup_confirm {
        draw_cleanup_prompt(p, w, h);
    }
    if let Some(plan) = shot_cleanup {
        draw_shot_cleanup_prompt(p, w, h, plan);
    }
    if let Some(plan) = restore_confirm {
        draw_restore_prompt(p, w, h, plan);
    }
    if let Some(menu) = cat_menu {
        draw_cat_menu(p, w, h, menu);
    }

    // 模态最后画：它压在所有东西上面。三页各自一份画法，位移与遮罩共用。
    if let Some(d) = detail {
        match d {
            DetailView::Device(d) => draw_detail(p, w, h, d),
            DetailView::App(a) => draw_app_detail(p, w, h, a),
            DetailView::Day(d) => draw_day_detail(p, w, h, d),
        }
    }
    // 键盘焦点框压在最上面：两圈 1px 叠成 2px，比单线在浅色底上更看得见。
    if let Some(r) = vs.kbd_focus {
        stroke_rect(
            p,
            rect(
                r.left - 2.0,
                r.top - 2.0,
                r.right - r.left + 4.0,
                r.bottom - r.top + 4.0,
            ),
            &p.br.accent,
        );
        stroke_rect(p, r, &p.br.accent);
    }
    if let Some((text, cell)) = tip.as_ref() {
        draw_tooltip(p, w, h, *cell, text);
    }
}

/// 这一格被截断、指针又正好压在上面时，把它记成这一帧的 tooltip 候选。
pub(crate) fn note_tooltip(
    tip: &mut Option<(String, D2D_RECT_F)>,
    vs: ViewState,
    cell: D2D_RECT_F,
    full: &str,
    clipped: bool,
) {
    if clipped && tip.is_none() && vs.tooltip && hit(cell, vs.ptr.0, vs.ptr.1) {
        *tip = Some((full.to_string(), cell));
    }
}

pub(crate) const VIEWS: [&str; 8] = [
    "看板",
    "键鼠排行",
    "应用排行",
    "设备排行",
    "活跃分析",
    "剪贴板",
    "插件管理",
    "设置",
];

/// 屏上从左到右的页签：(视图下标, 矩形)。
///
/// 看板关掉时整格不出现，后面的往前挪 —— 画图、悬停、键盘焦点与点击四个读者
/// 都读这一份；各写一套坐标的症状是"画在 A、命中在 B"。
pub(crate) fn visible_tabs(show_board: bool) -> Vec<(usize, D2D_RECT_F)> {
    let mut out = Vec::with_capacity(8);
    for view in V_BOARD..=V_SETTINGS {
        if view == V_BOARD && !show_board {
            continue;
        }
        let slot = out.len() as f32;
        out.push((view, rect(16.0 + slot * 84.0, TAB_ROW_TOP, 80.0, 26.0)));
    }
    out
}

/// 在可见页签里前后移动并回绕（←/→ 与点击顺序读同一份）。
pub(crate) fn nav_step(view: usize, dir: isize, show_board: bool) -> usize {
    let views: Vec<usize> = visible_tabs(show_board)
        .into_iter()
        .map(|(view, _)| view)
        .collect();
    let at = views.iter().position(|v| *v == view).unwrap_or(0) as isize;
    views[(at + dir).rem_euclid(views.len() as isize) as usize]
}

/// 活跃分析页的子页签（趋势 / 小时 / 星期 / 热力 / 日历 / 节奏 / 专注）。
///
/// 「日历」数的是**近一年**、不跟随顶部周期（其余五张图都跟）：这一条由它自己标题
/// 右边那半句说清，不靠用户猜。「节奏」是 7×24 的星期×小时网格：小时/星期两张图
/// 各自把另一维加总掉了，只有这一张看得出「周三 10 点」这种具体时段。
pub(crate) const ATABS: [&str; 7] = ["趋势", "小时", "星期", "热力", "日历", "节奏", "专注"];

pub(crate) fn atab_tabs() -> [D2D_RECT_F; 7] {
    let mut out = [rect(0.0, 0.0, 0.0, 0.0); 7];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = rect(16.0 + i as f32 * 68.0, 258.0, 64.0, 24.0);
    }
    out
}

/// 排行页：左表。
pub(crate) fn draw_dashboard(
    p: &P<'_>,
    w: f32,
    h: f32,
    snap: &Snapshot,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    let m = 16.0;
    let left = left_card(w, h);
    let right_x = left.right + 12.0;
    let right_w = w - m - right_x;
    let body_h = left.bottom - left.top;

    draw_table(p, left, snap, vs, tip);

    let chart_h = (body_h - 12.0) * 0.55;
    // 排行页右侧那两张小图不接悬停：这一屏的"光标下是什么"归左边那张表（分析页才读
    // `vs.chart_hover`），两处同时亮会给不出"我压的是哪一行"。
    draw_line_chart(p, rect(right_x, left.top, right_w, chart_h), snap, None);
    draw_hourly(
        p,
        rect(
            right_x,
            left.top + chart_h + 12.0,
            right_w,
            body_h - chart_h - 12.0,
        ),
        snap,
        None,
    );
}

/// 活跃分析页的内容区（子页签下面那一大块）。
pub(crate) fn analytics_content(w: f32, h: f32) -> D2D_RECT_F {
    rect(16.0, 292.0, w - 32.0, h - 292.0 - 16.0)
}

/// 每日目标条的位置（分析页顶部）。
pub(crate) fn goal_strip_rect(w: f32) -> D2D_RECT_F {
    rect(16.0, 204.0, w - 32.0, 46.0)
}

/// 柱顶那个数字要占的那一条带头（与下面画数字的 `- 18.0` 同一份）。
pub(crate) const WEEKDAY_VALUE_HEADROOM: f32 = 18.0;
