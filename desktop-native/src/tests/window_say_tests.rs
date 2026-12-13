use super::*;
use crate::data::Compare;

/// 「日均」那张卡下面那半句要跟着它**实际除过去的天数**说话。
///
/// 改前是无条件写「按周期窗口」：`总计` 那一档除的是全历史里记到过次数的天数
/// （`data::avg_divisor`），数额早修对了、话还说反 —— 而屏上这半句就是用户判断
/// "这个日均算的是什么"的唯一依据。三条腿：窗口档说窗口、总计档说全历史并且
/// **不许**再出现"窗口"二字、分母为 0 时兜成 1（不许写出除不动的那句话）。
#[test]
fn the_average_card_says_which_days_it_divided_by() {
    let window = Snapshot {
        period: 30,
        avg_days: 30,
        ..Default::default()
    };
    let line = avg_sub(&window);
    assert!(
        line.contains("窗口") && line.contains("30"),
        "有限窗口要说窗口天数: {line}"
    );
    assert!(!line.contains("全历史"), "窗口那一档不许念成全历史: {line}");

    let all = Snapshot {
        period: 0,
        avg_days: 412,
        ..Default::default()
    };
    let line = avg_sub(&all);
    assert!(
        line.contains("全历史") && line.contains("412"),
        "总计档要说全历史那几个字与实际天数: {line}"
    );
    assert!(
        !line.contains("窗口"),
        "「按周期窗口」正是总计档说谎的那句话: {line}"
    );

    let zero = Snapshot {
        period: 0,
        avg_days: 0,
        ..Default::default()
    };
    assert!(
        avg_sub(&zero).contains('1'),
        "分母为 0 要兜成 1，不许写「按全历史 0 天」: {}",
        avg_sub(&zero)
    );
}

/// 空榜那三句里的窗口必须就是这三屏数的那一段。
/// 卡片角落那句「较上期」：涨、跌、持平三种都要说得对，上期没有记录时**不许**印 +100%。
///
/// 这句话旁边就是卡片主数字，用户不会去核对它的分母；把“上期空”与“真的一次没按”
/// 印成同一个 +100%，是这一族里最容易糊过去、也最难被发现的一种。
#[test]
fn the_compare_line_never_invents_a_percentage_out_of_no_data() {
    let up = Compare {
        recent: 112,
        prior: 100,
        same_hour: false,
    };
    assert_eq!(compare_text(Some(&up)).as_deref(), Some("较上期 +12%"));
    let down = Compare {
        recent: 92,
        prior: 100,
        same_hour: false,
    };
    assert_eq!(compare_text(Some(&down)).as_deref(), Some("较上期 -8%"));
    let flat = Compare {
        recent: 100,
        prior: 100,
        same_hour: false,
    };
    assert!(compare_text(Some(&flat)).unwrap().contains("持平"));
    // 四舍五入到 0 也按持平说，不许写成 +0%。
    let almost = Compare {
        recent: 1004,
        prior: 1000,
        same_hour: false,
    };
    assert!(compare_text(Some(&almost)).unwrap().contains("持平"));

    let same_hour = Compare {
        recent: 50,
        prior: 0,
        same_hour: true,
    };
    let line = compare_text(Some(&same_hour)).unwrap();
    assert!(
        line.contains("较昨同期") && line.contains("无数据"),
        "今日档要念昨日同时段: {line}"
    );
    assert!(
        !line.contains('%'),
        "上期没有记录时不许编一个百分比: {line}"
    );
    assert_eq!(compare_text(None), None, "总计档没有上期，一个字都不该画");
}

/// 空榜那三句里的窗口必须就是这三屏数的那一段。
///
/// 改前把「今日」写死在三句话里，而这三屏读的是 `window_days(period)` 那一段
/// （`总计` 那一档是全历史）：切到近 30 天看到空榜，屏上说"今日还没有记录"，
/// 用户就去翻今天的数据 —— 与它无关。`pending` 那一臂讲的是还没落库的**今日**增量，
/// 与窗口无关，所以只有它保留"今日"的含义，且不许同时冒出两个窗口。
#[test]
fn the_empty_board_line_names_the_window_it_counted() {
    let apps = empty_board_line(1, "近 30 天", 0, 10, &[], "应用时长");
    assert!(
        apps.contains("近 30 天") && !apps.contains("今日"),
        "应用那一屏读的是 30 天，不许说今日: {apps}"
    );
    let dev = empty_board_line(2, "全部", 0, 10, &[], "设备统计");
    assert!(
        dev.contains("全部") && !dev.contains("今日"),
        "总计档的榜是全历史: {dev}"
    );
    let keys = empty_board_line(0, "近 7 天", 0, 10, &[], "按键统计");
    assert!(
        keys.contains("近 7 天") && keys.contains("还没有记录"),
        "排行那一屏同样跟着窗口: {keys}"
    );
    let pending = empty_board_line(0, "近 30 天", 12, 10, &[], "按键统计");
    assert!(
        pending.contains("还没落库") && pending.contains("12"),
        "有增量时说的是落库节奏: {pending}"
    );
    assert!(
        !pending.contains("还没有记录"),
        "不许给两个窗口口径: {pending}"
    );
    // 读不出来 ≠ 没有：这一栏有年份缺读时，整句换成"下界"口径。
    let gaps = vec!["2025 年库按键统计读不出来: 盘睡了".to_string()];
    let keys_bad = empty_board_line(0, "近 7 天", 0, 10, &gaps, "按键统计");
    assert!(
        keys_bad.contains("没读全") && !keys_bad.contains("还没有记录"),
        "缺读不许印成没有: {keys_bad}"
    );
    // 别的栏缺读不许串到应用那一屏（`gap_years` 按域名筛）。
    let apps_ok = empty_board_line(1, "近 30 天", 0, 10, &gaps, "应用时长");
    assert!(
        apps_ok.contains("还没有应用时长"),
        "按键的缺读串到应用屏了: {apps_ok}"
    );
}

/// 打卡条今天那颗点不许与同一页的进度条对着说话。
///
/// `g.days` 末位吃的是"库值 + 未落库增量"，而 `flush_pending` 把一批从内存取走、还没写进
/// SQLite 的那一瞬两边都没有它（`collect::today_total` 的注释记着实测 `5 → 0 → 5`）；
/// 进度条与「今日 x / 目标 y」读的是那条权威值 ⇒ 同一页绿条配灰点，屏上自己跟自己讲
/// "今天到底达没达标"。四条腿：达标时末格跟着亮、没过线时末格跟着灭、
/// 末格不是今天（刚跨午夜的那一拍旧快照）一个字都不改、其余六格永远不动（读库是对的）。
#[test]
fn the_newest_dot_follows_the_authoritative_today() {
    use focusflow_core::stats::GoalStatus;
    let g = |days: Vec<(String, i64, bool)>| GoalStatus {
        goal: 10,
        today: 0,
        today_met: false,
        streak: 0,
        best: 0,
        days,
    };
    let d = |s: &str, met: bool| (s.to_string(), 0, met);
    let week = vec![
        d("2026-10-28", true),
        d("2026-10-29", false),
        d("2026-10-30", true),
        d("2026-10-31", false),
        d("2026-11-01", true),
        d("2026-11-02", true),
        d("2026-11-03", false),
    ];

    let met = goal_dot_states(&g(week.clone()), "2026-11-03", true);
    assert_eq!(
        met,
        vec![true, false, true, false, true, true, true],
        "只有今天那一格能被进度条那份读数改写"
    );

    let mut last_lit = week.clone();
    last_lit[6].2 = true;
    let met = goal_dot_states(&g(last_lit), "2026-11-03", false);
    assert!(!met[6], "进度条没过线时，今天那颗不许自己亮着");
    assert_eq!(
        met[..6].to_vec(),
        vec![true, false, true, false, true, true],
        "其余六格读的是已经落库的日子，不该被今天的读数改动"
    );

    let met = goal_dot_states(&g(week.clone()), "2026-11-04", true);
    assert_eq!(
        met,
        vec![true, false, true, false, true, true, false],
        "末格是昨天（刚跨过午夜那一拍）时不许拿今天的读数去点它"
    );

    // 接线腿：画点那一圈必须吃这个函数，且喂进去的是进度条那份 `met`
    // 目标条已经搬到 `ui/views/analytics.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let flat: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(
        flat.matches("goal_dot_states(g,&today_str,met)").count(),
        1,
        "点那一圈没接上进度条那份权威读数，实得 {}",
        flat.matches("goal_dot_states(g,&today_str,met)").count()
    );
    assert_eq!(
        flat.matches("for(i,(_,_,dmet))in g.days.iter()").count(),
        0,
        "画点又改回直接吃 g.days（今天那颗会与进度条对着说）"
    );

    assert!(
        goal_dot_states(&g(vec![]), "2026-11-03", true).is_empty(),
        "空清单不许 panic，也不许凭空造出一格"
    );
}
