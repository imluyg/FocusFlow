use super::*;

/// 生产文本（整行注释与 `///` 一并滤掉：这条守卫曾被"把调用整块注释掉"假绿过一次，
/// 注释里那句话与针脚可以逐字相同）。
fn prod() -> String {
    crate::src_scan_util::prod_src()
}

/// 夹具：榜里这一轮读回来 100 次（字母 70 + 鼠标 30），另有 50 次还没落库；
/// 设备那一趟是侧信道，只读回来 40 次；应用那趟 50 秒。
fn snap() -> data::Snapshot {
    data::Snapshot {
        period: -1,
        period_total: 150,
        rank: vec![("a".to_string(), 70i64), ("b".to_string(), 30i64)],
        group: vec![
            ("字母键".to_string(), 70i64),
            ("鼠标点击".to_string(), 30i64),
        ],
        mouse_total: 30,
        keyboard_total: 70,
        device_total: 40,
        devices: vec![data::DevRow {
            key: "k1".to_string(),
            name: "鼠标".to_string(),
            auto_name: "鼠标".to_string(),
            has_alias: false,
            kind: "mouse".to_string(),
            count: 40,
        }],
        app_total: 50,
        apps: vec![("x".to_string(), 25i64)],
        ..Default::default()
    }
}

/// 纯算式那一条：给什么数除什么数，分母没答案就念 `0.0%`。
#[test]
fn share_text_divides_by_what_it_is_handed() {
    assert_eq!(share_text(30, 60), "50.0%");
    assert_eq!(share_text(1, 3), "33.3%");
    assert_eq!(
        share_text(5, 0),
        "0.0%",
        "一个数都没有，就没有「占了百分之几」这回事"
    );
    assert_eq!(share_text(5, -2), "0.0%", "分母是坏值也不许除出负占比");
    assert_eq!(share_text(-5, 100), "0.0%", "分子是历史坏行不许念成负占比");
}

/// 导出里每一栏的「占比」按**自己那一趟**除：键鼠那栏按榜的总数，设备那栏按设备那趟。
///
/// 旧的形状是六处各写各的除法，其中四处（含这两栏）拿的是卡片那个含未落库增量的
/// `period_total`：同一份 CSV 里「键鼠排行」按 150 除到 46.7%，而那一栏自己加起来
/// 根本到不了 100%；设备那栏更绕，分子是 Raw Input 侧信道、分母是主链路总数，
/// 除出来的是两把尺子的商。
#[test]
fn each_exported_column_divides_by_its_own_read() {
    let s = snap();
    let csv = export_csv_text(&s);
    let mut wrong: Vec<String> = Vec::new();
    for want in [
        "1,a,70,70.0%\r\n",
        "2,b,30,30.0%\r\n",
        "1,鼠标,mouse,40,100.0%\r\n",
    ] {
        if !csv.contains(want) {
            wrong.push(format!(
                "导出里该有这一行（占比按自己那一趟的总数除）：{want}"
            ));
        }
    }
    // 反向：按卡片那个含增量的总数（150）除出来的三个数，一个字都不许再出现
    for never in ["46.7%", "20.0%", "26.7%"] {
        if csv.contains(never) {
            wrong.push(format!("导出里又出现按卡片总数除出来的 {never}"));
        }
    }
    assert!(wrong.is_empty(), "导出占比判据红:\n{}", wrong.join("\n"));

    let html = export_html_text(&s);
    assert!(
        html.contains("<td class=\"num\">70.0%</td>"),
        "HTML 那一份的键鼠占比也要按榜的总数除，实得:\n{html}"
    );
}

/// 接线腿：屏上那几处占比各自点名分母，谁都不许再碰卡片那个含增量的数。
///
/// `draw_table` 与热力板那几处要 D2D 上下文，无头跑不了，所以钉的是调用形态；
/// 真正会被算错的那几个数由上面那条导出用例端到端盯着。
#[test]
fn the_share_columns_each_name_their_own_base() {
    let prod = prod();
    let mut wrong: Vec<String> = Vec::new();
    for (needle, want, what) in [
        (
            "share_text(*n, snap.rank_share_base())",
            2,
            "键名榜与「分组」那一屏",
        ),
        (
            "share_text(*v, s.rank_share_base())",
            2,
            "两份导出的键鼠那栏",
        ),
        ("share_text(c, total)", 1, "键盘热力板悬停那一格"),
        ("share_text(d.count, s.device_total)", 1, "导出的设备那栏"),
        ("share_text(*secs, snap.app_total)", 1, "应用那一屏的占比"),
    ] {
        let got = prod.matches(needle).count();
        if got != want {
            wrong.push(format!(
                "{what}的调用形态实得 {got} 处、应为 {want}：{needle}"
            ));
        }
    }
    if prod.contains(["period_total", " as f32"].concat().as_str()) {
        wrong.push("卡片那个含未落库增量的总数又回到除法里了".to_string());
    }
    let n = prod.matches(["100", ".0 /"].concat().as_str()).count();
    if n != 1 {
        wrong.push(format!(
            "「占比」的算式只许在 share_text 里写一次，实得 {n} 处"
        ));
    }
    assert!(wrong.is_empty(), "占比接线判据红:\n{}", wrong.join("\n"));
}

/// 卡片下面那一行念的是键名**种数**：榜只为面板列行截到显示上限，那一格的字不许跟着
/// 截断走。旧写法用 `snap.rank.len()`，键名一多就永远念成上限那个数，
/// 而 CLI 同一件事念的是未截断的种数 —— 两个屏对着骂架。
#[test]
fn the_card_sub_line_reads_the_kind_count_not_the_list_length() {
    let mut s = snap();
    s.rank = (0..data::RANK_DISPLAY_MAX)
        .map(|i| (format!("键 {i}"), 1i64))
        .collect();
    s.rank_kinds = data::RANK_DISPLAY_MAX + 37;
    let line = kinds_sub(&s);
    assert!(line.contains("137"), "种数没被念出来，实得一句「{line}」");
    assert!(
        !line.contains("100 个键位"),
        "那一格念的还是榜的行数（显示上限）：{line}"
    );
    // 没到上限时两种读法本来就该一致，这条不许被一起改坏
    let mut small = snap();
    small.rank_kinds = small.rank.len();
    assert_eq!(kinds_sub(&small), "本周期 2 个键位");
}

/// 三份导出必须互相核对得上：拿 JSON 交回的数重算占比，要得到与 CSV 同一个字符串。
///
/// CSV 与 HTML 那两份由应用自己算好每栏的占比（分母各是 `rank_total` / `app_total` /
/// `device_total`，都不是含未落库增量的 `period_total`）。JSON 过去只交出 `period_total`
/// ⇒ 谁拿 JSON 重算，算出来的一定与同一次点击导出的那两份不一样：同一个问题两个答案，
/// 三份文件并排放着还看不出谁对。
#[test]
fn the_json_export_hands_back_the_same_bases_the_csv_used() {
    let s = snap();
    let doc: serde_json::Value =
        serde_json::from_str(&export_json_text(&s)).expect("JSON 导出该是个能解析的对象");
    let mut wrong: Vec<String> = Vec::new();
    for (field, want) in [
        ("rank_total", 100i64),
        ("app_total", 50i64),
        ("device_total", 40i64),
    ] {
        let got = doc[field].as_i64();
        if got != Some(want) {
            wrong.push(format!(
                "JSON 里 {field} 该是 {want}（与 CSV 用的同一个分母），实得 {got:?}"
            ));
        }
    }
    let csv = export_csv_text(&s);
    let csv_row = csv
        .lines()
        .find(|l| l.starts_with("1,a,70,"))
        .unwrap_or_default();
    let from_json = share_text(
        doc["rank"][0]["count"].as_i64().unwrap_or(-1),
        doc["rank_total"].as_i64().unwrap_or(-1),
    );
    assert!(
        csv_row.ends_with(from_json.as_str()),
        "同一行、两份文件：JSON 重算得 {from_json}，CSV 那一行却是「{csv_row}」"
    );
    assert!(wrong.is_empty(), "JSON 分母判据红:\n{}", wrong.join("\n"));
}

/// 两张榜都只列前 100 行：三份导出都要带"一共多少个"，否则读文件的人
/// 会把"前 100"当成全部。面板那句「共 N 个键位」读的就是同一个 `rank_kinds`。
#[test]
fn the_exports_carry_the_full_counts_for_truncated_boards() {
    let mut s = snap();
    s.rank = (0..data::RANK_DISPLAY_MAX)
        .map(|i| (format!("k{i}"), 1i64))
        .collect();
    s.rank_kinds = data::RANK_DISPLAY_MAX + 37;
    s.apps = (0..100).map(|i| (format!("a{i}"), 1i64)).collect();
    s.app_rows_total = 137;

    let csv = export_csv_text(&s);
    assert!(csv.contains("键名种数,137"), "CSV 要交代键名总数: {csv}");
    assert!(csv.contains("应用个数,137"), "CSV 要交代应用总数: {csv}");

    let html = export_html_text(&s);
    assert_eq!(
        html.matches("只列了前 100 个（共 137 个）").count(),
        2,
        "键名与应用两张榜都要说清被截断: {html}"
    );

    let doc: serde_json::Value =
        serde_json::from_str(&export_json_text(&s)).expect("JSON 该是个能解析的对象");
    assert_eq!(doc["rank_kinds"].as_i64(), Some(137));
    assert_eq!(
        doc["rank"].as_array().map(|a| a.len()),
        Some(100),
        "夹具前提：榜本身只有 100 行"
    );
}
