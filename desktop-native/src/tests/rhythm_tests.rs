//! 活跃节奏（7×24 网格）：几何、命中、摘要读数与接线。
//!
//! 与 calendar_tests / chart_hover_tests 同一条口径：画与命中必须共用一份几何。
//! 只断「能命中」的话，"整块网格随便取整"照样能蒙过去，所以反向腿（格缝、网格外）
//! 也在；摘要那几句则钉住「峰值并列时取先出现的那一格」这种必须确定的选择。

use super::*;

fn wide_card() -> D2D_RECT_F {
    rect(16.0, 292.0, 1200.0, 552.0)
}

/// 960×480 那一档：内容区只有 172 高，网格仍要有面积。
fn short_card() -> D2D_RECT_F {
    rect(16.0, 292.0, 928.0, 172.0)
}

/// 168 个格子都要在卡片里、都要有面积：宽窗口与矮窗口两档都要成立。
#[test]
fn every_cell_has_area_and_stays_inside_the_card() {
    for card in [wide_card(), short_card()] {
        let g = rhythm_geom(card);
        assert!(g.cell_w > 0.0 && g.cell_h > 0.0, "格子不许被压成 0: {g:?}");
        assert!(g.plot.left >= card.left && g.plot.right <= card.right + 0.01);
        assert!(g.plot.top >= card.top && g.plot.bottom <= card.bottom + 0.01);
        for idx in [0usize, 1, 23, 24, 25, 100, 167] {
            let cell = rhythm_cell(&g, idx);
            assert!(cell.left >= g.plot.left - 0.01 && cell.right <= g.plot.right + 0.01);
            assert!(cell.top >= g.plot.top - 0.01 && cell.bottom <= g.plot.bottom + 0.01);
            assert!(cell.right > cell.left && cell.bottom > cell.top);
        }
    }
}

/// 下标 = row * 24 + col：第 25 格必须是「周二 1 点」，不是「周一 25 点」。
#[test]
fn the_index_is_row_major_weekday_then_hour() {
    let g = rhythm_geom(wide_card());
    let one = rhythm_cell(&g, 1);
    let monday_zero = rhythm_cell(&g, 0);
    assert!(
        (one.top - monday_zero.top).abs() < 0.01,
        "第 1 格仍是周一那一行"
    );
    assert!((one.left - (monday_zero.left + g.step_x)).abs() < 0.01);

    let tuesday_one = rhythm_cell(&g, 25);
    assert!(
        (tuesday_one.top - (monday_zero.top + g.step_y)).abs() < 0.01,
        "第 25 格要落到第二行（周二）"
    );
    assert!(
        (tuesday_one.left - (monday_zero.left + g.step_x)).abs() < 0.01,
        "第 25 格要落到第二列（1 点）"
    );
}

/// 画出来的格子必须能被自己命中回来；格缝与网格外必须答「没命中」。
#[test]
fn hit_testing_answers_the_cell_the_draw_wrote() {
    let g = rhythm_geom(wide_card());
    for idx in [0usize, 1, 22, 23, 24, 99, 166, 167] {
        let cell = rhythm_cell(&g, idx);
        let cx = (cell.left + cell.right) / 2.0;
        let cy = (cell.top + cell.bottom) / 2.0;
        assert_eq!(
            rhythm_cell_at(&g, cx, cy),
            Some(idx),
            "第 {idx} 格的中心必须命中它自己"
        );
    }
    // 格与格之间那条 2 px 的缝：不许并进左边那一格。
    let first = rhythm_cell(&g, 0);
    assert_eq!(
        rhythm_cell_at(&g, first.right + 1.0, (first.top + first.bottom) / 2.0),
        None,
        "缝里算没命中（与 slot_nearest 同一条口径）"
    );
    // 网格外。
    assert_eq!(
        rhythm_cell_at(&g, g.plot.left - 2.0, g.plot.top + 1.0),
        None
    );
    assert_eq!(
        rhythm_cell_at(&g, g.plot.left + 1.0, g.plot.bottom + 2.0),
        None
    );
}

/// 峰值：全零交 None；并列取先出现的那一格（周一 → 周日、0 点 → 23 点），
/// 否则同一份数据每次刷新会在两格之间跳。
#[test]
fn the_peak_is_deterministic_and_absent_when_empty() {
    let mut grid = [[0i64; 24]; 7];
    assert_eq!(rhythm_peak(&grid), None, "全零没有峰值");
    grid[2][10] = 50;
    grid[4][9] = 30;
    assert_eq!(rhythm_peak(&grid), Some((2, 10, 50)));
    grid[4][9] = 50;
    assert_eq!(
        rhythm_peak(&grid),
        Some((2, 10, 50)),
        "并列时取先出现的那一格（周三在周五前面）"
    );
    grid[2][10] = 0;
    assert_eq!(rhythm_peak(&grid), Some((4, 9, 50)));
}

/// 工作日 9–18 点与周末的占比：分母是网格自己的合计，不是卡片那个含增量的总数。
#[test]
fn the_work_hours_and_weekend_shares_use_the_grid_total() {
    let mut grid = [[0i64; 24]; 7];
    grid[0][9] = 10; // 周一 9 点（工作日块）
    grid[4][17] = 20; // 周五 17:59（仍算）
    grid[4][18] = 5; // 周五 18 点（不算）
    grid[5][10] = 30; // 周六
    grid[6][20] = 40; // 周日
    assert_eq!(rhythm_total(&grid), 105);
    assert_eq!(rhythm_work_hours(&grid), (30, 105));
    assert_eq!(rhythm_weekend(&grid), 70);
}

/// 悬停那条读数：星期/小时/千分位次数/占比一次说全。
#[test]
fn the_hover_line_names_the_slot_and_its_share() {
    assert_eq!(
        rhythm_tip_text(2, 10, 1234, 10000),
        "周三 10 点 · 1,234 次 · 12.3%"
    );
    assert_eq!(
        rhythm_tip_text(0, 0, 0, 0),
        "周一 0 点 · 0 次 · 0.0%",
        "分母为 0 时占比念 0.0%，不许除出 NaN"
    );
}

/// 接线：第六个子页签真的画节奏、悬停真的走同一个几何、数据真的来自那一趟窗口读。
///
/// 最后一条防的是「网格另查一次库」：那样小时图与节奏会在同一拍里读到两批数，
/// 而屏上没有任何一句话解释为什么。
#[test]
fn the_rhythm_is_wired_to_the_sixth_tab_and_reads_the_same_window() {
    assert_eq!(ATABS.len(), 7, "F-3 在末尾追加了「专注」");
    assert_eq!(ATABS[5], "节奏");
    assert!(atab_tabs()[5].left > atab_tabs()[4].right);
    assert_eq!(ATABS[6], "专注");
    assert!(atab_tabs()[6].left > atab_tabs()[5].right);

    let data_src = include_str!("../data.rs").replace("\r\n", "\n");
    let cut = data_src.find("#[cfg(test)]").unwrap_or(data_src.len());
    let data_prod = &data_src[..cut];
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("draw_rhythm(p, card, snap, vs.chart_hover)"),
        "节奏没接到分析页那一屏上"
    );
    assert!(
        prod.contains("rhythm_cell_at(&rhythm_geom(card), x, y)"),
        "悬停与画图必须算同一份几何（rhythm_geom）"
    );
    assert!(
        data_prod.contains("rhythm: hourly_read.rhythm"),
        "快照必须吃同一趟 hourly_window_totals 交回的网格，不许另查一遍库"
    );
}

/// 三个时段那张小榜：次数降序、同分按星期再按小时；n = 0 交回空表。
#[test]
fn the_top_slots_are_ranked_weekday_first_when_tied() {
    let mut grid = [[0i64; 24]; 7];
    grid[2][10] = 50;
    grid[4][9] = 50;
    grid[0][23] = 80;
    grid[6][1] = 10;
    assert_eq!(
        rhythm_top(&grid, 3),
        vec![(0, 23, 80), (2, 10, 50), (4, 9, 50)],
        "50 那次并列要按星期（周三在周五前）"
    );
    assert_eq!(rhythm_top(&grid, 0), Vec::new(), "n=0 不许交回整张榜");
    assert!(rhythm_top(&[[0i64; 24]; 7], 3).is_empty(), "全零没有榜");
}
