use super::*;

fn d(y: i32, m: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// 周报是唯一没有转义的导出面：导入数据里的键名、用户起的设备别名会原样进表格。
/// `|` 拆列、`<` 在允许内联 HTML 的查看器里生效，两种都必须在落盘前处理掉。
#[test]
fn the_weekly_markdown_escapes_cells_from_external_data() {
    assert_eq!(md_cell("Ctrl|C"), "Ctrl\\|C");
    assert_eq!(md_cell("<img src=x>"), "&lt;img src=x&gt;");
    assert_eq!(md_cell("A&B"), "A&amp;B");
    assert_eq!(md_cell("两行\n名字"), "两行 名字");
    // 原文里反斜杠紧挨竖线时，只把竖线换成 `\|` 会留下 `\\|`：Markdown 先把
    // `\\` 读成字面反斜杠，后面的竖线仍是列分隔符，整行表格照样被拆列。
    // 反斜杠必须先自己转义成 `\\`，再转义竖线。
    assert_eq!(md_cell("a\\|b"), "a\\\\\\|b");

    // 生产段三处表格（键名 / 应用名 / 设备名）都要过它，外加"最高单日"那一句。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    assert_eq!(
        prod.matches("md_cell(").count(),
        5,
        "定义 1 处 + 四个使用点（最高单日 / 键名 / 应用名 / 设备名）；少一处就是那一列没转义"
    );
    for old in ["\"| {} | {} |\", k,", "\"| {} | {} |\", name,"] {
        assert!(!prod.contains(old), "还有一列把外部名字原样写进表格：{old}");
    }
}

/// 「有 N 个年度库没读全」数的是**几本库**，不是几条读数。
///
/// 一年一份文件，而那一年读不动时按键统计／应用时长／设备统计三栏各记一条
/// （年份相同、域名不同 ⇒ `sort` + `dedup` 也并不掉）。从前周报那句直接念
/// `gaps.len()`：一本读不动的库被说成三本，跨年那一周说成六本 —— 而这句话正是
/// "上面那些数字只是下界"的凭据，念错本数没人会去核对。
///
/// 三条腿：①同年三条 ⇒ 1 本 / 3 处，并且**不许**出现"有 3 个"；②两个年份四条 ⇒ 2 本 / 4 处；
/// ③形状对不上的那条整串自成一类（吞掉一次读不动＝把下界念成实测，并进某一年＝少报一本）。
/// 最后再加一条"全都读到时不多一个字"，钉住空清单那一支。
#[test]
fn the_weekly_report_counts_libraries_not_domain_lines() {
    let one_year = vec![
        "2025 年库按键统计读不出来: 盘睡了".to_string(),
        "2025 年库应用时长读不出来: 盘睡了".to_string(),
        "2025 年库设备统计读不出来: 盘睡了".to_string(),
    ];
    let line = weekly_gap_sentence(&one_year);
    assert!(
        line.contains("有 1 个年度库") && line.contains("3 处读数"),
        "三条同年的缺读只有**一本**库，而清单长度也要一起给: {line}"
    );
    assert!(!line.contains("有 3 个"), "不许把一本念成三本: {line}");
    assert!(line.contains("盘睡了"), "原因尾巴得跟着走出去: {line}");

    let mut two_years = one_year.clone();
    two_years.push("2024 年库每日趋势读不出来: 打不开".to_string());
    let line = weekly_gap_sentence(&two_years);
    assert!(
        line.contains("有 2 个年度库") && line.contains("4 处读数"),
        "两个年份四条读数: {line}"
    );

    let odd = vec![
        "2025 年库按键统计读不出来: x".to_string(),
        "读不出是哪一年的那一句".to_string(),
    ];
    let line = weekly_gap_sentence(&odd);
    assert!(
        line.contains("有 2 个年度库") && line.contains("读不出是哪一年的那一句"),
        "形状对不上那条要自成一类、既不许被吞也不许并进任何一年: {line}"
    );

    assert_eq!(
        weekly_gap_sentence(&[]),
        "",
        "全都读到了就多一个字都不许说（空报告里冒出一句警告也是病）"
    );
}

/// 周一边界最容易判错：周一当天要的是"刚过去的那一周"（上周一），不是今天。
#[test]
fn last_week_starts_on_monday_of_the_previous_week() {
    let cases = [
        (d(2026, 10, 26), d(2026, 10, 19)), // 周一 → 上周一
        (d(2026, 10, 27), d(2026, 10, 19)), // 周二
        (d(2026, 11, 1), d(2026, 10, 19)),  // 周日（本周还没过完）
        (d(2026, 11, 2), d(2026, 10, 26)),  // 跨月的下一个周一
        (d(2027, 1, 1), d(2026, 12, 21)),   // 跨年
    ];
    for (today, want) in cases {
        assert_eq!(last_week_start(today), want, "{today} 的上周一算错");
    }
}

/// 周报设备榜按**身份键**归并，不按展示名：两台不同设备可以起同一个别名
/// （`merge_device_rows` 明确保留"用户说了算"），按名字并会把它们合成一行、
/// 次数相加 —— 而设备页上它们是两行。
#[test]
fn two_devices_sharing_an_alias_stay_two_rows_in_the_weekly_board() {
    let rows = vec![
        ("hid#vid_a&pid_1#x".to_string(), "鼠标".to_string(), 5),
        ("hid#vid_b&pid_2#y".to_string(), "鼠标".to_string(), 3),
        ("hid#vid_a&pid_1#x".to_string(), "鼠标".to_string(), 2),
    ];
    let got = merge_week_devices(rows);
    assert_eq!(got.len(), 2, "共用一个别名的两台设备仍是两行: {got:?}");
    assert_eq!(
        got[0],
        ("鼠标".to_string(), 7),
        "同一台设备跨天出现的次数要合并"
    );
    assert_eq!(got[1], ("鼠标".to_string(), 3));
}

/// 接线腿：「设备输入合计」那一句必须求和**在截断之前**。
///
/// 换到之后求和的症状不是红、是那句安静地少报：一周里只用过十几次的设备被排到 10 名
/// 开外，报告照出、TOP 10 那张表照少，两个数各看各的都"像对的"。周报要真跑（读库、写文件、
/// 按自然周取窗口）无头造不出来，所以钉的是同一份源码里的先后次序。
#[test]
fn the_weekly_report_sums_devices_before_it_cuts_the_list() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod: String = src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let sum_at = prod
        .find("let device_total: i64 = devices.iter().map(|(_, v)| *v).sum()")
        .expect("设备那一句「合计」的求和不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let trunc_at = prod
        .find("devices.truncate(10)")
        .expect("TOP 10 那一刀不见了（它没了这条判据就没意义，要一起改）");
    assert!(
        sum_at < trunc_at,
        "求和必须排在截断之前：合计={sum_at} 截断={trunc_at} —— \
             先切 10 行再求和，那句「设备输入合计」就只念前 10 名"
    );
}

/// 文件名里的日期就是上周一：手动生成与"要不要自动生成"共用这一份算法。
#[test]
fn the_report_file_name_carries_the_week_start_date() {
    let path = weekly_report_path(d(2026, 10, 26));
    assert!(
        path.ends_with("weekly-2026-10-19.md"),
        "实际：{}",
        path.display()
    );
    assert!(path.to_string_lossy().contains("reports"));
}
