//! 活跃日历：一年每天一格的几何、命中、强度分档，以及它和打卡条共用的那把尺子。
//!
//! 这几条钉的是「画与命中共用同一份几何」这条口径（与 `chart_hover_tests` 同一个理由）：
//! 只断「能命中」的话，"整块网格随便取整"照样能蒙过去 —— 所以反向腿也在：格与格之间
//! 那条 2 px 的缝、第一列前面那几个空格、序列之外的日子，都必须答"没命中"。

use super::*;

fn card() -> D2D_RECT_F {
    rect(16.0, 292.0, 1200.0, 552.0)
}

/// 这一段序列**结束在今天**：最后一天必须落在今天那一行，第一列前面留几个空格由
/// 天数反推。这条一错，整张日历就会整体错一行（最明显的是"今天"跑到隔壁行）。
#[test]
fn the_first_offset_lines_the_last_day_up_with_today() {
    for n in [1usize, 6, 7, 8, 30, 365, 370] {
        for wd in 0..7usize {
            let off = calendar_first_offset(n, wd);
            assert_eq!(
                (off + n - 1) % 7,
                wd,
                "最后一天必须落在今天那一行: n={n} wd={wd}"
            );
            assert_eq!(off, (wd + 7 - (n - 1) % 7) % 7);
        }
    }
    assert_eq!(calendar_first_offset(0, 3), 0, "没数据时不留空格");
}

/// 一年 370 天要在卡片的可用区里排得下，且每一格都真有面积（缩到 0 就是"看着有数据、
/// 实际一片糊"）。
#[test]
fn every_day_gets_a_cell_inside_the_card() {
    let c = card();
    let n = 370;
    let g = calendar_geom(c, n, calendar_first_offset(n, 4));
    assert_eq!(g.cols, (g.offset + n).div_ceil(7));
    assert!(g.plot.left >= c.left && g.plot.right <= c.right);
    assert!(g.plot.top >= c.top && g.plot.bottom <= c.bottom);
    assert!(g.cell > 0.0 && g.cell < g.step, "格与缝都要有宽度");
    for i in [0usize, 1, 6, 7, 180, n - 1] {
        let cell = calendar_cell(&g, i);
        assert!(cell.left >= g.plot.left - 0.01 && cell.right <= g.plot.right + 0.01);
        assert!(cell.top >= g.plot.top - 0.01 && cell.bottom <= g.plot.bottom + 0.01);
        assert!(cell.right - cell.left > 0.0);
    }
    // 最后一格：今天的星期几那一行、最后一列。
    let last = calendar_cell(&g, n - 1);
    let row = (g.offset + n - 1) % 7;
    assert!(last.right > g.plot.right - g.step, "今天必须是最后一列");
    assert!(
        (last.top - g.plot.top - row as f32 * g.step).abs() < 0.01,
        "今天要落在它自己那一行（不是上一行也不是下一行）"
    );
}

/// 月度柱只在 `chart_h >= 80` 时画，日历几何预留 80px 必须与 `draw_calendar` 同一把尺子。
/// 旧几何只看「扣掉 foot 后还剩 80」，没算 plot 与 chart_top 之间实际 84px 的间距：
/// 窗口高 576..~648 这一段预留之后 chart_h 恒为 62 —— 柱子根本不画，日历却被压成小点。
#[test]
fn calendar_does_not_reserve_month_bars_that_will_not_be_drawn() {
    let n = 370;
    let offset = calendar_first_offset(n, 4);
    for h in 576..=666 {
        let card = chart_card(analytics_content(960.0, h as f32));
        let g = calendar_geom(card, n, offset);
        let region_h = (card.bottom - 16.0) - g.plot.top;
        let chart_h = calendar_month_chart_h(region_h, g.step);
        assert!(
            chart_h >= CALENDAR_MONTH_MIN_H || g.cell >= 12.0,
            "窗口高 {h}：月度柱画不出来（chart_h={chart_h}），日历却仍被预留压成 cell={}",
            g.cell
        );
    }
    let card = chart_card(analytics_content(960.0, 600.0));
    let g = calendar_geom(card, n, offset);
    assert!(
        g.cell > 13.0,
        "960×600 下日历该按宽度上限铺满（cell≈14.1），不再被不会画的月度柱压扁，实得 cell={}",
        g.cell
    );
}

/// 画出来的那一格必须能被自己命中回来；缝里、空格里、序列外都不行。
#[test]
fn hit_testing_answers_the_cell_the_draw_wrote() {
    let n = 370;
    let g = calendar_geom(card(), n, calendar_first_offset(n, 4));
    for i in [0usize, 1, 5, 6, 7, 100, n - 2, n - 1] {
        let cell = calendar_cell(&g, i);
        let cx = (cell.left + cell.right) / 2.0;
        let cy = (cell.top + cell.bottom) / 2.0;
        assert_eq!(
            calendar_cell_at(&g, n, cx, cy),
            Some(i),
            "第 {i} 天的格子中心必须命中它自己"
        );
    }
    // 第一列前面那几个空格：那几天不在这段序列里，不许命中任何一个下标。
    if g.offset > 0 {
        let x = g.plot.left + g.cell / 2.0;
        let y = g.plot.top + g.cell / 2.0;
        assert_eq!(calendar_cell_at(&g, n, x, y), None, "空格不许命中到第 0 天");
    }
    // 格与格之间那条缝：不许并进左边那一格。
    let first = calendar_cell(&g, 0);
    assert_eq!(
        calendar_cell_at(&g, n, first.right + 1.0, (first.top + first.bottom) / 2.0),
        None,
        "缝里算没命中（`slot_nearest` 同一条口径）"
    );
    // 网格外。
    assert_eq!(
        calendar_cell_at(&g, n, g.plot.left - 2.0, g.plot.top + 1.0),
        None
    );
    assert_eq!(
        calendar_cell_at(&g, n, g.plot.left + 1.0, g.plot.bottom + 2.0),
        None
    );
}

/// 四档强度按「占最忙那天多少」分，不按绝对次数；全零的一段不许除出 inf。
#[test]
fn the_four_shades_bucket_by_share_of_the_busiest_day() {
    assert_eq!(calendar_level(0, 100), 0);
    assert_eq!(calendar_level(-5, 100), 0, "负数不许画成有记录");
    assert_eq!(calendar_level(10, 100), 1);
    assert_eq!(calendar_level(25, 100), 1);
    assert_eq!(calendar_level(26, 100), 2);
    assert_eq!(calendar_level(50, 100), 2);
    assert_eq!(calendar_level(51, 100), 3);
    assert_eq!(calendar_level(75, 100), 3);
    assert_eq!(calendar_level(76, 100), 4);
    assert_eq!(calendar_level(100, 100), 4);
    assert_eq!(calendar_level(1, 0), 0, "一段全零的日子不该有深浅");
    let mut prev = 0;
    for c in 0..=100 {
        let l = calendar_level(c, 100);
        assert!(l >= prev, "次数涨了，颜色不许变浅: c={c}");
        prev = l;
    }
}

/// 今天那格并上未落库增量：日历与打卡条同屏，两处必须念同一个数。
#[test]
fn today_pending_lands_on_today_and_nowhere_else() {
    use crate::data::merge_pending_into_calendar;

    let rows = vec![
        ("2026-12-10".to_string(), 10),
        ("2026-12-11".to_string(), 20),
    ];
    assert_eq!(
        merge_pending_into_calendar(rows, "2026-12-11", 5),
        vec![
            ("2026-12-10".to_string(), 10),
            ("2026-12-11".to_string(), 25),
        ],
        "今天那一格 = 库值 + 未落库增量"
    );
    // 序列还没走到今天（库刚建 / 这一天还没落库）：补一行，不许把增量丢了。
    assert_eq!(
        merge_pending_into_calendar(vec![("2026-12-10".to_string(), 10)], "2026-12-11", 7),
        vec![
            ("2026-12-10".to_string(), 10),
            ("2026-12-11".to_string(), 7),
        ]
    );
    // 空序列：今天就是唯一一行。
    assert_eq!(
        merge_pending_into_calendar(Vec::new(), "2026-12-11", 7),
        vec![("2026-12-11".to_string(), 7)]
    );
    // 没有增量（或负数）：原样交回。
    let rows = vec![("2026-12-11".to_string(), 3)];
    assert_eq!(
        merge_pending_into_calendar(rows.clone(), "2026-12-11", 0),
        rows
    );
    assert_eq!(
        merge_pending_into_calendar(rows.clone(), "2026-12-11", -4),
        rows
    );
    // 最后一行比今天还新（时钟回拨）：增量不许贴到明天。
    let future = vec![("2026-12-12".to_string(), 3)];
    assert_eq!(
        merge_pending_into_calendar(future.clone(), "2026-12-11", 9),
        future
    );
}

/// 接线：日历真的挂在第五个子页签上，画与命中走同一份几何，数据只吃 `calendar`。
///
/// 最后一条最要紧：那一段若改读 `snap.daily`（图窗口），选「今日」时日历会退化成
/// 一天一格 —— 屏上看着只是"几乎全空"，没有一处会报错。
#[test]
fn the_calendar_is_wired_to_the_fifth_tab_and_reads_the_year_series() {
    assert_eq!(ATABS.len(), 7, "F-3 加了「专注」第 7 档");
    assert_eq!(ATABS[4], "日历");
    assert_eq!(atab_tabs().len(), 7);
    assert!(
        atab_tabs()[4].left > atab_tabs()[3].right,
        "第五个子页签不许压着第四个"
    );
    assert_eq!(ATABS[5], "节奏");
    assert!(
        atab_tabs()[5].left > atab_tabs()[4].right,
        "第六个子页签不许压着第五个"
    );

    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("draw_calendar(p, card, snap, vs.chart_hover)"),
        "日历没接到分析页那一屏上"
    );
    assert!(
        prod.contains("calendar_geom(card, n, calendar_first_offset(n, local_weekday()))"),
        "悬停与画图必须算同一份几何（`calendar_geom` + 同一个对齐）"
    );
    // `data.rs` 不在 `prod_src()` 那份 UI 清单里（那份只收 main 拆出来的原生模块），
    // 所以这一段直接读它自己的源码。
    let data_src = include_str!("../data.rs").replace("\r\n", "\n");
    assert!(
        data_src
            .contains("let calendar = merge_pending_into_calendar(goal_rows, &today_str, pending)"),
        "日历那一段必须来自给打卡条的宽段查询，并并上今天未落库的增量"
    );

    // 函数体里只许读 `snap.calendar`：读 `snap.daily`/`snap.period` 就是"跟随周期"了。
    let body = function_body(&prod, "pub(crate) fn draw_calendar");
    assert!(body.contains("snap.calendar"), "日历那一屏没读 calendar");
    assert!(
        !body.contains("snap.daily"),
        "日历读回了图窗口 `daily`：选「今日」时会退化成一天一格"
    );
    assert!(
        !body.contains("snap.period"),
        "日历跟上了顶部周期 —— 它的窗口是近一年，标题那半句才是它的口径"
    );
}

/// 从生产段里切一个函数体（不含注释行）：按出现次数数"有没有读到某个字段"太脆，
/// 直接看这一支自己的源码。
fn function_body(prod: &str, head: &str) -> String {
    let start = prod.find(head).expect("要检查的函数不见了");
    let rest = &prod[start..];
    let end = rest.find("\n}\n").expect("函数体结束花括号找不到了");
    rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}
/// 趋势那一行：近 30 天与前 30 天按**行**切（序列逐日连续），三个方向都要说得对，
/// 而且「前一段是 0」不许印成「+100%」——那是没有数据，不是涨了。
#[test]
fn the_trend_line_compares_the_last_two_windows() {
    let mk = |old: i64, new: i64| -> Vec<(String, i64)> {
        (0..60)
            .map(|i| (format!("d{i:02}"), if i < 30 { old } else { new }))
            .collect()
    };
    let up = mk(10, 20);
    assert_eq!(period_delta(&up, 30), (600, 300));
    let text = period_delta_text(&up, 30);
    assert!(text.contains("↑ 100%"), "涨了一倍要念往上: {text}");
    assert!(text.contains("600"), "近段合计要在句子里: {text}");

    let down = mk(20, 10);
    assert_eq!(period_delta(&down, 30), (300, 600));
    assert!(period_delta_text(&down, 30).contains("↓ 50%"));

    let flat = mk(10, 10);
    assert!(period_delta_text(&flat, 30).contains("持平"));

    // 前一段一次都没有：不许说涨跌，只说「没有记录」。
    let empty_before = mk(0, 7);
    let text = period_delta_text(&empty_before, 30);
    assert!(text.contains("没有记录"), "前一段全空要明说: {text}");
    assert!(
        !text.contains('↑') && !text.contains('↓'),
        "没有基线不算涨跌: {text}"
    );

    // 库里的天数还不够两段：不许拿同一批天数当两段比。
    let short: Vec<(String, i64)> = (0..20).map(|i| (format!("d{i}"), 5)).collect();
    let text = period_delta_text(&short, 30);
    assert!(text.contains("凑不齐"), "两段都不够时要说明: {text}");
    assert_eq!(period_delta(&short, 0), (0, 0), "0 天不除、不 panic");
}
