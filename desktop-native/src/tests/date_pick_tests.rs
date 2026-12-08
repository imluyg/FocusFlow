use super::*;

/// 日历网格按周一开头；2 月/闰年与上下月的步进都在这里钉住。
#[test]
fn the_calendar_grid_starts_on_monday_and_handles_leap_years() {
    // 2024-01-01 是周一、2024-02-01 是周四（周一记 0）。
    assert_eq!(dp_first_weekday(2024, 1), 0);
    assert_eq!(dp_first_weekday(2024, 2), 3);
    assert_eq!(dp_days_in_month(2026, 2), 28);
    assert_eq!(dp_days_in_month(2028, 2), 29);
    assert_eq!(dp_days_in_month(2026, 12), 31);
    // 年份被夹在 1..=9999：12 月的“下个月 1 号”造不出来，旧实现会退成 30。
    assert_eq!(dp_days_in_month(9999, 12), 31);
    assert_eq!(dp_days_in_month(9999, 2), 28);
    assert_eq!(dp_days_in_month(2026, 13), 30, "非法月份保持旧的兜底值");
}

#[test]
fn month_steps_cross_the_year_boundary_both_ways() {
    assert_eq!(dp_month_add(2026, 1, -1), (2025, 12));
    assert_eq!(dp_month_add(2026, 12, 1), (2027, 1));
    assert_eq!(dp_month_add(2026, 3, -14), (2025, 1));
    // 可表示区间的两头：再往前/后翻不能绕回同年的另一头。
    assert_eq!(dp_month_add(9999, 12, 1), (9999, 12));
    assert_eq!(dp_month_add(1, 1, -1), (1, 1));
}

/// 字段里的年份是外部输入：翻月时整年乘 12 不许溢出（release 是 abort，
/// debug 是 panic），越界的年份打开时退回今天。
#[test]
fn a_typed_out_of_range_year_cannot_overflow_the_month_stepper() {
    assert_eq!(dp_month_add(i32::MAX, 12, 1), (9999, 12));
    assert_eq!(dp_month_add(i32::MIN, 1, -1), (1, 1));
    let (ty, tm, _) = dp_today();
    assert_eq!(dp_parse("999999999-01-01").0, ty, "越界年份要退回今天");
    assert_eq!(dp_parse("999999999-01-01").1, tm);
    assert_eq!(dp_parse("0000-01-01").0, ty, "0 年不是合法年份");
}

/// 打开时落在字段当前那个月；认不出的值退回今天，不能把选择器开在"2026 年 13 月"。
#[test]
fn the_current_value_decides_which_month_opens() {
    assert_eq!(dp_parse("2026-8-6"), (2026, 8, Some((2026, 8, 6))));
    assert_eq!(dp_parse("2026-02-31"), (2026, 2, None));
    let (ty, tm, _) = dp_today();
    assert_eq!(dp_parse("2026-13-01").0, ty);
    assert_eq!(dp_parse("2026-13-01").1, tm);
    assert_eq!(dp_parse("").1, tm);
}
