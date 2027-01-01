//! 通用 UI 绘制/几何助手：O1.1 起从 main.rs 逐步拆出，先搬最底层的 rect/hit。
use crate::{
    win_buttons, Ctl, ViewState, GAP_NOTE_YEARS, KH_H, KH_W, P, PV_TABLE_MAX_ROWS, R_CONTROL,
    WEEKDAY_VALUE_HEADROOM, WIN_BTN_H, WIN_BTN_W,
};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;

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

/// 插件柱状图的内缩绘图区与柱宽：两端柱子不许伸出绘图区（柱心在 `inner` 的端点，
/// 一半柱宽由内缩量让出来）。槽位太少时旧画法把 60% 槽宽当柱宽，首尾会压到纵轴数字
/// 上、末根还会被卡边截掉；这里同时给柱宽设上限，少点时是清楚的柱，不是一整块色墙。
pub(crate) fn plugin_bar_plot(plot: D2D_RECT_F, n: usize) -> (D2D_RECT_F, f32) {
    if n == 0 {
        return (plot, 0.0);
    }
    let usable = plot_width(plot).max(0.0);
    let bw = ((usable / n as f32) * 0.6).clamp(2.0, 56.0).min(usable);
    let inner = rect(
        plot.left + bw / 2.0,
        plot.top,
        (usable - bw).max(0.0),
        plot_height(plot),
    );
    (inner, bw)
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
    // 负数/非有限值同样交出 0：坏库里一天的 count < 0 会让某星期聚合为负，
    // 旧写法把柱子倒画到绘图区下方、柱顶数字压到星期标签上；
    // `max`/`plot_h` 非有限时“<=”比较也为假，会算出 NaN 继续传给 D2D。
    if !v.is_finite()
        || v <= 0.0
        || !max.is_finite()
        || max <= 0.0
        || !plot_h.is_finite()
        || plot_h <= WEEKDAY_VALUE_HEADROOM
    {
        return 0.0;
    }
    (v / max).clamp(0.0, 1.0) * (plot_h - WEEKDAY_VALUE_HEADROOM)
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
/// 唯一例外是 `i64::MAX` 附近：可表示范围内没有更大的 4 的倍数，此时返回 `max` 本身，
/// “不小于最大值”优先于“4 的倍数”。
pub(crate) fn axis_top(max: i64) -> i64 {
    let m = max.max(1);
    // `saturating_add(3)` 在 m 接近 i64::MAX 时饱和成 i64::MAX，
    // `/4*4` 后得到 i64::MAX-3 < m，“顶格不小于最大值”的约定就被打破了。
    // 上溢时 m 本身已经大于任何正常的四舍五入结果，直接拿它当顶格。
    match m.checked_add(3) {
        Some(rounded) => (rounded / 4 * 4).max(4),
        None => m,
    }
}

/// 第 `i` 条网格线对应的次数（0 = 顶格，往下四等分）。正常时顶格是 4 的倍数 ⇒ 每档都是整数；
/// 仅 `axis_top` 的极端上溢回退（顶格 = `max` 本身）末档可能不是 0。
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
/// 文本比点多时同理：多出来的是前面的旧文本，只保留最后 `n` 个；落不进任何点的返回
/// `n`（越界哨兵），由 [`chart_label_at`] 的 `i < n` 滤掉。
pub(crate) fn chart_label_index(n: usize, len: usize, j: usize) -> usize {
    if len <= n {
        return n.saturating_sub(len) + j;
    }
    let extra = len - n;
    if j < extra {
        n
    } else {
        j - extra
    }
}

/// 横轴文本那一格的矩形：居中在它那个点上方，但**左右都不许越出绘图区**。
///
/// 最右那一格是右对齐画的，从前只把左边夹进绘图区：`cell_w` 上限 90 ⇒ 它的右端
/// 会伸到绘图区外面 45 px（比卡片右边距还宽），被内容区裁剪吃掉最后一个字。
pub(crate) fn chart_label_rect(plot: D2D_RECT_F, cx: f32, cell_w: f32) -> D2D_RECT_F {
    let left = (cx - cell_w / 2.0).clamp(plot.left, (plot.right - cell_w).max(plot.left));
    rect(left, plot.bottom + 4.0, cell_w, 14.0)
}
pub(crate) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 三份导出共用的那一句"这一轮没读全"：文件里没这句，拿到导出的人就把下界当成了实测上限。
/// 这里**念全句**（哪一年、哪一栏、为什么），屏上那几格只念到年份 —— 文件没有宽度上限，
/// 而屏幕上是一行不换行的字。同一个判据（`snap.gaps` 是否非空）在两处说两种长度。
pub(crate) fn gap_line(gaps: &[String]) -> String {
    if gaps.is_empty() {
        return String::new();
    }
    format!(
        "注意：{} 条读数没读全，这些数字是下界（{}）",
        gaps.len(),
        gaps.join("；")
    )
}

/// 这一栏缺读的那几个年份，只取屏上念得下的那一小截。
///
/// core 交回的每条长这样 ——「2025 年库每日趋势读不出来: {原因}」（那个形状是它自己的文档
/// 写下的）。冒号后面那截原因不上屏：屏上这几格都是一行，而每一档字体都是 `NO_WRAP`、
/// `DrawText` 又不按传入的矩形裁切（试过给它设 `DWRITE_TRIMMING`，实测仍然照画过去），
/// 于是照抄原因的那句会一路画到隔壁卡上、甚至画出窗口外。原因本身在 error 日志里有。
/// 年份最多念三个，多出来的折成"等 N 年" —— 这句话因此有个上界。
pub(crate) fn gap_years(gaps: &[String], domain: &str) -> String {
    let mine: Vec<&str> = gaps
        .iter()
        .map(String::as_str)
        .filter(|g| g.contains(domain))
        .collect();
    if mine.is_empty() {
        return String::new();
    }
    let named: Vec<String> = mine
        .iter()
        .take(GAP_NOTE_YEARS)
        .map(|g| {
            let head = g.split(" 年库").next().unwrap_or(g);
            if head.is_empty() || !head.chars().all(|c| c.is_ascii_digit()) {
                // 形状对不上（core 改了那句话而没改这里）：念它的前半截，别把这一条吞掉。
                return head.to_string();
            }
            format!("{head} 年")
        })
        .collect();
    let mut s = named.join("、");
    if mine.len() > GAP_NOTE_YEARS {
        s.push_str(&format!(" 等 {} 年", mine.len()));
    }
    s
}

/// 念不全的那一句，供三张图自己那格用：年份由 [`gap_years`] 挑，域名不写第二遍
/// （那一格本身就是那一栏）。
pub(crate) fn gap_note(gaps: &[String], domain: &str) -> String {
    let years = gap_years(gaps, domain);
    if years.is_empty() {
        return String::new();
    }
    format!(" · {years}没读全")
}

/// 左表那一屏的页脚。三件事按"越要紧的越靠前"排：这一栏缺哪几年 → 整屏数字只是下界
/// → 数据源路径。那一格只有一行、装不下时被截掉的是句尾，所以路径必须排在最后 ——
/// 它设置在页与日志里都还有，而前面那句警告没有第二个地方会念。
pub(crate) fn footer_line(data_home: &str, gaps: &[String], lane: &str) -> String {
    if gaps.is_empty() {
        return format!("数据源：{data_home}");
    }
    let lane_years = gap_years(gaps, lane);
    let mine = if lane_years.is_empty() {
        String::new()
    } else {
        format!("本栏{lane_years}没读全 · ")
    };
    format!(
        "{mine}{} 条读数没读全（上面那些数字是下界） · 数据源：{data_home}",
        gaps.len()
    )
}

/// 一张表被截断时，表下面那一句：明说总行数与画出来的行数。
pub(crate) fn table_truncated_note(total_rows: usize) -> String {
    format!(
        "这张表共 {total_rows} 行，只画了前 {} 行（面板没有表格内滚动；要翻页请用 pager）",
        PV_TABLE_MAX_ROWS.min(total_rows)
    )
}

/// 中间省略：留头留尾，中间换成一个 `…`。
///
/// 为什么不砍尾巴：这一行里最要紧的两样是"在说什么事"（句首）与"哪个目录/哪个文件"
/// （路径的**末段**）。砍尾等于把 `…\迁移测试\data` 换成一个看不懂的省略号，而中间那段
/// `E:\mydata\agentdata\code\FocusFlow\.scratch\ab_longpath\Program Files (x86)\` 恰恰是
/// 信息量最低的一截。按字符走，不按字节 —— 中文在 UTF-8 里是三字节，按字节切会切坏字，
/// 而 release 是 `panic = "abort"`。
pub(crate) fn clip_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    // 省略号占一格，剩下的按 6:4 分给头与尾（句首比句尾更需要认得出来）
    let keep = max_chars.saturating_sub(1);
    let head = keep * 6 / 10;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// 这一格宽度**最多**能念多少个字符（按字符，不按字节），按**这一格真正用的那一档字号**
/// 换算，下限是 1。
///
/// 为什么要有这一句：这个 UI 没有"装不下"这回事 —— 每一档字体都是 `NO_WRAP`，而 `DrawText`
/// 不按传进来的矩形裁切。现量在案：把数据根与"已安排搬到"两个路径都换成 114 / 91 个字符，
/// 底部那句「注意：没能搬到 …」一路画到窗口右边界之外，用户看到的是括号都没闭合的半句。
///
/// 一个全角字占多少像素 = 这一档的字号：全中文时一个字吃掉约一个字号宽，路径与英文更窄，
/// 所以按它算出来的预算是保守的 —— 宁可少念几个字，也不会画到隔壁卡上。预算跟着矩形宽度走
/// （不是写死的常数）：窗口能拖窄，写死的数在窄窗口里照样顶出去。
///
/// 为什么下限不能兜到 8：排行页摘要那一格在 960px 窗口下只剩约 84px，8 个全角字要 100px ——
/// 兜底就成了"预算说装得下、屏上画到胶囊底下"。字号也不能借隔壁那档：两档不相等时
/// 这把尺子量的不是这一格。
///
/// ⚠ 这一句只按**字符数**折算，是"全角那一档"的上界：数字与拉丁字母实际只有约半个全角宽，
/// 光靠它会把屏上明明画得下的句子夹成省略号。屏上真装不装得下由 [`crate::hotkey_tray::clip_to_cell`] 实测复核。
pub(crate) fn char_budget_at(rect_w: f32, per_char: f32) -> usize {
    if !rect_w.is_finite() || !per_char.is_finite() || rect_w <= 0.0 || per_char <= 0.0 {
        return 1;
    }
    ((rect_w / per_char).floor() as usize).max(1)
}

/// 底栏那格「N 条」。读失败时列表已被清空、状态行正说着"这一轮没读出来"；
/// 再跟一句「0 条」就是同一屏里的两句自相矛盾的话（与弹窗标题那格同一条尺子）。
pub(crate) fn footer_count(total: usize, load_failed: bool) -> String {
    if load_failed {
        "读不出来".to_string()
    } else {
        format!("{total} 条")
    }
}

/// 一栏「占比」的唯一出处：分子那一行除以**与它同一次读回来的**总数，念成 `NN.N%`。
///
/// 分母由调用方给，而且只许给同源的数：屏上六处占比过去各写各的 `if total > 0 {}`，
/// 于是"分母该用哪一个"这件事在六处各答了一次 —— 其中四处（键名榜、分组榜、两份导出的
/// 键名列、热力板悬停那格）拿的是卡片那个含未落库增量的 `period_total`，而分子是已落库的
/// 榜行。这里把写法收成一处，分母选哪一把尺子就变成每个调用点上明摆着要回答的问题。
/// `total <= 0` 时念 `0.0%`：一个数都没有，就没有"占了百分之几"这回事。
pub(crate) fn share_text(count: i64, total: i64) -> String {
    if total <= 0 {
        return "0.0%".to_string();
    }
    let pct = count.max(0) as f32 * 100.0 / total as f32;
    format!("{pct:.1}%")
}

/// 一格的小提示：全文、贴在那格下面（下面放不下就翻到上面），不越出窗口。
pub(crate) fn draw_tooltip(p: &P<'_>, w: f32, h: f32, anchor: D2D_RECT_F, text: &str) {
    let pad = 8.0;
    let max_w = (w - 32.0).min(460.0);
    let measured = p.measure(text, &p.fmt.caption).unwrap_or(max_w);
    let tw = (measured + pad * 2.0).min(max_w);
    let th = 26.0;
    let mut x = anchor.left;
    if x + tw > w - 12.0 {
        x = (w - 12.0 - tw).max(12.0);
    }
    let mut y = anchor.bottom + 4.0;
    if y + th > h - 12.0 {
        y = (anchor.top - 4.0 - th).max(12.0);
    }
    let r = rect(x, y, tw, th);
    p.overlay_card(r, R_CONTROL);
    p.text(
        &p.clip(text, &p.fmt.caption, tw - pad * 2.0),
        rect(x + pad, y + 4.0, tw - pad * 2.0, 18.0),
        &p.fmt.caption,
        &p.br.fg,
    );
}

/// 1px 方框（最大化/还原图标用）。四边各画一条线，比 `DrawRectangle` 更好控粗细。
pub(crate) fn stroke_rect(p: &P<'_>, r: D2D_RECT_F, b: &ID2D1SolidColorBrush) {
    p.line(r.left, r.top, r.right, r.top, b, 1.0);
    p.line(r.left, r.bottom, r.right, r.bottom, b, 1.0);
    p.line(r.left, r.top, r.left, r.bottom, b, 1.0);
    p.line(r.right, r.top, r.right, r.bottom, b, 1.0);
}

/// 右上角三颗窗口按钮：最小化 / 最大化-还原 / 关闭。
///
/// 关闭键悬停压主色红（Windows 的约定），另外两颗只叠一层淡色；字形一律用细线，
/// 与系统标题栏的笔画粗细接近。最大化时第二颗画"还原"（两个错开的方框）。
pub(crate) fn draw_window_buttons(p: &P<'_>, w: f32, vs: ViewState) {
    for (i, r) in win_buttons(w).iter().enumerate() {
        let hot = vs.ctl == Some(Ctl::WinBtn(i as u8));
        if hot {
            p.fill(
                *r,
                if i == 2 {
                    &p.br.danger
                } else {
                    &p.br.row_hover
                },
            );
        }
        let ink = if hot && i == 2 {
            &p.br.white
        } else {
            &p.br.muted
        };
        let cx = r.left + WIN_BTN_W / 2.0;
        let cy = r.top + WIN_BTN_H / 2.0;
        match i {
            0 => p.line(cx - 5.0, cy, cx + 5.0, cy, ink, 1.0),
            1 => {
                if vs.zoomed {
                    stroke_rect(p, rect(cx - 2.0, cy - 6.0, 8.0, 8.0), ink);
                    stroke_rect(p, rect(cx - 6.0, cy - 2.0, 8.0, 8.0), ink);
                } else {
                    stroke_rect(p, rect(cx - 5.0, cy - 5.0, 10.0, 10.0), ink);
                }
            }
            _ => {
                p.line(cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0, ink, 1.0);
                p.line(cx + 5.0, cy - 5.0, cx - 5.0, cy + 5.0, ink, 1.0);
            }
        }
    }
}

// ===== 活跃日历（分析页第五个子页签）=====
//
// 一年 365 天 × 一天的格子：横着一周一列、竖着一行一个工作日，与 GitHub 的贡献图
// 同一个读法。它数的是**近一年**，不跟顶部那排周期药丸走 —— 所以标题旁边那半句必须
// 自己说清窗口（见 `ui/views/analytics.rs` 的 `draw_calendar`），不然用户会以为
// 切周期没生效。

/// 一周七天的名字，下标 = `num_days_from_monday`（周一 = 0）。
pub(crate) const WEEKDAY_CN: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

/// 今天在星期几（0 = 周一）。日历与悬停两边都要用它，读的是同一个本地时钟。
pub(crate) fn local_weekday() -> usize {
    chrono::Datelike::weekday(&chrono::Local::now()).num_days_from_monday() as usize
}

/// `YYYY-MM-DD` 是星期几（0 = 周一）；解析不了交回 `None`，不拿 0 顶替 ——
/// 那会把"这一天读不出来"画成"它是周一"。
pub(crate) fn calendar_weekday(date: &str) -> Option<usize> {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .map(|d| chrono::Datelike::weekday(&d).num_days_from_monday() as usize)
}

/// 日历第一格前面要留几个空格：这一段序列**结束在今天**，所以反推第一天的星期几。
///
/// 画与命中共用这一份：悬停命中按"格位"反推下标，第一格的对齐一改，两处必须一起动。
pub(crate) fn calendar_first_offset(n: usize, today_weekday: usize) -> usize {
    if n == 0 {
        return 0;
    }
    (today_weekday + 7 - (n - 1) % 7) % 7
}

/// 日历下面那排月度柱至少要这么高才画：矮窗口下先撤柱子、保日历 —— 一列 13 根柱子
/// 挤在 40 px 里读不出任何东西，而日历本身还有用。
pub(crate) const CALENDAR_MONTH_MIN_H: f32 = 80.0;

/// 给定日历网格步距后，底部月度柱**实际**能拿到的高度：与 `draw_calendar` 的
/// legend / 年度小结 / 趋势 / `chart_top` 用的是同一套 y 账。
///
/// `region_h` 是 `calendar_geom` 里从网格顶（`plot.top`）到卡片底内缩 16 的距离。
/// 网格实际高 `7*step - 2`，月度柱顶在 `plot.bottom + 84`，所以
/// `chart_h = region_h - (7*step - 2) - 84 = region_h - 7*step - 82`。
/// 几何里预留 [`CALENDAR_MONTH_MIN_H`] 之前必须用这一把尺子确认柱子真的会画。
pub(crate) fn calendar_month_chart_h(region_h: f32, step: f32) -> f32 {
    region_h - 7.0 * step - 82.0
}

/// 日历网格的几何。**画与命中共用这一份**（与 `heat_geom` / `hourly_plot` 同一个做法）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct CalendarGeom {
    /// 第一格左上角 → 最后一格右下角。悬停只认这一块。
    pub(crate) plot: D2D_RECT_F,
    /// 一格画多大、相邻两格走多远（步距 = 边长 + 2 的缝）。
    pub(crate) cell: f32,
    pub(crate) step: f32,
    /// 列数（一列 = 一周）。
    pub(crate) cols: usize,
    /// 第一格在星期几（0 = 周一）：第一列上面那几个空格。
    pub(crate) offset: usize,
}

/// 日历那一块的格子大小：由卡片自己量出来，窗口拖窄/拖矮时跟着缩，
/// 但一格不小于 3 px（再小就只剩一片糊）、不大于 24 px（一年也铺不满一张宽卡）。
pub(crate) fn calendar_geom(card: D2D_RECT_F, n: usize, offset: usize) -> CalendarGeom {
    // 左边留给「一/三/五/日」；上边留给**标题那一行 + 月份那一行**：
    // 16（上内边距）+ 50 ⇒ 月份标签落在卡片顶边 +66 处，标题（14..34）与右上那句
    // 副标题（16..34）都在它上面 —— 这两处贴太近会叠字，`TOP_H` 就是这条间距的唯一出处。
    // 下边留给图例、年度小结与那排月度柱。这几条与 `draw_calendar` 里画标题/月份/
    // 小结/柱子的 y 是同一套账：改一处要一起改。
    const LABEL_W: f32 = 26.0;
    const TOP_H: f32 = 50.0;
    const FOOT_H: f32 = 64.0;
    let pad = 16.0;
    let n = n.max(1);
    let cols = (offset + n).div_ceil(7).max(1);
    let region_top = card.top + pad + TOP_H;
    let region_h = ((card.bottom - pad) - region_top).max(0.0);
    let avail_w = (card.right - card.left) - pad * 2.0 - LABEL_W;
    // 高度这一头先把「图例 + 小结 + 最少能画的月度柱」扣掉：一年 53 列时瓶颈是宽度，
    // 但矮窗口下这条上限才保得住柱子不被挤成 0 高。
    //
    // 两条**按剩余高度取撤**，不是恒扣：960×480 那一档内容区只有 172 高，恒扣 144 会把
    // 日历压成一条点线（实测截图里就是一排看不清的小点）——没有地方的东西宁可不画。
    let foot = if region_h >= 7.0 * 6.0 + FOOT_H {
        FOOT_H
    } else {
        0.0
    };
    let width_step = (avail_w / cols as f32).clamp(3.0, 24.0);
    let stepped = |month_min: f32| {
        let grid_max_h = ((region_h - foot - month_min).max(0.0) / 7.0).max(3.0);
        width_step.min(grid_max_h).clamp(3.0, 24.0)
    };
    let reserved = if region_h - foot >= 7.0 * 6.0 + CALENDAR_MONTH_MIN_H {
        CALENDAR_MONTH_MIN_H
    } else {
        0.0
    };
    let mut step = stepped(reserved);
    // 预留 80px 的前提是柱子真能画出来：`draw_calendar` 只在 chart_h >= 80 时画月度柱。
    // 旧实现只看「扣掉 foot 后还剩 80」，没算 plot 与 chart_top 之间实际 84px 的间距
    // （以及 plot 的 -2），高窗口下预留之后 chart_h 恒为 62 —— 柱子根本不画，日历却被
    // 这 80px 压扁（576..~648 这一档 cell 从 14.4 掉到 4..8，跨 1px 窗口高度还跳变）。
    // 用同一把尺子复核：柱子画不出来就不预留，把高度还给日历。
    if reserved > 0.0 && calendar_month_chart_h(region_h, step) < CALENDAR_MONTH_MIN_H {
        step = stepped(0.0);
    }
    let cell = (step - 2.0).max(2.0);
    let x0 = card.left + pad + LABEL_W;
    CalendarGeom {
        plot: rect(x0, region_top, cols as f32 * step - 2.0, 7.0 * step - 2.0),
        cell,
        step,
        cols,
        offset,
    }
}

/// 第 `idx` 天那一格的矩形。
pub(crate) fn calendar_cell(g: &CalendarGeom, idx: usize) -> D2D_RECT_F {
    let slot = g.offset + idx;
    let (col, row) = (slot / 7, slot % 7);
    rect(
        g.plot.left + col as f32 * g.step,
        g.plot.top + row as f32 * g.step,
        g.cell,
        g.cell,
    )
}

/// 光标压着的是第几天：`None` = 没命中（在网格外、落在空格里，或那一格不属于这一段）。
///
/// 与 `slot_nearest` 同一条口径：**格里**才算命中，缝里不算 —— 反推下标时若不查格子，
/// 两格之间那条 2 px 的缝会被并进左边那一格，"没命中"就再也测不出来。
pub(crate) fn calendar_cell_at(g: &CalendarGeom, n: usize, x: f32, y: f32) -> Option<usize> {
    if !hit(g.plot, x, y) {
        return None;
    }
    let col = ((x - g.plot.left) / g.step).floor() as i64;
    let row = ((y - g.plot.top) / g.step).floor() as i64;
    if !(0..g.cols as i64).contains(&col) || !(0..7).contains(&row) {
        return None;
    }
    // 格子内缘之外（步距里那 2 px 的缝）不算命中。
    let cx = g.plot.left + col as f32 * g.step;
    let cy = g.plot.top + row as f32 * g.step;
    if x > cx + g.cell || y > cy + g.cell {
        return None;
    }
    let idx = col * 7 + row - g.offset as i64;
    if idx < 0 || idx >= n as i64 {
        None
    } else {
        Some(idx as usize)
    }
}

/// 强度分四档（0 = 这天没有记录）。阈值按"占最忙那天多少"取，
/// 不按绝对次数：一年里 1 月 2 万的用户与一天 3 千的用户看到的深浅分布应当一样。
pub(crate) fn calendar_level(count: i64, max: i64) -> u8 {
    if count <= 0 || max <= 0 {
        return 0;
    }
    let ratio = count as f32 / max as f32;
    if ratio <= 0.25 {
        1
    } else if ratio <= 0.5 {
        2
    } else if ratio <= 0.75 {
        3
    } else {
        4
    }
}

// ===== 活跃节奏（分析页第六个子页签）=====
//
// 7 行（周一..周日）× 24 列（0..23 点）。与「小时」「星期」两张图的关系是：
// 那两张各自把另一维加总掉了 —— 一小时那一屏说「10 点总共多忙」，星期那一屏说
// 「周三总共多忙」；只有两维同时留着，才看得出「周三 10 点」这种真正可安排的位置。
// 数据来自 core 的 `hourly_window_totals` 同一个结构体（`rhythm` 字段），
// 与小时那一屏是同一趟窗口读，不是第二次查库。

/// 节奏网格的几何。**画与命中共用这一份**（与 `calendar_geom` / `heat_geom` 同一个做法）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct RhythmGeom {
    /// 第一格左上角 → 最后一格右下角。悬停只认这一块。
    pub(crate) plot: D2D_RECT_F,
    pub(crate) cell_w: f32,
    pub(crate) cell_h: f32,
    pub(crate) step_x: f32,
    pub(crate) step_y: f32,
}

/// 节奏网格的格子大小：宽度由 24 列均分，高度由 7 行均分；两者都设下限与上限。
///
/// 下限 4/6 px 是「还看得出一格」的底线；上限让格子接近方形 —— 大步距纵向拉满
/// 会变成一面色墙，读不出「哪一行是哪一天」。行高不高于列宽：宽窗口里格子是方的，
/// 窄窗口里宁可扁一点，也不让 7 行撑出卡片。
pub(crate) fn rhythm_geom(card: D2D_RECT_F) -> RhythmGeom {
    // 左边留给「周一..周日」；上边留给标题 + 小时刻度（刻度画在网格上方，
    // 否则会和下面的峰值/占比那两行抢位置）；下边留给图例与读数。
    const LABEL_W: f32 = 36.0;
    const TOP_H: f32 = 58.0;
    const FOOT_H: f32 = 30.0;
    let pad = 16.0;
    let avail_w = ((card.right - card.left) - pad * 2.0 - LABEL_W).max(24.0);
    let region_top = card.top + pad + TOP_H;
    let avail_h = ((card.bottom - pad - FOOT_H) - region_top).max(0.0);
    let step_x = (avail_w / 24.0).max(4.0);
    let step_y = (avail_h / 7.0).clamp(4.0, 48.0).min(step_x.max(6.0));
    let cell_w = (step_x - 2.0).max(2.0);
    let cell_h = (step_y - 2.0).max(2.0);
    let x0 = card.left + pad + LABEL_W;
    RhythmGeom {
        plot: rect(x0, region_top, 24.0 * step_x - 2.0, 7.0 * step_y - 2.0),
        cell_w,
        cell_h,
        step_x,
        step_y,
    }
}

/// 第 `idx` 格（`row * 24 + col`，row = 周一..周日，col = 0..23 点）的矩形。
pub(crate) fn rhythm_cell(g: &RhythmGeom, idx: usize) -> D2D_RECT_F {
    let (row, col) = (idx / 24, idx % 24);
    rect(
        g.plot.left + col as f32 * g.step_x,
        g.plot.top + row as f32 * g.step_y,
        g.cell_w,
        g.cell_h,
    )
}

/// 光标压着的是哪一格：`None` = 没命中（网格外、落在格缝里）。
///
/// 与 `slot_nearest` / `calendar_cell_at` 同一条口径：**格里**才算命中，缝里不算。
pub(crate) fn rhythm_cell_at(g: &RhythmGeom, x: f32, y: f32) -> Option<usize> {
    if !hit(g.plot, x, y) {
        return None;
    }
    let col = ((x - g.plot.left) / g.step_x).floor() as i64;
    let row = ((y - g.plot.top) / g.step_y).floor() as i64;
    if !(0..24).contains(&col) || !(0..7).contains(&row) {
        return None;
    }
    let cx = g.plot.left + col as f32 * g.step_x;
    let cy = g.plot.top + row as f32 * g.step_y;
    if x > cx + g.cell_w || y > cy + g.cell_h {
        return None;
    }
    Some(row as usize * 24 + col as usize)
}

/// 网格里所有格子的合计（窗口内键鼠次数）。也是占比那一栏的分母。
pub(crate) fn rhythm_total(grid: &[[i64; 24]; 7]) -> i64 {
    grid.iter().flatten().filter(|v| **v > 0).sum()
}

/// 最忙的一格：`(星期几 0..7, 几点 0..24, 次数)`。全零时交 `None`，
/// 不拿「周一 0 点 0 次」冒充一个峰值。
///
/// 并列时取**先出现**的那一格（周一 → 周日、0 点 → 23 点）：同一份数据每次刷新
/// 得交出同一个答案，否则悬停与摘要会在两格之间跳。
pub(crate) fn rhythm_peak(grid: &[[i64; 24]; 7]) -> Option<(usize, usize, i64)> {
    let mut best: Option<(usize, usize, i64)> = None;
    for (row, hours) in grid.iter().enumerate() {
        for (col, count) in hours.iter().enumerate() {
            if *count <= 0 {
                continue;
            }
            if best.is_none_or(|(_, _, c)| *count > c) {
                best = Some((row, col, *count));
            }
        }
    }
    best
}

/// 工作日 9–18 点（9:00–17:59）那一块占多少：`(那一块, 全网格)`。
///
/// 分母用网格自己的合计（与「峰值」同一批格子），不用卡片那个含未落库增量的总数：
/// 两个分母混用，占比会随一次还没 flush 的增量整体偏小，而屏上不会说为什么。
pub(crate) fn rhythm_work_hours(grid: &[[i64; 24]; 7]) -> (i64, i64) {
    let mut work = 0i64;
    for hours in grid.iter().take(5) {
        for count in &hours[9..18] {
            work += count.max(&0);
        }
    }
    (work, rhythm_total(grid))
}

/// 最活跃的 `n` 个时段（次数降序；同分按星期、再按小时升序），`n = 0` 交回空表。
///
/// 与 `rhythm_peak` 同一条并列规则：先出现的那一格在前。卡片下半截空着时用它把
/// 「除了峰值还有哪两个时段值得安排」说全；矮窗口里调用方按剩余高度整段撤掉。
pub(crate) fn rhythm_top(grid: &[[i64; 24]; 7], n: usize) -> Vec<(usize, usize, i64)> {
    let mut all: Vec<(usize, usize, i64)> = grid
        .iter()
        .enumerate()
        .flat_map(|(row, hours)| {
            hours
                .iter()
                .enumerate()
                .filter(|(_, c)| **c > 0)
                .map(move |(col, c)| (row, col, *c))
        })
        .collect();
    all.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    all.truncate(n);
    all
}

/// 周末（周六、周日）的合计。
pub(crate) fn rhythm_weekend(grid: &[[i64; 24]; 7]) -> i64 {
    grid[5]
        .iter()
        .chain(grid[6].iter())
        .map(|v| v.max(&0))
        .sum()
}

/// 悬停那一格的读数：「周三 10 点 · 1,234 次 · 12.3%」。
pub(crate) fn rhythm_tip_text(wd: usize, hour: usize, count: i64, total: i64) -> String {
    let wd = WEEKDAY_CN.get(wd).copied().unwrap_or("—");
    format!(
        "{wd} {hour} 点 · {} 次 · {}",
        thousands(count.max(0) as u64),
        share_text(count, total)
    )
}

// ===== 汇总读数卡（Widget::StatCards）的几何 =====
// 画、命中与内容高度三处读同一份：卡片高度、列数、每格的矩形都从下面这几个函数来。

/// 一张汇总卡片的高度（标题 / 大号主读数+单位 / 副说明 三行）。与主界面顶部的五张统计卡同一种比例。
pub(crate) const PV_STAT_CARD_H: f32 = 84.0;
/// 卡片之间的横、纵间隙。
pub(crate) const PV_STAT_CARD_GAP: f32 = 10.0;
/// 一张卡最窄能压到多少：再窄标题和数字就该换行了，所以宁可少放一张。
pub(crate) const PV_STAT_CARD_MIN_W: f32 = 150.0;

/// 一行放几张：按可用宽算，至少 1 张、至多 `n` 张（不放大地硬撑满一行）。
pub(crate) fn stat_card_per_row(w: f32, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let fit = ((w + PV_STAT_CARD_GAP) / (PV_STAT_CARD_MIN_W + PV_STAT_CARD_GAP)).floor();
    (fit.max(1.0) as usize).min(n)
}

/// `n` 张卡在 `w` 宽里排成 `rows` 行时总共占多高（`emit` 用它推进 y，画只读 POp 的矩形）。
pub(crate) fn stat_cards_height(w: f32, n: usize) -> f32 {
    let per_row = stat_card_per_row(w, n);
    if per_row == 0 {
        return 0.0;
    }
    let rows = n.div_ceil(per_row);
    rows as f32 * PV_STAT_CARD_H + (rows.saturating_sub(1)) as f32 * PV_STAT_CARD_GAP
}

/// 每张卡的矩形（先行后列，与 `cards` 的下标一一对应）。
pub(crate) fn stat_card_rects(r: D2D_RECT_F, n: usize) -> Vec<D2D_RECT_F> {
    let per_row = stat_card_per_row(r.right - r.left, n);
    if per_row == 0 {
        return Vec::new();
    }
    let row_w = r.right - r.left;
    let tile_w = ((row_w - (per_row as f32 - 1.0) * PV_STAT_CARD_GAP) / per_row as f32).max(1.0);
    (0..n)
        .map(|i| {
            let row = i / per_row;
            let col = i % per_row;
            rect(
                r.left + col as f32 * (tile_w + PV_STAT_CARD_GAP),
                r.top + row as f32 * (PV_STAT_CARD_H + PV_STAT_CARD_GAP),
                tile_w,
                PV_STAT_CARD_H,
            )
        })
        .collect()
}

// ===== 日历热力图（Widget::Heatmap）的几何 =====

/// 整块热力图卡片的高度（含标题、月份刻度、格子、图例）。
pub(crate) const PV_HEATMAP_H: f32 = 236.0;
/// 卡片左右内边距。
pub(crate) const PV_HEAT_PAD_X: f32 = 20.0;
/// 左侧星期文字那一列的宽度（一 / 三 / 五 / 日）。
pub(crate) const PV_HEAT_WEEKDAY_W: f32 = 26.0;
/// 月份刻度行到卡片顶边的距离（也是格子的顶边）。
pub(crate) const PV_HEAT_GRID_TOP: f32 = 52.0;
/// 图例色块边长与间隔。
pub(crate) const PV_HEAT_SWATCH: f32 = 12.0;
pub(crate) const PV_HEAT_SWATCH_GAP: f32 = 4.0;

/// 热力图网格的几何：画格、悬停命中与月份刻度定位共用这一份。
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeatGeom {
    /// 网格左上角与整体宽高（`step * (cols-1) + cell` 宽，`step * 6 + cell` 高）。
    pub(crate) grid: D2D_RECT_F,
    /// 相邻两列（或两行）左/上边之间的距离。
    pub(crate) step: f32,
    /// 格子边长；`gap = step - cell`。
    pub(crate) cell: f32,
}

/// 热力图网格：列数随数据来（窗口 53 列 ≈ 近 12 个月），格子大小由可用宽导出并封顶。
/// 可用宽再窄也至少给 6px 的步距，宁可让调用方裁也不返回 0（0 会让除法炸）。
pub(crate) fn heatmap_geom(r: D2D_RECT_F, cols: usize) -> HeatGeom {
    let cols = cols.max(1);
    let grid_left = r.left + PV_HEAT_PAD_X + PV_HEAT_WEEKDAY_W;
    let avail = (r.right - PV_HEAT_PAD_X - grid_left).max(1.0);
    let step = (avail / cols as f32).clamp(6.0, 22.0);
    let gap = (step * 0.24).clamp(1.0, 4.5);
    let cell = (step - gap).max(1.0);
    let width = step * (cols - 1) as f32 + cell;
    let height = step * 6.0 + cell;
    HeatGeom {
        grid: rect(grid_left, r.top + PV_HEAT_GRID_TOP, width, height),
        step,
        cell,
    }
}

/// 第 `col` 列、第 `row` 行（0 = 周一）那一格的矩形。
pub(crate) fn heatmap_cell_rect(g: &HeatGeom, col: usize, row: usize) -> D2D_RECT_F {
    rect(
        g.grid.left + col as f32 * g.step,
        g.grid.top + row as f32 * g.step,
        g.cell,
        g.cell,
    )
}

/// 指针落在哪一格：格子之间的缝不算（与 `slot_nearest` / `calendar_cell_at` 同一条口径）。
pub(crate) fn heatmap_cell_at(g: &HeatGeom, cols: usize, x: f32, y: f32) -> Option<(usize, usize)> {
    for col in 0..cols {
        for row in 0..7 {
            if hit(heatmap_cell_rect(g, col, row), x, y) {
                return Some((col, row));
            }
        }
    }
    None
}
