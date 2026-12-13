/// 归类菜单（F-3）：四项固定顺序；命中只认菜单项矩形，点菜单外回 None
/// （点击分发据此决定"关菜单"还是"归类"）。
#[test]
fn the_category_menu_has_four_items_and_maps_hits() {
    use super::{cat_menu_geom, cat_menu_item_at, rect, CatMenu, CAT_MENU_ITEMS};
    assert_eq!(CAT_MENU_ITEMS, ["专注", "中性", "分心", "取消归类"]);
    let menu = CatMenu {
        app: "code.exe".to_string(),
        anchor: rect(100.0, 100.0, 200.0, 22.0),
        hover: None,
    };
    let (m, items) = cat_menu_geom(&menu, 1200.0, 860.0);
    assert_eq!(items.len(), 4, "三类 + 取消归类");
    for (i, r) in items.iter().enumerate() {
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        assert_eq!(
            cat_menu_item_at(&menu, 1200.0, 860.0, cx, cy),
            Some(i),
            "第 {i} 项命不中"
        );
    }
    assert_eq!(
        cat_menu_item_at(&menu, 1200.0, 860.0, m.left - 10.0, m.top - 10.0),
        None,
        "菜单外必须交给\"关菜单\"那一支"
    );
}
