use super::{empty_select_note, rect, select_menu_geom};

#[test]
fn an_empty_select_menu_says_so_instead_of_drawing_a_blank_card() {
    assert_eq!(empty_select_note(0), Some("没有可选项"));
    assert_eq!(empty_select_note(1), None, "有选项时不该多出这一句");

    // 空菜单那一格装得下那行字：菜单高 = 1×24 + 8，文字 18 高、顶部留 4。
    let (menu, items, _) = select_menu_geom(rect(100.0, 100.0, 260.0, 24.0), 0, 0, 1200.0, 860.0);
    assert!(items.is_empty(), "空 options 不该排出任何选项格");
    assert!(
        menu.bottom - menu.top >= 4.0 + 18.0,
        "空菜单那一格装不下一行字：{menu:?}"
    );

    // 接线：画的那一头用这句空态（函数名在别处出现不算）。
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("if let Some(note) = empty_select_note(sel.options.len()) {"),
        "空下拉又画成一块空白卡"
    );
}
