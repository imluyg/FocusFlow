use crate::ui::views::analytics::category_rows_top;

/// 空态那两句提示占着卡片 72..~114：四条占比行必须从它下面起。
///
/// 这条来自第一次真窗口截图验收：提示与「专注」标签叠成一片，而编译、门禁全绿。
#[test]
fn the_empty_focus_state_pushes_the_bars_below_its_two_lines() {
    let top = 292.0;
    let normal = category_rows_top(true, top + 36.0, top);
    assert_eq!(normal, top + 64.0, "有归类时条子仍从 64 起");
    let empty = category_rows_top(false, top + 36.0, top);
    assert!(
        empty > top + 114.0,
        "空态提示画到 ~114，条子必须在它下面: {empty}"
    );
    assert_eq!(empty, top + 122.0);
}
