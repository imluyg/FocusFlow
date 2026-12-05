//! 通用 UI 绘制/几何助手：O1.1 起从 main.rs 逐步拆出，先搬最底层的 rect/hit。
use windows::Win32::Graphics::Direct2D::Common::*;

pub(crate) fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

pub(crate) fn hit(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// 趋势图第 `i` 个点的横坐标。只有一个点时落在绘图区正中 —— 除零之外没有第二种口径，
/// 画线的除法、命中测试的除法与那条"最近点"的取整共用这一个函数。
pub(crate) fn line_point_x(plot: D2D_RECT_F, n: usize, i: usize) -> f32 {
    if n < 2 {
        return plot.left + plot_width(plot) / 2.0;
    }
    plot.left + (i as f32 / (n - 1) as f32) * plot_width(plot)
}

/// 小时图的绘图区。
pub(crate) fn hourly_plot(card: D2D_RECT_F) -> D2D_RECT_F {
    let pad = 12.0;
    rect(
        card.left + pad,
        card.top + 42.0,
        (card.right - card.left) - pad * 2.0,
        (card.bottom - card.top) - 62.0,
    )
}

/// 小时图柱与柱之间的空档（逻辑像素）：画柱与命中测试都读这一份，不许两边各写一个数。
pub(crate) const HOURLY_GAP: f32 = 3.0;

/// 等宽柱排的柱位：第 `i` 根的 `(x, 宽)`，柱宽由根数与空档导出 ——
/// 画柱与命中测试走的是同一句除法。
pub(crate) fn bar_slot(plot: D2D_RECT_F, n: usize, i: usize, gap: f32) -> (f32, f32) {
    let n = n.max(1);
    let bw = ((plot_width(plot) - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
    (plot.left + i as f32 * (bw + gap), bw)
}

/// 小时图的柱位（那一排 24 根）。
pub(crate) fn hourly_bar_slot(plot: D2D_RECT_F, n: usize, i: usize) -> (f32, f32) {
    bar_slot(plot, n, i, HOURLY_GAP)
}

/// 光标落在绘图区里时命中的那一根柱；**柱与柱之间的空档算没命中** ——
/// 只按取整反推下标的话，空档会被并进左边那根，"未命中"这一半就再也测不出来了。
pub(crate) fn slot_nearest(plot: D2D_RECT_F, n: usize, gap: f32, x: f32, y: f32) -> Option<usize> {
    if n == 0 || y < plot.top || y > plot.bottom || x < plot.left || x > plot.right {
        return None;
    }
    let i = ((x - plot.left) / (bar_slot(plot, n, 0, gap).1 + gap)).floor();
    if i < 0.0 || i as usize >= n {
        return None;
    }
    let (x0, bw) = bar_slot(plot, n, i as usize, gap);
    if x > x0 + bw {
        return None;
    }
    Some(i as usize)
}

/// 光标落在绘图区里时，横坐标最近的那个点；区外不算命中。
pub(crate) fn line_nearest(plot: D2D_RECT_F, n: usize, x: f32, y: f32) -> Option<usize> {
    if n == 0 || y < plot.top || y > plot.bottom || x < plot.left || x > plot.right {
        return None;
    }
    if n < 2 {
        return Some(0);
    }
    let t = (x - plot.left) / plot_width(plot);
    let i = (t * (n - 1) as f32).round();
    Some(i.clamp(0.0, (n - 1) as f32) as usize)
}

pub(crate) fn plot_width(r: D2D_RECT_F) -> f32 {
    r.right - r.left
}
pub(crate) fn plot_height(r: D2D_RECT_F) -> f32 {
    r.bottom - r.top
}
