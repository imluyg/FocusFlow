use super::*;

/// 键名表的截断规则：截断时最后一行让给「其余 N 类」，不截断时不浪费那一行。
#[test]
fn the_key_table_plan_keeps_a_row_for_the_remainder() {
    assert_eq!(key_table_plan(4, 3), (3, false), "装得下就全画");
    assert_eq!(key_table_plan(4, 4), (4, false), "刚好装满不算截断");
    assert_eq!(key_table_plan(4, 9), (3, true), "截断时留一行写汇总");
    assert_eq!(key_table_plan(1, 9), (0, true), "只剩一行：全让给汇总");
    assert_eq!(key_table_plan(0, 9), (0, true), "一行都没有也要说还有几类");
    assert_eq!(key_table_plan(3, 0), (0, false), "没有键名就不多一行");
}

/// 弹窗放大到 560 之后，键名栏必须夹在统计行与趋势图之间；矮屏按实际高度缩行数。
#[test]
fn the_detail_dialog_keeps_the_key_band_between_the_stats_and_the_trend() {
    for h in [1080.0_f32, 768.0, 600.0, 480.0] {
        let (dialog, close) = detail_rects(1200.0, h);
        let (kt, kb) = key_band(&dialog);
        assert!(kb > kt, "{h}: 键名栏上下界反了 {kt}..{kb}");
        // 统计区最后一行在 top + 96 + 26×5 + 18，键名栏必须落在它下面
        assert!(kt >= dialog.top + 244.0, "{h}: 键名栏压住统计行");
        // 趋势图标题在 bottom - 94，键名栏不许越过去
        assert!(kb <= dialog.bottom - 94.0, "{h}: 键名栏压住趋势图标题");
        // 关闭按钮仍在弹窗里
        assert!(
            close.right <= dialog.right && close.bottom <= dialog.bottom,
            "{h}: 关闭按钮跑出弹窗"
        );
        if h >= 768.0 {
            assert!(
                key_rows_that_fit(&dialog) >= 6,
                "{h}: 常规窗口至少要画 6 行键名，实得 {}",
                key_rows_that_fit(&dialog)
            );
        }
    }
    // 极限矮窗：行数收敛到 0，不 panic、不算出负高度
    let (tiny, _) = detail_rects(1200.0, 300.0);
    assert_eq!(key_rows_that_fit(&tiny), 0);
}
