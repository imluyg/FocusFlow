use super::edge::{build_view, refresh_hint, EdgePanel, EdgeSnapshot, PANEL_CLOSED};
use super::{Panel, Registry};
use crate::ui_model::{PluginView, Widget};

fn snap(
    today: Result<Option<i64>, String>,
    total: Result<Option<i64>, String>,
    counts: Result<Vec<(String, i64)>, String>,
    state: &'static str,
) -> EdgeSnapshot {
    EdgeSnapshot {
        today,
        total,
        counts,
        state,
    }
}

fn empty() -> EdgeSnapshot {
    snap(Ok(None), Ok(None), Ok(Vec::new()), "idle")
}

fn kv(view: &PluginView, key: &str) -> String {
    view.widgets
        .iter()
        .find_map(|w| match w {
            Widget::KeyValue(k, v) if k == key => Some(v.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("视图上没有「{key}」这一格"))
}

fn labels(view: &PluginView) -> Vec<String> {
    view.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Label(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn texts(view: &PluginView) -> Vec<String> {
    view.widgets
        .iter()
        .filter_map(|w| match w {
            Widget::Heading(t) | Widget::Label(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

/// 「有数 / 确认没刷过 / 读不出来」是三档，压成两档就是本仓修过两轮的那个症状。
#[test]
fn the_three_states_stay_three() {
    let with_number = build_view(
        &snap(Ok(Some(7)), Ok(Some(42)), Ok(Vec::new()), "idle"),
        None,
    );
    assert_eq!(kv(&with_number, "今日记录数"), "7");
    assert_eq!(kv(&with_number, "总记录数"), "42");

    let never = build_view(&snap(Ok(None), Ok(None), Ok(Vec::new()), "idle"), None);
    assert_eq!(kv(&never, "今日记录数"), "—", "从没刷过画短横");

    let unreadable = build_view(
        &snap(
            Err("库被占住".into()),
            Err("库被占住".into()),
            Ok(Vec::new()),
            "idle",
        ),
        None,
    );
    assert_eq!(kv(&unreadable, "今日记录数"), "读不出来");
    assert_eq!(kv(&unreadable, "总记录数"), "读不出来");
}

/// 峰值与今日/总数同一口径：0 在「近 30 天」的表里分不清真话还是没读到。
#[test]
fn the_peak_follows_the_same_three_states() {
    let rows = vec![
        ("2026-12-10".to_string(), 3i64),
        ("2026-12-11".to_string(), 9i64),
        ("2026-12-12".to_string(), 4i64),
    ];
    let peak = build_view(&snap(Ok(None), Ok(None), Ok(rows), "idle"), None);
    assert_eq!(kv(&peak, "近30天峰值"), "9");

    assert_eq!(kv(&empty_view(), "近30天峰值"), "—");

    let bad = build_view(
        &snap(Ok(None), Ok(None), Err("读不动".into()), "idle"),
        None,
    );
    assert_eq!(kv(&bad, "近30天峰值"), "读不出来");
}

fn empty_view() -> PluginView {
    build_view(&empty(), None)
}

#[test]
fn trend_rows_are_newest_first() {
    let rows = vec![
        ("2026-12-10".to_string(), 1i64),
        ("2026-12-11".to_string(), 2i64),
        ("2026-12-12".to_string(), 3i64),
    ];
    let view = build_view(&snap(Ok(None), Ok(None), Ok(rows), "idle"), None);
    let table = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .expect("趋势表不见了");
    assert_eq!(table.0, vec!["日期".to_string(), "记录数".to_string()]);
    assert_eq!(
        table.1,
        vec![
            vec!["2026-12-12".to_string(), "3".to_string()],
            vec!["2026-12-11".to_string(), "2".to_string()],
            vec!["2026-12-10".to_string(), "1".to_string()],
        ]
    );
}

/// 四种刷新状态各说一句话：关 Edge、让统计目录可写、查 Profile 路径是三条不同的下一步。
#[test]
fn every_refresh_state_names_its_own_next_step() {
    let cases: [(&'static str, &str); 4] = [
        ("running", "正在后台读取"),
        ("write_fail", "统计目录写不进去"),
        ("fail", "Edge 历史库被占用或不可读"),
        ("no_source", "没找到 Edge 的历史库"),
    ];
    for (state, needle) in cases {
        let view = build_view(&snap(Ok(None), Ok(None), Ok(Vec::new()), state), None);
        let all = labels(&view).join("\n");
        assert!(all.contains(needle), "状态 {state} 没印出它自己那句：{all}");
    }
    for state in ["idle", "ok"] {
        let view = build_view(&snap(Ok(None), Ok(None), Ok(Vec::new()), state), None);
        let all = labels(&view).join("\n");
        assert!(
            !all.contains("⚠") && !all.contains("⏳"),
            "{state} 不该多印一行"
        );
    }
}

#[test]
fn the_hint_line_only_shows_when_there_is_one() {
    let quiet = build_view(&empty(), None);
    assert!(!labels(&quiet).iter().any(|l| l.contains("已启动后台读取")));

    let loud = build_view(&empty(), Some(refresh_hint(true)));
    assert!(labels(&loud).iter().any(|l| l == refresh_hint(true)));
}

#[test]
fn the_refresh_hint_has_two_outcomes() {
    assert_eq!(
        refresh_hint(true),
        "已启动后台读取，读完后这个面板的数值会自己更新（不用重开面板）"
    );
    assert_eq!(refresh_hint(false), "上一次读取还没结束，稍后再试");
}

/// 文案与控件顺序照抄 Lua 版：迁移只许改实现，不许顺手改交互。
#[test]
fn the_page_skeleton_matches_the_lua_baseline() {
    let view = empty_view();
    assert_eq!(view.title, "Edge 历史记录");
    let seen = texts(&view);
    assert_eq!(seen[0], "概览");
    assert_eq!(seen[1], "近 30 天趋势");
    assert!(seen
        .iter()
        .any(|t| t == "点击「刷新数据」在后台从 Edge 浏览器读取最新记录，不阻塞界面"));
    assert!(view.widgets.iter().any(|w| matches!(
        w,
        Widget::Button { id, text, disabled: false, .. } if id == "refresh" && text == "刷新数据"
    )));
}

/// 渲染一次不许把空缓存库建出来：从没用过这个功能的机器上不该凭空多一个空库。
#[test]
fn a_fresh_app_dir_shows_dashes_and_creates_no_cache_db() {
    let _g = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("panel_edge_absent");
    let mut panel = EdgePanel::new();
    let view = panel.view();
    assert_eq!(kv(&view, "今日记录数"), "—");
    assert_eq!(kv(&view, "近30天峰值"), "—");
    assert!(
        !crate::edge_history::edge_db_path().exists(),
        "渲染一次就把空缓存库建出来 ⇒ 从没用过这个功能的机器上也躺着一个空库"
    );
}

/// 缓存库读不动时，不许把「读不出来」印成「从没刷过」。
#[test]
fn an_unreadable_cache_is_not_reported_as_never_refreshed() {
    let _g = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("panel_edge_unreadable");
    let db = crate::edge_history::edge_db_path();
    std::fs::create_dir_all(&db).expect("此时缓存库的位置该还是空的");
    let mut panel = EdgePanel::new();
    let view = panel.view();
    assert_eq!(kv(&view, "今日记录数"), "读不出来");
    assert_eq!(kv(&view, "总记录数"), "读不出来");
    assert_eq!(kv(&view, "近30天峰值"), "读不出来");
}

#[test]
fn closing_the_panel_and_unknown_actions_are_no_ops() {
    let mut panel = EdgePanel::new();
    let before = labels(&panel.view()).len();
    panel.action(PANEL_CLOSED);
    panel.action("nope");
    assert_eq!(
        labels(&panel.view()).len(),
        before,
        "没有提示时这两条不该多出一行"
    );
}

#[test]
fn the_registry_lists_the_native_edge_page() {
    let mut reg = Registry::builtin();
    assert_eq!(reg.ids(), vec!["edge_history"]);
    let panel = reg.get("edge_history").expect("注册表里没有 Edge 页");
    assert_eq!(panel.title(), "Edge 历史记录");
    assert_eq!(panel.refresh_ms(), 1000);
    assert!(reg.get("pomodoro").is_none());
}
