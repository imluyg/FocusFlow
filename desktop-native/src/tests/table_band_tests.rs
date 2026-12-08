use super::{hit, left_card, table_row_band};

#[test]
fn the_rank_row_band_covers_the_card_not_the_neighbours() {
    let (w, h) = (1000.0, 860.0);
    let card = left_card(w, h);
    let r = table_row_band(card, 300.0, 24.0);
    assert_eq!((r.left, r.right), (card.left, card.right));
    assert!(
        hit(r, card.left + 5.0, 310.0),
        "卡片内边距里点得到，悬停也要亮"
    );
    assert!(
        !hit(r, card.right + 20.0, 310.0),
        "指针在右侧趋势图上，不许点亮左表那一行"
    );
    assert!(!hit(r, card.left - 10.0, 310.0), "卡片外面不许点亮");
    assert!(!hit(r, card.left + 5.0, 325.0), "行间空档不归这一行");

    // 悬停与点击读同一个函数，不是各写一套坐标。
    // O1.1：行带与命中已拆到 `layout.rs`。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    assert!(
        prod.contains("if hit(table_row_band(card, y0, g.row_h), x, y) {"),
        "命中函数没有读那一份行带"
    );
    for call in [
        "table_row_at(count, &g, card, self.view, self.scroll, x, y)",
        "table_row_at(count, &g, r, self.view, self.scroll, x, y)",
    ] {
        assert!(
            prod.contains(call),
            "悬停或点击没有走 table_row_at：缺 {call}"
        );
    }
}
