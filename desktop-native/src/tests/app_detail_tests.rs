use super::*;

fn app() -> focusflow_core::db::AppDetail {
    focusflow_core::db::AppDetail {
        name: "编辑器".to_string(),
        today: 600,
        week: 1800,
        month: 4800,
        all: 9000,
        period: 7,
        period_seconds: 1800,
        period_total: 3600,
        rank: 2,
        app_count: 5,
        active_days: 4,
        avg_per_active_day: 2250.0,
        first_date: "2026-01-02".to_string(),
        last_date: "2026-03-04".to_string(),
        trend: vec![("2026-03-04".to_string(), 600); 30],
        unreadable: Vec::new(),
    }
}

/// 时长写法与应用排行/KPI 同一把尺子：这条一改，同一个 5400 秒会在两屏上是两种写法。
#[test]
fn app_duration_uses_the_same_ruler_as_the_boards() {
    assert_eq!(app_duration(0), "0m");
    assert_eq!(app_duration(30), "<1m", "不足一分钟不许念成 0");
    assert_eq!(app_duration(90), "1m");
    assert_eq!(app_duration(5400), "1.5h");
    assert_eq!(app_duration(-5), "0m", "坏值不许印出负时长");
}

/// 应用详情那份几何：比设备详情矮（没有键名明细表）、始终在窗口里，矮屏按 h-40 收。
#[test]
fn the_app_modal_is_smaller_and_stays_inside_the_window() {
    let (d, c) = app_detail_rects(1200.0, 860.0);
    assert!(d.left >= 0.0 && d.top >= 0.0 && d.right <= 1200.0 && d.bottom <= 860.0);
    assert!((d.bottom - d.top - 470.0).abs() < 0.01, "默认高度 470");
    assert!(
        c.left >= d.left && c.right <= d.right && c.top >= d.top && c.bottom <= d.bottom,
        "关闭按钮要在对话框里"
    );
    let (dd, _) = detail_rects(1200.0, 860.0);
    assert!(
        d.bottom - d.top < dd.bottom - dd.top,
        "应用详情没有键名明细表，必须比设备详情矮"
    );
    let (tiny, tc) = app_detail_rects(1000.0, 300.0);
    assert!(
        (tiny.bottom - tiny.top - 260.0).abs() < 0.01,
        "矮屏按 h-40 收"
    );
    assert!(tc.bottom <= tiny.bottom, "收矮之后关闭按钮不许掉出去");
    assert!(tiny.left >= 0.0 && tiny.right <= 1000.0);
}

/// 模态位里那一页自己决定用哪份矩形：点击命中与画图都从 `DetailView::rects` 拿，
/// 两页各写一套就会"画在 A、点在 B"。
#[test]
fn the_modal_rects_follow_the_page_it_holds() {
    let view = DetailView::App(app());
    let (d, c) = view.rects(1200.0, 860.0);
    let (want, want_close) = app_detail_rects(1200.0, 860.0);
    assert_eq!(
        (d.left, d.top, d.right, d.bottom),
        (want.left, want.top, want.right, want.bottom)
    );
    assert_eq!(
        (c.left, c.top, c.right, c.bottom),
        (
            want_close.left,
            want_close.top,
            want_close.right,
            want_close.bottom
        )
    );
}

/// 接线：应用榜点行开应用详情、设备榜点行开设备详情；改名/还原那两颗按钮只属于设备页。
#[test]
fn clicking_an_app_row_opens_the_app_modal() {
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("V_APPS => self.open_app_detail(hwnd, idx),"),
        "应用页那一条没接上（点行只会选中）"
    );
    assert!(
        prod.contains("V_DEVICES => self.open_detail(hwnd, idx),"),
        "设备页那一条被改坏了"
    );
    assert!(
        prod.contains("if self.view == V_DEVICES {"),
        "改名/还原按钮必须只在设备页接：应用页同一块矩形是「占比」列"
    );
    assert!(
        prod.contains("self.detail = Some(DetailView::App("),
        "应用详情没有进那个共用的模态位"
    );
    assert!(
        prod.contains("DetailView::App(a) => draw_app_detail(p, w, h, a)"),
        "模态最后那一步没给应用详情分派画法"
    );
    assert!(
        prod.contains("let (dialog, close) = d.rects(w, h);"),
        "点击命中又自己挑了一套矩形（必须走 `DetailView::rects`）"
    );
}

/// 应用详情只说它有数的东西：没有键名明细表，口径那半句必须点明与「活跃时长」同源。
#[test]
fn the_app_modal_only_promises_numbers_it_read() {
    let sub = app_detail_sub();
    assert!(
        sub.contains("活跃时长"),
        "口径要指到用户能对照的那一格: {sub}"
    );
    assert!(sub.contains("60 秒"), "连续的判据要写出来: {sub}");

    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("pub(crate) fn draw_app_detail(")
        .expect("draw_app_detail 找不到了");
    let body: String = prod[at..]
        .lines()
        .take_while(|l| *l != "}")
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 今日 / 近 7 天 / 近 30 天 / 全部 / 当期 / 活跃日均：六处时长都要走同一个写法。
    assert_eq!(
        body.matches("app_duration(").count(),
        6,
        "这四个窗口、当期与活跃日均都要走同一个时长写法"
    );
    assert!(
        body.contains("share_text(d.period_seconds, d.period_total)"),
        "占比的分母必须是自己那一趟的应用总时长"
    );
    assert!(
        !body.contains("键名明细"),
        "应用维度没有键名明细，这一页不该出现那张表"
    );
    assert!(
        body.contains("没读上来"),
        "这一轮没读全时必须当面说，不能把下界当答案"
    );
}

/// 详情弹窗打开时右键不能开出一份被遮住的归类菜单：那份菜单会偷走下一次左键。
#[test]
fn an_open_detail_blocks_the_hidden_category_menu() {
    let allowed = crate::app_click::cat_menu_allowed;
    assert!(allowed(V_APPS, false), "应用页无模态时归类菜单照常可用");
    assert!(!allowed(V_APPS, true), "详情打开后不能再开归类菜单");
    assert!(!allowed(V_DEVICES, false), "归类菜单只属于应用页");
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("if !cat_menu_allowed(self.view, self.detail.is_some()) {"),
        "open_cat_menu 没有把详情模态挡在入口"
    );
    let at = prod
        .find("pub(crate) fn open_app_detail(&mut self, hwnd: HWND, idx: usize) {")
        .expect("open_app_detail 不见了");
    let body = &prod[at..at + prod[at..].find("\n    }").expect("open_app_detail 没收尾")];
    assert!(
        body.contains("self.cat_menu = None;"),
        "打开应用详情时没有清掉可能残留的归类菜单状态"
    );
}

/// 任何弹层开着时，点在其后的滚动条滑块必须按弹层语义处理（点框外取消/关下拉），
/// 不能直接拖底层列表。守卫要早于 scroll_geom/滑块命中。
#[test]
fn a_modal_or_dropdown_blocks_scroll_drag_before_the_thumb_hit() {
    let blocked = crate::app_input::scroll_drag_is_blocked;
    assert!(
        !blocked(false, false, false, false, false, false, false),
        "没有弹层时滑块拖动必须照常可用"
    );
    for i in 0..7 {
        let mut flags = [false; 7];
        flags[i] = true;
        assert!(
            blocked(flags[0], flags[1], flags[2], flags[3], flags[4], flags[5], flags[6]),
            "第 {i} 种弹层必须挡住滚动条拖动"
        );
    }
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("pub(crate) fn begin_scroll_drag(&mut self, hwnd: HWND, px: f32, py: f32)")
        .expect("begin_scroll_drag 不见了");
    let body = &prod[at..at
        + prod[at..]
            .find("\n    }")
            .expect("begin_scroll_drag 没收尾")];
    let guard = body
        .find("scroll_drag_is_blocked(")
        .expect("begin_scroll_drag 没查弹层状态");
    let hit_thumb = body
        .find("self.scroll_geom(")
        .expect("滚动条几何不在这条路径上");
    assert!(
        guard < hit_thumb,
        "必须先判弹层再看滚动条：看到了滑块就已经晚了"
    );
}
