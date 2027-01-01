use super::edge::{build_view, refresh_hint, EdgePanel, EdgeSnapshot, PANEL_CLOSED};
use super::{Panel, Registry};
use crate::edge_history::RefreshStart;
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

    let started = refresh_hint(&RefreshStart::Started);
    let loud = build_view(&empty(), Some(&started));
    assert!(labels(&loud).iter().any(|l| l == &started));
}

#[test]
fn the_refresh_hint_has_three_outcomes() {
    assert_eq!(
        refresh_hint(&RefreshStart::Started),
        "已启动后台读取，读完后这个面板的数值会自己更新（不用重开面板）"
    );
    assert_eq!(
        refresh_hint(&RefreshStart::Busy),
        "上一次读取还没结束，稍后再试"
    );
    let failed = refresh_hint(&RefreshStart::ThreadFailed("no more threads".into()));
    assert!(
        failed.contains("no more threads") && failed.contains("没能启动后台读取"),
        "线程起不来要说真正的原因: {failed}"
    );
    assert!(
        !failed.contains("上一次读取还没结束"),
        "没有轮次在跑时不许说成上一轮还在跑: {failed}"
    );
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
fn the_registry_lists_the_native_pages() {
    let mut reg = Registry::builtin();
    assert_eq!(
        reg.ids(),
        vec![
            "pomodoro",
            "scheduler",
            "accounting",
            "edge_history",
            "scripts",
            "hanzi"
        ]
    );
    let pomo = reg.get("pomodoro").expect("注册表里没有番茄钟");
    assert_eq!(pomo.title(), "番茄工作法");
    assert_eq!(pomo.refresh_ms(), 1000);
    let edge = reg.get("edge_history").expect("注册表里没有 Edge 页");
    assert_eq!(edge.title(), "Edge 历史记录");
    assert!(reg.get("nope").is_none());
}
// ---- 番茄钟页 ----

use super::pomodoro::{
    build_view as pomo_view, durations_ok_hint, fmt_seconds, parse_minutes, skip_hint,
    start_break_hint, start_fail_hint, start_work_hint, stop_hint, toggle_pause_hint, PomoSnapshot,
    PomodoroPanel,
};
use crate::pomodoro::{Session, Stopped};

fn empty_pomo() -> PomoSnapshot {
    PomoSnapshot {
        state: 0,
        remaining: 0,
        key_count: 0,
        paused: false,
        work_min: 25,
        brk_min: 5,
        summary: (0, 0, String::new()),
        sessions: Vec::new(),
        hist_gap: String::new(),
        save_error: String::new(),
    }
}

fn session(kind: &str, start: &str, actual: i64, keys: i64) -> Session {
    Session {
        id: 1,
        rtype: kind.to_string(),
        start_time: start.to_string(),
        end_time: String::new(),
        planned_seconds: actual,
        actual_seconds: actual,
        key_count: keys,
        created_at: String::new(),
    }
}

fn buttons_of(view: &PluginView) -> Vec<(String, String)> {
    fn walk(widgets: &[Widget], out: &mut Vec<(String, String)>) {
        for w in widgets {
            match w {
                Widget::Button { id, text, .. } => out.push((id.clone(), text.clone())),
                Widget::Row { children } => walk(children, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&view.widgets, &mut out);
    out
}

/// 控件顺序、按钮文案、表头、引导语都照抄 Lua 版。
#[test]
fn the_pomodoro_skeleton_matches_the_lua_baseline() {
    let view = pomo_view(&empty_pomo(), "点击「开始工作」开始一个番茄钟", "", "");
    assert_eq!(view.title, "番茄工作法");
    assert_eq!(texts(&view)[0], "计时器");
    assert!(texts(&view).contains(&"历史记录（最近 20 条）".to_string()));
    assert_eq!(kv(&view, "状态"), "空闲");
    assert_eq!(kv(&view, "倒计时"), "00:00");
    assert_eq!(kv(&view, "今日完成（按开始日）"), "0 个");
    assert_eq!(kv(&view, "工作时长"), "25 分钟");
    assert_eq!(kv(&view, "休息时长"), "5 分钟");
    let ids: Vec<String> = buttons_of(&view).into_iter().map(|(id, _)| id).collect();
    assert_eq!(
        ids,
        vec![
            "start_work",
            "start_break",
            "toggle_pause",
            "stop",
            "skip",
            "apply_durations"
        ]
    );
    assert!(labels(&view)
        .iter()
        .any(|l| l == "点击「开始工作」开始一个番茄钟"));
}

#[test]
fn state_text_has_three_states_and_a_pause_suffix() {
    let mut snap = empty_pomo();
    assert_eq!(kv(&pomo_view(&snap, "", "", ""), "状态"), "空闲");
    snap.state = 1;
    assert_eq!(kv(&pomo_view(&snap, "", "", ""), "状态"), "工作中");
    snap.state = 2;
    assert_eq!(kv(&pomo_view(&snap, "", "", ""), "状态"), "休息中");
    snap.paused = true;
    assert_eq!(
        kv(&pomo_view(&snap, "", "", ""), "状态"),
        "休息中（已暂停）"
    );
}

#[test]
fn countdown_formats_and_floors_at_zero() {
    assert_eq!(fmt_seconds(0), "00:00");
    assert_eq!(fmt_seconds(65), "01:05");
    assert_eq!(fmt_seconds(1500), "25:00");
    assert_eq!(fmt_seconds(-9), "00:00", "倒计时不该出现负号");
}

#[test]
fn the_start_hints_say_what_actually_happened() {
    assert_eq!(start_work_hint(false), "已开始一个工作阶段");
    assert_eq!(
        start_work_hint(true),
        "已经在工作阶段里了：要继续按「暂停」，要作废按「跳过」"
    );
    assert_eq!(start_break_hint(false), "已开始休息阶段");
    assert_eq!(start_break_hint(true), "已经在休息阶段里了");
}

/// R-12：开始被拒时不许报「已开始」。
///
/// 旧面板在 `start_work()/start_break()` 返回 `Err` 时只写一行日志，提示照旧无条件写成功 ——
/// 于是「计时线程起不来」被念成「已开始」，而倒计时一动不动。旧 Lua 那边宿主函数返回 Err
/// 会让调用失败、`hint` 一个字都不赋值，所以正确形状是「明确说没能开始 + 原因」。
#[test]
fn a_failed_pomodoro_start_does_not_claim_success() {
    let why = "番茄钟计时线程没有在运行，倒计时无法开始；请重启程序后再试";
    assert_eq!(
        start_fail_hint("工作", why),
        format!("没能开始工作阶段：{why}")
    );

    // 面板那一头：把计时器打到「已关闭」（spawn 失败之后的同一档），开始必须被拒。
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("panel_pomo_start_fail");
    crate::pomodoro::init_db().ok();
    crate::pomodoro::runtime::reset_for_test();
    let timer = crate::pomodoro::runtime::timer();
    timer.start_work().expect("计时线程应可用");
    timer.shutdown();

    let mut panel = PomodoroPanel::new();
    panel.action("start_work");
    let all = labels(&panel.view()).join("\n");
    assert!(all.contains("没能开始工作阶段"), "提示要说清失败了: {all}");
    assert!(!all.contains("已开始"), "不许出现任何「已开始」: {all}");

    panel.action("start_break");
    let all = labels(&panel.view()).join("\n");
    assert!(all.contains("没能开始休息阶段"), "{all}");
    assert!(!all.contains("已开始"), "{all}");
    crate::pomodoro::runtime::reset_for_test();
}

#[test]
fn the_pause_hint_reads_the_state_not_only_the_return_value() {
    assert_eq!(
        toggle_pause_hint(0, false),
        "没有在计时的番茄钟：先点「开始工作」，暂停才有意义"
    );
    assert_eq!(
        toggle_pause_hint(1, true),
        "已暂停：倒计时与键鼠计数都停住，再点一次继续"
    );
    assert_eq!(toggle_pause_hint(1, false), "已继续计时");
}

/// 停止的五种结局，一句都不许合并。
#[test]
fn the_stop_hint_has_five_distinct_endings() {
    assert_eq!(
        stop_hint(false, &Stopped::Nothing),
        "没有在计时的番茄钟：什么都没有结束，也没有落库"
    );
    assert_eq!(
        stop_hint(true, &Stopped::Nothing),
        "已停止：这一段一秒都没计到，没有落库，也不计入「今日完成」"
    );
    assert_eq!(
        stop_hint(
            true,
            &Stopped::SaveFailed {
                rtype: "work".into(),
                seconds: 90
            }
        ),
        "已停止：这一段（01:30）没能写进库（库被占用或打不开），没有算作完成"
    );
    assert_eq!(
        stop_hint(
            true,
            &Stopped::Recorded {
                rtype: "work".into(),
                seconds: 1500
            }
        ),
        "已停止：这一段 25:00 按完成落库，计入开始那天的「今日完成」"
    );
    assert_eq!(
        stop_hint(
            true,
            &Stopped::Recorded {
                rtype: "break".into(),
                seconds: 300
            }
        ),
        "已停止：这段休息 05:00 落库了，但「今日完成」只数工作阶段"
    );
}

/// 空闲停止顺手补存了此前失败的会话：提示必须说「补存进库」而不是「没有落库」，
/// 并分清工作段计入今日完成、休息段只进历史、以及仍有几段失败。
#[test]
fn the_stop_hint_reports_retried_sessions_truthfully() {
    let only_work = Stopped::Retried {
        saved: 1,
        saved_work: 1,
        saved_seconds: 5,
        failed: 0,
    };
    assert_eq!(
        stop_hint(false, &only_work),
        "已停止：此前没落库的 1 段已补存进库（共 00:05）：工作段按完成计入「今日完成」"
    );
    assert_eq!(
        stop_hint(true, &only_work),
        "已停止：此前没落库的 1 段已补存进库（共 00:05）：工作段按完成计入「今日完成」",
        "即使当前这一段一秒没计到，也要把补存成功说出来"
    );
    assert_eq!(
        stop_hint(
            false,
            &Stopped::Retried {
                saved: 1,
                saved_work: 0,
                saved_seconds: 300,
                failed: 0,
            }
        ),
        "已停止：此前没落库的 1 段已补存进库（共 05:00）：都是休息段，只进历史，「今日完成」只数工作阶段"
    );
    assert_eq!(
        stop_hint(
            false,
            &Stopped::Retried {
                saved: 2,
                saved_work: 1,
                saved_seconds: 305,
                failed: 1,
            }
        ),
        "已停止：此前没落库的 2 段已补存进库（共 05:05）：工作段计入「今日完成」，休息段只进历史；另有 1 段仍没写进库"
    );
    assert_eq!(
        stop_hint(
            false,
            &Stopped::Retried {
                saved: 0,
                saved_work: 0,
                saved_seconds: 0,
                failed: 2,
            }
        ),
        "已停止：此前没落库的 2 段这次仍然没能写进库（库被占用或打不开），没有算作完成"
    );
}

#[test]
fn the_skip_hint_never_invents_a_voided_segment() {
    assert_eq!(skip_hint(false, 0), "没有在计时的番茄钟：没有可作废的段落");
    assert_eq!(
        skip_hint(true, 0),
        "已跳过：这一段一秒都没计到，什么也没有作废"
    );
    assert_eq!(
        skip_hint(true, 42),
        "已跳过：这一段作废，不落库、也不计入「今日完成」"
    );
}

/// 「1..180 的有限数字」这一道必须自己把：`1e300` / `inf` / `NaN` 都能被 f64 解析。
#[test]
fn durations_only_accept_one_to_one_hundred_eighty() {
    assert_eq!(parse_minutes("25"), Some(25));
    assert_eq!(parse_minutes(" 1 "), Some(1));
    assert_eq!(parse_minutes("180"), Some(180));
    assert_eq!(parse_minutes("25.7"), Some(25));
    assert_eq!(parse_minutes("0"), None);
    assert_eq!(parse_minutes("181"), None);
    assert_eq!(parse_minutes("-3"), None);
    assert_eq!(parse_minutes("inf"), None);
    assert_eq!(parse_minutes("1e300"), None);
    assert_eq!(parse_minutes("NaN"), None);
    assert_eq!(parse_minutes(""), None);
    assert_eq!(
        durations_ok_hint(30, 6),
        "时长已设为 工作 30 分钟 / 休息 6 分钟：从下一个阶段开始倒数"
    );
}

/// 两处「没读全」都要上屏：空表 + 两个 0 与「今天真没做过」长得一模一样。
#[test]
fn both_gap_lines_show_up_only_when_the_read_failed() {
    let clean = pomo_view(&empty_pomo(), "", "", "");
    assert!(labels(&clean).iter().all(|l| !l.contains("没读全")));

    let mut snap = empty_pomo();
    snap.summary = (0, 0, "库被占住".to_string());
    let with_gap = pomo_view(&snap, "", "", "");
    assert!(labels(&with_gap)
        .iter()
        .any(|l| l == "今日汇总这次没读全：库被占住。上面那两个 0 是没读到，不等于今天没做过"));

    let mut snap = empty_pomo();
    snap.hist_gap = "读不动".to_string();
    let with_gap = pomo_view(&snap, "", "", "");
    assert!(labels(&with_gap)
        .iter()
        .any(|l| l == "这份历史没读全：读不动。表里缺的行不代表没有做过"));
}

#[test]
fn the_save_error_line_says_the_segment_is_missing() {
    let mut snap = empty_pomo();
    snap.save_error = "database is locked".to_string();
    let view = pomo_view(&snap, "", "", "");
    assert!(labels(&view).iter().any(|l| l
        == "最近一次段落没能写进库：database is locked。这一段不在历史里，也没有计入「今日完成」"));
}

#[test]
fn the_history_table_maps_kind_and_counts() {
    let mut snap = empty_pomo();
    snap.sessions = vec![
        session("work", "2026-12-14 09:00:00", 1500, 321),
        session("break", "2026-12-14 09:30:00", 300, 12),
    ];
    let view = pomo_view(&snap, "", "", "");
    let (headers, rows) = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .expect("历史表不见了");
    assert_eq!(
        headers,
        ["类型", "开始时间", "时长", "键鼠数"]
            .map(|s| s.to_string())
            .to_vec()
    );
    assert_eq!(rows[0][0], "工作");
    assert_eq!(rows[0][2], "1500s");
    assert_eq!(rows[0][3], "321");
    assert_eq!(rows[1][0], "休息");
    assert_eq!(rows[1][2], "300s");
}

fn text_inputs(view: &PluginView) -> Vec<(String, String)> {
    fn walk(widgets: &[Widget], out: &mut Vec<(String, String)>) {
        for w in widgets {
            match w {
                Widget::TextInput { field, value, .. } => out.push((field.clone(), value.clone())),
                Widget::Row { children } => walk(children, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&view.widgets, &mut out);
    out
}

/// 两个时长草稿要回显到输入框里（面板重建后不丢字）：Lua 版的 `value = d_work`。
#[test]
fn the_duration_drafts_are_echoed_into_the_inputs() {
    let view = pomo_view(&empty_pomo(), "", "30", "6");
    assert_eq!(
        text_inputs(&view),
        vec![
            ("d_work".to_string(), "30".to_string()),
            ("d_brk".to_string(), "6".to_string())
        ]
    );
    assert_eq!(buttons_of(&view).len(), 6);
}

/// 面板本体：id / 标题 / 自刷节拍与插件的 `PLUGIN_REFRESH_MS` 一致。
/// 注册表：全部内置页都在，按 id/标题找得回。
#[test]
fn the_registry_lists_all_builtin_pages() {
    let reg = Registry::builtin();
    assert!(reg.has("pomodoro"));
    assert!(reg.has("scripts"));
    assert!(reg.has("hanzi"));
    assert!(!reg.has("nope"));
    assert_eq!(reg.refresh_ms("edge_history"), Some(1000));
    assert_eq!(reg.refresh_ms("scripts"), Some(500));
    assert_eq!(reg.titles().len(), 6);
}

/// 内置页面顺序：保存的 id 清单排前面，缺失/重复/不认识的 id 不许把页面弄丢或弄重。
#[test]
fn the_registry_orders_entries_by_saved_ids_and_keeps_missing_ones() {
    let mut reg = Registry::builtin();
    let ids = |v: Vec<crate::panels::PanelEntry>| {
        v.into_iter().map(|e| e.id.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(
        ids(reg.entries_with_order("accounting,pomodoro")),
        vec![
            "accounting",
            "pomodoro",
            "scheduler",
            "edge_history",
            "scripts"
        ]
    );
    assert_eq!(
        ids(reg.entries_with_order(" accounting , nope , accounting ,")),
        vec![
            "accounting",
            "pomodoro",
            "scheduler",
            "edge_history",
            "scripts"
        ]
    );
    assert_eq!(
        ids(reg.entries_with_order("")),
        vec![
            "pomodoro",
            "scheduler",
            "accounting",
            "edge_history",
            "scripts"
        ]
    );
    // 汉字统计已经升为顶部一级页签：仍注册、能取、能刷新，但不占内置清单行。
    let hanzi = reg.get("hanzi").expect("汉字统计仍应由注册表持有状态");
    assert!(hanzi.top_level());
    assert_eq!(hanzi.refresh_ms(), 1000);
    assert!(
        !reg.entries().iter().any(|e| e.id == "hanzi"),
        "汉字统计不该继续出现在内置页面清单里"
    );
}

/// 面板本体：id / 标题 / 自刷节拍与插件的 `PLUGIN_REFRESH_MS` 一致。
#[test]
fn the_pomodoro_panel_declares_its_id_title_and_cadence() {
    let panel = PomodoroPanel::new();
    assert_eq!(panel.id(), "pomodoro");
    assert_eq!(panel.title(), "番茄工作法");
    assert_eq!(panel.refresh_ms(), 1000);
}

#[test]
fn the_pomodoro_page_opened_without_work_shows_the_opening_hint() {
    let view = pomo_view(&empty_pomo(), "点击「开始工作」开始一个番茄钟", "", "");
    assert!(labels(&view)
        .iter()
        .any(|l| l == "点击「开始工作」开始一个番茄钟"));
}
// ---- 定时任务页 ----

use super::scheduler::{
    add_fail_hint, add_ok_hint, build_view as sched_view, del_fail_hint, del_ok_hint,
    edit_fail_hint, not_in_list, save_fail_hint, save_ok_hint, start_at_app_boot, toggle_fail_hint,
    toggle_ok_hint, SchedSnapshot, SchedUi, SchedulerPanel, OWNER,
};
use crate::scheduler::ScheduledTask;

fn task(id: i64, name: &str, enabled: bool) -> ScheduledTask {
    ScheduledTask {
        id,
        name: name.to_string(),
        target_path: "C:\\Windows\\notepad.exe".to_string(),
        args: String::new(),
        schedule_type: "daily".to_string(),
        schedule_time: "09:00".to_string(),
        enabled,
        last_run: None,
        last_error: None,
        created_at: String::new(),
    }
}

fn ui_default() -> SchedUi<'static> {
    SchedUi {
        msg: None,
        edit_id: -1,
        edit_msg: "",
        ed_name: "",
        ed_target: "",
        ed_args: "",
        ed_type: "daily",
        ed_time: "",
        ed_enabled: "1",
    }
}

fn snap_of(tasks: Vec<ScheduledTask>) -> SchedSnapshot {
    SchedSnapshot {
        tasks,
        gap: String::new(),
    }
}

fn modal_of(view: &PluginView) -> &Widget {
    view.widgets
        .iter()
        .find(|w| matches!(w, Widget::ModalForm { .. }))
        .expect("编辑弹窗不见了")
}

/// 控件顺序、表头、按钮、弹窗字段、三条固定说明都照抄 Lua 版。
#[test]
fn the_scheduler_skeleton_matches_the_lua_baseline() {
    let view = sched_view(&snap_of(vec![]), &ui_default());
    assert_eq!(view.title, "定时任务");
    assert_eq!(texts(&view)[0], "任务列表");
    let ids: Vec<String> = buttons_of(&view).into_iter().map(|(i, _)| i).collect();
    assert_eq!(ids, vec!["refresh", "add"]);
    let (headers, rows) = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { headers, rows, .. } => Some((headers.clone(), rows.clone())),
            _ => None,
        })
        .expect("任务表不见了");
    assert_eq!(
        headers,
        ["ID", "名称", "调度", "上次执行", "状态"]
            .map(|s| s.to_string())
            .to_vec()
    );
    assert!(rows.is_empty());
    assert!(matches!(
        modal_of(&view),
        Widget::ModalForm { id, submit, submit_text, open: false, .. }
            if id == "edit_modal" && submit == "save_edit" && submit_text == "保存"
    ));
    assert!(texts(&view)
        .iter()
        .any(|t| t.starts_with("调度类型：daily=每日")));
    assert!(texts(&view)
        .iter()
        .any(|t| t.starts_with("示例任务固定启动记事本")));
}

/// 行怎么映射：id / 名称 / 调度说明 / 上次执行（没跑过是「从未」）/ 状态，且带 ids 与三个行内动作。
#[test]
fn the_task_rows_map_fields_and_actions() {
    let mut t = task(7, "备份", true);
    let recorded = "2026-12-13T09:00:00+08:00";
    t.last_run = Some(recorded.to_string());
    let mut idle = task(8, "打印", false);
    idle.last_error = None;
    let view = sched_view(&snap_of(vec![t, idle]), &ui_default());
    let (rows, ids, actions) = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table {
                rows, ids, actions, ..
            } => Some((rows.clone(), ids.clone(), actions.clone())),
            _ => None,
        })
        .expect("任务表不见了");
    assert_eq!(rows[0][0], "7");
    assert_eq!(rows[0][1], "备份");
    assert_eq!(
        rows[0][3],
        chrono::DateTime::parse_from_rfc3339(recorded)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        "带偏移的新记录在面板上仍显示本地日期时刻，不能露出 T / +08:00"
    );
    assert_eq!(rows[0][4], "启用");
    assert_eq!(rows[1][3], "从未", "没跑过要写「从未」，不是空串");
    assert_eq!(rows[1][4], "禁用");
    assert_eq!(ids, vec!["7".to_string(), "8".to_string()]);
    assert_eq!(
        actions,
        vec![
            ("toggle_".to_string(), "启用/禁用".to_string()),
            ("edit_".to_string(), "编辑".to_string()),
            ("del_".to_string(), "删除".to_string()),
        ]
    );
}

/// 表头只描述数据列：「操作」列由宿主按 `actions` 追加（旧 WebView 宿主就是这么做的）。
/// 从前这里把「操作」也写进了 `headers`，于是 6 个表头对 5 个数据格：宿主按表头数
/// 均分数据列，第 6 个「操作」标题落在按钮左边的空列上，操作按钮自己那栏反倒没有标题。
#[test]
fn every_scheduler_header_owns_a_data_cell_and_actions_are_host_drawn() {
    let mut t = task(7, "备份", true);
    t.last_error = None;
    let view = sched_view(&snap_of(vec![t]), &ui_default());
    let (headers, rows, actions) = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table {
                headers,
                rows,
                actions,
                ..
            } => Some((headers.clone(), rows.clone(), actions.clone())),
            _ => None,
        })
        .expect("任务表不见了");
    assert!(!actions.is_empty(), "行内动作还在，操作列就由宿主来画");
    assert_eq!(
        headers.len(),
        rows[0].len(),
        "每个数据表头都必须有且只有一个数据格对位，操作列不能混进 headers"
    );
    assert!(
        !headers.iter().any(|h| h == "操作"),
        "「操作」表头由宿主追加，插件再写一遍会多出一列"
    );
}

/// `last_run` 存的是带当时偏移的绝对时刻；面板必须像调度的 `last_run_wall_time`
/// 一样换算到**当前** Local。否则用户改过时区/夏令时后，界面还印着旧偏移的墙上时间，
/// 与调度按当前本地日期算出的“今天跑没跑”对不上。
#[test]
fn the_last_run_column_converts_the_recorded_offset_to_current_local_time() {
    use chrono::{FixedOffset, Local, TimeZone};
    let local_off = Local::now().fixed_offset().offset().local_minus_utc();
    let other_off = if local_off == 0 { 3600 } else { -local_off };
    let tz = FixedOffset::east_opt(other_off).expect("合法偏移");
    let at = tz
        .with_ymd_and_hms(2026, 6, 15, 12, 0, 0)
        .single()
        .expect("固定时刻");
    let mut t = task(9, "跨时区", true);
    t.last_run = Some(at.to_rfc3339());
    let view = sched_view(&snap_of(vec![t]), &ui_default());
    let rows = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .expect("任务表不见了");
    let expected = at
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    assert_eq!(
        rows[0][3], expected,
        "面板要按当前系统时区换算，不能直接按记录时的偏移印墙上时间"
    );
}

/// 编辑弹窗：打开状态、标题（失败时带「（没保存）」）、六个字段与两个下拉的选项。
#[test]
fn the_edit_modal_carries_the_drafts_and_the_rejection_reason() {
    let mut ui = ui_default();
    ui.edit_id = 5;
    ui.edit_msg = "目标不在白名单";
    ui.ed_name = "备份";
    ui.ed_target = "C:\\Tools\\b.exe";
    ui.ed_type = "once";
    ui.ed_enabled = "0";
    let view = sched_view(&snap_of(vec![]), &ui);
    let Widget::ModalForm {
        title,
        open,
        content,
        fields,
        ..
    } = modal_of(&view)
    else {
        panic!("弹窗不见了")
    };
    assert!(*open, "编辑时弹窗要开着");
    assert_eq!(title, "编辑任务 #5（没保存）");
    assert_eq!(content, "目标不在白名单");
    let names: Vec<&str> = fields.iter().map(|f| f.field.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "ed_name",
            "ed_target",
            "ed_args",
            "ed_type",
            "ed_time",
            "ed_enabled"
        ]
    );
    let ty = fields.iter().find(|f| f.field == "ed_type").unwrap();
    assert_eq!(ty.kind, "select");
    assert_eq!(ty.options.len(), 3);
    let en = fields.iter().find(|f| f.field == "ed_enabled").unwrap();
    assert_eq!(en.value, "0");
}

/// 「没读全」与「上次没启动成功」两族提示都只有在真发生时才上屏。
#[test]
fn the_gap_and_failure_lines_show_up_only_when_they_exist() {
    let clean = sched_view(&snap_of(vec![]), &ui_default());
    assert!(labels(&clean).iter().all(|l| !l.contains("没读全")));

    let mut broken = SchedSnapshot {
        tasks: vec![],
        gap: "库被占住".to_string(),
    };
    let with_gap = sched_view(&broken, &ui_default());
    assert!(labels(&with_gap)
        .iter()
        .any(|l| l == "这份清单这次没读全：库被占住"));

    let mut bad = task(3, "备份", true);
    bad.last_error = Some("目标不存在".to_string());
    broken.tasks = vec![bad];
    broken.gap = String::new();
    let with_fail = sched_view(&broken, &ui_default());
    assert!(labels(&with_fail)
        .iter()
        .any(|l| l == "任务 #3 上次没启动成功：目标不存在"));
}

#[test]
fn the_last_action_line_shows_the_result() {
    let mut ui = ui_default();
    ui.msg = Some("已删除任务 #3");
    let view = sched_view(&snap_of(vec![]), &ui);
    assert!(labels(&view).iter().any(|l| l == "已删除任务 #3"));
}

/// 手册那一族：宿主给了原因就用它，没给才落到兜底句；三种「不在清单里」分得开。
#[test]
fn the_action_hints_keep_their_branches() {
    assert_eq!(not_in_list(4, ""), "任务 #4 不在列表里（先点刷新）");
    assert_eq!(
        not_in_list(4, "库读不出来"),
        "任务 #4 不在列表里（这份清单这次没读全：库读不出来）"
    );
    assert_eq!(toggle_ok_hint(4, true), "任务 #4 已启用");
    assert_eq!(toggle_ok_hint(4, false), "任务 #4 已禁用");
    assert_eq!(toggle_fail_hint(4, ""), "切换失败：任务 #4 没改成");
    assert_eq!(toggle_fail_hint(4, "库被占住"), "切换失败：库被占住");
    assert_eq!(
        edit_fail_hint(4, ""),
        "编辑失败：任务 #4 不在列表里（先点刷新）"
    );
    assert_eq!(add_ok_hint(9), "已添加任务 #9（每日 09:00 启动记事本）");
    assert_eq!(
        add_fail_hint("目标不在白名单"),
        "示例任务被拒绝：目标不在白名单"
    );
    assert_eq!(
        save_ok_hint(4, "备份", false),
        "已更新任务 #4：备份（禁用）"
    );
    assert_eq!(save_fail_hint(4, ""), "更新失败：任务 #4 没改成");
    assert_eq!(del_ok_hint(4), "已删除任务 #4");
    assert_eq!(del_fail_hint(4, ""), "删除失败：任务 #4 不存在");
}

/// 面板本体：id / 标题 / 自刷节拍。
#[test]
fn the_scheduler_panel_declares_its_id_title_and_cadence() {
    let panel = SchedulerPanel::new();
    assert_eq!(panel.id(), "scheduler");
    assert_eq!(panel.title(), "定时任务");
    assert_eq!(panel.refresh_ms(), 1000);
}

/// R-01：程序启动那一刻调度线程就得在，而不是等用户点开「定时任务」页。
///
/// 旧版是插件加载时 `load_plugin → get_view()` 顺带把线程拉起来的；原生化之后只剩
/// `SchedulerPanel::view()/action()` 里的 `ensure_owner()`，于是升级/重启后只要没打开那一页，
/// 每日/一次性/间隔任务就一次都不触发 —— 任务列表还在，到点却什么都不发生，日志里也没一句话。
#[test]
fn booting_the_app_starts_the_scheduler_without_opening_the_page() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("panel_sched_boot");
    assert!(
        !crate::scheduler::runtime::has_owner_for_test(OWNER),
        "前置：这条用例要从未登记的状态开始"
    );
    // 一次 view() 都不调：这就是「程序启动了，但用户没点开定时任务页」。
    start_at_app_boot();
    assert!(
        crate::scheduler::runtime::has_owner_for_test(OWNER),
        "启动之后调度线程必须已登记，否则到点的任务永远不会启动"
    );
    // 页面自己那次登记是幂等的：再登记一次不该多出第二个 owner 或第二条线程。
    start_at_app_boot();
    assert!(crate::scheduler::runtime::has_owner_for_test(OWNER));
    // 收尾：别把调度线程留给后面的用例。
    crate::scheduler::runtime::shutdown();
    assert!(!crate::scheduler::runtime::has_owner_for_test(OWNER));
}

/// R-11：编辑被拒时弹窗正文也要带「更新失败：」前缀（旧 Lua 的 `edit_msg = msg`）。
///
/// 新写法把原因单独放进 `edit_msg`，弹窗里于是少了一句前缀 —— 读起来像一条配置说明，
/// 不像「这次没保存」。页面那句 `msg` 一直是对的，所以只有打开弹窗才看得出这一条。
#[test]
fn a_rejected_scheduler_edit_keeps_the_prefix_in_the_modal() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("panel_sched_edit_reject");
    crate::scheduler::init_db().expect("调度库该能建起来");
    let id = crate::scheduler::add_task(
        "备份",
        "C:\\Windows\\notepad.exe",
        "",
        "daily",
        "09:00",
        true,
    )
    .expect("示例任务该能入库");

    let mut panel = SchedulerPanel::new();
    panel.action(&format!("edit_{id}"));
    // 目标改成相对路径：`update_task` 只在目标**真变了**时才重新校验，这一手正好撞上那道闸。
    panel.set_field("ed_target", "notepad.exe");
    panel.action("save_edit");

    let view = panel.view();
    let Widget::ModalForm { title, content, .. } = modal_of(&view) else {
        panic!("弹窗不见了")
    };
    assert!(
        content.starts_with("更新失败："),
        "弹窗正文少了前缀: {content}"
    );
    assert!(title.contains("没保存"), "{title}");

    // 收尾：`action()` 会经 `ensure_owner()` 登记调度线程，别把 owner 留给
    // 「启动即拉起」那条用例当既成事实（两处都持有同一把目录锁，不会交错）。
    crate::scheduler::runtime::shutdown();
}

/// R-18：每个内置页面都要能出图、能收「页面已关闭」、字段回写要上屏。
///
/// 原来那批插件页交互用例随插件运行时一起删掉了，这里补一份页面级的最小交互网：
/// 缺了它，页面接线回归（标题不对、关面板不清态、输入框不回显）可以全绿漏过。
#[test]
fn every_builtin_page_renders_closes_and_echoes_its_fields() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("panels_interaction");
    let mut reg = Registry::builtin();
    for id in [
        "pomodoro",
        "scheduler",
        "accounting",
        "edge_history",
        "scripts",
        "hanzi",
    ] {
        let panel = reg.get(id).expect("注册表里没有这一页");
        let title = panel.title();
        let view = panel.view();
        assert!(!view.widgets.is_empty(), "{id} 的第一帧没有控件");
        assert_eq!(view.title, title, "{id} 的 view 标题与 title() 不一致");
        panel.action(crate::panels::PANEL_CLOSED);
    }

    // 字段回写：调度页的草稿（弹窗里的表单字段）要把值回显出来 —— 桌面端点输入框后走 set_field。
    crate::scheduler::init_db().ok();
    let tid = crate::scheduler::add_task(
        "备份",
        "C:\\Windows\\notepad.exe",
        "",
        "daily",
        "09:00",
        true,
    )
    .expect("示例任务该能入库");
    let sched = reg.get("scheduler").expect("调度页不见了");
    sched.action(&format!("edit_{tid}"));
    sched.set_field("ed_name", "备份任务");
    let view = sched.view();
    let modal = view
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::ModalForm {
                fields, open: true, ..
            } => Some(fields),
            _ => None,
        })
        .expect("编辑弹窗没开着");
    assert!(
        modal
            .iter()
            .any(|f| f.field == "ed_name" && f.value == "备份任务"),
        "字段回写没上屏: {modal:?}"
    );

    // 关面板：调度页的编辑态要收掉（旧 Lua 的 `__panel_closed` 同一口径）。
    sched.action(crate::panels::PANEL_CLOSED);
    let view = sched.view();
    assert!(
        !view
            .widgets
            .iter()
            .any(|w| matches!(w, Widget::ModalForm { open: true, .. })),
        "关面板之后编辑弹窗还开着"
    );

    // 这一页登记过调度线程（`view()` 里的 ensure_owner），收尾别把 owner 留给别的用例。
    crate::scheduler::runtime::shutdown();
}
