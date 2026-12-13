use crate::ui::views::analytics::{category_rows_top, category_shares};

/// 四条占比显示之和必须正好 100.0：逐行取整会给出 100.1，屏上像算错。
#[test]
fn the_four_shares_always_add_up_to_one_hundred() {
    let total = 1_398_600;
    let parts = [186_832, 24_000, 366_213, 821_555];
    let s = category_shares(parts, total);
    let sum: f64 = s.iter().sum();
    assert!((sum - 100.0).abs() < 1e-9, "四条加起来是 {sum}：{s:?}");

    // 真实那一组：13.4 / 26.2 / 60.5 的逐行取整是 100.1。
    let s = category_shares(
        [
            51 * 3600 + 53 * 60,
            0,
            101 * 3600 + 43 * 60,
            234 * 3600 + 49 * 60,
        ],
        388 * 3600 + 38 * 60,
    );
    let sum: f64 = s.iter().sum();
    assert!((sum - 100.0).abs() < 1e-9, "真实那组是 {sum}: {s:?}");
}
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
