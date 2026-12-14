use super::*;

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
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

/// R-01：调度线程必须随程序启动拉起，不能等用户点开「定时任务」页。
///
/// 旧版靠插件加载时 `load_plugin → get_view()` 顺带把线程拉起来；原生化之后只剩页面里的
/// `ensure_owner()`，于是升级/重启后只要没打开那一页，每日/一次性/间隔任务就一次都不触发
/// （任务列表还在，到点却什么都不发生）。这里钉两件事：钩子接在 `App::new` 里（构造 `App`
/// 之前、无条件执行 ⇒ `--hidden` 启动也拉起），以及注册表只建一份（建两份等于把启动当两次）。
#[test]
fn the_scheduler_thread_starts_with_the_app_not_with_its_page() {
    let src = include_str!("../app_paint.rs").replace("\r\n", "\n");
    let call = "panels::scheduler::start_at_app_boot()";
    assert_eq!(
        src.matches(call).count(),
        1,
        "启动钩子要且只有一处调用（{call}）；没了就是回到「打开页面才启动」"
    );
    let at = src.find(call).expect("启动钩子不见了");
    let new_at = src
        .find("fn new(hwnd: HWND, mica: bool)")
        .expect("App::new 的锚不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let build_at = src.find("Ok(Self {").expect("App::new 的构造点不见了");
    assert!(
        new_at < at && at < build_at,
        "启动钩子必须写在 App::new 里、构造 App 之前：app::new={new_at} hook={at} build={build_at}"
    );
    assert_eq!(
        src.matches("Registry::builtin()").count(),
        1,
        "内置页面注册表只建一份：建两份会让第一份（连同它的启动副作用）被立刻丢掉"
    );
}
