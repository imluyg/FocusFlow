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
