use super::*;

#[test]
fn the_axis_top_rounds_up_without_wasting_a_whole_step() {
    assert_eq!(axis_top(0), 4, "一天都没记也不许顶格是 0（反推要除它）");
    assert_eq!(axis_top(1), 4);
    assert_eq!(axis_top(5), 8);
    assert_eq!(axis_top(7), 8);
    assert_eq!(axis_top(100), 100);
    assert_eq!(axis_top(101), 104);
    for max in [1i64, 2, 6, 7, 9, 40, 999, 12_345] {
        let top = axis_top(max);
        assert!(top >= max, "顶格不能低于最大值：max={max} top={top}");
        assert!(top - max < 4, "顶格不许整格整格地空让：max={max} top={top}");
        assert_eq!(
            top % 4,
            0,
            "顶格必须是 4 的倍数，四等分才每档都是整数：top={top}"
        );
    }
    // 天文数字不许绕回：症状是顶格变成负数、整条轴翻过来画。
    assert!(axis_top(i64::MAX) > 0);
}

#[test]
fn the_five_ticks_are_integers_with_an_equal_step() {
    for max in [1i64, 7, 8, 100, 1001] {
        let top = axis_top(max);
        let vals: Vec<i64> = (0..=4).map(|i| line_tick_value(top, i)).collect();
        assert_eq!(vals[0], top, "顶格那条线念的就是顶格");
        assert_eq!(vals[4], 0, "最底那条是 0");
        let steps: Vec<i64> = vals.windows(2).map(|w| w[0] - w[1]).collect();
        assert!(
            steps.iter().all(|s| *s == steps[0]) && steps[0] > 0,
            "等距网格线必须等值：{vals:?}"
        );
        assert_eq!(steps[0], top / 4, "步长就是顶格的四等分：{vals:?}");
    }
}

/// 这条镜像腿最有牙的一条：把最高点的高度**按刻度反推**回次数，必须等于真实最大值。
/// 点高与刻度一旦分家（历史症状：点高按 `峰×1.12`、刻度按 `峰×分数`），这条立刻红。
#[test]
fn the_peak_point_reads_back_as_the_peak_count_through_the_ticks() {
    let plot = rect(0.0, 0.0, 300.0, 200.0);
    for max in [1i64, 7, 33, 500, 9_999] {
        let top = axis_top(max);
        let y = line_point_y(plot, top, max);
        let implied = (plot.bottom - y) as f64 / plot_height(plot) as f64 * top as f64;
        // 容差按 f32 往返来定（高度是 f32，反推回来的相对误差在 1e-7 量级），
        // 而这条要抓的是"分母分了两处"那种 12% 级别的分家 —— 相对 1e-5 既不误报，
        // 也留着四个数量级的牙齿。
        assert!(
            (implied - max as f64).abs() <= max as f64 * 1e-5,
            "最高点按刻度反推是 {implied}，真实最大值是 {max} ⇒ 分母分在了两处"
        );
        let top_y = line_grid_y(plot, 0);
        let value_at_top = (plot.bottom - top_y) as f64 / plot_height(plot) as f64 * top as f64;
        assert!(
            (value_at_top - line_tick_value(top, 0) as f64).abs() < 1e-6,
            "顶格那条刻度写着 {}，可那条线对应的是 {value_at_top}",
            line_tick_value(top, 0)
        );
    }
}

#[test]
fn each_tick_label_sits_on_its_own_grid_line() {
    let plot = rect(10.0, 20.0, 200.0, 160.0);
    for i in 0..=4 {
        // 期望值独立写一遍：两边以前各抄一次同一条算式，抄歪一次就飘。
        let want = plot.top + plot_height(plot) * i as f32 / 4.0;
        assert_eq!(
            line_grid_y(plot, i),
            want,
            "第 {i} 条网格线不在自己的位置上"
        );
    }
    assert_eq!(line_grid_y(plot, 4), plot.bottom, "第四条线就是绘图区下沿");
}

/// 生产文本的边界：`include_str!` 那批接线守卫都按"第一个 `#[cfg(test)]` 之前"取生产码。
/// 测试模块一旦插到文件中段，边界就往前挪，后面那些守卫扫到的"生产码"凭空少一截 ——
/// 症状不是红，而是**少数了几处调用还照样绿**（这一条就是被 such 一次插错位置逼出来的）。
#[test]
fn the_prod_scan_boundary_stays_below_the_production_code() {
    let prod = crate::src_scan_util::prod_src();
    for what in [
        "fn draw_table",
        "fn draw_line_chart",
        "fn draw_plugin_chart",
        "fn plugin_chart_plan",
        "fn draw_board_page",
        "fn left_rows",
        "fn gap_note",
    ] {
        assert!(
            prod.contains(what),
            "{what} 落到了第一个 #[cfg(test)] 后面：有测试模块插在中段，\
                 接线守卫会开始少扫生产码（少扫不会红，只会假绿）"
        );
    }
}

/// 插件图表与内置页那张折线**共用同一把纵轴尺子**：顶格由 [`axis_top`] 定，
/// 最高点拿刻度反推必须回得到原值。
///
/// 分两处算分母的后果内置页已经演过一遍：点高按 `峰 × 1.12`、刻度按另一套，
/// 整条纵轴每档少报约 12%，而"峰刚好贴着顶格"看着完全像对的 ——
/// 只有拿刻度反推高度才看得出来（本轮的插件图必须走同一条路，否则同一天的数字
/// 在插件面板与内置看板页会画成两个高度）。
#[test]
fn a_plugin_chart_shares_the_axis_ruler_with_the_builtin_trend() {
    let card = rect(0.0, 0.0, 900.0, 150.0);
    let points: Vec<i64> = vec![10, 40, 25, 7];
    let plan = plugin_chart_plan(card, "line", &points);
    assert_eq!(
        plan.top,
        axis_top(40),
        "顶格必须是 axis_top(峰值)，不许自己乘系数"
    );
    assert!(plan.top >= 40, "顶格低于峰值会把最高点画到卡片外面");

    let y = line_point_y(plan.plot, plan.top, 40);
    let back = ((plan.plot.bottom - y) / plot_height(plan.plot) * plan.top as f32) as i64;
    assert!(
        (39..=41).contains(&back),
        "拿刻度反推最高点 = {back}，应为 40 ⇒ 点高与刻度分了两个分母"
    );

    let ticks: Vec<i64> = (0..5).map(|i| line_tick_value(plan.top, i)).collect();
    assert_eq!(ticks[0], plan.top, "最上面那条网格必须就是顶格");
    assert_eq!(ticks[4], 0, "最下面那条必须是 0（基线）");
    let step = plan.top / 4;
    for i in 1..5 {
        assert_eq!(
            ticks[i - 1] - ticks[i],
            step,
            "四档必须等差，否则刻度念得出、图上量不出来: {ticks:?}"
        );
    }
    for i in 0..5 {
        assert!(
            line_grid_y(plan.plot, i) <= plan.plot.bottom + 0.01,
            "网格线第 {i} 条落到绘图区外面"
        );
    }
}

/// 空数据、漏写 kind、写错 kind 这三种都要"仍然画出可读的一张图"，不是留白、不是消失。
///
/// 3.2.2 把这条写成了硬要求（空数据画基线并显示「暂无数据」）；而 `points` 为空
/// 是这一族最常见的真实状态：今天还没人按键、新装的第一周、插件刚启用还没数据。
/// 顶格那一头还有一条隐藏要求：**不能取 0**，[`line_point_y`] 拿它做除数。
#[test]
fn an_empty_or_mis_kinded_plugin_chart_still_draws_something() {
    let card = rect(0.0, 0.0, 900.0, 150.0);
    let empty = plugin_chart_plan(card, "", &[]);
    assert!(empty.empty, "没有点 ⇒ 必须走「暂无数据」那一支，而不是留白");
    assert_eq!(empty.label_step, 0, "空数据不标横轴文本");
    assert_eq!(empty.top, axis_top(0), "顶格不许取 0：它是点高的除数");
    assert!(!empty.bars, "kind 漏写按折线画");

    for kind in ["bar", "BAR", " bar ", "Bar"] {
        assert!(chart_is_bar(kind), "{kind} 该按柱状画");
    }
    for kind in ["", "line", "LINE", "pie", "柱状", "histogram"] {
        assert!(
            !chart_is_bar(kind),
            "{kind} 不该被认成柱状：认错了会画成完全不同的图，而写的人看不出来"
        );
    }
}

/// 横轴文本必须**永远包含最后一格**，且总标注数不超过那一档上限。
///
/// 按"索引整除"来标会让最后一天有没有文本取决于点数能否整除步长 —— 而趋势图最需要
/// 认出的就是最新那一格（今天）。这条函数从尾部往前数，把这个依赖拿掉。
#[test]
fn the_newest_point_always_gets_an_axis_label() {
    for n in [1usize, 2, 3, 7, 8, 13, 30, 31, 60, 90] {
        let step = n.div_ceil(PV_CHART_MAX_LABELS);
        assert!(
            chart_label_at(n, step, n - 1),
            "{n} 个点时最后一格没有文本（step={step}）"
        );
        let marked: Vec<usize> = (0..n).filter(|i| chart_label_at(n, step, *i)).collect();
        assert!(
            marked.len() <= PV_CHART_MAX_LABELS,
            "{n} 个点标了 {} 格，超出这一档上限 {PV_CHART_MAX_LABELS} ⇒ 糊成一片",
            marked.len()
        );
        assert!(
            marked.iter().all(|i| *i < n),
            "标到了不存在的格: {marked:?}"
        );
    }
    assert!(
        !chart_label_at(5, 0, 4),
        "step=0（空数据/没文本）一个都不标"
    );
    assert!(!chart_label_at(5, 2, 5), "越界索引不标");
}

/// 文本比点少时，最后一个文本必须对最后一个点（文档承诺的「尾对齐」）。
/// 按左对齐那版会把「最近三天的日期」画在最早三格上：数不变、字不差，归属全错，
/// 除了数格子没有第二种发现方式。
#[test]
fn a_short_label_list_hangs_on_the_newest_points() {
    assert_eq!(chart_label_index(10, 3, 0), 7, "缺的是前面旧点的文本");
    assert_eq!(chart_label_index(10, 3, 2), 9, "最后一个文本对最后一个点");
    assert_eq!(chart_label_index(3, 3, 0), 0, "一样长时一格都不挪");
    assert_eq!(
        chart_label_index(10, 0, 0),
        10,
        "一个文本都没有时不许倒着算（下标越界由标记判据滤掉）"
    );
    // 文本反比点多：尾对齐保留最后 n 个文本，前面多出来的旧文本不配任何点（越界下标
    // 由 chart_label_at 的 i < n 滤掉），否则最新点会被挂上最旧的那个标签。
    assert_eq!(chart_label_index(3, 5, 0), 3, "多出来的旧文本不配点");
    assert_eq!(chart_label_index(3, 5, 1), 3, "多出来的旧文本不配点");
    assert_eq!(chart_label_index(3, 5, 2), 0, "最后三个文本对前三个点");
    assert_eq!(chart_label_index(3, 5, 4), 2, "最后一个文本仍对最后一个点");
}

/// 横轴那一格：最右一格是右对齐画的，右端不许伸出绘图区。
///
/// 从前只夹左端，`cell_w` 90 时最后一格右端落在 `plot.right + 45` —— 比卡片
/// 右边距还宽，那截被内容区裁剪吃掉：日期少一个字，而图本身看着没坏。
#[test]
fn axis_label_boxes_stay_inside_the_plot() {
    let plot = rect(46.0, 46.0, 800.0, 76.0);
    for cx in [plot.left, plot.left + 123.0, plot.right] {
        for cell_w in [28.0f32, 60.0, 90.0] {
            let r = chart_label_rect(plot, cx, cell_w);
            assert!(
                r.left >= plot.left - 0.01,
                "横轴文本左端跑出绘图区: {r:?}（cx={cx}，格宽={cell_w}）"
            );
            assert!(
                r.right <= plot.right + 0.01,
                "横轴文本右端跑出绘图区: {r:?}（cx={cx}，格宽={cell_w}）"
            );
        }
    }
    // 中间那一格仍然居中：别为了夹边把整排文本整体挪走。
    let mid = chart_label_rect(plot, plot.left + 400.0, 60.0);
    assert!(
        (mid.left - (plot.left + 370.0)).abs() < 0.01,
        "中间那一格被挪了：{mid:?}"
    );
}

/// 布局这一头：图占自己那一格高度、进 ops、并跟着算进内容高度；
/// 而点击那一圈**必须没有它**（本期不做交互，见 3.2.2）。
///
/// 后半截是接线判据而不是行为判据：交互没做的时候，加一个 `POp::Chart` 的点击分支
/// 不会让任何用走红，却会把这块矩形变成一块吃掉后续按钮的点击区（表格那一条
/// `a_table_with_more_rows_than_drawn_has_no_invisible_hit_rows` 就是同族的教训）。
#[test]
fn a_plugin_chart_takes_its_own_row_and_stays_inert_to_clicks() {
    let view = focusflow_core::ui_model::PluginView {
        title: "夹具".to_string(),
        widgets: vec![
            focusflow_core::ui_model::Widget::Chart {
                kind: "line".to_string(),
                labels: vec!["一".to_string(), "二".to_string()],
                points: vec![3, 9],
            },
            focusflow_core::ui_model::Widget::Button {
                id: "b".to_string(),
                text: "刷新".to_string(),
                disabled: false,
                modal: None,
                sel: false,
                group: String::new(),
            },
        ],
    };
    let area = rect(0.0, 0.0, 900.0, 400.0);
    let ops = plugin_view_ops(&view, area, 0.0, &HashMap::new());
    let Some(POp::Chart {
        rect: r,
        kind,
        labels,
        points,
    }) = ops.first()
    else {
        panic!("夹具那张图没走到 POp::Chart，实得 {} 项", ops.len());
    };
    assert_eq!(r.bottom - r.top, PV_CHART_H, "卡片高度必须由那一处常量定");
    assert_eq!(kind, "line");
    assert_eq!(labels.len(), 2);
    assert_eq!(points, &vec![3, 9]);

    // 排在它后面的按钮必须被推下去，而不是压在图上（正文没有重叠布局）
    let Some(button_top) = ops.get(1).map(|op| op.bounds().top) else {
        panic!("按钮那一格没进布局：ops 只有 {} 项", ops.len());
    };
    assert!(
        button_top >= r.bottom,
        "图表后面的控件压在了图上: 按钮 top={button_top} 卡片 bottom={}",
        r.bottom
    );
    assert!(
        plugin_content_height(&view, area) >= PV_CHART_H,
        "内容高度没把这一格算进去 ⇒ 滚动位置会被夹过头，图的下半截看不见"
    );

    // 接线：`POp::Chart` 在生产段只出现在三处（bounds 那一条 | 列表、布局 push、画），
    // 第四处只可能是有人给它加了点击分支。
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(
        flat.matches("POp::Chart{").count(),
        3,
        "图表这一族的落点不再是「bounds／布局／画」三处 —— \
             本期不做交互，多一处要先问它是不是把这块矩形变成了点击区"
    );
}
