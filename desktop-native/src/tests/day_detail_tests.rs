//! 单日详情弹窗：几何、标题/摘要那两句话，以及「日历格子 → 弹窗」这条接线。
//!
//! 与设备/应用详情同一套口径：画与命中读同一个矩形，弹窗开着只认弹窗。这里钉的是
//! 单日这一页自己的三件事 —— 弹窗在 1200×860 与 960×480 两档都放得下、日期/星期
//! 只在解析得了时才念、点击与悬停走同一份日历几何。

use super::*;
use focusflow_core::db::queries::DayDetail;

fn sample() -> DayDetail {
    DayDetail {
        date: "2026-10-26".to_string(),
        total: 100,
        seconds: 3660,
        pending: 0,
        mouse_total: 20,
        keyboard_total: 40,
        key_total: 60,
        keys: Vec::new(),
        apps: Vec::new(),
        app_total: 0,
        hourly: vec![0i64; 24],
        unreadable: Vec::new(),
    }
}

/// 8 与 6 两个倍率都要放得下：960×480 是窗口下限，弹窗 640×440 不能画出客户区。
#[test]
fn the_day_dialog_fits_the_window_at_both_sizes() {
    for (w, h) in [(1200.0_f32, 860.0_f32), (960.0, 480.0)] {
        let (dialog, close) = day_detail_rects(w, h);
        assert!(dialog.left >= 19.0 && dialog.top >= 19.0);
        assert!(dialog.right <= w - 19.0 && dialog.bottom <= h - 19.0);
        assert!(dialog.right > dialog.left && dialog.bottom > dialog.top);
        assert!(close.left > dialog.left && close.right < dialog.right);
        assert!(close.top > dialog.top && close.bottom < dialog.bottom);

        let d = DetailView::Day(sample());
        let (same, same_close) = d.rects(w, h);
        assert_eq!(same, dialog, "画与命中共用 day_detail_rects");
        assert_eq!(same_close, close);
    }
}

/// 标题：日期 + 星期几；解析不了时只念原串 + 破折号，不许拿“周一”顶替。
#[test]
fn the_day_title_names_the_weekday_only_when_the_date_parses() {
    let d = sample();
    assert_eq!(day_title(&d), "2026-10-26 · 周一");
    let mut bad = sample();
    bad.date = "not-a-date".to_string();
    assert_eq!(day_title(&bad), "not-a-date · —");
}

/// 摘要那一句：次数、活跃时长与“其中 鼠标/键盘”。键盘侧用“其中”，不暗示两侧相加
/// 等于 total（键名榜只汇总已落库的键名行，两者本来就会差一截）。
#[test]
fn the_metric_line_says_what_the_two_sides_are() {
    let d = sample();
    assert_eq!(
        day_metric_line(&d),
        "共 100 次 · 活跃 1.0h · 其中 鼠标 20 / 键盘 40"
    );
}

/// 接线：日历格子点下去真的开单日详情，且点击/悬停/画读同一份 calendar_geom。
#[test]
fn the_calendar_cell_opens_the_day_page() {
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("DetailView::Day(d) => draw_day_detail(p, w, h, d)"),
        "单日详情没接到 draw_screen 上"
    );
    assert!(
        prod.contains("self.open_day_detail(hwnd, &date)"),
        "日历格子点下去没有开单日详情"
    );
    let click = include_str!("../app_click.rs").replace("\r\n", "\n");
    assert!(
        click.contains("calendar_geom(card, n, calendar_first_offset(n, local_weekday()))"),
        "点击必须读画图那一份 calendar_geom"
    );
    let misc = include_str!("../app_misc.rs").replace("\r\n", "\n");
    assert!(
        misc.contains("calendar_geom(card, n, calendar_first_offset(n, local_weekday()))"),
        "悬停与点击必须读同一份几何（少一处就会点到隔壁那一天）"
    );
}
