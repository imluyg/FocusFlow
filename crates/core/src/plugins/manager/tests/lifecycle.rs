#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 「要先授权才能加载、要先加载才能授权」那条死锁（2026-11-04 的 GUI 屏证逮到的）。
///
/// API 2 的插件若在 `init()` 里就调权限 API（脚手架正是这样），未授权会让 init 抛
/// `DENIED`、加载失败；而「授权」原先要求"已加载" —— 用户永远点不动那颗按钮。
/// 这一条钉两半：未加载时授权要成功；授权之后同一份文件要装得起来。
#[test]
fn a_plugin_that_fails_init_for_want_of_a_grant_can_still_be_granted() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("grant_before_load");
    let script = "PLUGIN_NAME = \"needs_grant\"\nPLUGIN_API = 2\n\
                  PLUGIN_PERMISSIONS = { \"storage.read\" }\n\
                  function init() local v = focusflow.store.get(\"k\") end\n\
                  function get_view() return { widgets = {} } end\n";
    let path = write_lua(&paths::plugins_user_dir(), "needs_grant", script);
    let mut pm = manager_in(tmp.path());

    let err = pm
        .load_plugin(&path, PluginSource::User)
        .expect_err("未授权时 init 会撞 DENIED，加载应当失败");
    assert!(
        err.contains("DENIED") || err.contains("storage.read"),
        "失败原因要指向权限：{err}"
    );
    assert!(pm.get_plugin("needs_grant").is_none(), "它不该在实例表里");

    let said = pm
        .grant_plugin("needs_grant")
        .expect("没加载的那一档也必须能授权（否则那颗按钮永远点不动）");
    assert!(said.contains("已授权"), "{said}");

    pm.load_plugin(&path, PluginSource::User)
        .expect("授权之后同一份文件要装得起来");
}

/// panel 档不能被热重载顺手拉起来：它要等面板打开（3.14 那条生命周期）。
#[test]
fn a_new_panel_plugin_waits_for_its_panel() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hot_load_panel");
    let mut pm = manager_in(tmp.path());
    assert!(pm.load_all());

    write_lua(
        &paths::plugins_user_dir(),
        "late_panel",
        "PLUGIN_NAME = \"面板型\"\n\
         function get_view() return { widgets = {} } end\n",
    );
    assert!(
        !pm.reload_plugin("late_panel"),
        "panel 档不该在热重载里加载"
    );
    assert!(pm.loaded_plugin_names().is_empty());
    let row = pm
        .list_discovered()
        .unwrap()
        .into_iter()
        .find(|p| p.file == "late_panel")
        .expect("清单里该有这一行");
    assert_eq!(row.note.as_deref(), Some("面板打开时才加载"));
}

/// 要求比当前程序更高的插件在**执行脚本之前**被拒，实例表里不会出现它。
#[test]
fn a_plugin_requiring_a_newer_program_is_refused_before_running() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("min_app_gate");
    let script = "PLUGIN_NAME = \"too_new\"\nPLUGIN_MIN_APP = \"99.0.0\"\n\
                  function init() end\n\
                  function get_view() return { widgets = {} } end\n";
    let path = write_lua(&paths::plugins_user_dir(), "too_new", script);
    let mut pm = manager_in(tmp.path());
    let err = pm
        .load_plugin(&path, PluginSource::User)
        .expect_err("程序版本不够的插件必须被拒");
    assert!(
        err.contains("需要程序版本 99.0.0") && err.contains("当前"),
        "拒绝原因要写清需要哪个版本、当前是哪个: {err}"
    );
    assert!(pm.get_plugin("too_new").is_none(), "被拒的插件不该留下实例");
}

/// 「插件已启用/停用」这句话要有盘上的事实兜着，而不是只看着内存里改了。
///
/// `config::set` 恒回 `Ok(())`（真落盘的是另一头的去抖线程），所以从前 `set_enabled`
/// 里那句 `if let Err(e) = self.config.set(...)` 是**死路**，调用方 `toggle_plugin`
/// 把 `Ok` 一律念成「插件 X 已停用」：屏上说完，重启之后那条又活了。
/// 现在当场落盘并问一次结局，落不成就交回 Err，并把"只到本次运行"说清楚。
///
/// 两条腿各钉一边：干净那条钉**成功必须真的写进文件**（只断"不报错"盯不住
/// "回 Ok 而盘上没动"那一半）；障碍那条钉失败必须回 Err 且点名是哪一样。
#[test]
fn a_plugin_toggle_that_cannot_persist_says_so_instead_of_claiming_success() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("plugin_toggle_persist");
    let plugins = tmp.path().join("plugins");
    let alpha = write_lua(&plugins, "alpha", &view_only("甲"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&alpha, PluginSource::Builtin)
        .expect("alpha 该能加载");

    let path = tmp.path().join("config.ini");
    pm.set_enabled("alpha", false)
        .expect("正常情况下停用该成功");
    let on_disk = std::fs::read_to_string(&path).expect("配置文件该在");
    assert!(
        on_disk.contains("disabled") && on_disk.contains("alpha"),
        "屏上说了已停用，文件里却没有它: {on_disk}"
    );

    // 夹具：把 `config.ini` 的位置换成**同名目录** ⇒ 那次 rename 必然失败
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let err = pm
        .set_enabled("alpha", true)
        .expect_err("写不进文件就不许回 Ok（回 Ok 屏上就是「已启用」）");
    assert!(
        err.contains("alpha") && err.contains("没写进 config.ini") && err.contains("重启"),
        "失败要说清是哪一样、为什么、以及只到本次运行，实得: {err}"
    );
    std::fs::remove_dir_all(&path).unwrap();
}

#[test]
fn a_failed_first_load_rolls_back_store_writes() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("first_load_store_rollback");
    let plugins = tmp.path().join("plugins");
    let p = write_lua(
        &plugins,
        "tx_first",
        "PLUGIN_NAME = \"首载回滚\"\n\
         function init()\n\
           focusflow.store.set(\"keep\", \"candidate\")\n\
           focusflow.store.flush()\n\
           error(\"first load failed\")\n\
         end\n",
    );
    let mut pm = manager_in(tmp.path());
    assert!(pm.load_plugin(&p, PluginSource::Builtin).is_err());
    assert_eq!(plugin_store::get("tx_first", "keep").unwrap(), None);
    assert!(!paths::plugin_state_path("tx_first")
        .join("state.json")
        .exists());
}

/// `init()` 跑一半才失败（首次启用/启动补载这条路上没有"旧实例"可留）：
/// 那次尝试在调度线程上登记的 owner 也要跟着回滚，不然同样留下一个本进程
/// 再也回收不掉的孤儿 —— 而 `release_scheduler` 只有 Lua 侧一个调用点。
#[test]
fn a_failed_first_load_does_not_leave_an_orphan_scheduler_owner() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("failed_load_owner");
    let plugins = tmp.path().join("plugins");
    write_lua(
        &plugins,
        "orphan",
        "PLUGIN_NAME = \"跑一半就坏\"\nfunction init() focusflow.scheduler_tasks() \
         error(\"下一行才坏\") end\n",
    );
    let mut pm = manager_in(tmp.path());
    pm.load_all();
    assert!(
        pm.get_plugin("跑一半就坏").is_none(),
        "加载失败的插件不该在表里"
    );
    assert_eq!(
        host::scheduler_state_for_test(),
        None,
        "这次尝试登记下的 owner 必须销掉：表里没有它的插件，就再没人能归还"
    );
}

/// 回归（第九扫 A1）：**超限停用**把调度线程的 owner 变成永久孤儿。
///
/// `mark_plugin_error` 原来只置 `info.lua = None` 就完事 —— 而 Lua 侧唯一的归还
/// 入口（`scheduler_shutdown()`）跟着那个状态一起消失，`unload_plugin` 也只在还有
/// lua 实例时才跑 cleanup。后果不是占点内存：插件页显示这个面板"已停用"，
/// `Scheduler` 线程却为整个进程续命，它登记的定时任务照旧到点启动程序
/// （`scheduler_plugin.lua` 的注释自己就写着"不叫这句，插件停用后定时任务仍会照常触发"）。
///
/// 夹具：`init` 里先 claim（`scheduler_tasks`），`get_view` 里跑一条有界大循环，
/// 临时 `config.ini` 把 `instruction_limit` 压到 3000 ⇒ 渲染必然超限。
#[test]
fn an_over_limit_disable_does_not_orphan_the_scheduler_owner() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("limit_owner");
    std::fs::write(
        tmp.path().join("config.ini"),
        "[plugins]\ninstruction_limit = 3000\n",
    )
    .unwrap();
    write_lua(
        // 夹具落在**内置那一格**：它要用 `scheduler_tasks`，而那一组从 3.4 起只对内置模块开放。
        // 落在旧的平铺格会被当成用户插件迁进数据目录，于是 `init()` 第一句就取到 nil ——
        // 红的是这条前提，而不是被测的归还逻辑。
        &tmp.path().join("plugins").join("builtin"),
        "hog",
        r###"
PLUGIN_NAME = "超限甲"
function init() focusflow.scheduler_tasks() end
function cleanup() focusflow.scheduler_shutdown() end
function get_view()
  local n = 0
  for i = 1, 200000 do n = n + i end
  return { title = "超限甲", widgets = { {type="label", text=tostring(n)} } }
end
"###,
    );
    let mut pm = manager_in(tmp.path());
    pm.load_all();
    // 调度线程槽是**进程全局**的，同二进制里并行跑的用例也可能各占一个 owner
    // ⇒ 前提只看"至少登记了一个"，归还之后才断精确的 None（那才是要钉的东西）。
    assert!(
        host::scheduler_state_for_test()
            .map(|n| n >= 1)
            .unwrap_or(false),
        "前提：init 里那句 scheduler_tasks 该把 owner 登记上"
    );

    let r = pm.refresh_view("超限甲");
    assert!(r.is_err(), "超限那次渲染该报错，实得 {r:?}");
    assert!(
        pm.get_plugin("超限甲")
            .map(|p| !p.loaded && p.error.is_some())
            .unwrap_or(false),
        "插件必须被停用（表里留着错误信息）"
    );
    assert_eq!(
        host::scheduler_state_for_test(),
        None,
        "停用必须同时归还 owner：Lua 状态一没，就再没有别的归还入口了"
    );

    // 反向腿：正常停用（没超限的那条路）仍然要能回收
    pm.unload_plugin("超限甲");
    assert_eq!(
        host::scheduler_state_for_test(),
        None,
        "对一个已停用条目再卸载不该 panic，也不该把 owner 留下"
    );
}

/// 停用一条**从没打算归还**的插件，owner 也得从调度线程表里摘掉。
///
/// `unload_plugin` 里归还动作一个都没有：它只跑 Lua 的 `cleanup()`，而 `cleanup` 是
/// 插件自愿写的（`Ok(None)`＝没写，是合法形态，`host.rs` 的注释还专门叮嘱不许为此出声）。
/// 于是"用日程 API 但没写 cleanup"这一整类插件停用之后，owner 永远留在
/// `SCHEDULER.users` 里：线程为它续命、它登记的定时任务照旧到点启动程序，而插件页
/// 写着已停用 —— Lua 侧那个归还入口跟着 `info.lua = None` 一起消失了，本进程再没有
/// 第二条路。这与**超限停用**那条是同一类（`mark_plugin_error` 已经补过它那一份），
/// 漏的是正常停用这一条。
///
/// 反向腿钉住"兜底"两字的边界：只摘自己那个 stem，别家的用户不许被一起带走
/// （`host.rs` 顶部写的就是无条件 `scheduler_shutdown` 会把内置定时任务压掉的旧事故），
/// 而已经自己归还过一次的插件，第二次归还必须是空操作（`users` 是集合）。
#[test]
fn unloading_a_plugin_that_never_releases_still_gives_the_scheduler_back() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("unload_owner");
    // 两份夹具都要用 `scheduler_tasks` ⇒ 落在内置那一格（用户格子从 3.4 起看不见那一组）
    let plugins = tmp.path().join("plugins").join("builtin");
    write_lua(
        &plugins,
        "quiet",
        "PLUGIN_NAME = \"不归还\"\nfunction init() focusflow.scheduler_tasks() end\n",
    );
    write_lua(
        &plugins,
        "polite",
        "PLUGIN_NAME = \"自己归还\"\nfunction init() focusflow.scheduler_tasks() end\n\
         function cleanup() focusflow.scheduler_shutdown() end\n",
    );
    let mut pm = manager_in(tmp.path());
    pm.load_all();

    assert!(
        host::scheduler_has_owner_for_test("quiet"),
        "前提：init 里那句 scheduler_tasks 该把 quiet 登记进去"
    );
    assert!(
        host::scheduler_has_owner_for_test("polite"),
        "前提：同一条路上 polite 也登记了"
    );

    // 先卸会自己归还的那个：它的第二次归还（兜底那行）必须是空操作，
    // 且不许顺手把邻居的 owner 带走。
    assert!(pm.unload_plugin("自己归还"), "卸载应当成功");
    assert!(
        !host::scheduler_has_owner_for_test("polite"),
        "自己归还过的插件，卸载后 owner 该没了"
    );
    assert!(
        host::scheduler_has_owner_for_test("quiet"),
        "兜底归还只摘自己那个 stem：邻居的用户数不许被动到（动了就是旧事故的镜像）"
    );

    // 正题：没写 cleanup 的那一条，卸载必须替它把 owner 摘掉。
    assert!(pm.unload_plugin("不归还"), "卸载应当成功");
    assert!(
        !host::scheduler_has_owner_for_test("quiet"),
        "插件都不在表里了，owner 却还占着调度线程 ⇒ 定时任务照旧触发，且再无归还入口"
    );
}

// ---------- 第八节 A8：元数据扫描只认真正的顶层赋值 ----------

/// 内置那份**由位置强制**常驻，用户装的认自己写的（方案 3.3）。
///
/// 这条钉的是"谁说了算"：如果哪天有人改成读脚本里的 `PLUGIN_KIND`，
/// 一个用户插件自述 builtin 就能免掉一切按位置算的口径（授权、备份都在这条上）。
#[test]
fn a_bundled_plugin_is_resident_even_without_declaring_it() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("lifecycle_by_position");
    let builtin = tmp.path().join("plugins").join("builtin");
    let user = tmp.path().join("data").join("plugins");
    write_lua(
        &builtin,
        "quiet_builtin",
        "PLUGIN_NAME = \"没声明的内置\"\n",
    );
    write_lua(&user, "quiet_user", "PLUGIN_NAME = \"没声明的用户插件\"\n");
    write_lua(
        &user,
        "loud_user",
        "PLUGIN_NAME = \"自己说要常驻\"\nPLUGIN_LIFECYCLE = \"always\"\n",
    );
    write_lua(
        &user,
        "fake_builtin",
        "PLUGIN_NAME = \"自称内置的\"\nPLUGIN_KIND = \"builtin\"\n",
    );

    let pm = manager_in(tmp.path());
    let by_file = |file: &str| -> DiscoveredPlugin {
        pm.list_discovered()
            .expect("两处目录都该读得动")
            .into_iter()
            .find(|p| p.file == file)
            .unwrap_or_else(|| panic!("清单里没有 {file}"))
    };
    assert_eq!(
        by_file("quiet_builtin").lifecycle(),
        PluginLifecycle::Always,
        "内置模块没自己声明也该常驻"
    );
    assert_eq!(
        by_file("quiet_user").lifecycle(),
        PluginLifecycle::Panel,
        "用户插件的缺省档是面板"
    );
    assert_eq!(
        by_file("loud_user").lifecycle(),
        PluginLifecycle::Always,
        "用户插件自己声明的 always 要认"
    );
    let fake = by_file("fake_builtin");
    assert_eq!(
        (fake.source, fake.lifecycle()),
        (PluginSource::User, PluginLifecycle::Panel),
        "脚本自述 PLUGIN_KIND 不改变身份：身份只由位置决定"
    );
}

// ---------- 第八节 A11：core 自己那份热重载扫描的三条保护 ----------

/// `init` 与 `cleanup` 被写成别的东西时必须出声，不能安静地不跑。
///
/// 这两处连报错的出口都没有：加载那步吃 `has_fn("init")`（不是函数就当没写），
/// 卸载那步是 `if let Ok(cleanup) = ...`。于是 `cleanup = "shutdown"` 的插件
/// 停用之后一个字的痕迹都不留，而这条卸载路径上归还调度线程的动作**只有** cleanup 里那句
/// （见 `host.rs` 的 owner 表）—— 没跑就是不还，本进程再也回收不掉。
///
/// 反向腿：真没写 init/cleanup 的插件不许被这两条误伤（那是绝大多数插件）。
#[test]
fn init_and_cleanup_written_as_a_non_function_say_so() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hook_init_cleanup");
    let bad = write_lua(
        &tmp.path().join("plugins"),
        "badinit",
        r###"
PLUGIN_NAME = "钩子写错"
init = "setup"
cleanup = "shutdown"
"###,
    );
    let mut pm = manager_in(tmp.path());
    let (name, logs) = crate::logger::capture_logs(|| {
        pm.load_plugin(&bad, PluginSource::Builtin)
            .expect("该装得上")
    });
    assert!(
        logs.iter()
            .any(|l| l.contains("init") && l.contains("不是函数")),
        "init 不是函数却没跑，要有一条话指着它，实得日志：{logs:?}"
    );
    let (_, logs) = crate::logger::capture_logs(|| {
        pm.unload_plugin(&name);
    });
    assert!(
        logs.iter()
            .any(|l| l.contains("cleanup") && l.contains("不是函数")),
        "cleanup 没跑等于没归还调度线程，必须出声，实得日志：{logs:?}"
    );

    // 反向腿：两个钩子都没写的插件，这两条一句话都不该说。
    let none = write_lua(
        &tmp.path().join("plugins"),
        "nohooks",
        "PLUGIN_NAME = \"什么都没有\"\n",
    );
    let (_, logs) = crate::logger::capture_logs(|| {
        let n = pm
            .load_plugin(&none, PluginSource::Builtin)
            .expect("该装得上");
        pm.unload_plugin(&n);
    });
    assert!(
        !logs.iter().any(|l| l.contains("不是函数")),
        "没写钩子是正常形态，不许喊：{logs:?}"
    );
}

/// 上限只有一处出处，而且是夹过的：页面与 VM 不许各说一套。
///
/// 原先页面拿原始字符串自己 parse（不夹），于是 `memory_limit_mb = 999999` 时
/// 屏上说 999999 MB、VM 实际 4096 MB；写成 0 时屏上说 0、VM 是 1。
#[test]
fn the_memory_cap_is_clamped_in_one_place() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("mem_cap");
    let loaded = |text: &str| {
        std::fs::write(tmp.path().join("config.ini"), text).unwrap();
        FocusFlowConfig::load(tmp.path().join("config.ini")).unwrap()
    };
    assert_eq!(
        memory_limit_mb(&loaded("[plugins]\nmemory_limit_mb = 999999\n")),
        4096,
        "天文数字要按笔误夹住"
    );
    assert_eq!(
        memory_limit_mb(&loaded("[plugins]\nmemory_limit_mb = 0\n")),
        1,
        "0 会让每个插件立刻 MemoryError"
    );
    assert_eq!(
        memory_limit_mb(&loaded("[plugins]\nmemory_limit_mb = 很多\n")),
        16,
        "读不出来按默认值"
    );
}

/// 配置写不进盘时，停用**仍然要生效**：`set_now` 已经把内存那一档改了，配置的契约
/// 是"这次运行按新的来、盘上可能还是旧的"。早返回会让插件继续跑，而页面重扫之后
/// 写着「已停用」—— 屏上与手上跑的插件不是一回事。
#[test]
fn a_disable_that_cannot_be_saved_still_stops_the_plugin() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("disable_unsaved");
    let dir = paths::plugins_user_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("unsaved_off.lua");
    std::fs::write(
        &file,
        "PLUGIN_NAME = \"写不进配置\"\nfunction get_view() return { widgets = {} } end\n",
    )
    .unwrap();
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::User)
        .expect("插件该装得上");
    // 让这一次落盘必失败：配置文件那一格换成同名目录（rename 过不去）。
    std::fs::remove_file(tmp.path().join("config.ini")).unwrap();
    std::fs::create_dir(tmp.path().join("config.ini")).unwrap();
    let err = pm
        .set_enabled("unsaved_off", false)
        .expect_err("写不进配置要报出来");
    assert!(err.contains("本次运行已按停用生效"), "{err}");
    assert!(
        !pm.loaded_plugin_names().iter().any(|n| n == &name),
        "配置没写进去，插件却被留在运行态 —— 页面会写着已停用"
    );
}

/// 停用的插件不许从“打开面板”这条入口被重新加载。
///
/// `load_all` 会跳过 `[plugins] disabled`，但插件页点行走的是 `ensure_loaded`：
/// 它原先只问“是否已加载”，于是停用的 `always` 插件点一下又跑起来，开关看起来是假的。
#[test]
fn ensure_loaded_refuses_a_disabled_plugin() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("ensure_disabled");
    let dir = paths::plugins_user_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("off_view.lua");
    std::fs::write(
        &file,
        "PLUGIN_NAME = \"停用的面板\"\nfunction get_view() return { widgets = {} } end\n",
    )
    .unwrap();
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::User)
        .expect("插件该装得上");
    pm.set_enabled("off_view", false).expect("停用应成功");
    assert!(
        !pm.loaded_plugin_names().iter().any(|n| n == &name),
        "前提：停用之后插件应已卸下"
    );
    let err = pm
        .ensure_loaded(&name)
        .expect_err("停用的插件不许被点开加载");
    assert!(err.contains("已停用"), "原因要说清是停用，实得: {err}");
    assert!(
        !pm.loaded_plugin_names().iter().any(|n| n == &name),
        "被拒之后插件仍被加载了"
    );
}

/// 回收路径只有那一个名字（方案 3.11 的名册）。
///
/// 三条路各查一遍：出错停用、正常卸载、加载失败回滚 —— 从前这三处各写着
/// `host::release_scheduler` 与 `shutdown_pomodoro_if_owned_by`（第三处还漏了番茄钟），
/// 加第四份共享资源时就要三处各补一行，早晚有一处漏。现在都收成 `release_all`，
/// 而"名册里每份都被叫到"由 `resources` 自己的用例钉。
#[test]
fn every_recycle_path_releases_the_whole_roster() {
    // O1.2：`unload_plugin`/`try_load` 已抽到 `lifecycle.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../lifecycle.rs").replace("\r\n", "\n"));
    src.push_str(&include_str!("../core.rs").replace("\r\n", "\n"));
    let src = src.as_str();
    let call = ["resources::release_all", "(&o"].concat();
    let call_stem = ["resources::release_all", "(&s"].concat();
    for (site, needle) in [
        ("fn mark_plugin_error", call.as_str()),
        ("fn unload_plugin", call_stem.as_str()),
        ("fn try_load", call_stem.as_str()),
    ] {
        let at = src.find(site).unwrap_or_else(|| panic!("{site} 不见了"));
        let rest = &src[at..];
        let cut = ["\n    fn ", "\n    pub fn "]
            .iter()
            .filter_map(|p| rest[2..].find(p).map(|i| i + 2))
            .min()
            .unwrap_or(rest.len());
        let body: String = rest[..cut]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(
            body.contains(needle),
            "{site} 这条回收路径没有按名册一次叫完：那份资源会为已停用的插件继续跑"
        );
    }
    // 旧的"各叫各的"写法不许在某一条路上偷偷回来
    for site in ["fn mark_plugin_error", "fn unload_plugin"] {
        let at = src.find(site).expect("回收路径的函数头不见了");
        let rest = &src[at..];
        let cut = ["\n    fn ", "\n    pub fn "]
            .iter()
            .filter_map(|p| rest[2..].find(p).map(|i| i + 2))
            .min()
            .unwrap_or(rest.len());
        let body: String = rest[..cut]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(
            !body.contains("host::release_scheduler(&"),
            "{site} 又自己去还调度线程了：这一份该由名册叫"
        );
    }
}
