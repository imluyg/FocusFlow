#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 内嵌控件的两个出口都必须走 `skip_nested_widget`，不许退回静默的 `if let Ok(..)`。
///
/// 为什么按源码形状钉而不是跑一遍：这里要防的恰恰是"有人在某个内嵌分支上把
/// `match` 改回 `if let`" —— 那种改动的症状是界面上少一块控件、日志里一个字都没有，
/// 谁都不会报错，也就没有一条行为用例能盯住它（顶层那条 `跳过无法解析的控件` 当年
/// 就是这么补上的，内嵌两处漏了半边）。
#[test]
fn nested_widget_failures_are_never_silent() {
    // O1.2：`skip_nested_widget` 的定义已抽到 `lua_parse.rs`，两个调用点在 `mod.rs` 的 impl 里，
    // 所以这里把两处生产源码拼起来扫（口径与拆分前"整份文件"一致）。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.push_str(&include_str!("../lua_parse.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    assert_eq!(
        prod.match_indices("skip_nested_widget(").count(),
        3,
        "应当是「定义一处 + row.children 与 modal_form.widgets 各一处」，多一处少一处都要查"
    );
    assert!(
        !prod.contains("if let Ok(widget) = parse_widget("),
        "内嵌控件又退回静默丢弃了 —— 少一块控件会重新变成看不见的事"
    );
    // 顶层那条同样要在：三个出口共用一把尺子，不能只修内嵌
    assert!(
        prod.contains("跳过无法解析的控件"),
        "顶层的失败留痕被摘掉了"
    );
}

/// 没写 `id` 的弹窗要拿到一个**稳定**的 id。
///
/// 前端 `plugins.js` 那圈 `modal_form` 的兜底是 `"pf-modal-" + Math.random()`：
/// 空 id 每渲染一次就换一个 DOM id，而"哪个弹窗开着"记在 `openModals` 这把集合里、
/// 键就是那个 id ⇒ 插件页每 2 秒一次的数据推送会把用户**正在填的弹窗自己关掉**
/// （症状是"填了一半突然没了"）。派生只依赖控件在列表里的位置，所以同一份视图
/// 每轮渲染都给出同一个值。
#[test]
fn a_modal_without_id_gets_a_stable_one() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("modal_auto_id");
    let plugins = tmp.path().join("plugins");
    let src = r###"
PLUGIN_NAME = "弹窗插件"
function get_view()
  return { title = "t", widgets = {
{ type = "modal_form", title = "新增", submit = "add",
  fields = { { kind = "text", field = "f", label = "L" } } },
{ type = "modal_form", id = "mine", title = "编辑", submit = "edit" },
  } }
end
"###;
    let file = write_lua(&plugins, "modal", src);
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&file, PluginSource::Builtin)
        .expect("这份视图该装得起来");

    let ids = |pm: &PluginManager| -> Vec<String> {
        let info = pm.get_plugin("弹窗插件").expect("插件应在表里");
        let view = info.view.clone().expect("加载时就该有视图");
        view.widgets
            .iter()
            .map(|w| match w {
                crate::plugins::Widget::ModalForm { id, .. } => id.clone(),
                other => panic!("第二个控件不是弹窗：{other:?}"),
            })
            .collect()
    };

    let first = ids(&pm);
    assert_eq!(first.len(), 2, "夹具前提：两个弹窗控件");
    assert!(
        first[0].starts_with("pf-modal-"),
        "缺 id 的弹窗必须拿到带前缀的派生 id，绝不能留空（空 id 会让前端退到 Math.random）：{first:?}"
    );
    assert_eq!(first[1], "mine", "插件自己写了 id 就要用他的，一个字不改");
    assert_ne!(
        first[0], first[1],
        "派生值要按位置唯一，两个弹窗不能抢同一个 DOM id"
    );

    // 再渲染一次：这条才是那场"弹窗自己关掉"的真正判据
    assert!(
        pm.reload_plugin("modal"),
        "内容没变的重载该成功（这一步会重跑 get_view 并重新派生 id）"
    );
    assert_eq!(
        ids(&pm),
        first,
        "id 每轮渲染都变 ⇒ 推送一来，正在填的弹窗就没了"
    );
}

/// 图表控件的解析口径：点数上限夹头部、横轴与数值尾对齐、非法元素只丢自己那一格。
///
/// 四条腿各对一个"面板看起来正常但数据是错的"形状：
/// ① 超上限夹**尾部**会把最新几天藏起来 —— 趋势图留的必须是最近这一段；
/// ② 横轴写成数字（`labels = {1,2,3}`，作者拿日序号填的很常见）时，整表转
///    `Vec<String>` 会一句都不剩 ⇒ 图有、轴空白、还不报错；
/// ③ `points` 里混进一个 `"12 万"`（从展示文本抄来的）时，整表转 `Vec<i64>` 同样清零，
///    画出来是一张「暂无数据」的空图，而盘上明明有值 —— 必须只丢那一格并出声；
/// ④ `kind` 写错（`pie`）不许把整个控件变成 `[未知控件]` 或空白：按折线画照样看得出趋势。
/// 空 `points` 是合法输入（今天还没数据），交回空序列，怎么画由渲染那一头负责（那边
/// 有自己的一条：画基线并写「暂无数据」，不许留白）。
#[test]
fn a_chart_keeps_the_recent_points_and_pairs_its_axis() {
    use crate::plugins::{Widget, MAX_CHART_POINTS};
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("chart_parse");
    let plugins = tmp.path().join("plugins");

    let many_points = (1..=100i64)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let many_labels = (1..=100i32)
        .map(|n| format!("\"d{n}\""))
        .collect::<Vec<_>>()
        .join(",");
    let fixture = |name: &str, body: &str| {
        format!(
            "PLUGIN_NAME = \"{name}\"\nfunction get_view() return {{ title = \"t\", \
             widgets = {{ {body} }} }} end\n"
        )
    };
    let cases: Vec<(&str, String)> = vec![
        (
            "基本形状",
            fixture(
                "基本形状",
                r#"{ type = "chart", kind = "bar", labels = {"甲", "乙"}, points = {1, 2} }"#,
            ),
        ),
        (
            "夹掉的是头部",
            fixture(
                "夹掉的是头部",
                &format!(
                    "{{ type = \"chart\", labels = {{{many_labels}}}, points = {{{many_points}}}}}"
                ),
            ),
        ),
        (
            "横轴填的是数字",
            fixture(
                "横轴填的是数字",
                r#"{ type = "chart", labels = {1, 2, 3}, points = {7, 8, 9} }"#,
            ),
        ),
        (
            "数值里混进一个词",
            fixture(
                "数值里混进一个词",
                r#"{ type = "chart", labels = {"a", "b", "c"}, points = {5, "12 万", 7} }"#,
            ),
        ),
        (
            "标签比点多",
            fixture(
                "标签比点多",
                r#"{ type = "chart", labels = {"旧", "a", "b"}, points = {5, 7} }"#,
            ),
        ),
        (
            "kind 写了个画不了的",
            fixture(
                "kind 写了个画不了的",
                r#"{ type = "chart", kind = "pie", points = {3} }"#,
            ),
        ),
        (
            "今天还没有数据",
            fixture("今天还没有数据", r#"{ type = "chart", points = {} }"#),
        ),
    ];

    let mut pm = manager_in(tmp.path());
    let mut parsed: Vec<(String, String, Vec<String>, Vec<i64>)> = Vec::new();
    for (stem, src) in &cases {
        let file = write_lua(&plugins, stem, src);
        let name = pm
            .load_plugin(&file, PluginSource::Builtin)
            .unwrap_or_else(|e| panic!("这份视图该装得起来（{stem}）: {e}"));
        let info = pm.get_plugin(&name).expect("插件应在表里");
        let view = info.view.clone().expect("加载时就该有视图");
        let widget = view
            .widgets
            .first()
            .unwrap_or_else(|| panic!("{stem} 一个控件都没有"));
        match widget {
            Widget::Chart {
                kind,
                labels,
                points,
            } => parsed.push((
                stem.to_string(),
                kind.clone(),
                labels.clone(),
                points.clone(),
            )),
            other => panic!(
                "{stem} 的 chart 没解析成 Chart 控件，退化成 {other:?} —— \
                 落到「未知控件」那条臂上时编译与既有判据都不会响"
            ),
        }
    }
    let find = |stem: &str| -> &(String, String, Vec<String>, Vec<i64>) {
        parsed
            .iter()
            .find(|p| p.0 == stem)
            .unwrap_or_else(|| panic!("夹具里少了 {stem}"))
    };

    let (_, kind, labels, points) = find("基本形状");
    assert_eq!(kind, "bar", "kind 要原样交出去");
    assert_eq!(labels, &vec!["甲".to_string(), "乙".to_string()]);
    assert_eq!(points, &vec![1, 2]);

    // ① 一百个点 ⇒ 留最后 90 个（11..=100），横轴跟着一起对齐（d11..=d100）
    let (head_dropped, tail): (Vec<i64>, Vec<i64>) =
        ((1..=10i64).collect(), (11..=100i64).collect());
    let want_labels: Vec<String> = (11..=100i32).map(|n| format!("d{n}")).collect();
    let got = find("夹掉的是头部");
    assert_eq!(got.2, want_labels, "横轴必须跟着夹掉同样的头部");
    assert!(
        !got.3.starts_with(&head_dropped),
        "头部那 10 个点还留着 ⇒ 夹的位置不对: {:?}",
        &got.3[..10.min(got.3.len())]
    );
    assert_eq!(got.3, tail, "留的必须是最近 90 天");
    assert_eq!(
        got.3.len(),
        MAX_CHART_POINTS,
        "上限挂在一个地方，别这里 90 那里 89"
    );

    // ② 横轴给数字 ⇒ 变成自己的十进制文本，不是一个都不剩
    assert_eq!(
        find("横轴填的是数字").2,
        vec!["1".to_string(), "2".to_string(), "3".to_string()],
        "整表转 Vec<String> 在这条输入上会清零 ⇒ 图有轴空白"
    );

    // ③ 混进一个词 ⇒ 只丢那一格（5 与 7 都要留着），**标签也跟着丢那一格**：
    // 从前按长度从头砍一刀，5 那根柱子会顶着本该属于坏值的 "b"。
    let mixed = find("数值里混进一个词");
    assert_eq!(mixed.3, vec![5, 7], "一格坏不能把整条序列清零");
    assert_eq!(
        mixed.2,
        vec!["a".to_string(), "c".to_string()],
        "坏值那一格的标签要跟着它一起消失，而不是把后面的标签整体前移"
    );

    // 标签比点多：多出来的那几格是前面的旧点，与夹头同一个口径一起截掉。
    let extra = find("标签比点多");
    assert_eq!(extra.3, vec![5, 7]);
    assert_eq!(
        extra.2,
        vec!["a".to_string(), "b".to_string()],
        "标签尾部对点的尾部，多出的头部标签跟着旧点一起截掉"
    );

    // ④ kind 不认识也照样收下（按折线画是渲染那一头的兜底，控件本身不许消失）
    assert_eq!(find("kind 写了个画不了的").1, "pie");
    assert_eq!(find("kind 写了个画不了的").3, vec![3]);

    // 空数据是合法输入：交回空序列，「暂无数据」由渲染画
    assert!(
        find("今天还没有数据").3.is_empty(),
        "空 points 不该变成错误或缺失控件"
    );
}

/// 图表的两处出声要点名到"是哪个控件"，并且同一件事本进程只说一次。
///
/// 插件面板开着时 `get_view()` 每秒跑一轮：夹了 10 个点如果每秒都 warn 一句，
/// 日志就被同一件事刷满，而真正要看的那条线索（哪个控件、夹了多少）反而找不到。
#[test]
fn an_over_long_chart_says_it_once_and_names_the_widget() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("chart_cap_notice");
    let plugins = tmp.path().join("plugins");
    let many = (1..=200i64)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let src = format!(
        "PLUGIN_NAME = \"长图\"\nfunction get_view() return {{ title = \"t\", widgets = {{ \
         {{ type = \"chart\", points = {{{many}}} }} }} }} end\n"
    );
    let file = write_lua(&plugins, "longchart", &src);
    let mut pm = manager_in(tmp.path());
    let (loaded, logs) =
        crate::logger::capture_logs(|| pm.load_plugin(&file, PluginSource::Builtin));
    loaded.expect("这份视图该装得起来");
    let shown = logs.join("\n");
    assert!(
        logs.iter()
            .any(|l| l.contains("只画最近") && l.contains("200") && l.contains("110")),
        "夹了头部要点名交了多少、夹掉几个: {shown}"
    );

    // 第二轮（同一个进程、同一个控件）不许再说一遍
    let (_, second) = crate::logger::capture_logs(|| {
        pm.reload_plugin("longchart");
    });
    assert!(
        !second.iter().any(|l| l.contains("只画最近")),
        "同一件事第二轮不许再刷一遍: {}",
        second.join("\n")
    );
}

/// 钩子写了名字、偏偏不是函数：三处入口都要说「不是函数」，不许说「没定义」。
///
/// `on_action = "handle_click"`（把函数名写成了字符串）与 `get_view = { ... }`
/// 都是作者笔误，而旧写法一律走 `get::<mlua::Function>` 的失败分支，把两种完全不同的
/// 事捏成一句「插件未定义 on_action」：作者照着这句话去查「我哪里没写」，
/// 可他明明写了。`record_key` 那一条已经分开（见 `plugin_key_event` 的
/// 「有值但不是函数」），这里是同一族剩下的三处。
///
/// 反向腿一并钉死：真的没写钩子时那句「未定义」必须还在说「未定义」，
/// 没定义 get_view 的插件继续算正常（多数插件没有面板），否则这条闸只是换了个瞎法。
#[test]
fn a_hook_written_as_a_non_function_is_not_reported_as_missing() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hook_not_a_function");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "mistyped",
        r###"
PLUGIN_NAME = "写错钩子"
on_action = "handle_click"
set_field = 42
get_view = { title = "这是一张表" }
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("钩子写错类型不该挡住加载");

    let checks: [(Result<(), String>, &str); 3] = [
        (pm.plugin_action(&name, "start"), "on_action"),
        (pm.plugin_set_field(&name, "d_work", "9"), "set_field"),
        (pm.refresh_view(&name), "get_view"),
    ];
    for (got, hook) in checks {
        let Err(err) = got else {
            panic!("{hook} 不是函数，这条入口必须报错");
        };
        assert!(
            err.contains(hook) && err.contains("不是函数"),
            "{hook} 要指名是哪个钩子、错在哪一类，实得：{err}"
        );
        assert!(
            !err.contains("未定义"),
            "{hook} 明明写了名字，不许报成没定义，实得：{err}"
        );
    }

    // 反向腿：真没写钩子的插件，话必须说回「未定义」。
    let plain = write_lua(
        &tmp.path().join("plugins"),
        "plain",
        "PLUGIN_NAME = \"没写钩子\"\nfunction get_view() \
         return { title = \"v\", widgets = { {type=\"label\", text=\"v\"} } } end\n",
    );
    let name2 = pm
        .load_plugin(&plain, PluginSource::Builtin)
        .expect("无钩子插件应装得上");
    let err = pm
        .plugin_action(&name2, "start")
        .expect_err("没写 on_action 要报错");
    assert!(
        err.contains("未定义"),
        "没写的场合要说「未定义」，实得：{err}"
    );
    assert!(
        pm.refresh_view(&name2).is_ok(),
        "没定义 get_view 是正常形态，不许变成失败"
    );
}

/// 攒批交来的两条增量，进 VM 只该有两次，而且每次都带着这一批的总数。
///
/// 这条盯的是"面板那一栏不再是 0"的实质：钩子真的收到 `(键名, 增量)` —— 不是逐键一次
/// （那等于把每键进 VM 的代价请回按键热路径），也不是只收到键名（那数会少报成"出现过几种键"）。
#[test]
fn a_batch_of_two_keys_reaches_the_hook_twice_with_its_counts() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_batch_counts");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "kb_batch",
        r###"
PLUGIN_NAME = "按键攒批"
function record_key(key, count)
  focusflow.log("kb-line key=" .. tostring(key) .. " count=" .. tostring(count))
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&file, PluginSource::Builtin)
        .expect("夹具该加载得动");
    let names = pm.loaded_plugin_names();
    assert!(
        names.iter().any(|n| n == "按键攒批"),
        "已加载名单里没有它: {names:?}"
    );
    // 攒批那一头交过来的形状：两个键各按了若干次。这里直接摆出来，不绕件口 ——
    // 件口是进程全局的，同一个二进制里别的用例一落库就往里投，拿它当被测对象会互相污染
    // （完整跑里红过一次：捞到别人留下的 ("A", 8)）。件口自己的相加与取空由
    // `db::writer` 那侧的用例钉。
    let batches = vec![("A".to_string(), 10i64), ("B".to_string(), 7i64)];
    let name = "按键攒批".to_string();
    let (_, logs) = crate::logger::capture_logs(|| {
        for (k, c) in &batches {
            pm.plugin_key_event(&name, k, *c);
        }
    });
    let hits: Vec<&String> = logs.iter().filter(|l| l.contains("kb-line key=")).collect();
    assert_eq!(
        hits.len(),
        2,
        "两个键该只有两次钩子（不是 17 次），实得 {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|l| l.contains("key=A") && l.contains("count=10")),
        "A 这一批的增量没带过去: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|l| l.contains("key=B") && l.contains("count=7")),
        "B 这一批的增量没带过去: {hits:?}"
    );
    assert!(
        !logs
            .iter()
            .any(|l| l.contains("收按键失败") || l.contains("record_key 抛错")),
        "钩子跑通了却还在出声: {logs:?}"
    );
}

/// 插件的 `record_key` 抛错时，按键停摆必须看得见。
///
/// 同一族里 `on_action` 与 `set_field` 都把原因 `return Err` 给点按钮的那个人，
/// 唯独按键投递的返回值是 `()`、调用方是键盘分发线程 —— 于是非限额的报错过去整包丢掉：
/// 番茄钟插件的按键数从第一次抛错起再也不涨，而插件页仍写着已加载、一行原因都没有
/// （用户看到的只是"这个面板不数我的按键了"）。
#[test]
fn a_key_hook_that_throws_leaves_a_reason_on_the_plugin_page() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_hook_throws");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "boom",
        r###"
PLUGIN_NAME = "按键会炸"
function record_key(k)
  local t = nil
  return t.x
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件本身该装得上");

    let (_, logs) = crate::logger::capture_logs(|| pm.plugin_key_event(&name, "A", 1));
    let info = pm.get_plugin(&name).expect("插件应还在表里");
    assert!(info.loaded, "一次表达式写错不该没收整个面板");
    let reason = info
        .error
        .clone()
        .expect("按键停摆要在插件页上看得见，不能只剩一片安静");
    assert!(
        reason.contains("record_key"),
        "要说清是哪个钩子坏了: {reason}"
    );
    assert!(reason.contains("按键数"), "还得说清现在的症状: {reason}");
    assert!(
        logs.iter().any(|l| l.contains("收按键失败")),
        "第一次要出声，否则这一刻只有用户在猜: {logs:?}"
    );

    // 观察量：这条是每个按键调一次，已经挂过原因就不许再刷日志
    let (_, logs) = crate::logger::capture_logs(|| {
        for i in 0..50 {
            pm.plugin_key_event(&name, &format!("K{i}"), 1);
        }
    });
    assert_eq!(
        logs.iter().filter(|l| l.contains("收按键失败")).count(),
        0,
        "同一件事不该每按一键喊一次: {logs:?}"
    );
    assert!(
        pm.get_plugin(&name).expect("插件应还在表里").loaded,
        "五十次抛错之后仍然不该停用"
    );
}

/// 跑满指令上限那一类**仍然**停用整个插件。
///
/// 新加的那一支只挂原因、不停用；这条腿防的是"把这条弱化口径一路带下去"，
/// 因为限额命中的语义是"这个 Lua 环境已经不可信"（`is_limit_error` 的注释写着）。
#[test]
fn an_over_limit_key_hook_is_still_disabled_not_just_annotated() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_hook_limit");
    std::fs::write(
        tmp.path().join("config.ini"),
        "[plugins]\ninstruction_limit = 3000\n",
    )
    .unwrap();
    let file = write_lua(
        &tmp.path().join("plugins"),
        "hog",
        r###"
PLUGIN_NAME = "按键跑飞"
function record_key(k)
  local n = 0
  for i = 1, 200000 do n = n + i end
  return n
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件本身该装得上");

    let (_, logs) = crate::logger::capture_logs(|| pm.plugin_key_event(&name, "A", 1));
    let info = pm.get_plugin(&name).expect("插件应还在表里");
    assert!(
        !info.loaded,
        "限额命中必须停用，不能只挂个原因继续复用这个 Lua 环境"
    );
    let reason = info.error.clone().expect("停用的原因也要写出来");
    assert!(reason.contains("record_key 失败"), "{reason}");
    assert!(
        logs.iter().any(|l| l.contains("插件已停用")),
        "限额那一支走的是停用，日志要这么说: {logs:?}"
    );
    assert!(
        !logs.iter().any(|l| l.contains("收按键失败")),
        "限额那一支不该被新加的弱口径接走: {logs:?}"
    );
}

/// 三条按键失败之后只停**按键这一路**：插件不卸、视图照出，且不再进 Lua。
#[test]
fn three_key_failures_stop_only_the_key_route() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_route_trip");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "keytrip",
        r###"
PLUGIN_NAME = "按键连坏"
count = 0
function record_key(k)
  count = count + 1
  local t = nil
  return t.x
end
function get_view()
  return { widgets = { { type = "label", text = tostring(count) } } }
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");
    for i in 0..3 {
        pm.plugin_key_event(&name, "A", 1);
        let _ = i;
    }
    let info = pm.get_plugin(&name).expect("插件还在");
    assert!(info.loaded, "按键那一路出错不该没收整个插件");
    let reason = info.error.clone().expect("停了要有原因");
    assert!(
        reason.contains("按键采集已停") && reason.contains("record_key"),
        "{reason}"
    );

    // 再按十次也不再进 Lua：视图里的计数停在 3。
    for _ in 0..10 {
        pm.plugin_key_event(&name, "A", 1);
    }
    pm.refresh_view(&name).expect("视图这一路还必须能跑");
    let text = match &pm
        .get_plugin(&name)
        .expect("插件还在")
        .view
        .as_ref()
        .expect("视图该在")
        .widgets[0]
    {
        crate::plugins::Widget::Label(text) => text.clone(),
        other => panic!("夹具应当是 label，实得 {other:?}"),
    };
    assert_eq!(text, "3", "停了之后不许再进 record_key");
}

/// 视图连续失败三次 → 停这一路；之后不再进 Lua，插件本身仍在。
#[test]
fn three_view_failures_stop_only_the_view_route() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("view_route_trip");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "viewtrip",
        r###"
PLUGIN_NAME = "视图连坏"
function get_view()
  local t = nil
  return t.x
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");
    let mut last = String::new();
    for _ in 0..3 {
        last = pm.refresh_view(&name).expect_err("三次都该失败");
    }
    assert!(last.contains("视图刷新已停"), "{last}");
    // 失败的三次也是真跑过的三次：那一档的"共跑过多少次"要是 0，详情页就会把
    // 一个一直在失败的插件念成「没跑过」——与"这一类没接线"是同一句话。
    let calls = plugin_health::board_for("viewtrip")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .samples(plugin_health::HookKind::View)
        .map(|s| s.calls())
        .unwrap_or(0);
    assert_eq!(calls, 3, "失败的重建没进耗时台账");
    let (_, logs) = crate::logger::capture_logs(|| {
        for _ in 0..5 {
            let _ = pm.refresh_view(&name);
        }
    });
    assert!(
        !logs.iter().any(|l| l.contains("get_view")),
        "停了之后不该再进 Lua: {logs:?}"
    );
    assert!(
        pm.get_plugin(&name).expect("插件还在").loaded,
        "停一路不等于停整个插件"
    );
}

/// 定时/事件回调连续失败三次 → 停这一路，后续拍不再投。
#[test]
fn three_event_failures_stop_only_the_event_route() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("event_route_trip");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "evtrip",
        r###"
PLUGIN_NAME = "定时连坏"
function init()
  for i = 1, 3 do
focusflow.after(1, function()
  local t = nil
  return t.x
end)
  end
end
function get_view()
  return { widgets = { { type = "label", text = "ok" } } }
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");
    // 定时器最短 1 秒：等过这一秒，三格在同一拍里一起到。
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    pm.pump_timers();
    let reason = pm
        .get_plugin(&name)
        .and_then(|i| i.error.clone())
        .expect("停了要留原因");
    assert!(reason.contains("定时/事件回调已停"), "{reason}");
    let again = pm.pump_timers();
    assert!(again.is_empty(), "停了之后不该再投: {again:?}");
    pm.refresh_view(&name).expect("视图这一路还必须能跑");
}

/// 「这个插件不收按键」是正常形态，不许因此出声、也不许挂原因。
///
/// 反向腿：新加的三态里 `nil`（没定义这个钩子）必须仍然安静 —— 多数插件都没有
/// `record_key`，一次按键给每个插件各喊一句红字的话，这条链就再没人看了。
#[test]
fn a_plugin_without_a_key_hook_stays_quiet() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_hook_absent");
    let file = write_lua(&tmp.path().join("plugins"), "quiet", &view_only("不收按键"));
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");

    let (_, logs) = crate::logger::capture_logs(|| pm.plugin_key_event(&name, "A", 1));
    let info = pm.get_plugin(&name).expect("插件应还在表里");
    assert!(
        info.error.is_none(),
        "没有这个钩子不是失败: {:?}",
        info.error
    );
    assert!(info.loaded);
    assert!(
        !logs.iter().any(|l| l.contains("收按键失败")),
        "没定义钩子不该出声: {logs:?}"
    );
}

/// 同名存在但**不是函数**：过去与"没定义"共用同一个静默出口。
///
/// `record_key = "..."` 这类笔误的症状与抛错那条一模一样（按键数永远不涨、
/// 页面说健康），所以它得有自己的那句原因 —— 而这条又不能被"没定义"那条腿吞掉。
#[test]
fn a_key_hook_that_is_not_a_function_says_so() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("key_hook_not_function");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "str",
        "PLUGIN_NAME = \"钩子写成字符串\"\nrecord_key = \"我把它写成字符串了\"\n",
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");

    let (_, logs) = crate::logger::capture_logs(|| pm.plugin_key_event(&name, "A", 1));
    let info = pm.get_plugin(&name).expect("插件应还在表里");
    let reason = info.error.clone().expect("非函数的钩子要有原因");
    assert!(reason.contains("不是函数"), "{reason}");
    assert!(info.loaded, "写错类型也只挂原因，不停用");
    assert!(
        logs.iter().any(|l| l.contains("收按键失败")),
        "这一支同样要出声: {logs:?}"
    );

    // 形状腿：四个出口各有归属，谁被摘掉都要红。
    // O1.2：`plugin_key_event`/`note_key_hook_failure` 已抽到 `events.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../events.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    let flat: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(
        flat.matches("self.note_key_hook_failure(").count(),
        3,
        "非函数、取不出、非限额抛错三条都要挂原因，多一条少一条都要查"
    );
    // 判据里不写引号：这段要在**去掉全部空白**的源码上比，带引号的片段一旦被转义写错
    // 就是语法错，而它的形状本身（停用走 `mark_plugin_error`）已经够用。
    assert_eq!(
        flat.matches("self.mark_plugin_error(name,format!(").count(),
        1,
        "限额那一支必须仍然走停用，多一处停用要说清是谁"
    );
    assert!(
        flat.contains("record_key失败:"),
        "停用的那句原因还是要点名 record_key"
    );
}
