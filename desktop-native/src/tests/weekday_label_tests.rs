use super::*;

/// 柱顶那个数字必须留在绘图区里：最高的那一根也得给它留出带头。
///
/// 改前的形状：`hh = (v / max) * plot_height(plot)` ⇒ 最高的柱顶到 `plot.top`，数字画在
/// `bar.top - 18` 就落到 `r.top + 36`，而那正是「本栏…没读全 · 数据源：…」那一行的格子
/// （`p.text` 不带裁切 ⇒ 两句直接叠在一起，屏幕上是糊的）。
#[test]
fn the_tallest_weekday_bar_leaves_room_for_its_number() {
    // 现量的绘图区高：卡片 300 − 上边带 54 − 下边带 42
    let plot_h = 204.0;
    assert_eq!(
        weekday_bar_height(plot_h, plot_h, plot_h),
        plot_h - WEEKDAY_VALUE_HEADROOM,
        "最高的那一根必须把带头让出来"
    );
    let hh = weekday_bar_height(1200.0, 1200.0, plot_h);
    assert!(
        plot_h - hh - WEEKDAY_VALUE_HEADROOM >= 0.0,
        "数字的上沿跑到绘图区外面了"
    );
    assert!(
        weekday_bar_height(600.0, 1200.0, plot_h) < hh,
        "柱高该跟着数走"
    );
    assert_eq!(weekday_bar_height(0.0, 1200.0, plot_h), 0.0);
    assert_eq!(weekday_bar_height(5.0, 0.0, plot_h), 0.0, "max 为 0 不许除");
    assert_eq!(
        weekday_bar_height(5.0, 10.0, 18.0),
        0.0,
        "绘图区连带头都不够就不画柱"
    );
}

/// 坏数据里的负数或非有限值不许变成负柱高：旧写法把柱子倒画到绘图区下方，
/// 柱顶数字（`plot.bottom - hh - 18`）也跟着落到星期标签那一行。
#[test]
fn a_negative_or_non_finite_weekday_value_has_no_bar() {
    let plot_h = 204.0;
    for v in [-1.0, -1200.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            weekday_bar_height(v, 1200.0, plot_h),
            0.0,
            "v={v} 应该没有柱高"
        );
    }
    for (max, plot_h) in [
        (f32::NAN, 204.0),
        (f32::INFINITY, 204.0),
        (1200.0, f32::NAN),
        (1200.0, f32::INFINITY),
    ] {
        assert_eq!(
            weekday_bar_height(5.0, max, plot_h),
            0.0,
            "max={max} plot_h={plot_h} 应该没有柱高"
        );
    }
}

/// 纵轴顶格必须不小于最大值：`i64::MAX` 附近旧写法饱和后倒算出更小的顶格。
#[test]
fn the_axis_top_never_falls_below_an_extreme_maximum() {
    for max in [
        i64::MAX,
        i64::MAX - 1,
        i64::MAX - 2,
        i64::MAX - 3,
        i64::MAX - 4,
    ] {
        let top = crate::ui::widgets::axis_top(max);
        assert!(top >= max, "axis_top({max}) = {top} 小于最大值");
        assert!(top >= 4, "axis_top({max}) = {top} 小于最小刻度");
    }
    assert_eq!(crate::ui::widgets::axis_top(0), 4);
    assert_eq!(crate::ui::widgets::axis_top(5), 8);
}

/// 接线守卫：画柱与画数字**两处**都问同一把尺子——少一处就是叠字复发的形状。
#[test]
fn the_weekday_bar_and_its_number_share_one_headroom() {
    // 星期分布已经搬到 `ui/views/analytics.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("lethh=weekday_bar_height(v,max,plot_height(plot));"),
        "星期分布的柱高不再问这把尺子了"
    );
    assert!(
        flat.contains("rect(x,plot.bottom-hh-WEEKDAY_VALUE_HEADROOM,bw,16.0)"),
        "柱顶数字的偏移不再与带头同一份"
    );
}
