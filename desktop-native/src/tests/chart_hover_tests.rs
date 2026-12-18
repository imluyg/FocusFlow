use super::*;

fn plot() -> D2D_RECT_F {
    rect(0.0, 0.0, 100.0, 50.0)
}

#[test]
fn the_line_picks_the_nearest_point_and_nothing_outside() {
    let p = plot();
    // 三个点落在 0 / 50 / 100：这条除法与画线用的是同一个函数。
    assert_eq!(line_point_x(p, 3, 1), 50.0);
    assert_eq!(line_nearest(p, 3, 0.0, 25.0), Some(0));
    assert_eq!(
        line_nearest(p, 3, 49.0, 25.0),
        Some(1),
        "差一点就该归最近那一个"
    );
    assert_eq!(line_nearest(p, 3, 100.0, 25.0), Some(2));
    assert_eq!(line_nearest(p, 3, 50.0, -1.0), None, "绘图区上面不接");
    assert_eq!(line_nearest(p, 3, 50.0, 51.0), None, "绘图区下面不接");
    assert_eq!(line_nearest(p, 3, 101.0, 25.0), None, "右边轴外不接");
    assert_eq!(
        line_nearest(p, 0, 50.0, 25.0),
        None,
        "序列是空的，什么都不能命中"
    );
    // 「今日」那一档只有一个点：落在正中，左右都算它。
    assert_eq!(line_point_x(p, 1, 0), 50.0);
    assert_eq!(line_nearest(p, 1, 10.0, 25.0), Some(0));
}

#[test]
fn the_hourly_bars_answer_and_the_gap_between_them_does_not() {
    let p = plot();
    // 四根柱、空档 3 ⇒ 柱宽 (100 - 3×3) / 4 = 22.75（这一批数都是精确的二进制值）。
    assert_eq!(bar_slot(p, 4, 1, HOURLY_GAP), (25.75, 22.75));
    assert_eq!(slot_nearest(p, 4, HOURLY_GAP, 10.0, 25.0), Some(0));
    assert_eq!(slot_nearest(p, 4, HOURLY_GAP, 30.0, 25.0), Some(1));
    assert_eq!(slot_nearest(p, 4, HOURLY_GAP, 99.0, 25.0), Some(3));
    assert_eq!(
        slot_nearest(p, 4, HOURLY_GAP, 24.0, 25.0),
        None,
        "柱画到 22.75 就停了，24 落在空档里：不许并进左边那根"
    );
    assert_eq!(
        slot_nearest(p, 4, HOURLY_GAP, 50.0, 60.0),
        None,
        "轴下方不接"
    );
    assert_eq!(slot_nearest(p, 0, HOURLY_GAP, 10.0, 25.0), None);
}

#[test]
fn plugin_bars_are_inset_so_edge_bars_stay_inside_the_plot() {
    let p = plot(); // 100 x 50
                    // 5 根：槽宽 20，柱宽 12；内缩 6 后首柱左缘 0、末柱右缘 100。
    let (inner, bw) = plugin_bar_plot(p, 5);
    assert_eq!(bw, 12.0);
    assert_eq!(inner.left, 6.0);
    assert_eq!(inner.right, 94.0);
    assert_eq!(line_point_x(inner, 5, 0) - bw / 2.0, 0.0);
    assert_eq!(line_point_x(inner, 5, 4) + bw / 2.0, 100.0);
    // 只有一根时也不许画成整块墙：柱宽封顶 56，仍居中。
    let (one, bw1) = plugin_bar_plot(p, 1);
    assert_eq!(bw1, 56.0);
    assert_eq!(line_point_x(one, 1, 0), 50.0);
    assert!(line_point_x(one, 1, 0) - bw1 / 2.0 >= p.left);
    assert!(line_point_x(one, 1, 0) + bw1 / 2.0 <= p.right);
    // 空序列不除零，原样交回。
    assert_eq!(plugin_bar_plot(p, 0), (p, 0.0));
}

/// 接线腿：这个下标真的走到了画图那两处，而且每一处"这一屏没有图"的分支都撤了它。
/// 漏撤的那一屏会亮着一格谁都没指的读数 —— 那比没有读数更糟。
#[test]
fn the_hover_state_reaches_the_draw_and_is_reset_wherever_it_cannot_apply() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let to_draw = ["vs.", "chart_hover"].concat();
    assert_eq!(
        prod.matches(to_draw.as_str()).count(),
        4,
        "趋势 / 小时 / 日历 / 节奏四处画图都读这个下标，少一处就是那张图接不上"
    );
    assert_eq!(
        prod.matches(["self.chart_hover = idx"].concat().as_str())
            .count(),
        1,
        "只有一个地方写它（鼠标那一问）"
    );
    assert_eq!(
        prod.matches(["self.chart_hover.", "take()"].concat().as_str())
            .count(),
        3,
        "详情弹窗 / 分析页两个互斥分支 / 其余屏的统一收尾：三处，新增一屏要跟着补"
    );
    assert_eq!(
        prod.matches(["self.chart_hover = None"].concat().as_str())
            .count(),
        3,
        "换视图、换子页签、换周期这三处必须当场清掉"
    );
}
