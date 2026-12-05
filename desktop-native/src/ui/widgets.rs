//! 通用 UI 绘制/几何助手：O1.1 起从 main.rs 逐步拆出，先搬最底层的 rect/hit。
use crate::{KH_H, KH_W, WEEKDAY_VALUE_HEADROOM};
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
/// 星期分布那一根柱的高度：给柱顶那个数字留出带头。
///
/// 为什么要有这一层：`plot` 从卡片 `r.top + 54` 起，而柱顶的数字画在 `bar.top - 18`。
/// 不留出带头时最高的那一根顶到 `plot.top`，数字就落在 `r.top + 36` —— 那正是
/// 「本栏…没读全 · 数据源：…」那一行的格子（只在有年份读不动时出现），而这个 UI
/// 没有"装不下"这回事：`p.text` 不带裁切，两句直接叠在一起。
/// `max <= 0` / `plot_h <= 0` 交出 0：没有可画的高度就是没有高度，不返回负数。
pub(crate) fn weekday_bar_height(v: f32, max: f32, plot_h: f32) -> f32 {
    if max <= 0.0 || plot_h <= WEEKDAY_VALUE_HEADROOM {
        return 0.0;
    }
    (v / max) * (plot_h - WEEKDAY_VALUE_HEADROOM)
}

/// 版面原点与单位：整块板子等比缩放后居中。
pub(crate) fn heat_geom(r: D2D_RECT_F) -> (f32, f32, f32) {
    let avail_w = (r.right - r.left) - 40.0;
    let avail_h = (r.bottom - r.top) - 104.0;
    let u = (avail_w / KH_W).min(avail_h / KH_H).max(1.0);
    let board_w = KH_W * u;
    let board_h = KH_H * u;
    let ox = r.left + ((r.right - r.left) - board_w) / 2.0;
    let oy = r.top + 64.0 + ((avail_h - board_h) / 2.0).max(0.0);
    (u, ox, oy)
}

/// 纵轴的顶格：**点高与刻度共用这一个分母**（旧前端 `charts.js` 里 `axisTop` 那条规则搬过来）。
/// 取 4 的倍数、不小于最大值、最多只让出 3 —— 五条等距网格线才每一档都念得出整数、
/// 而且步长相等。分母要是分两处（点高一个、刻度一个），刻度就整体比实际低一截。
pub(crate) fn axis_top(max: i64) -> i64 {
    let m = max.max(1);
    (m.saturating_add(3) / 4 * 4).max(4)
}

/// 第 `i` 条网格线对应的次数（0 = 顶格，往下四等分）。顶格是 4 的倍数 ⇒ 每档都是整数。
pub(crate) fn line_tick_value(top: i64, i: usize) -> i64 {
    top - top / 4 * i as i64
}

/// 网格线（与贴在它上面的刻度）的纵坐标：两处必须走这一个函数，
/// 否则"刻度贴在自己的网格线上"这件事只靠两边各写一遍同样的算式碰巧一致。
pub(crate) fn line_grid_y(plot: D2D_RECT_F, i: usize) -> f32 {
    plot.top + plot_height(plot) * i as f32 / 4.0
}

/// 某个次数在绘图区里的纵坐标：与刻度共用 `top` 做分母，从高度反推才回得到原值。
pub(crate) fn line_point_y(plot: D2D_RECT_F, top: i64, value: i64) -> f32 {
    plot.bottom - (value as f64 / top as f64) as f32 * plot_height(plot)
}

/// `kind` 只认 `bar`（大小写与首尾空格都不挑），其它一律按折线画。
///
/// 作者把控件类型写成字符串是本协议里的常态，写错一档的代价不该是"整张图消失"或报错：
/// 折线照样看得出趋势，而这是那一族控件共用的口径（未知控件退化成一行可读的文本，
/// 不是一片空白）。
pub(crate) fn chart_is_bar(kind: &str) -> bool {
    kind.trim().eq_ignore_ascii_case("bar")
}

/// 第 `i` 格的横轴文本该不该标出来（`n` = 点数）。最后一格必标，其余往前每 `step` 格一个。
///
/// 单独一个函数是因为画与测都要问同一件事：按"索引整除"来标会让最后一天有没有文本
/// 取决于点数是不是步长的整数倍 —— 那正是趋势图最需要看的那一天。
pub(crate) fn chart_label_at(n: usize, step: usize, i: usize) -> bool {
    step > 0 && i < n && (n - 1 - i).is_multiple_of(step)
}

/// 第 `j` 个横轴文本画在哪一格。`labels` 与 `points` **尾对齐**（`Widget::Chart` 的
/// 文档就是这么写的）：文本比点少时，缺的是前面那些旧点的文本，而不是把最近几天的
/// 文本挤到最早几格去 —— 后者每个字都对、归属全错，只有数格子才看得出来。
pub(crate) fn chart_label_index(n: usize, len: usize, j: usize) -> usize {
    n.saturating_sub(len) + j
}

/// 横轴文本那一格的矩形：居中在它那个点上方，但**左右都不许越出绘图区**。
///
/// 最右那一格是右对齐画的，从前只把左边夹进绘图区：`cell_w` 上限 90 ⇒ 它的右端
/// 会伸到绘图区外面 45 px（比卡片右边距还宽），被内容区裁剪吃掉最后一个字。
pub(crate) fn chart_label_rect(plot: D2D_RECT_F, cx: f32, cell_w: f32) -> D2D_RECT_F {
    let left = (cx - cell_w / 2.0).clamp(plot.left, (plot.right - cell_w).max(plot.left));
    rect(left, plot.bottom + 4.0, cell_w, 14.0)
}
