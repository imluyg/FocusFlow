use super::*;
use focusflow_core::ui_model::{HeatCell, HeatGrid, HeatMonth, PluginView, StatCard, Widget};
use std::collections::HashMap;

fn button(id: &str) -> Widget {
    Widget::Button {
        id: id.to_string(),
        text: "刷新".to_string(),
        disabled: false,
        modal: None,
        sel: false,
        group: String::new(),
    }
}

fn fixture_grid() -> HeatGrid {
    let columns = (0..53)
        .map(|col| {
            std::array::from_fn(|row| {
                Some(HeatCell {
                    level: ((col + row) % 5) as u8,
                    tip: format!("c{col} r{row}"),
                })
            })
        })
        .collect();
    HeatGrid {
        columns,
        months: vec![
            HeatMonth {
                first_col: 0,
                last_col: 4,
                label: "12月".to_string(),
            },
            HeatMonth {
                first_col: 5,
                last_col: 52,
                label: "1月".to_string(),
            },
        ],
        note: "近 12 个月，颜色越深输入越多".to_string(),
        summary: "近 12 个月 0 字 · 0 天有记录".to_string(),
    }
}

fn fixture_cards(n: usize) -> Vec<StatCard> {
    (0..n)
        .map(|i| StatCard {
            label: format!("指标{i}"),
            value: format!("{}", i + 1),
            unit: "字".to_string(),
            sub: "示例".to_string(),
        })
        .collect()
}

#[test]
fn select_label_shows_the_option_label_and_only_falls_back_to_the_raw_value() {
    let options = vec![
        ("today".to_string(), "今日".to_string()),
        ("last7".to_string(), "近 7 天".to_string()),
        ("last30".to_string(), "近 30 天".to_string()),
        ("all".to_string(), "全部".to_string()),
    ];
    assert_eq!(select_label("today", &options), "今日");
    assert_eq!(select_label("last7", &options), "近 7 天");
    assert_eq!(select_label("all", &options), "全部");
    assert_eq!(
        select_label("removed", &options),
        "removed",
        "查不到才退回原值，不空着也不猜"
    );
    assert_eq!(select_label("all", &[]), "all");
}

#[test]
fn a_select_op_keeps_the_raw_key_and_the_renderer_resolves_its_label() {
    let options = vec![
        ("today".to_string(), "今日".to_string()),
        ("all".to_string(), "全部".to_string()),
    ];
    let view = PluginView {
        title: "夹具".to_string(),
        widgets: vec![Widget::Select {
            field: "period".to_string(),
            label: "统计周期".to_string(),
            value: "all".to_string(),
            options: options.clone(),
            refresh: true,
        }],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 900.0, 400.0), 0.0, &HashMap::new());
    let Some(POp::Select {
        value,
        options: drawn,
        ..
    }) = ops.first()
    else {
        panic!("下拉没走到 POp::Select");
    };
    assert_eq!(value, "all", "回写/比较仍用稳定 ASCII 键");
    assert_eq!(select_label(value, drawn), "全部", "值框画的是标签");
    // 接线：正文值框与弹窗 select 字段都必须经 select_label，不能再直接画原始 value。
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("select_label(value,options)"),
        "正文下拉值框必须经 select_label 取标签"
    );
    assert!(
        flat.contains("select_label(&f.value,&f.options)"),
        "弹窗 select 字段必须经 select_label 取标签"
    );
}

#[test]
fn stat_cards_keep_one_row_when_wide_and_wrap_instead_of_squeezing() {
    assert_eq!(stat_cards_height(1000.0, 0), 0.0, "空清单不占高度");
    assert!(stat_card_rects(rect(0.0, 0.0, 1000.0, 84.0), 0).is_empty());

    // 宽窗（1200 窗口的正文宽约 1132）：五张一行。
    let w = 1132.0;
    assert_eq!(stat_card_per_row(w, 5), 5);
    assert_eq!(stat_cards_height(w, 5), PV_STAT_CARD_H);
    let tiles = stat_card_rects(rect(10.0, 20.0, w, PV_STAT_CARD_H), 5);
    assert_eq!(tiles.len(), 5);
    let expect_w = (w - 4.0 * PV_STAT_CARD_GAP) / 5.0;
    for (i, t) in tiles.iter().enumerate() {
        assert!((t.top - 20.0).abs() < 0.01, "都应排在第一行");
        assert!((t.right - t.left - expect_w).abs() < 0.01);
        assert!((t.bottom - t.top - PV_STAT_CARD_H).abs() < 0.01);
        if i > 0 {
            let prev = tiles[i - 1];
            assert!((t.left - prev.right - PV_STAT_CARD_GAP).abs() < 0.01);
        }
    }
    assert!((tiles[4].right - (10.0 + w)).abs() < 0.01, "末张贴右边界");

    // 窄正文（500）：一行放 3 张 → 2 行，第二行两张按同一列宽，不把五张硬挤成一条。
    let w = 500.0;
    assert_eq!(stat_card_per_row(w, 5), 3);
    assert_eq!(
        stat_cards_height(w, 5),
        2.0 * PV_STAT_CARD_H + PV_STAT_CARD_GAP
    );
    let tiles = stat_card_rects(rect(0.0, 0.0, w, 200.0), 5);
    assert_eq!(tiles.len(), 5);
    let tile_w = (w - 2.0 * PV_STAT_CARD_GAP) / 3.0;
    for t in &tiles[..3] {
        assert!((t.top - 0.0).abs() < 0.01);
        assert!((t.right - t.left - tile_w).abs() < 0.01);
    }
    for t in &tiles[3..] {
        assert!((t.top - (PV_STAT_CARD_H + PV_STAT_CARD_GAP)).abs() < 0.01);
        assert!((t.right - t.left - tile_w).abs() < 0.01);
    }
    assert!((tiles[3].left - 0.0).abs() < 0.01);
    assert!(
        (tiles[3].right - tile_w).abs() < 0.01,
        "换行后从左边重新起排"
    );
}

#[test]
fn stat_cards_take_their_own_row_and_stay_inert_to_clicks() {
    let view = PluginView {
        title: "夹具".to_string(),
        widgets: vec![
            Widget::StatCards {
                cards: fixture_cards(5),
            },
            button("after"),
        ],
    };
    let area = rect(0.0, 0.0, 1132.0, 600.0);
    let ops = plugin_view_ops(&view, area, 0.0, &HashMap::new());
    let Some(POp::StatCards { rect: r, cards }) = ops.first() else {
        panic!("汇总卡没走到 POp::StatCards");
    };
    assert_eq!(cards.len(), 5);
    assert_eq!(r.bottom - r.top, PV_STAT_CARD_H);
    assert_eq!(r.right - r.left, 1132.0 - 32.0);
    let b = ops.get(1).expect("后面的按钮");
    assert!(
        b.bounds().top >= r.bottom,
        "汇总卡后面的控件压在了卡上: button top={} cards bottom={}",
        b.bounds().top,
        r.bottom
    );
    assert!(
        plugin_content_height(&view, area) >= PV_STAT_CARD_H,
        "内容高度没把汇总卡算进去"
    );
    assert!(
        !pv_op_claims_click(&ops[0], (r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0),
        "汇总卡是纯展示，不许吃掉点击"
    );
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(
        flat.matches("POp::StatCards{").count(),
        3,
        "POp::StatCards 只该出现在 bounds / 布局 / 绘制三处；多一处先问它是不是认领了点击"
    );
}

#[test]
fn heatmap_geometry_covers_every_week_and_the_gaps_between_cells_do_not_hit() {
    let cols = 53usize;
    let r = rect(32.0, 100.0, 1132.0, PV_HEATMAP_H);
    let g = heatmap_geom(r, cols);
    assert!(g.step > 0.0 && g.cell > 0.0 && g.cell < g.step);
    assert!(g.step <= 22.0, "宽窗里格子封顶，不撑成色块墙");
    // 网格整体留在卡片内：左让出星期列，右留出内边距。
    assert!(g.grid.left >= r.left + PV_HEAT_PAD_X + PV_HEAT_WEEKDAY_W - 0.01);
    assert!(
        g.grid.right <= r.right - PV_HEAT_PAD_X + 0.01,
        "grid right={} card right={}",
        g.grid.right,
        r.right
    );
    assert!(g.grid.top >= r.top + 40.0);
    assert!(g.grid.bottom < r.bottom - 30.0, "网格别压到底部图例行");
    // 首末格与每一列的中格都命中自己那一格。
    for &(col, row) in &[
        (0usize, 0usize),
        (0, 6),
        (1, 3),
        (26, 2),
        (cols - 1, 0),
        (cols - 1, 6),
    ] {
        let cr = heatmap_cell_rect(&g, col, row);
        assert_eq!(
            heatmap_cell_at(
                &g,
                cols,
                (cr.left + cr.right) / 2.0,
                (cr.top + cr.bottom) / 2.0
            ),
            Some((col, row)),
            "格 ({col},{row}) 的中心没命中自己"
        );
        // 四角也在格内（格子是闭合的 hit）。
        assert_eq!(heatmap_cell_at(&g, cols, cr.left, cr.top), Some((col, row)));
        assert_eq!(
            heatmap_cell_at(&g, cols, cr.right, cr.bottom),
            Some((col, row))
        );
    }
    // 相邻两格之间的缝不算命中（与柱状图槽缝同一口径）。
    let a = heatmap_cell_rect(&g, 10, 3);
    let b = heatmap_cell_rect(&g, 11, 3);
    let gap_x = (a.right + b.left) / 2.0;
    assert!(
        heatmap_cell_at(&g, cols, gap_x, (a.top + a.bottom) / 2.0).is_none(),
        "列缝被并进了旁边的格子"
    );
    let below = heatmap_cell_rect(&g, 10, 4);
    let gap_y = (a.bottom + below.top) / 2.0;
    assert!(
        heatmap_cell_at(&g, cols, (a.left + a.right) / 2.0, gap_y).is_none(),
        "行缝被并进了旁边的格子"
    );
    // 卡片里网格之外不吃命中。
    assert!(heatmap_cell_at(&g, cols, r.left + 2.0, r.top + 2.0).is_none());
    assert!(heatmap_cell_at(&g, cols, r.right - 2.0, r.top + 2.0).is_none());
    assert!(heatmap_cell_at(&g, cols, r.left + 2.0, r.bottom - 2.0).is_none());

    // 最小窗口（960 → 正文宽 896）里还能排下 53 列 7 行，格子不退化。
    let narrow = rect(32.0, 100.0, 896.0, PV_HEATMAP_H);
    let ng = heatmap_geom(narrow, cols);
    assert!(ng.cell >= 8.0, "最窄窗口格子还有 {}px", ng.cell);
    assert!(ng.grid.right <= narrow.right - PV_HEAT_PAD_X + 0.01);
    assert!(ng.grid.bottom < narrow.bottom - 30.0);
}

#[test]
fn heatmap_colours_come_from_the_theme_as_opaque_levels_not_blended_accent() {
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        !flat.contains("heat_level_alpha"),
        "热力图叠 alpha 的旧档位必须退场，否则第一档又和空格子分不清"
    );
    assert_eq!(
        flat.matches("p.brush(p.pal.heat_color(").count(),
        6,
        "三张网格（日历热力图 / 活跃日历 / 活跃节奏）的日格与图例都只取主题实色"
    );
}

#[test]
fn a_heatmap_takes_its_own_row_stays_inert_and_keeps_its_grid() {
    let grid = fixture_grid();
    let view = PluginView {
        title: "夹具".to_string(),
        widgets: vec![Widget::Heatmap(grid.clone()), button("after")],
    };
    let area = rect(0.0, 0.0, 1132.0, 600.0);
    let ops = plugin_view_ops(&view, area, 0.0, &HashMap::new());
    let Some(POp::Heatmap {
        rect: r,
        grid: stored,
    }) = ops.first()
    else {
        panic!("热力图没走到 POp::Heatmap");
    };
    assert_eq!(r.bottom - r.top, PV_HEATMAP_H, "卡片高度必须由那一处常量定");
    assert_eq!(r.right - r.left, 1132.0 - 32.0);
    assert_eq!(stored, &grid, "格子/月份刻度/说明原样交给渲染器");
    assert_eq!(stored.columns.len(), 53);
    assert_eq!(stored.columns[0][0].as_ref().unwrap().tip, "c0 r0");
    let b = ops.get(1).expect("后面的按钮");
    assert!(
        b.bounds().top >= r.bottom,
        "热力图后面的控件压在了图上: button top={} heat bottom={}",
        b.bounds().top,
        r.bottom
    );
    assert!(
        plugin_content_height(&view, area) >= PV_HEATMAP_H,
        "内容高度没把热力图算进去 ⇒ 滚动位置会被夹过头"
    );
    assert!(
        !pv_op_claims_click(&ops[0], r.left + 100.0, r.top + 100.0),
        "热力图是纯展示（悬停由绘制顺手记 tip），不许认领点击"
    );
    assert!(
        !pv_op_claims_click(&ops[0], r.left + 200.0, r.top + 60.0),
        "热力图任一点都不能吃掉下面控件的点击"
    );
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(
        flat.matches("POp::Heatmap{").count(),
        4,
        "POp::Heatmap 只该出现在 bounds / 布局 / 绘制 / 只悬停热区（pv_hot_rects）四处；\
         多一处先问它是不是认领了点击"
    );
    assert!(
        flat.contains("POp::Heatmap{rect:r,grid}=>draw_heatmap(p,*r,grid,vs,tip)"),
        "绘制分支必须把 vs 与 tip 交给热力图，悬停读数才接得上"
    );
}

#[test]
fn a_heatmap_with_future_and_empty_cells_is_still_a_valid_op() {
    // 空日期/未来日期的格子用 None 表示：渲染器跳过它，不因为缺 tip 就 panic 或错位。
    let grid = HeatGrid {
        columns: vec![
            std::array::from_fn(|row| {
                if row < 3 {
                    Some(HeatCell {
                        level: 0,
                        tip: "2026-12-14 周一 · 无记录".to_string(),
                    })
                } else {
                    None
                }
            }),
            [None, None, None, None, None, None, None],
        ],
        months: Vec::new(),
        note: String::new(),
        summary: String::new(),
    };
    let view = PluginView {
        title: "夹具".to_string(),
        widgets: vec![Widget::Heatmap(grid)],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 900.0, 500.0), 0.0, &HashMap::new());
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].bounds().bottom - ops[0].bounds().top, PV_HEATMAP_H);
}

#[test]
fn heatmap_hot_cells_cover_the_full_grid_for_tooltip_dwell_but_never_become_click_targets() {
    let view = PluginView {
        title: "夹具".to_string(),
        widgets: vec![Widget::Heatmap(fixture_grid()), button("after")],
    };
    let ops = plugin_view_ops(&view, rect(0.0, 0.0, 1132.0, 600.0), 0.0, &HashMap::new());
    let Some(POp::Heatmap { rect: r, grid }) = ops.first() else {
        panic!("热力图没走到 POp::Heatmap");
    };
    let g = heatmap_geom(*r, grid.columns.len());
    let hot = pv_hot_rects(&ops);
    assert_eq!(
        hot.len(),
        53 * 7,
        "53 列 × 7 行都要有悬停落点（含今天之后的空格）"
    );
    assert_eq!(hot[0], heatmap_cell_rect(&g, 0, 0));
    assert_eq!(hot[53 * 7 - 1], heatmap_cell_rect(&g, 52, 6));
    // 能点的格子只来自按钮；热力图一个都不进 pv_targets（否则会亮手型、像能点）。
    let targets = pv_targets_of(&ops);
    assert_eq!(targets.len(), 1, "只有按钮是可点目标: {targets:?}");
    assert!(
        targets.iter().all(|t| !hot.contains(&t.rect)),
        "热力图日格混进了可点/亮手型的目标表"
    );
    // 接线：只悬停的 Ctl 必须让 tooltip 计时跑起来，但光标仍是箭头。
    let flat: String = crate::src_scan_util::prod_src()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("self.pv_hot.iter().any(|r|hit(*r,x,y))"),
        "control_at 必须把热力图日格报成一个悬停目标，tooltip_ready 才会打开"
    );
    assert!(
        flat.contains("returnSome(Ctl::PvTip)") || flat.contains("Ctl::PvTip"),
        "热力图日格要有自己的只悬停 Ctl"
    );
    assert!(
        flat.contains("Ctl::WinBtn(_)|Ctl::PvTip"),
        "只悬停的日格必须保持箭头光标（不可点的不该亮手型）"
    );
}
