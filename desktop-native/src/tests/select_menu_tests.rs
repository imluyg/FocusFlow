use super::{empty_select_note, rect, select_menu_geom, select_menu_owner, PvSelect};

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

/// 下拉菜单按**页面 id** 认领，不是按展示标题：记账本的 id 是 `accounting`、
/// 标题是「记账本」。两边拿错就会「点值框有状态、菜单却一格都不画」。
#[test]
fn the_select_menu_is_owned_by_the_page_id_not_by_its_title() {
    let sel = PvSelect {
        plugin: "accounting".to_string(),
        field: "f_cat".to_string(),
        value: "全部".to_string(),
        options: vec![("全部".to_string(), "全部".to_string())],
        anchor: rect(100.0, 100.0, 260.0, 24.0),
        scroll: 0,
    };
    assert!(
        select_menu_owner(Some(&sel), "accounting").is_some(),
        "用页面 id 必须能认领到这个下拉"
    );
    assert!(
        select_menu_owner(Some(&sel), "记账本").is_none(),
        "拿展示标题去比对会认领失败（旧缺陷）"
    );
}

/// 接线守卫：绘制那一头必须把**稳定 id** 一起交给 `draw_screen`，并且画菜单时按 id 认领。
/// 只测纯函数挡不住调用方又把展示标题塞回来（旧缺陷正是这样来的）。
#[test]
fn the_paint_side_hands_the_page_id_to_the_select_menu_filter() {
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("(id.as_str(), title, view)"),
        "app_paint 没把页面 id 和展示标题分开交出去"
    );
    assert!(
        prod.contains("select_menu_owner(pv_select, id)"),
        "画下拉菜单那一头没按页面 id 认领"
    );
}
