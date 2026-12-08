use super::*;

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// 按键分发的接线形状：生产端得有调用方，而且**不许**站在每键热路径上。
///
/// 逐键进 Lua 是这次刻意躲开的代价（插件钩子死循环炸过一次启动），所以这条钉的是位置：
/// 分发只在 GUI 那一拍的取件里；`listener.rs` 的按键路径一行都不许沾它；写线程那一侧
/// 只许有一个"出锁交件"的点。摘掉任一处，这条要红 —— 病状是"功能没坏、数不涨了"。
#[test]
fn the_key_dispatch_sits_on_the_batch_side_not_the_per_key_path() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        prod.matches("pm.plugin_key_event(").count(),
        1,
        "攒批分发的调用点不是一份（两份就会重复投）"
    );
    // 钉**调用形态**：光找 pump_plugin_key_batches 会先撞上那句 `fn pump_...` 的定义，
    // 摘掉心跳里的调用照样绿（本场自己踩到的一次假绿，探针验出来的）。
    assert_eq!(
        prod.matches("app.pump_plugin_key_batches();").count(),
        1,
        "心跳里那一拍取件的调用不见了：件口没人收，键鼠栏照旧是 0"
    );
    assert!(
        prod.contains("take_key_batches()"),
        "GUI 线程取件那一跳不见了：件口没人收，键鼠栏照旧是 0"
    );
    assert!(
        prod.contains("load_plugins_at_startup()"),
        "启动即加载退回了进插件页才建管理器"
    );
    let listener = include_str!("../../../crates/core/src/listener/mod.rs").replace("\r\n", "\n");
    let lcut = listener.find("#[cfg(test)]").unwrap_or(listener.len());
    assert!(
        !listener[..lcut].contains("plugin_key_event"),
        "每键热路径上又出现了一次 Lua 分发"
    );
    let writer = include_str!("../../../crates/core/src/db/writer/mod.rs").replace("\r\n", "\n");
    let wcut = writer.find("#[cfg(test)]").unwrap_or(writer.len());
    assert_eq!(
        writer[..wcut].matches("queue_key_batch(").count(),
        1,
        "出锁交件的调用点该只有一份"
    );
    assert!(
        writer[..wcut].contains("merged_key_deltas()"),
        "按键增量没按键名合并就交了出去"
    );
}

/// 静默启动的两条入口必须各自成立，且**参数赢**：带 `--hidden` 的那一次不管配置写什么都静默
/// （开机自启要的就是这个），配置那条是持久版。
#[test]
fn either_entry_hides_the_window_and_the_argument_wins() {
    assert!(
        hidden_at_startup(&args(&["--hidden"]), false),
        "参数那条没接上"
    );
    assert!(hidden_at_startup(&args(&[]), true), "配置那条没接上");
    assert!(
        hidden_at_startup(&args(&["--hidden"]), true),
        "两条都开更该静默"
    );
    assert!(
        !hidden_at_startup(&args(&[]), false),
        "两条都没开还静默：新装用户第一次打开就找不到窗口"
    );
    // argv[0] 是 exe 自己，不算参数（调用方在那里 skip(1)，这一条盯的是别把路径当成参数）
    assert!(!hidden_at_startup(&args(&["C:\\x\\FocusFlow.exe"]), false));
    // 只认这一个写法：`--hidden=true` / `-/hidden` 都不算，别给自己造第二条口径
    assert!(!hidden_at_startup(&args(&["--hidden=true"]), false));
}

/// 开机自启写进 `.lnk` 的那个参数，必须与原生端解析的是同一个字符串。
///
/// 这条是本次缺陷的正身：`.lnk` 一直带 `--hidden`，而全仓没有解析点 —— 两边各写一份、
/// 谁都没核对过，所以"开机静默进托盘"这个意图今天没有任何一条路能达成。抄错的形状就是
/// 症状本身，所以钉的是字面量相等，不是"两边都出现过 hidden"。
#[test]
fn the_autostart_shortcut_and_the_parser_use_one_spelling() {
    let src = include_str!("../../../crates/core/src/autostart.rs").replace("\r\n", "\n");
    let at = src
        .find("$s.Arguments = '")
        .expect("开机自启那条快捷方式的参数不见了");
    let rest = &src[at + "$s.Arguments = '".len()..];
    let written = &rest[..rest.find('\'').expect("参数没有收尾引号")];
    assert_eq!(
        written, HIDDEN_ARG,
        "开机自启带的参数与原生端解析的那一个不是同一个字符串"
    );
}

/// 默认值必须是关。接线之前 `true` 是个死值（屏上那行点了存了什么都不发生），接上之后
/// 再留 `true` 就等于让每个新装用户第一次打开只看得见托盘图标。
#[test]
fn a_new_install_shows_the_window() {
    let cfg = include_str!("../../../crates/core/src/config/mod.rs").replace("\r\n", "\n");
    assert!(
        cfg.contains(r#"("start_to_tray", "false")"#),
        "默认值又翻回 true 了：新装用户第一次打开只看得见托盘"
    );
    assert!(
        !cfg.contains(r#"("start_to_tray", "true")"#),
        "默认表里出现了第二份 start_to_tray"
    );
    // 读点也得在（只改默认值不改读点，就是这次缺陷的另一半）
    let prod = {
        let src = super::src_scan_util::prod_src_without_ui();
        src[..]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        prod.matches("get_bool(\"gui\", \"start_to_tray\"").count(),
        1,
        "配置键的读点不见了或抄了两份"
    );
    assert_eq!(
        prod.matches("hidden_at_startup(").count(),
        2,
        "一份定义 + 一份调用；调用不见了就是又成了死键"
    );
    assert!(
        prod.contains("WS_OVERLAPPEDWINDOW | WS_VISIBLE"),
        "唤窗那条路整个不见了"
    );
    assert!(
        prod.contains("if hidden {"),
        "静默那条分支不见了：参数与配置都白读"
    );
}
