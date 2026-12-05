use super::*;

/// 往 `plugins/` 里放一个插件文件（路径按 `discover()` 的口径来）。
fn write_lua(dir: &Path, file: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(format!("{file}.lua"));
    std::fs::write(&p, body).unwrap();
    p
}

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

/// 一个用到调度线程、并按 `host.rs` 的说明在 cleanup 里归还的插件。
fn scheduler_user(name: &str) -> String {
    format!(
        r###"
PLUGIN_NAME = "{name}"
function init() focusflow.scheduler_tasks() end
function cleanup() focusflow.scheduler_shutdown() end
function get_view() return {{ title = "{name}", widgets = {{ {{type="label", text="ok"}} }} }} end
"###
    )
}

/// 一个有视图、别的什么都不干的插件。
fn view_only(name: &str) -> String {
    format!(
        "PLUGIN_NAME = \"{name}\"\nfunction get_view() return {{ title = \"{name}\", \
         widgets = {{ {{type=\"label\", text=\"v\"}} }} }} end\n"
    )
}

/// 每个用例一套**自己的** config：`config::instance()` 是另一个进程级全局，
/// 一旦被哪个用例初始化，后面任何一次 `config.set` 都会把盘写到它那个已经删掉的
/// 临时目录里（`%TEMP%` 就是这么堆起来的）。这里只 `load`，且用例一律不碰 `set`。
fn manager_in(tmp: &Path) -> PluginManager {
    db::queries::invalidate_years_cache();
    let config: &'static FocusFlowConfig = Box::leak(Box::new(
        FocusFlowConfig::load(tmp.join("config.ini")).expect("临时配置应能载入"),
    ));
    manager_in_with(config, tmp)
}

/// 同上，但配置由调用方给（回滚开关那条用例要在载入之后再改口一次）。
fn manager_in_with(config: &'static FocusFlowConfig, _tmp: &Path) -> PluginManager {
    PluginManager::new(config, db::Database::init_readonly())
}

/// 运行期新增的常驻插件：热重载请求要按 `load_all` 同一套门把它装起来（改前直接 false）。
#[test]
fn a_new_always_plugin_is_loaded_by_a_reload_request() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hot_load_new");
    let mut pm = manager_in(tmp.path());
    assert!(pm.load_all(), "空目录也该算清单拿全了");
    assert!(pm.loaded_plugin_names().is_empty());

    write_lua(
        &paths::plugins_user_dir(),
        "late",
        "PLUGIN_NAME = \"迟到的\"\nPLUGIN_LIFECYCLE = \"always\"\n\
         function get_view() return { widgets = {} } end\n",
    );
    assert!(
        pm.reload_plugin("late"),
        "新文件的加载请求应当把它装起来，而不是必须重启"
    );
    assert!(
        pm.loaded_plugin_names().iter().any(|n| n == "迟到的"),
        "加载成功后实例表里该有它"
    );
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

/// 已加载插件的授权结论要当场改口：页面读的是实例上的 `authorization`，只翻闸不够。
#[test]
fn granting_a_loaded_plugin_updates_its_row_without_reload() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("grant_row");
    let script = "PLUGIN_NAME = \"row_grant\"\nPLUGIN_API = 2\n\
                  PLUGIN_PERMISSIONS = { \"storage.read\" }\n\
                  function get_view() return { widgets = {} } end\n";
    let path = write_lua(&paths::plugins_user_dir(), "row_grant", script);
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&path, PluginSource::User)
        .expect("不调权限 API 的插件应能加载");

    let before = pm
        .list_discovered()
        .unwrap()
        .into_iter()
        .find(|p| p.file == "row_grant")
        .expect("清单里该有这一行");
    assert!(before.authorization.needs_action(), "加载时还没授权");

    pm.grant_plugin("row_grant").expect("授权应落盘");
    let after = pm
        .list_discovered()
        .unwrap()
        .into_iter()
        .find(|p| p.file == "row_grant")
        .expect("清单里该有这一行");
    assert_eq!(after.authorization, permissions::Authorization::Granted);
    assert!(!after.authorization.needs_action(), "行上不该再要授权");
}

/// 标记写下去之后，从数据目录删掉的单文件插件不能再被旧目录搬回来（改前每轮都复制）。
#[test]
fn a_deleted_user_plugin_is_not_copied_back_after_the_marker_exists() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("legacy_no_revive");
    let legacy = tmp.path().join("plugins");
    let user = tmp.path().join("data").join("plugins");
    std::fs::create_dir_all(&user).unwrap();
    write_lua(&legacy, "gone", "PLUGIN_NAME = \"gone\"\n");

    run_legacy_migration(&legacy, &user);
    assert!(user.join("gone.lua").is_file(), "第一轮该把它复制过来");

    std::fs::remove_file(user.join("gone.lua")).unwrap();
    run_legacy_migration(&legacy, &user);
    assert!(
        !user.join("gone.lua").exists(),
        "删掉的插件又被旧目录搬回来了：用户没有别的办法删它"
    );
    assert!(legacy.join("gone.lua").is_file(), "旧目录原件仍是回滚退路");
}

/// 版本门槛只按三段数字比；读不懂的值按不限处理，多一段也算读不懂。
#[test]
fn min_app_compares_three_numeric_components() {
    assert_eq!(super::min_app_satisfied("0.6.3", "0.6.3"), Some(true));
    assert_eq!(super::min_app_satisfied("0.6", "0.6.0"), Some(true));
    assert_eq!(super::min_app_satisfied("0.6.4", "0.6.3"), Some(false));
    assert_eq!(super::min_app_satisfied("1.6.0", "0.6.3"), Some(false));
    assert_eq!(super::min_app_satisfied("1.x", "0.6.3"), None);
    assert_eq!(super::min_app_satisfied("1.2.3.4", "0.6.3"), None);
    assert_eq!(super::min_app_satisfied("", "0.6.3"), None);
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

/// 展示名固定、只换 `get_view` 标题的插件：条目在表里的键不变，
/// 断言就不必去管 `load_plugin` 的改名退休逻辑。
fn view_with_name(display: &str, title: &str) -> String {
    format!(
        "PLUGIN_NAME = \"{display}\"\nfunction get_view() return {{ title = \"{title}\", \
         widgets = {{ {{type=\"label\", text=\"v\"}} }} }} end\n"
    )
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

/// 热重载的键是**文件名**，所以先按文件匹配、再按展示名。
///
/// 回归：`plugins` 以展示名为键，旧顺序先 `get(key)`。文件 `beta.lua` 变了 ⇒
/// key="beta"，而 `alpha.lua` 的 `PLUGIN_NAME` 正好叫「beta」⇒ 命中的是 alpha：
/// **没改的那个被重载、改过的那个继续跑旧代码**，日志还写着"插件已热重载: beta"
/// —— 用户看到的就是"存盘没生效"。
#[test]
fn a_reload_key_prefers_the_changed_file_over_a_same_named_display_name() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("reload_key_prefers_stem");
    let plugins = tmp.path().join("plugins");
    let alpha = write_lua(&plugins, "alpha", &view_with_name("beta", "alpha-旧"));
    let beta = write_lua(&plugins, "beta", &view_with_name("真正的乙", "beta-旧"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&alpha, PluginSource::Builtin)
        .expect("alpha 该能加载");
    pm.load_plugin(&beta, PluginSource::Builtin)
        .expect("beta 该能加载");

    // 只有文件 beta.lua 变了（展示名不变，只换标题）
    write_lua(&plugins, "beta", &view_with_name("真正的乙", "beta-新"));
    assert!(
        pm.reload_plugin("beta"),
        "键 beta 既是 beta.lua 的文件名、又是 alpha.lua 的展示名，总得命中一个"
    );

    let reloaded = pm.get_plugin("真正的乙").expect("beta.lua 的条目还在");
    assert_eq!(
        reloaded.view.as_ref().map(|v| v.title.as_str()),
        Some("beta-新"),
        "改了的那个文件必须换上新代码（旧顺序在这里仍然跑 beta-旧）"
    );
    let untouched = pm.get_plugin("beta").expect("alpha.lua 的条目还在");
    assert_eq!(
        untouched.view.as_ref().map(|v| v.title.as_str()),
        Some("alpha-旧"),
        "没改过的 alpha 不该因为展示名撞上就被顶替"
    );
    assert_eq!(untouched.file_path, alpha, "键 beta 指向的仍是 alpha.lua");
}

// ---------- 第八节 A7：热重载失败不许把还能用的插件弄丢 ----------

/// 把一个还能用的插件文件写成半截语法错误（编辑器自动保存、网盘同步到一半都会这样）：
/// 重载必须"什么都没发生"，而不是旧实例已被摘除、新版本又装不回来。
///
/// 旧实现是 `plugins.remove(n)` 之后才 `try_load`，于是那一刻：插件从列表里消失、
/// 正打开的详情页变成「插件未提供视图」，而它记在 `claim_scheduler` 上的 owner
/// 成了无主孤儿 —— 唯一的释放入口是插件 Lua 里的 `scheduler_shutdown()`，
/// 而那份 Lua 状态已经跟着条目一起没了 → 本进程的调度线程再也还不回来。
#[test]
fn a_failed_reload_leaves_the_old_plugin_exactly_where_it_was() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("reload_keeps_old");
    let plugins = tmp.path().join("plugins");
    let p = write_lua(&plugins, "keep_old", &scheduler_user("重载别丢我"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&p, PluginSource::Builtin)
        .expect("好版本该能加载");
    assert_eq!(
        host::scheduler_state_for_test(),
        Some(1),
        "init() 用过调度线程就该把这个文件名登记成使用者"
    );
    // 旧实例在 init() 里排下的定时器（这里直接排一格代替跑脚本）：
    // 一次失败的换字节不许把它清掉，否则页面写着插件还在、回调却永不触发。
    let old_board = crate::plugins::plugin_timers::board_for("keep_old");
    old_board
        .lock()
        .unwrap()
        .arm(
            crate::plugins::plugin_timers::Kind::Every,
            30,
            std::time::Instant::now(),
        )
        .expect("给旧实例排一格");

    // 半截的语法错误
    write_lua(
        &plugins,
        "keep_old",
        "PLUGIN_NAME = \"重载别丢我\"\nfunction init() 这行不是 Lua ((( \n",
    );
    assert!(
        !pm.reload_plugin("keep_old"),
        "坏版本不能让重载报成功（否则调用方以为换上了新的）"
    );

    // 旧实例还在表里，而且照常能渲染（详情页不该变成「插件未提供视图」）
    let info = pm
        .get_plugin("重载别丢我")
        .expect("旧实例必须还挂着：摘掉它的那一步只能在新版本装好之后发生");
    assert!(info.loaded, "旧实例不该被顺手标成未加载");
    assert_eq!(info.file_path, p);
    pm.refresh_view("重载别丢我")
        .expect("旧实例的 get_view 该照常能跑");
    assert!(pm.get_plugin("重载别丢我").unwrap().view.is_some());
    // owner 记账一个字都不许动 —— 这份账现在是旧实例的，不是孤儿的
    assert_eq!(
        host::scheduler_state_for_test(),
        Some(1),
        "加载失败时把旧实例的 owner 销掉，等于把定时任务的线程拆了"
    );

    // 旧实例的排程表也不能被这次失败的换字节动过：它还在表里跑，`every`/`on`
    // 还得继续到期。旧实现先 `forget` 再执行新脚本，失败路径把旧表留成了空表 ——
    // 页面写着插件还在，回调却永不触发，且没有任何日志。
    let after = crate::plugins::plugin_timers::board_for("keep_old");
    assert!(
        std::sync::Arc::ptr_eq(&old_board, &after),
        "失败的重载换掉了旧实例的排程表：回调从此永远不会到期"
    );
    assert_eq!(after.lock().unwrap().len(), 1, "旧格子被清掉了");

    // 反向腿：旧实例活着 ⇒ 停用就能回收。旧实现走到这里条目已经没了，
    // `unload_plugin` 返回 false、owner 永远留在表上（= 上面那句"再也回收不掉"）。
    assert!(pm.unload_plugin("重载别丢我"), "卸载应当成功");
    assert_eq!(
        host::scheduler_state_for_test(),
        None,
        "最后一个用户走了就该回收"
    );
}

#[test]
fn a_failed_reload_restores_store_scheduler_and_health_side_effects() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("reload_side_effects");
    let plugins = tmp.path().join("plugins");
    let p = write_lua(
        &plugins,
        "tx_reload",
        "PLUGIN_NAME = \"副作用回滚\"\n\
         function init()\n\
           focusflow.store.set(\"keep\", \"old\")\n\
           focusflow.scheduler_tasks()\n\
         end\n\
         function get_view() return { title = \"旧视图\" } end\n",
    );
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&p, PluginSource::Builtin)
        .expect("好版本该能加载");
    plugin_store::flush("tx_reload").unwrap();
    let health = plugin_health::board_for("tx_reload");
    health.lock().unwrap().record(
        plugin_health::HookKind::View,
        std::time::Duration::from_micros(1000),
    );
    plugin_health::flush("tx_reload").unwrap();

    write_lua(
        &plugins,
        "tx_reload",
        "PLUGIN_NAME = \"副作用回滚\"\n\
         function init()\n\
           focusflow.store.clear()\n\
           focusflow.store.flush()\n\
           focusflow.scheduler_shutdown()\n\
           error(\"candidate failed\")\n\
         end\n",
    );
    assert!(!pm.reload_plugin("tx_reload"), "坏版本必须重载失败");
    assert_eq!(
        plugin_store::get("tx_reload", "keep").unwrap(),
        Some(serde_json::json!("old")),
        "候选 init 清掉的数据必须恢复"
    );
    assert!(host::scheduler_has_owner_for_test("tx_reload"));
    assert_eq!(host::scheduler_state_for_test(), Some(1));
    assert!(std::sync::Arc::ptr_eq(
        &health,
        &plugin_health::board_for("tx_reload")
    ));
    assert_eq!(
        plugin_health::board_for("tx_reload")
            .lock()
            .unwrap()
            .samples(plugin_health::HookKind::View)
            .map(|h| h.calls()),
        Some(1),
        "失败重载不能提前摘掉旧健康台账"
    );
    std::thread::sleep(std::time::Duration::from_millis(350));
    let disk =
        std::fs::read_to_string(paths::plugin_state_path("tx_reload").join("state.json")).unwrap();
    assert!(
        disk.contains("old"),
        "去抖保存也不能把候选数据留在盘上：{disk}"
    );
    assert!(pm.get_plugin("副作用回滚").unwrap().view.is_some());

    write_lua(
        &plugins,
        "tx_reload",
        "PLUGIN_NAME = \"副作用回滚\"\n\
         function init()\n\
           focusflow.store.set(\"keep\", \"new\")\n\
           focusflow.scheduler_tasks()\n\
         end\n\
         function get_view() return { title = \"新视图\" } end\n",
    );
    assert!(pm.reload_plugin("tx_reload"), "好版本必须能提交");
    assert_eq!(
        plugin_store::get("tx_reload", "keep").unwrap(),
        Some(serde_json::json!("new"))
    );
    assert!(host::scheduler_has_owner_for_test("tx_reload"));
    assert_eq!(
        plugin_health::board_for("tx_reload")
            .lock()
            .unwrap()
            .samples(plugin_health::HookKind::View)
            .map(|h| h.calls()),
        Some(1),
        "成功重载应从盘上接回旧健康历史"
    );
    assert!(pm.unload_plugin("副作用回滚"));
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

/// 撞名闸按**源文件**判重之后，两个方向都要钉住：
/// - 改了名的重载要真能换上来，并且把旧名字那条一起带走（不然同一个文件两份实例，
///   旧那份再没有 unload 入口、cleanup 永不执行）；
/// - 撞上**别的文件**占用的名字仍然要拒，而且被拒的那次不许动旧实例。
#[test]
fn a_renamed_reload_retires_the_old_entry_and_still_respects_the_gate() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("reload_rename");
    let plugins = tmp.path().join("plugins");
    let p = write_lua(&plugins, "ren", &view_only("旧名"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&p, PluginSource::Builtin).expect("加载失败");

    write_lua(&plugins, "ren", &view_only("新名"));
    assert!(pm.reload_plugin("ren"), "改名重载应当成功");
    assert!(pm.get_plugin("新名").is_some(), "新名字该进表");
    assert!(
        pm.get_plugin("旧名").is_none(),
        "insert 顶不掉改了名的旧条目，必须显式退休，否则留一份僵尸"
    );
    assert_eq!(
        pm.get_all_plugins().len(),
        1,
        "同一个文件不该同时有两份实例"
    );

    let other = write_lua(&plugins, "neighbour", &view_only("邻居"));
    pm.load_plugin(&other, PluginSource::Builtin)
        .expect("加载邻居失败");
    write_lua(&plugins, "ren", &view_only("邻居"));
    assert!(!pm.reload_plugin("ren"), "抢了别人的名字要被拒");
    assert!(
        pm.get_plugin("新名").is_some(),
        "被拒的那次重载不许把旧实例一起带走"
    );
    assert_eq!(pm.get_all_plugins().len(), 2);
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

/// `--[[ ]]` 里被注释掉的旧值、函数体里缩进的同名赋值、`local PLUGIN_NAME`、
/// 顶层长字符串里的那一行，都不许赢过真声明。
///
/// 扫错的代价写在 `scan_meta` 上：插件管理页的「打开」按钮传的就是这里扫出来的
/// 名字（原生端同样是这一份名字，见 `desktop-native/src/main.rs` 的 `open_plugin_view`），
/// 名字对不上就是点一次
/// 报一次「插件未提供视图」；旧实现"取第一条匹配行"，只要注释那行带缩进就先命中。
#[test]
fn scan_meta_only_takes_top_level_assignments() {
    let path = Path::new("whatever.lua");
    let name_of = |src: &str| PluginManager::scan_meta_source(src, path).name;

    // 块注释里的假名正好顶在第 0 列 —— 旧实现就是它赢
    assert_eq!(
        name_of("--[[\nPLUGIN_NAME = \"注释掉的旧名\"\n--]]\nPLUGIN_NAME = \"真名\"\n",),
        "真名",
        "块注释里的行不能算声明"
    );
    // 同行块的 `--[[ … ]]`、以及 `--[==[ … ]==]` 这种带等号的形状
    assert_eq!(
        name_of("--[[ PLUGIN_NAME = \"同行的假名\" ]] PLUGIN_NAME = \"真名2\"\n"),
        "真名2"
    );
    assert_eq!(
        name_of("--[==[\nPLUGIN_NAME = \"等号块里的\"\n]==]\nPLUGIN_NAME = \"真名3\"\n"),
        "真名3"
    );
    // 函数体里缩进的同名赋值（那是个局部变量，加载后 globals 里根本没有它）
    assert_eq!(
        name_of("function init()\n  PLUGIN_NAME = \"函数体里的\"\nend\nPLUGIN_NAME = \"顶层的\"\n",),
        "顶层的",
        "带缩进的说明它写在某个块里"
    );
    // `local` 的同样不会成为全局变量
    assert_eq!(
        name_of("local PLUGIN_NAME = \"局部的\"\nPLUGIN_NAME = \"全局的\"\n"),
        "全局的"
    );
    // 顶层长字符串里的那一行是数据
    assert_eq!(
        name_of("local hint = [[\nPLUGIN_NAME = \"串里的\"\n]]\nPLUGIN_NAME = \"真名4\"\n"),
        "真名4"
    );
    // 行注释（旧实现靠"行首不是 --"侥幸挡住，现在由同一套规则挡住）
    assert_eq!(
        name_of("-- PLUGIN_NAME = \"行注释里的\"\nPLUGIN_NAME = \"真名5\"\n"),
        "真名5"
    );
}

/// 正常形状照旧扫得出来（含"简介里带 `--`"这种不能被注释规则吃掉的形状），
/// 什么都没有时回退成文件名 —— 这两条不是新行为，是防上面那套规则改过头的网。
#[test]
fn scan_meta_still_reads_normal_fields() {
    let path = Path::new("whatever.lua");
    let scanned = PluginManager::scan_meta_source(
        "PLUGIN_NAME = '单引号也行'\nPLUGIN_DESC = \"含 -- 破折号的简介\"\n\
         PLUGIN_VERSION = \"1.2.3\"\nPLUGIN_AUTHOR = \"某人\"\n",
        path,
    );
    assert_eq!(scanned.name, "单引号也行");
    assert_eq!(scanned.desc, "含 -- 破折号的简介", "引号里的 -- 不是注释");
    assert_eq!(scanned.version, "1.2.3");
    assert_eq!(scanned.author, "某人");

    let scanned = PluginManager::scan_meta_source("function init() end\n", path);
    assert_eq!(scanned.name, "whatever", "扫不到就回退成文件名");
    assert_eq!(scanned.desc, "");
    assert_eq!(scanned.version, "1.0");
    assert_eq!(scanned.author, "");
}

/// 新加的 5 个声明字段扫得出来，而且**不靠执行代码**（方案 3.3）。
///
/// 这条不是"能解析就行"的样板用例：`PLUGIN_PERMISSIONS = { … }` 与两个整数声明
/// 都不是原来那把尺子（只认 `KEY = "字符串"`）覆盖的形状 —— 少一项的症状是插件页
/// 那一格永远空着，而作者明明写了。数组还要检查**排序去重**：将来授权哈希绑的
/// 就是这一份，两处顺序不同会让同一个权限集合算出两个哈希。
#[test]
fn scan_reads_the_five_new_manifest_fields() {
    let path = Path::new("whatever.lua");
    let scanned = PluginManager::scan_meta_source(
        "PLUGIN_NAME = \"声明齐全\"\n\
         PLUGIN_API = 2\n\
         PLUGIN_PERMISSIONS = { \"stats.read\", \"storage.write\", \"stats.read\" }\n\
         PLUGIN_REFRESH_MS = 1500\n\
         PLUGIN_LIFECYCLE = \"always\"\n\
         PLUGIN_MIN_APP = \"1.6.0\"\n\
         function init() error(\"扫这一轮绝不该跑到这里\") end\n",
        path,
    );
    assert_eq!(scanned.api, 2, "PLUGIN_API 扫不出来");
    assert_eq!(
        scanned.permissions,
        vec!["stats.read".to_string(), "storage.write".to_string()],
        "权限清单要排序 + 去重（授权哈希将来就绑这一份）"
    );
    assert_eq!(scanned.refresh_ms, 1500, "PLUGIN_REFRESH_MS 扫不出来");
    assert_eq!(
        scanned.lifecycle,
        PluginLifecycle::Always,
        "PLUGIN_LIFECYCLE = \"always\" 认不出来"
    );
    assert_eq!(scanned.min_app, "1.6.0", "PLUGIN_MIN_APP 扫不出来");
    // 名字仍照旧（这一句是防"新规则把老的 4 项吃掉了"）
    assert_eq!(scanned.name, "声明齐全");
}

/// 老插件什么都不写 ⇒ 五项全按缺省（v1 的 5 个随包脚本一字不改也要有这份清单）。
#[test]
fn absent_manifest_fields_fold_to_the_documented_defaults() {
    let path = Path::new("old.lua");
    let scanned = PluginManager::scan_meta_source("PLUGIN_NAME = \"老插件\"\n", path);
    assert_eq!(scanned.api, 1, "PLUGIN_API 的缺省是 1");
    assert!(scanned.permissions.is_empty(), "没声明就是零项");
    assert_eq!(scanned.refresh_ms, 0, "缺省只在动作后刷新");
    assert_eq!(
        scanned.lifecycle,
        PluginLifecycle::Panel,
        "PLUGIN_LIFECYCLE 的缺省是 panel"
    );
    assert_eq!(scanned.min_app, "", "缺省不限版本");
}

/// 扫描侧与加载侧必须交出**同一份清单**（含非法值的折叠）。
///
/// 这是这一族缺陷的共用尺子：插件页那一行读扫描侧（不执行代码），加载之后的运行态
/// 读加载侧。两边折得不一样，症状是"屏上写着常驻、跑起来是面板"这种最难查的一半 ——
/// 所以三条臂都放在一起比，而不是各比各的：齐全那条钉五个字段都接得上，
/// 非法那条钉折叠规则同源，缺省那条钉"没写"这个状态两侧一致。
#[test]
fn manifest_scan_and_load_agree_on_one_manifest() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("manifest_two_sides");
    let pm = manager_in(tmp.path());
    let cases = [
        (
            "齐全",
            "PLUGIN_NAME = \"齐全\"\nPLUGIN_API = 2\n\
             PLUGIN_PERMISSIONS = {\n  \"timer\",\n  \"stats.read\",\n}\n\
             PLUGIN_REFRESH_MS = 30000\nPLUGIN_LIFECYCLE = \"always\"\n\
             PLUGIN_MIN_APP = \"1.6.0\"\n",
        ),
        (
            "非法",
            "PLUGIN_NAME = \"非法\"\nPLUGIN_API = 0\nPLUGIN_API_OVERRIDE = 7\n\
             PLUGIN_REFRESH_MS = -5\nPLUGIN_LIFECYCLE = \"Always\"\n\
             PLUGIN_MIN_APP = 123\n",
        ),
        ("缺省", "PLUGIN_NAME = \"缺省\"\nfunction init() end\n"),
    ];
    for (tag, src) in cases {
        let file = write_lua(&tmp.path().join("plugins").join("builtin"), tag, src);
        let scanned = PluginManager::scan_meta(&file).expect("扫描侧读得动");
        let loaded = pm
            .read_meta(&file)
            .unwrap_or_else(|e| panic!("加载侧（{tag}）跑不了：{e}"))
            .manifest;
        assert_eq!(
            scanned, loaded,
            "「{tag}」这一份两处口径不一致：{scanned:?} vs {loaded:?}"
        );
    }
}

/// 非法声明要出声一次，不许静默折回缺省。
///
/// 折叠本身由上面那条盯等值；这条盯的是"作者能不能知道自己写错了"。
/// `PLUGIN_LIFECYCLE = "Always"` 那一档差一个大写字母，静默折叠的症状是
/// 「我明明写了常驻，插件页却写着面板」。
#[test]
fn an_illegal_declaration_says_so_instead_of_quietly_defaulting() {
    let logs = crate::logger::capture_logs(|| {
        PluginManager::scan_meta_source(
            "PLUGIN_LIFECYCLE = \"Always\"\nPLUGIN_API = 0\nPLUGIN_REFRESH_MS = -5\n",
            Path::new("noisy.lua"),
        );
    })
    .1;
    for want in ["PLUGIN_LIFECYCLE", "PLUGIN_API", "PLUGIN_REFRESH_MS"] {
        assert!(
            logs.iter().any(|l| l.contains(want)),
            "{want} 写坏了却没有一句说明（日志只有 {logs:?}）"
        );
    }
}

/// 权限表的两条边界：跨行要读得动，注释与函数体里的不算声明。
///
/// 反面形状各钉一次：块注释里那份"以前用的权限清单"顶班 ⇒ 插件页显示成早已作废的
/// 一组；函数体里的缩进表根本是局部变量，加载后 globals 里没有它 ⇒ 两侧不一致。
#[test]
fn the_permissions_table_is_only_read_at_top_level() {
    let path = Path::new("x.lua");
    // 跨行的那一行紧跟着 `}` ⇒ 仍要读全
    let multi = PluginManager::scan_meta_source(
        "PLUGIN_PERMISSIONS = {\n  \"timer\",\n  \"notify\",\n}\n",
        path,
    );
    assert_eq!(
        multi.permissions,
        vec!["notify".to_string(), "timer".to_string()],
        "跨行写的权限表要读得动（作者真会这么写）"
    );
    // 块注释里的旧清单不顶班
    let commented = PluginManager::scan_meta_source(
        "--[[\nPLUGIN_PERMISSIONS = { \"早就作废的那一组\" }\n--]]\n\
         PLUGIN_PERMISSIONS = { \"stats.read\" }\n",
        path,
    );
    assert_eq!(
        commented.permissions,
        vec!["stats.read".to_string()],
        "注释里那份是历史，不是声明"
    );
    // 函数体里缩进的那一份是局部变量，加载后 globals 里没有它
    let nested = PluginManager::scan_meta_source(
        "function init()\n  PLUGIN_PERMISSIONS = { \"函数体里的\" }\nend\n",
        path,
    );
    assert!(
        nested.permissions.is_empty(),
        "缩进的那一份不算声明: {:?}",
        nested.permissions
    );
    // 表没闭合（文件被写坏）⇒ 按"没声明"折回缺省，不许把剩下的整份文件当权限读
    let unclosed = PluginManager::scan_meta_source(
        "PLUGIN_PERMISSIONS = { \"timer\",\nfunction init() end\n",
        path,
    );
    assert!(
        unclosed.permissions.is_empty(),
        "没闭合的表不该读出东西: {:?}",
        unclosed.permissions
    );
}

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

/// 新文件要报、删文件也要报（旧实现只遍历本轮看到的，消失的那个永远没人提），
/// 而 0 字节的 `.lua` 本轮不能算"有新版本"—— 空的 .lua 会被 Lua 当成空块、
/// 一句错都不报，插件就此变成没有函数的空壳。
#[test]
fn hot_reload_round_reports_new_and_deleted_files_but_not_empty_ones() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hr_new_del");
    let dir = tmp.path().join("plugins");
    write_lua(&dir, "a", "PLUGIN_NAME = \"甲\"\n");
    let mut last = HashMap::new();
    let mut primed = false;

    assert!(
        hot_reload_round(&dir, &mut last, &mut primed).0.is_empty(),
        "首轮只建基线，否则每次启动都把全部插件重载一遍"
    );
    assert!(primed);

    // 半截文件（编辑器"先截断再写入"的那一瞬间 / 网盘还没同步上来）
    write_lua(&dir, "b", "");
    assert!(
        hot_reload_round(&dir, &mut last, &mut primed).0.is_empty(),
        "0 字节的 b 不该被当成新版本，也不该被记进基线"
    );
    assert!(!last.contains_key("b"), "空壳不该有指纹");

    // 内容写上了 → 这才算一个新文件
    write_lua(&dir, "b", "PLUGIN_NAME = \"乙\"\n");
    assert_eq!(hot_reload_round(&dir, &mut last, &mut primed).0, ["b"]);

    // 已知插件被截成 0 字节：本轮不发请求，指纹沿用上一轮
    let known = last["a"];
    std::thread::sleep(std::time::Duration::from_millis(60));
    write_lua(&dir, "a", "");
    assert!(
        hot_reload_round(&dir, &mut last, &mut primed).0.is_empty(),
        "0 字节 = 还没写完，不能判成变更（旧实现在这里发请求，把空壳装上去）"
    );
    assert_eq!(last["a"], known, "删除检测不能把截断误判成文件消失");

    // 真删掉：必须报（旧实现漏这一整条）
    std::fs::remove_file(dir.join("a.lua")).unwrap();
    assert_eq!(hot_reload_round(&dir, &mut last, &mut primed).0, ["a"]);
    assert!(!last.contains_key("a"), "基线要跟着收缩");
}

/// 目录整体没读出来（`plugins` 被建成同名文件、整份放在断线的网盘上、构建脚本
/// 正在替换目录）时既不判定任何变更，**也不许把基线清空** —— 清空的话下一轮
/// 成功读取会把所有文件都当成新变更，白重载一整轮。
#[test]
fn hot_reload_round_keeps_the_baseline_when_the_dir_cannot_be_listed() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hr_unreadable");
    let dir = tmp.path().join("plugins");
    write_lua(&dir, "a", "PLUGIN_NAME = \"甲\"\n");
    write_lua(&dir, "b", "PLUGIN_NAME = \"乙\"\n");
    let not_a_dir = write_lua(tmp.path(), "not_a_dir", "这是个文件，不是目录\n");
    let mut last = HashMap::new();
    let mut primed = false;
    let (first, why) = hot_reload_round(&dir, &mut last, &mut primed);
    assert!(first.is_empty());
    assert!(why.is_none(), "读得动的那一轮不该交回原因");
    let baseline = last.clone();

    assert!(
        scan_plugin_mtimes(&not_a_dir, &last).is_err(),
        "读不出来要当成「不知道」，不是「目录空了」"
    );
    let (reqs, why) = hot_reload_round(&not_a_dir, &mut last, &mut primed);
    assert!(
        reqs.is_empty(),
        "读不出来的那一轮不该判成\"所有插件都被删了\""
    );
    // 原因要交回调用方：线程按目录去重之后只说一次，判定函数自己不出声
    // （每 2 秒真说一次，一天四万条，把要看的那几条埋掉）。
    let why = why.expect("读不出来的原因要一路交回去，不是就地吞掉");
    assert!(
        !why.is_empty(),
        "交了错却没带上原因＝日志里只能说「读不出来」"
    );
    assert_eq!(last, baseline, "基线一个字都不许动");
    assert!(
        hot_reload_round(&dir, &mut last, &mut primed).0.is_empty(),
        "下一轮成功读取不能把每个文件都当成新变更（旧实现在这里全员重载）"
    );
}

/// 单个文件的元数据读不出来（杀软/同步盘握着、权限瞬时变化）≠ 文件被删。
///
/// 漏进 `seen` 的名字会与基线做差，被判成删除而**卸载插件** —— 与上面那条
/// "目录读不出来"同一个后果，只是范围变成一条。这里用独占句柄真实挡住
/// `metadata`（Windows 上 `share_mode(0)`），确认基线里那条还在、不发请求。
#[test]
#[cfg(windows)]
fn a_plugin_whose_metadata_cannot_be_read_is_not_reported_deleted() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hr_meta_denied");
    let dir = tmp.path().join("plugins");
    let p = write_lua(&dir, "a", "PLUGIN_NAME = \"甲\"\n");
    let mut last = HashMap::new();
    let mut primed = false;
    assert!(hot_reload_round(&dir, &mut last, &mut primed).0.is_empty());
    assert!(last.contains_key("a"), "首轮只建基线");

    let blocker = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&p)
        .expect("夹具：独占句柄要能开起来");
    let (reqs, why) = hot_reload_round(&dir, &mut last, &mut primed);
    assert!(
        reqs.is_empty(),
        "元数据读不出来不是删除，不许发卸载请求: {reqs:?}（why={why:?}）"
    );
    assert!(last.contains_key("a"), "基线里不许少掉这一条");
    drop(blocker);

    let (after, _) = hot_reload_round(&dir, &mut last, &mut primed);
    assert!(
        after.is_empty(),
        "句柄放开之后也不许突然补一个变更: {after:?}"
    );
}

/// 「只说一次」这件事必须**按目录各记一格**：用常数当键，内置那一格读不动就会把
/// 数据目录那一格的公告一起吃掉 —— 症状是只有一处坏了，日志里永远只提另一处。
/// 这条只能钉调用形态（一次线程要跑 2 秒一轮，用例里等不到）。
#[test]
fn the_unreadable_notice_is_keyed_per_directory() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let loop_body = &prod[prod
        .find("fn hot_reload_loop(")
        .expect("热重载线程的本体找不到了")
        ..prod.find("fn hot_reload_round(").expect("一轮扫描找不到了")];
    assert!(
        loop_body.contains("notice_once(&format!(\"watch-unreadable:{}\", dir.display()))"),
        "读不出来的公告不再按目录去重了（改成了常数键、或干脆不去重每轮都说）"
    );
    // 判定函数那一侧不许自己出声，否则去重这一层管不到它
    let scan_body = &prod[prod
        .find("fn scan_plugin_mtimes(")
        .expect("扫描函数找不到了")
        ..prod
            .find("/// 两轮快照之间该发哪些重载请求")
            .expect("下一段找不到")];
    assert!(
        !scan_body.contains("tracing::error!("),
        "一轮扫描自己出声了：去重在线程那一层，它拦不住每 2 秒一条"
    );
}

/// `poll_reload_requests` 这条路上，"文件已经不在盘上"要真的把插件卸掉。
/// 扫描线程那边现在会发删除事件了，而 core 这头的处理原先是空的：
/// `reload_plugin` 按名字找不到实例就返回 false → 删掉的插件要重启才停得下来，
/// 而删除表达的意思恰恰是「别再跑它了」（桌面侧 `reload_plugin_by_key` 早就做了）。
#[test]
fn poll_unloads_a_plugin_whose_file_was_deleted() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hr_poll_delete");
    let plugins = tmp.path().join("plugins");
    let p = write_lua(&plugins, "gone", &scheduler_user("会被删掉的"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&p, PluginSource::Builtin).expect("加载失败");
    assert_eq!(host::scheduler_state_for_test(), Some(1));

    std::fs::remove_file(&p).unwrap();
    // 不经线程：直接往检测线程那条 channel 里塞一条请求
    pm.reload_tx.send("gone".to_string()).unwrap();
    assert_eq!(pm.poll_reload_requests(), ["gone"], "删除该被当成一次卸载");
    assert!(
        pm.get_plugin("会被删掉的").is_none(),
        "文件没了却还在跑 = cleanup 永不执行"
    );
    assert_eq!(
        host::scheduler_state_for_test(),
        None,
        "卸载走了 cleanup，owner 才还得回来"
    );
}

/// 删掉一个「加载失败、从没进过插件表」的文件之后，同名的新文件不许顶着上一份的
/// 失败原因。`unload_by_stem` 只在 `plugins` 里找实例，而失败那份只留在
/// `load_errors` ⇒ 删除分支从来摘不到它；插件页的「未加载」那一支直接读这一格，
/// 于是新放进来、还没试过加载的同名文件一上页就报「上次加载失败」。
/// 自检报告（`load_failures`）同样会把已经不存在的文件继续报成「启用但加载失败」。
#[test]
fn deleting_a_never_loaded_plugin_drops_its_load_error() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("hr_delete_failed");
    // 用户插件那一侧（目录分离后的真实位置），source 跟着目录走
    let plugins = tmp.path().join("data").join("plugins");
    let p = write_lua(
        &plugins,
        "same_stem",
        "PLUGIN_NAME = \"坏的那份\"\n这不是 Lua",
    );
    let mut pm = manager_in(tmp.path());
    assert!(
        pm.try_load(&p, PluginSource::User).is_err(),
        "这份本来就该加载失败"
    );
    assert_eq!(
        pm.load_failures().len(),
        1,
        "失败没记到账上，这条用例就测不到东西"
    );

    std::fs::remove_file(&p).unwrap();
    pm.reload_tx.send("same_stem".to_string()).unwrap();
    assert_eq!(
        pm.poll_reload_requests(),
        ["same_stem"],
        "删掉一个加载失败的文件也要让插件页重扫，否则页上留一条指向空文件的幽灵"
    );
    assert!(
        pm.load_failures().is_empty(),
        "文件已经不在了，失败原因不该还挂在账上：{:?}",
        pm.load_failures()
    );

    // 同名的新文件放进来：还没试过加载，行上不许有字
    write_lua(&plugins, "same_stem", &view_with_name("新的一份", "新"));
    let row = pm
        .list_discovered()
        .expect("这一轮的插件目录该读得动")
        .into_iter()
        .find(|p| p.file == "same_stem")
        .expect("列表里得有这个文件那一行");
    assert!(
        row.error.is_none(),
        "同名新文件顶着上一份的失败原因＝用户以为新代码也坏了：{:?}",
        row.error
    );
}

/// 死循环必须被指令数上限打断，且沙箱里不能留着"换个线程躲开 hook"的出口。
///
/// 实测（去掉本修复前）：同样规模的主线程循环被 hook 中断，而包进
/// `coroutine.create` 就一路跑完不报错 —— Lua 的 hook 是 per-thread 的。
/// 用有界循环而不是 `while true`：绕过成立时测试会自己跑完，不会挂住 CI。
#[test]
fn instruction_limit_cannot_be_escaped_by_coroutines() {
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        |_lua, _dbg| -> mlua::Result<VmState> {
            Err(mlua::Error::RuntimeError("超出指令数上限".into()))
        },
    );

    let err = lua
        .load("local n = 0 for i = 1, 200000 do n = n + i end")
        .exec()
        .expect_err("主线程死循环必须被 hook 中断");
    assert!(err.to_string().contains("指令数上限"), "{err}");

    assert!(
        lua.globals()
            .get::<mlua::Value>("coroutine")
            .unwrap()
            .is_nil(),
        "协程是唯一能把指令计数搬走的入口，必须整体不可用"
    );
    let escaped = lua
        .load(
            "coroutine.resume(coroutine.create(function() \
             local n = 0 for i = 1, 200000 do n = n + i end end))",
        )
        .exec();
    assert!(
        escaped.is_err(),
        "协程入口被移除后这段要立刻报错，而不是安静跑完"
    );
}

/// 沙箱必须让 io/package 库不可用、os 高危函数被移除，
/// 同时保留 os.date 等插件在用的安全函数。
#[test]
fn sandboxed_lua_blocks_dangerous_stdlib() {
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    // io/package 库整体不可用
    assert!(lua.globals().get::<mlua::Value>("io").unwrap().is_nil());
    assert!(lua
        .globals()
        .get::<mlua::Value>("package")
        .unwrap()
        .is_nil());
    // os 高危函数已移除
    for name in ["execute", "exit", "getenv", "remove", "rename", "tmpname"] {
        let v: mlua::Value = lua.load(format!("return os.{name}")).eval().unwrap();
        assert!(v.is_nil(), "os.{name} 应为 nil");
    }
    // base 库 mlua 会无条件打开（白名单里没有 BASE 也挡不住），能落盘的两个
    // 入口只能按名字摘掉；协程与 require 则整体不在白名单内
    for name in ["dofile", "loadfile", "coroutine", "require"] {
        let v: mlua::Value = lua.globals().get(name).unwrap();
        assert!(v.is_nil(), "{name} 应为 nil");
    }
    // 插件在用的安全函数仍在
    for expr in [
        "return os.date",
        "return os.time",
        "return os.clock",
        "return string.format",
        "return math.floor",
    ] {
        lua.load(expr).exec().unwrap();
    }
    // 运行时兜底：io.open 即便被伪造调用也应报"未定义"
    let err = lua.load("return io.open('C:/x.txt','w')").exec();
    let Err(err) = err else {
        panic!("io 不可用时必须报错");
    };
    assert!(err.to_string().contains("io"));
}

#[test]
fn sandboxed_lua_cannot_require_a_real_module() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("sandbox_require");
    let module = tmp.path().join("probe_module.lua");
    std::fs::write(&module, "return { value = 42 }\n").unwrap();
    let lua = PluginManager::create_sandboxed_lua().unwrap();
    let script = format!(
        "package.path = [[{}]]\nreturn require('probe_module')",
        module.display()
    );
    let loaded = lua.load(&script).eval::<mlua::Value>();
    assert!(
        loaded.is_err(),
        "真实模块就在盘上，旧沙箱会加载成功；本次必须失败: {loaded:?}"
    );
}

/// 内嵌控件的两个出口都必须走 `skip_nested_widget`，不许退回静默的 `if let Ok(..)`。
///
/// 为什么按源码形状钉而不是跑一遍：这里要防的恰恰是"有人在某个内嵌分支上把
/// `match` 改回 `if let`" —— 那种改动的症状是界面上少一块控件、日志里一个字都没有，
/// 谁都不会报错，也就没有一条行为用例能盯住它（顶层那条 `跳过无法解析的控件` 当年
/// 就是这么补上的，内嵌两处漏了半边）。
#[test]
fn nested_widget_failures_are_never_silent() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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

/// 存进一个坏版本之后，插件页必须看得见原因。
///
/// 症状是"我改了文件但没生效"：热重载失败只进日志、`plugins-reloaded` 照发、
/// 列表那一行既不报红也不说为什么 —— 因为 `list_discovered` 在"插件还活着"那一支
/// 只看 `info.error`，从不看 `load_errors`。
#[test]
fn a_failed_hot_reload_shows_its_reason_on_the_plugin_page() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("reload_error_visible");
    let plugins = tmp.path().join("plugins");
    let file = write_lua(&plugins, "w", &view_only("视图插件"));
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&file, PluginSource::Builtin)
        .expect("第一版该装上");

    // 用户按一次 Ctrl+S：这次写进去的是半截表达式（语法错，Lua 编译就拒）
    std::fs::write(
        &file,
        "PLUGIN_NAME = \"视图插件\"\nfunction get_view() return { ",
    )
    .unwrap();
    assert!(!pm.reload_plugin("w"), "坏版本必须被判定成重载失败");

    let row = pm
        .list_discovered()
        .expect("这一轮的插件目录该读得动")
        .into_iter()
        .find(|p| p.file == "w")
        .expect("列表里得有这个文件那一行");
    let reason = row
        .error
        .clone()
        .expect("重载失败要在插件页上看得见，不能只剩一片安静");
    assert!(
        reason.contains("重载失败"),
        "要说清这是最近一次重载的结论：{reason}"
    );
    assert!(
        reason.contains("改之前"),
        "还得说清现在跑的是哪一份，否则用户以为新代码生效了：{reason}"
    );
    // 旧实例仍在服务（这不是"插件没了"）：`try_load` 刻意不销活着的旧实例，
    // 那条口径也在这里一起钉住 —— 哪天改成回滚成未加载，这条会红着提醒
    assert!(row.loaded, "重载失败不该把还在跑的旧实例判成未加载");

    // 改好之后再重载一次：那条原因必须消失，不能挂在行上不走
    std::fs::write(&file, view_with_name("视图插件", "视图插件-新")).unwrap();
    assert!(pm.reload_plugin("w"), "修好的版本该重载成功");
    let row = pm
        .list_discovered()
        .expect("这一轮的插件目录该读得动")
        .into_iter()
        .find(|p| p.file == "w")
        .expect("列表里得有这个文件那一行");
    assert!(
        row.error.is_none(),
        "成功那次要把失败原因清掉，否则红字会永久挂着：{:?}",
        row.error
    );
    assert!(row.loaded, "重载成功后跑的就是新那份");
}

/// 枚举到一半的条目错误也要让整份插件清单失败：少一项就会被当成"这个插件被删了"。
#[test]
fn an_entry_error_fails_the_whole_plugin_file_list() {
    let script: Vec<std::io::Result<PathBuf>> = vec![
        Ok(PathBuf::from(r"E:\plugins\a.lua")),
        Ok(PathBuf::from(r"E:\plugins\notes.txt")),
        Err(std::io::Error::other("枚举中断")),
    ];
    let why = plugin_files_from_paths(script.into_iter())
        .expect_err("有条目列不出来时，整份清单不许交出来");
    assert!(why.contains("1 个条目列不出来"), "{why}");
    assert!(why.contains("枚举中断"), "{why}");

    let clean: Vec<std::io::Result<PathBuf>> = vec![
        Ok(PathBuf::from(r"E:\plugins\a.lua")),
        Ok(PathBuf::from(r"E:\plugins\b.zip")),
        Ok(PathBuf::from(r"E:\plugins\notes.txt")),
    ];
    let got = plugin_files_from_paths(clean.into_iter()).unwrap();
    assert_eq!(
        got.iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        vec!["a.lua", "b.zip"],
        "读得全时只收 .lua/.zip: {got:?}"
    );
}

/// 插件目录"这一轮读不动"与"一个插件都没有"必须是两种结局。
///
/// 症状是界面上一句「暂无插件」：`discover()` 过去把 `read_dir` 的错误折成空清单，
/// 而插件页对两种结局的画法是同一个。插件明明在盘上时这句话会把用户推向
/// 重命名、重传插件，甚至以为自己的插件被删了。
/// 四种读数缺一不可：读得动的清单／空目录／目录本来不存在（首启）／这一轮读不动（带原因）。
#[test]
fn an_unreadable_plugin_dir_is_not_reported_as_having_no_plugins() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("unreadable_plugin_dir");

    // —— 尺子本身：按路径钉住三种结局，先不碰进程全局 ——
    let ok_dir = tmp.path().join("scan_ok");
    std::fs::create_dir_all(&ok_dir).unwrap();
    std::fs::write(ok_dir.join("beta.lua"), "PLUGIN_NAME = \"乙\"\n").unwrap();
    std::fs::write(ok_dir.join("alpha.lua"), "PLUGIN_NAME = \"甲\"\n").unwrap();
    std::fs::write(ok_dir.join("readme.txt"), "这不是插件\n").unwrap();
    // 装进来的包与单文件在这里**一样是一个条目**：清单只认文件名，包什么时候拆
    // 是加载那一侧的事（`package::read_script`）。
    std::fs::write(ok_dir.join("gamma.zip"), b"packed").unwrap();
    let got = list_plugin_files(&ok_dir).expect("这个目录该读得动");
    assert_eq!(
        got.iter()
            .map(|p| p.file_stem().unwrap().to_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta", "gamma"],
        "收 .lua 与 .zip 两种源文件、按文件名排序（列表稳定是页面上的顺序）: {got:?}"
    );

    let empty_dir = tmp.path().join("scan_empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    assert!(
        list_plugin_files(&empty_dir)
            .expect("空目录是读得动的")
            .is_empty(),
        "读全了、里面确实没有 ⇒ 空清单"
    );
    let absent = tmp.path().join("scan_never_created");
    assert!(
        list_plugin_files(&absent)
            .expect("目录不存在＝一个插件都没有，不是读不出来")
            .is_empty(),
        "全新安装一个目录都没建，此刻该报\"没有插件\"，不许报读不出来"
    );

    let not_a_dir = tmp.path().join("scan_is_a_file");
    std::fs::write(&not_a_dir, "这是一个文件，不是目录\n").unwrap();
    let err = list_plugin_files(&not_a_dir)
        .expect_err("把一个普通文件当插件目录读，必须交回原因而不是空清单");
    assert!(
        err.contains("读不出来") && err.contains("没有插件"),
        "要说清\"读不出来\"并且不许被读成\"没有插件\": {err}"
    );
    assert!(
        err.contains(&not_a_dir.display().to_string()),
        "得说出是哪个目录读不动，否则用户只能猜: {err}"
    );

    // —— 消费侧：命令层拿到的必须是同一个 Err ——
    // `plugins` 占成同名文件：`create_dir_all` 建不成，`read_dir` 也读不动。
    let plugins = tmp.path().join("plugins");
    std::fs::write(&plugins, "占位：这是一个文件\n").unwrap();
    let mut pm = manager_in(tmp.path());
    let err = pm
        .discover()
        .expect_err("插件目录是个文件时，取数这一头必须拿到原因");
    assert!(err.contains("读不出来"), "discover() 把结局弄丢了: {err}");
    let Err(err) = pm.list_discovered() else {
        panic!("插件目录读不动时，列表这一头必须交 Err，而不是回一份空清单让页面画「暂无插件」");
    };
    assert!(err.contains("读不出来"), "原因要原样交给命令层: {err}");

    // 点「启用」时那句假话（「插件文件不存在」）也不许再出现：文件在不在，
    // 这一轮根本没读出来，用户照着那句去重传插件是白跑一趟。
    let err = pm
        .set_enabled("w", true)
        .expect_err("目录读不动时启用必须失败");
    assert!(
        !err.contains("不存在"),
        "目录整体读不动时那句\"插件文件不存在\"是假的: {err}"
    );
    assert!(
        err.contains("读不出来"),
        "启用被拒的原因要落在目录上: {err}"
    );

    // —— 对照组：不许把矫枉过正当成修好 ——
    std::fs::remove_file(&plugins).unwrap();
    std::fs::create_dir_all(&plugins).unwrap();
    assert!(
        pm.list_discovered()
            .unwrap_or_else(|e| panic!("空的插件目录该读得动，实得 Err: {e}"))
            .is_empty(),
        "真没有插件时仍回空清单，页面那句「暂无插件」才说得起"
    );
}

/// 启动那一次加载，目录读不动必须出声。
///
/// `load_all` 吃的是启动路径上唯一一份清单：它静默回手时，"5 个插件一个都没加载"
/// 与"本来就没装插件"是同一个样子，而用户要等自己点开插件页才发现全是空的 ——
/// 那一刻目录可能早已能读了，现场也就没了。
#[test]
fn load_all_announces_an_unreadable_plugin_directory() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("load_all_unreadable");
    std::fs::write(tmp.path().join("plugins"), "占位：这是一个文件\n").unwrap();
    let mut pm = manager_in(tmp.path());
    let (_, logs) = crate::logger::capture_logs(|| pm.load_all());
    assert!(
        pm.get_all_plugins().is_empty(),
        "读不动时一个插件也不该被加载（半份清单比没清单更难解释）"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("读不出来") && l.contains("不加载")),
        "启动那一次的静默等于永远没人知道: {logs:?}"
    );

    // 对照组：目录读得动（哪怕空）时不许喊
    let plugins = tmp.path().join("plugins");
    std::fs::remove_file(&plugins).unwrap();
    std::fs::create_dir_all(&plugins).unwrap();
    let (_, logs) = crate::logger::capture_logs(|| pm.load_all());
    assert!(
        !logs.iter().any(|l| l.contains("不加载")),
        "读得动就别喊，否则每启动一次都假警: {logs:?}"
    );
}

/// 同一份现场量第二样东西：`load_all` 的**返回值**。桌面端那个「已经加载过一遍」的闩
/// 现在只由它决定 —— 读不动 ⇒ `false`（闩不抬，下次进页再试一次）。
///
/// 与上一条分开写：那条盯的是"有没有出声"，这条盯的是"调用方能不能知道该不该重试"。
#[test]
fn load_all_reports_whether_the_directory_was_readable() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("load_all_latch");
    let plugins = tmp.path().join("plugins");
    std::fs::write(&plugins, "占位：这是一个文件\n").unwrap();
    let mut pm = manager_in(tmp.path());
    assert!(
        !pm.load_all(),
        "清单没拿到就是「一个都没试」，闩不许抬，否则整个会话不再加载"
    );
    assert!(
        pm.get_all_plugins().is_empty(),
        "读不动时不该有插件被记成已加载"
    );

    // 对照组：目录读得动（哪怕里面一个插件都没有）⇒ 这一轮是问得出答案的，闩该抬。
    // 「确认没有插件」与「这一刻问不出」必须是两个值，否则每次进页都要重扫一遍目录。
    std::fs::remove_file(&plugins).unwrap();
    std::fs::create_dir_all(&plugins).unwrap();
    assert!(pm.load_all(), "空目录是「问得出、答案是零个」，不是问不出");
}

/// 闩必须接在那一句返回值上 —— 这条盯的是桌面端的**调用形态**，不是函数名。
///
/// 撤掉修复的写法是 `pm.load_all(); self.plugins_loaded = true;`：它照样调用
/// `load_all`，所以"这个名字还在不在"那种判据对它无效（本仓那条教训）。
#[test]
fn the_native_latch_is_driven_by_the_load_result() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../desktop-native/src/main.rs");
    let src = std::fs::read_to_string(&path).expect("桌面端源码读不出来（路径变了？）");
    // 生产段：第一个 `#[cfg(test)]` 之前
    let prod = &src[..src
        .find("#[cfg(test)]")
        .expect("桌面端测试模块的起点找不到了")];
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("self.plugins_loaded=pm.load_all()"),
        "那个闩不再认这一轮的加载结果了"
    );
    assert!(
        !flat.contains("pm.load_all();self.plugins_loaded=true"),
        "读不动时不许无条件抬闩"
    );
}

/// 这道闸的形状：取数的三个消费点，一个也不许偷偷把 Err 折回"空"。
///
/// 上面两条行为用例盯的是现在的写法；这里防的是"下一次有人把 `?` 换成
/// `unwrap_or_default()`" —— 那种改动的症状恰恰是界面重新变成一片安静的「暂无插件」，
/// 而改的那一瞬间之外没有任何东西会响。判序按归一化后的调用形态数，
/// 光数函数名会被 `discover()` 的注释与另一种写法顶班。
///
/// 目录分离之后 `discover()` 交出带来源的清单（路线图 11 节第 2 步：返回项带来源），
/// 三个消费点如今**都要**那一份来源：列表要它分组、启动加载与「启用」要它决定
/// 插件看见哪一组宿主 API（3.4）。`discover_paths()` 那条抹平来源的薄壳只剩测试在用。
/// 两条都必须把"读不出来"交出去，合计仍是三个消费点。
#[test]
fn no_caller_folds_an_unreadable_plugin_dir_back_into_empty() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let flat: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // `discover_paths()` 只是"把来源抹平"的薄壳，它自己那一句委托不算消费点。
    // 先按位置把它摘掉，剩下的才是要判的三个消费点 —— 不摘的话它与列表那一处的
    // 归一化形状一模一样（都是 `Ok(self.discover()?)`），数出来的 2 说不清是谁。
    let shell_head = "pubfndiscover_paths(&self)->Result<Vec<PathBuf>,String>{";
    let shell_at = flat
        .find(shell_head)
        .expect("`discover_paths()` 的函数头形状变了（这条判序要跟着改）");
    let shell =
        &flat[shell_at..shell_at + flat[shell_at..].find('}').expect("函数体没有结束？") + 1];
    assert!(
        shell.contains("self.discover()"),
        "`discover_paths()` 不再经带来源那一头取数 = 它自己重新扫了一遍目录，\
         两处各扫会出现\"清单与来源对不上\""
    );
    let consumers = flat.replacen(shell, "", 1);
    assert!(
        !consumers.contains(shell_head),
        "薄壳没摘干净（生产段里出现了第二个同形状的 `discover_paths()`？）"
    );

    assert_eq!(
        consumers.matches("self.discover_paths()?").count(),
        0,
        "「启用」这一处从 3.4 起也要来源（它决定插件看见哪一组宿主 API），\
         生产段不再有只要路径的消费点。新加一处若真只要路径，先在这里说清它为什么不需要身份"
    );
    assert_eq!(
        consumers.matches("self.discover()?").count(),
        4,
        "带来源的四个消费点（列表、启用、面板打开时的 ensure_loaded、未加载时的授权）\
         都必须把 Err 原样交出去（`?`），而不是就地折成空 —— 折成空的那一档，症状是\
         \"目录读不动\"被念成\"没有这一份插件\"，授权就会报一个假原因"
    );
    assert_eq!(
        consumers.matches("matchself.discover()").count(),
        2,
        "启动加载与热重载兜底这两处必须自己接住 Err 并出声"
    );
    // 兜底：这些消费点之外不许再有人取数（再多一处一定是新加的，先问它吃哪种结局）
    let total = consumers.matches("self.discover()").count()
        + consumers.matches("self.discover_paths()").count();
    assert_eq!(
        total, 6,
        "取数的消费点是：列表、启用、启动加载、面板打开时的 ensure_loaded、\
         未加载时的授权（这一处用 `?` 把读不出来的原因原样交给调用方）、\
         热重载发现新文件时。新加一处要先说清它吃的是哪种结局"
    );
    for (at, call) in consumers.match_indices("self.discover()") {
        let after = &consumers[at + call.len()..];
        let taken_by_question = after.starts_with('?');
        let taken_by_match = consumers[..at].ends_with("match");
        assert!(
            taken_by_question || taken_by_match,
            "第 {} 个字符处这一处 `discover()` 既没把 Err 交出去（`?`），也没自己接住并出声\
             （match）—— 它接下来一定会把\"读不出来\"折成空清单",
            at
        );
    }
    for (at, call) in consumers.match_indices("self.discover_paths()") {
        let after = &consumers[at + call.len()..];
        let taken_by_question = after.starts_with('?');
        assert!(
            taken_by_question,
            "第 {} 个字符处这一处 `discover_paths()` 没把 Err 交出去（`?`）",
            at
        );
    }
    // 来源在清单这一头不能丢：`discover()` 交出的必须是带来源的那一项，
    // 退化成 `Vec<PathBuf>` 就等于把身份那件事又抹平（第 8 步的两栏分组会拿不到依据）。
    assert!(
        flat.contains("pubfndiscover(&self)->Result<Vec<Discovered>,String>{"),
        "`discover()` 的返回项不再带来源了"
    );
}

/// 目录分离这两步的接线形状：清单来自两处、旧目录只当迁移的源、开关是那条唯一的分支。
///
/// 行为用例已经各自钉住了自己那一块，这里防的是**换法**：把内置目录改成又去读平铺目录、
/// 或者把迁移偷偷变成移动，行为用例可能照样绿（夹具刚好都在），而产品语义已经换了。
#[test]
fn the_two_dirs_are_the_only_things_the_new_layout_reads() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let flat: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // 清单只从"那一处唯一的尺子"取目录，扫描本身对每处目录只写一遍。
    // 这两条是变异探针逼出来的：先前这里数的是 `list_plugin_files(&builtin_dir)`，
    // 也就是**清单自己又列了一遍目录** —— 把内置目录从 `paths::plugin_scan_dirs` 摘掉，
    // 行为用例照样绿，而插件页那一行「目录」已经和清单来的不是同一处。
    assert_eq!(
        flat.matches("paths::plugin_scan_dirs(self.legacy_layout())")
            .count(),
        1,
        "`plugin_dirs()`（热重载与存在性检查那几处用）不再委托那一把尺子"
    );
    assert!(
        flat.contains("letdirs=paths::plugin_scan_dirs(legacy)"),
        "`discover()` 不再从那一把尺子取目录 = 界面与清单会各说一套"
    );
    assert_eq!(
        flat.matches("list_plugin_files(dir)").count(),
        1,
        "每处目录一次扫描；数到第二处说明清单又列了一遍目录"
    );
    // 身份按位次翻译，不在清单里硬编码目录名（那样一改目录顺序就把身份贴错）。
    assert!(
        flat.contains("letsource=Self::source_at(index,legacy)"),
        "`source` 不再由位次决定 = 位置决定身份这条被换了"
    );
    // 身份不看脚本自己写什么：生产段里不许出现读 PLUGIN_KIND 的代码。
    // 判据要吃**去掉注释**的那一份 —— 上面这几段注释本身就写着这个词，
    // 拿原文数会把"注释里提到"数成"代码里在读"（假红），而摘掉判据又等于没判。
    assert_eq!(
        flat.matches("PLUGIN_KIND").count(),
        0,
        "身份由位置决定；一旦开始读脚本自述的 PLUGIN_KIND，权限模型第一天就失效"
    );
    // 内置目录不许在这份文件里被单独列进清单（只在 `paths` 那一处出现）
    assert_eq!(
        flat.matches("plugins_builtin_dir()").count(),
        0,
        "清单在这份文件里又点了一次内置目录 = 与界面那一行「目录」各说一套"
    );
    assert_eq!(
        flat.matches("get_bool(\"plugins\",\"legacy_layout\",false)")
            .count(),
        1,
        "开关只有一处读点，默认值必须是 false（新布局）"
    );
    // 迁移只复制：生产段里不许出现 remove/move 那两条（12.2 第一条纪律）
    let migrate = &flat[flat
        .find("fnmigrate_legacy_plugins")
        .expect("迁移函数不在了")..];
    let migrate = &migrate[..migrate
        .find("fnrun_legacy_migration")
        .expect("迁移函数与它的日志包装之间该是相邻的")];
    for forbidden in ["std::fs::remove", "std::fs::rename"] {
        assert!(
            !migrate.contains(forbidden),
            "迁移里出现 {forbidden} = 复制变成了移动，回滚开关会读不到东西"
        );
    }
    assert!(
        migrate.contains("BUILTIN_PLUGIN_STEMS.contains(&stem.as_str())"),
        "白名单那道判断不在迁移里 = 内置脚本会被搬进数据目录"
    );
}

/// 「插件文件不存在」不能当成"这一轮没列出它"的默认解释。
///
/// 目录整体读不出来的那条路已经由 `discover()` 直接交 Err（见
/// `an_unreadable_plugin_dir_is_not_reported_as_having_no_plugins`），剩下的"目录读全了、
/// 清单里却没有这个名字"仍然有两种可能：文件在盘上但这一轮没扫到（目录正在被整份替换），
/// 或真没有这个名字。后者才配得上「不存在」—— 把前者说成不存在，用户会去重命名、重传插件。
///
/// 目录分离之后这个名字可能在**两处**里的任何一处，所以存在性检查必须问全部被扫的目录：
/// 只问内置那一处的话，用户装的那份会被说成「插件文件不存在」。
#[test]
fn an_unreadable_directory_is_not_reported_as_a_missing_file() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("missing_reason");
    let dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("w.lua"), "PLUGIN_NAME = \"w\"\n").unwrap();
    // 第二处：只在数据目录里有的名字，也必须被认成"在盘上"
    let user = tmp.path().join("data").join("plugins");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(user.join("u.lua"), "PLUGIN_NAME = \"u\"\n").unwrap();
    let both = vec![dir.clone(), user.clone()];

    let present = missing_plugin_reason(&both, "w");
    assert!(
        present.contains("这一轮没扫到") && present.contains("再试一次"),
        "文件在盘上就该说\"读不到/没扫到\"，不是\"不存在\": {present}"
    );
    let present_in_second_dir = missing_plugin_reason(&both, "u");
    assert!(
        present_in_second_dir.contains("这一轮没扫到"),
        "名字在第二处目录里，那句\"不存在\"就是假的: {present_in_second_dir}"
    );
    let absent = missing_plugin_reason(&both, "nope");
    assert!(
        absent.contains("插件文件不存在") && absent.contains("nope"),
        "真没有这个名字才配得上那句\"不存在\": {absent}"
    );
    // 带路径分隔或 `..` 的名字不许触发存在性检查：那会把这里变成文件存在预言机
    for evil in ["../plugins/w", "..\\plugins\\w", "a/b", ""] {
        let r = missing_plugin_reason(&both, evil);
        assert!(
            !r.contains("这一轮没扫到"),
            "越界/畸形名不该给出探测结果: {evil} → {r}"
        );
    }

    // 接线：`set_enabled` 走的必须就是这个函数（判据写在源码里，行为用例碰不得配置）
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    assert_eq!(
        prod.match_indices("missing_plugin_reason(").count(),
        2,
        "应当是「定义一处 + set_enabled 用一处」，多一处少一处都要查"
    );
    // 而且问的是"这一轮被扫的那几处"，不是硬编码的某一个目录
    let flat: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("missing_plugin_reason(&self.plugin_dirs()"),
        "存在性检查必须跟着 plugin_dirs() 那把尺子走，否则内置/数据两处会各说一套"
    );
}

/// 两处目录的身份由**位置**决定，清单一并交出来源；同名只认随包那一份。
///
/// 这条盯三件事，都是目录分离之后才会出现的形状：
/// ① 内置与用户各自从自己的目录进清单，来源标签不能贴反（贴反＝授权与备份口径全错）；
/// ② 数据目录里放一份与内置同名的文件，不会变成两条清单条目，也不会顶掉内置那份；
/// ③ 顶掉的那一刻要在日志里留下原因 —— 否则用户看到的是"我放了但插件页没多一条"。
#[test]
fn the_two_plugin_dirs_keep_their_identities_and_same_name_collides_once() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("two_dirs");
    let builtin = tmp.path().join("plugins").join("builtin");
    let user = tmp.path().join("data").join("plugins");
    write_lua(&builtin, "shared", "PLUGIN_NAME = \"随包那份\"\n");
    write_lua(&builtin, "only_builtin", "PLUGIN_NAME = \"只内置\"\n");
    write_lua(&user, "only_user", "PLUGIN_NAME = \"只用户\"\n");
    // 同名的第二份：内容刻意不同，读出来的名字能证明是哪一份进了清单
    write_lua(&user, "shared", "PLUGIN_NAME = \"用户改过的那份\"\n");

    let pm = manager_in(tmp.path());
    // 第一轮的日志里必须有那句"顶掉"：`notice_once` 是按本进程记的，第二轮只该安静。
    let (found, first_logs) = crate::logger::capture_logs(|| pm.discover());
    let found = found.expect("两处目录都读得动，该交出完整清单");
    let by_stem = |stem: &str| -> Vec<&Discovered> {
        found
            .iter()
            .filter(|f| PluginManager::stem_of(&f.path) == stem)
            .collect()
    };
    assert_eq!(
        by_stem("shared").len(),
        1,
        "同名的两份只该进清单一条（内置在前），实测 {found:?}"
    );
    assert_eq!(
        by_stem("shared")[0].source,
        PluginSource::Builtin,
        "内置模块以随包那一份为准"
    );
    assert_eq!(
        by_stem("only_user")[0].source,
        PluginSource::User,
        "数据目录那份的身份是用户插件，来源不许贴反"
    );
    assert_eq!(by_stem("only_builtin")[0].source, PluginSource::Builtin);
    assert_eq!(
        found.len(),
        3,
        "两处各一份 + 同名一条 ⇒ 清单共 3 条，实测 {found:?}"
    );

    // 名字读出来的是随包那份 ⇒ 顶掉的那一份在日志里留了原因
    let (listed, second_logs) = crate::logger::capture_logs(|| pm.list_discovered());
    let rows = listed.expect("清单读得动");
    let shared = rows
        .iter()
        .find(|r| r.file == "shared")
        .expect("清单里有 shared");
    assert_eq!(
        shared.manifest.name, "随包那份",
        "插件页那一行是内置那份的名字，用户复制的那份没有顶掉它"
    );
    assert_eq!(shared.source, PluginSource::Builtin);
    assert!(
        rows.iter()
            .any(|r| r.file == "only_user" && r.source == PluginSource::User),
        "列表这一头也要带上来源: {rows:?}"
    );
    let shown = first_logs.join("\n");
    assert!(
        first_logs
            .iter()
            .any(|l| l.contains("shared") && l.contains("不加载")),
        "同名被内置顶掉这件事要出声，否则症状是\"放了插件但插件页没多一条\": {shown}"
    );
    // 那句只说一次：插件页开着时 `discover()` 每秒一轮，同一件事刷满日志就等于没说。
    // 这条腿的观察量是"第二轮确实看得见重跑"（同一份盘、同一组目录），不是猜的。
    assert!(
        !second_logs.iter().any(|l| l.contains("不加载")),
        "同一件事第二轮不许再刷一遍: {}",
        second_logs.join("\n")
    );
}

/// 字符串不同的两个 stem 可能在盘上落到同一格：Windows 忽略大小写，并吞掉结尾的点。
///
/// 两条真实形态：① 内置 `stats_overview.lua` 与用户手放的 `STATS_OVERVIEW.lua`
/// 分居两处目录、字符串不同，但 `state/stats_overview/` 是同一格；
/// ② `p..lua` 的 `file_stem()` 是 `p.`，与 `p.lua` 的 `p` 也是同一格 —— 两份同时
/// 加载就会共享状态与授权文件（授权按 permission_hash 判，换个文件同样能对上）。
/// 所以扫描判重必须按"Windows 上的身份"算，后一处那份不加载并出声。
#[test]
fn stems_that_resolve_to_one_state_dir_collide_across_directories() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("state_stem_collision");
    let builtin = tmp.path().join("plugins").join("builtin");
    let user = tmp.path().join("data").join("plugins");
    write_lua(&builtin, "stats_overview", "PLUGIN_NAME = \"内置统计\"\n");
    write_lua(&user, "STATS_OVERVIEW", "PLUGIN_NAME = \"用户统计\"\n");
    write_lua(&builtin, "tool", "PLUGIN_NAME = \"内置工具\"\n");
    write_lua(&user, "tool.", "PLUGIN_NAME = \"尾点工具\"\n");
    // 同一目录里"非法 stem 排在前面"的形态：`p..lua` 按字节序先于 `p.lua`。
    // 非法的那份必须先出局，否则它会占住 `p` 这一格、把能用的 `p.lua` 挡掉。
    write_lua(&user, "p..", "PLUGIN_NAME = \"尾点占用者\"\n");
    write_lua(&user, "p", "PLUGIN_NAME = \"正常 p\"\n");

    let pm = manager_in(tmp.path());
    let (found, logs) = crate::logger::capture_logs(|| pm.discover());
    let found = found.expect("两处目录都读得动");
    let stems: Vec<String> = found
        .iter()
        .map(|f| PluginManager::stem_of(&f.path))
        .collect();
    assert_eq!(
        stems,
        vec![
            "stats_overview".to_string(),
            "tool".to_string(),
            "p".to_string()
        ],
        "与内置落到同一格状态目录的两份都不该进清单，非法的 p.. 也不该占住 p，实测 {found:?}"
    );
    let sources: Vec<PluginSource> = found.iter().map(|f| f.source).collect();
    assert_eq!(
        sources,
        vec![
            PluginSource::Builtin,
            PluginSource::Builtin,
            PluginSource::User
        ],
        "留下的是随包那两份 + 用户那份真正的 p"
    );
    let shown = logs.join("\n");
    assert!(
        logs.iter()
            .any(|l| l.contains("STATS_OVERVIEW") && l.contains("不加载")),
        "大小写不同被顶掉这件事要出声: {shown}"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("tool.") && l.contains("不加载")),
        "结尾的点被顶掉这件事要出声: {shown}"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("不能当插件标识") && l.contains("p.")),
        "非法 stem 被跳过这件事要出声，并且点名: {shown}"
    );

    // 绕过清单直接加载同样要被挡：否则它的 store/grants 还是会落进 `state/tool/`。
    let lone = write_lua(&user, "lonely.", "PLUGIN_NAME = \"孤零零尾点\"\n");
    let mut pm = manager_in(tmp.path());
    let err = pm
        .load_plugin(&lone, PluginSource::User)
        .expect_err("结尾是点的文件名不许当插件标识");
    assert!(
        err.contains("不能当插件标识"),
        "拒绝原因要说清是名字的问题: {err}"
    );
}

/// 旧平铺目录里的用户插件是**复制**进数据目录的，同名不覆盖，内置白名单不搬。
///
/// 三条各对一个真实后果：
/// · 原件不删 —— `[plugins] legacy_layout = true` 那条回滚只认旧目录，搬走就把回滚
///   变成"请用户重新下载插件"；
/// · 同名不动 —— 用户已经在新目录放过一份，说明那才是他要跑的（12.2 第 2 步：以数据目录为准）；
/// · 白名单不搬 —— 内置脚本搬进数据目录会变成两条同 stem 条目，而且"用户改过的内置脚本
///   从此以用户插件身份活着"与「升级覆盖内置脚本」这条既有行为相反。
#[test]
fn legacy_plugins_are_copied_into_the_data_dir_without_overwriting() {
    // 用 `test_app_dir` 那一套临时目录（Drop 收尾，**断言失败也收**）：手写
    // `remove_dir_all` 只在全绿时执行，一次红就在 %TEMP% 里永久留一份；
    // 门禁的 TEMP_LEAK 那一道量的就是这个。
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("legacy_copy");
    let legacy = tmp.path().join("plugins");
    let user = tmp.path().join("data").join("plugins");
    write_lua(&legacy, "mytool", "PLUGIN_NAME = \"旧目录那份\"\n");
    write_lua(&legacy, "pomodoro_plugin", "PLUGIN_NAME = \"随包的内置\"\n");
    write_lua(&user, "keepme", "PLUGIN_NAME = \"新目录已有\"\n");

    let report = migrate_legacy_plugins(&legacy, &user);
    assert_eq!(report.copied, vec!["mytool".to_string()], "只搬用户那份");
    assert_eq!(
        report.builtin_kept,
        vec!["pomodoro_plugin".to_string()],
        "白名单里的名字由 plugins/builtin/ 提供，不搬"
    );
    // 复制不移动：原件必须还在旧目录
    assert!(
        legacy.join("mytool.lua").is_file(),
        "旧目录的原件被删了 —— 回滚开关就没东西可读了"
    );
    assert!(user.join("mytool.lua").is_file(), "数据目录该多出这一份");
    assert!(
        !user.join("pomodoro_plugin.lua").exists(),
        "内置脚本被搬进了数据目录：插件页会出现两条同名"
    );

    // 同名不覆盖：把数据目录那份改成另一个内容，再跑一轮，它一个字都不许变
    std::fs::write(user.join("mytool.lua"), "PLUGIN_NAME = \"用户自己那份\"\n").unwrap();
    let again = migrate_legacy_plugins(&legacy, &user);
    assert_eq!(
        again.conflicts,
        vec!["mytool".to_string()],
        "这一份该记成\"没覆盖\"，不是\"复制成功\""
    );
    assert!(again.copied.is_empty(), "重跑一轮不能又搬一次");
    assert_eq!(
        std::fs::read_to_string(user.join("mytool.lua")).unwrap(),
        "PLUGIN_NAME = \"用户自己那份\"\n",
        "数据目录那份被旧目录顶掉了 —— 12.2 说的是以数据目录为准"
    );

    // 旧目录本来不存在 = 全新安装，不是"读不出来"
    let fresh = migrate_legacy_plugins(
        &tmp.path().join("no_such_plugins_dir"),
        &tmp.path().join("no_such_user_dir"),
    );
    assert!(
        fresh.unreadable.is_none(),
        "目录不存在就是没有旧插件，不许报读不出来: {:?}",
        fresh.unreadable
    );
}

/// 迁移搬不动时只记 error，启动照旧：清单不因此变空，也不交 Err。
///
/// 这是整套方案里唯一不可逆那一步的反面：如果"复制失败"变成"起不来"，用户双击没反应
/// 而日志里只有一句权限错误 —— 那比留在旧目录不能用了更糟。
/// 夹具取"数据目录那一格被同名普通文件占住"（复制必败，而 `run_legacy_migration`
/// 拿的是已经算好的两处目录，不看这一格）。
#[test]
fn a_migration_copy_failure_is_logged_and_does_not_block_startup() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("migration_fail");
    let legacy = tmp.path().join("plugins");
    write_lua(&legacy, "mytool", "PLUGIN_NAME = \"旧目录那份\"\n");

    // 尺子本身：目标目录建不出来（父级是个普通文件）⇒ 进的是 failed，不是 copied/conflicts
    let blocked_user = tmp.path().join("no_such_parent").join("plugins");
    std::fs::write(tmp.path().join("no_such_parent"), "这不是目录").unwrap();
    let report = migrate_legacy_plugins(&legacy, &blocked_user);
    assert!(
        report.copied.is_empty() && report.conflicts.is_empty(),
        "一份都没搬成，不该有 copied/conflicts: {report:?}"
    );
    assert_eq!(
        report.failed.iter().map(|(s, _)| s).collect::<Vec<_>>(),
        vec!["mytool"],
        "复制失败要落在 failed 里，并带上文件名"
    );
    assert!(!report.failed[0].1.is_empty(), "还要带上原因");

    // 消费侧：这一轮失败要说 error、要点名文件，并且不许念"已复制"
    let (_, logs) = crate::logger::capture_logs(|| {
        run_legacy_migration(&legacy, &blocked_user);
    });
    let shown = logs.join("\n");
    assert!(
        logs.iter()
            .any(|l| l.contains("mytool") && l.contains("不阻塞启动")),
        "失败要点名是哪个文件、并说不阻塞这件事: {shown}"
    );
    assert!(
        !shown.contains("已复制到数据目录"),
        "一份都没搬成，不该念\"已复制\": {shown}"
    );
    assert!(
        !blocked_user.join(MIGRATION_MARKER).is_file(),
        "什么都没搬成却写了标记 = 下次启动不再重试，那份插件就永远留在旧目录"
    );

    // 旧目录整个读不出来（被建成同名文件）也只出声，并说不影响新布局的加载
    let legacy_file = tmp.path().join("broken.lua");
    std::fs::write(&legacy_file, "占位：这是一个文件").unwrap();
    let (_, logs) = crate::logger::capture_logs(|| {
        run_legacy_migration(&legacy_file, &tmp.path().join("some_user_dir"));
    });
    let shown = logs.join("\n");
    assert!(
        shown.contains("旧目录这一轮搬不动也不影响加载"),
        "旧目录读不出来要出声，但要说不影响加载: {shown}"
    );
}

/// `[plugins] legacy_layout = true`：只扫旧目录，忽略新布局，也不做迁移。
///
/// 这条开关存在的意义是"线上新布局出问题时用户能自己退回去"，所以退回的必须是
/// **完整旧行为**：旧目录那份清单、不碰数据目录、来源只能是旧目录。
/// 开关打开时还往数据目录复制，回滚就不再是"退回上一版"而是"两份都在跑"。
#[test]
fn the_rollback_switch_scans_only_the_legacy_dir() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("legacy_switch");
    let legacy = tmp.path().join("plugins");
    write_lua(&legacy, "oldstyle", "PLUGIN_NAME = \"旧目录那份\"\n");
    write_lua(
        &tmp.path().join("plugins").join("builtin"),
        "newstyle",
        "PLUGIN_NAME = \"内置那份\"\n",
    );
    write_lua(
        &tmp.path().join("data").join("plugins"),
        "userstyle",
        "PLUGIN_NAME = \"用户那份\"\n",
    );

    // 开关默认关：新布局两处
    let off = FocusFlowConfig::load(tmp.path().join("config.ini")).unwrap();
    let off = Box::leak(Box::new(off));
    let pm = manager_in_with(off, tmp.path());
    assert!(!pm.legacy_layout(), "默认值就该是新布局");
    let found = pm.discover().expect("两处都读得动");
    let got: Vec<(String, PluginSource)> = found
        .iter()
        .map(|f| (PluginManager::stem_of(&f.path), f.source))
        .collect();
    assert!(
        got.contains(&("newstyle".to_string(), PluginSource::Builtin)),
        "内置那份要从 plugins/builtin/ 进清单，来源标内置: {got:?}"
    );
    assert!(
        got.contains(&("userstyle".to_string(), PluginSource::User)),
        "数据目录那份的来源必须是用户插件: {got:?}"
    );
    assert!(
        got.contains(&("oldstyle".to_string(), PluginSource::User)),
        "旧目录那份要先复制进数据目录、再以用户插件的身份进清单 —— 迁移不接进清单，\
         升级后就等于把用户已有的插件弄丢了: {got:?}"
    );
    assert!(
        tmp.path().join("plugins").join("oldstyle.lua").is_file(),
        "复制不是移动：旧目录那份原件必须还在（回滚开关只认它）"
    );

    // 开关打开：只认旧目录，且数据目录一个字都不被写
    std::fs::write(
        tmp.path().join("config.ini"),
        "[plugins]\nlegacy_layout = true\n",
    )
    .unwrap();
    let on = Box::leak(Box::new(
        FocusFlowConfig::load(tmp.path().join("config.ini")).unwrap(),
    ));
    let pm = manager_in_with(on, tmp.path());
    assert!(pm.legacy_layout(), "配置里那句 true 要读得出来");
    let found = pm.discover().expect("旧目录读得动");
    assert_eq!(
        found
            .iter()
            .map(|f| (PluginManager::stem_of(&f.path), f.source))
            .collect::<Vec<_>>(),
        vec![("oldstyle".to_string(), PluginSource::Legacy)],
        "回滚分支里清单只有旧目录那一份，来源也必须说清是旧目录"
    );
}

/// 指令上限的配置值：笔误的大数按默认处理，不许当成"没有上限"。
///
/// 这条防的是把"防死循环"这道保险用一次配置就关掉：`every_nth_instruction` 的
/// 粒度是"跑满 N 条才查一次钩子"，N 被夹到 42.9 亿时一次 UI 调用永远查不到第二次，
/// `while true do end` 照旧冻住主线程 —— 症状与没有这道保险完全一样，
/// 而插件页上不会有任何异常。
#[test]
fn a_typo_in_instruction_limit_does_not_disable_the_guard() {
    let default = DEFAULT_INSTRUCTION_LIMIT as u32;
    assert_eq!(instruction_budget_from(0), default, "没写/写 0 用默认");
    assert_eq!(
        instruction_budget_from(-1),
        default,
        "负数不能变成 0 次检查"
    );
    assert_eq!(
        instruction_budget_from(5_000_000),
        5_000_000,
        "合理值原样采纳"
    );
    assert_eq!(
        instruction_budget_from(MAX_INSTRUCTION_LIMIT),
        MAX_INSTRUCTION_LIMIT as u32,
        "上边界本身要收（夹的是越界，不是边界）"
    );
    assert_eq!(
        instruction_budget_from(MAX_INSTRUCTION_LIMIT + 1),
        default,
        "越界按笔误回落默认，不能往上夹成 u32::MAX"
    );
    assert_eq!(instruction_budget_from(999_999_999_999), default);
    assert_eq!(
        instruction_budget_from(i64::MAX),
        default,
        "天文数字也不能翻上去"
    );

    // 接线：旧的那句 clamp 不许回来。needle 用拼接 —— 上面那个函数的**注释里
    // 就写着这串原文**，直接当字面量会先匹配到说明文字，把判据变成自己盯自己。
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let old_clamp = format!("clamp(0, {} as i64)", "u32::MAX");
    assert!(
        !prod.contains(old_clamp.as_str()),
        "指令上限又回到「越界就抬到最大」的夹法了"
    );
    assert_eq!(
        prod.match_indices("instruction_budget_from(").count(),
        2,
        "应当是「定义一处 + arm_instruction_budget 用一处」"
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

/// 文件名前后带空格的插件停不掉：`[plugins] disabled` 是逗号分隔的裸值，读回来会
/// `trim` —— 写进去的 `" sp"` 读出来是 `"sp"`，于是"停用"当场卸了、重启又加载回来，
/// 页面重扫之后还写着已启用。表示不了的名字要当场说清，别写一份自己读不回来的账。
#[test]
fn a_stem_the_disabled_list_cannot_represent_is_refused() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("disabled_space_stem");
    let dir = paths::plugins_user_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(" padded.lua");
    std::fs::write(
        &file,
        "PLUGIN_NAME = \"sp\"\nfunction get_view() return { widgets = {} } end\n",
    )
    .unwrap();
    let mut pm = manager_in(tmp.path());
    pm.load_plugin(&file, PluginSource::User)
        .expect("插件该装得上");
    let err = pm
        .set_enabled(" padded", false)
        .expect_err("表示不了的名字要当场拒绝");
    assert!(err.contains("空格"), "{err}");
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

/// 插件文件已经没了（卸载时选了「删除设置」、或用户自己删了文件）⇒ 卸载那条路
/// 只摘格子、不落盘：`forget` 那一笔会把刚被清掉的 `plugins/state/<stem>/` 建回来。
#[test]
fn unloading_a_deleted_plugin_does_not_recreate_its_state_directory() {
    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("unload_gone_state");
    let file = write_lua(
        &tmp.path().join("plugins"),
        "gonep",
        "PLUGIN_NAME = \"没了\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let mut pm = manager_in(tmp.path());
    let name = pm
        .load_plugin(&file, PluginSource::Builtin)
        .expect("插件该装得上");
    pm.refresh_view(&name).expect("视图该刷得动");
    let stem = "gonep";
    assert!(
        !paths::plugin_state_path(stem).exists(),
        "夹具前提：这一格还没写过 state"
    );
    std::fs::remove_file(&file).expect("删掉插件文件");
    assert!(pm.unload_by_stem(stem), "文件没了也该能按 stem 卸");
    assert!(
        !paths::plugin_state_path(stem).exists(),
        "卸载把刚清掉的 state 目录又建回来了"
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

    // 形状腿：四个出口各有归属，谁被摘掉都要红
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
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

/// 回收路径只有那一个名字（方案 3.11 的名册）。
///
/// 三条路各查一遍：出错停用、正常卸载、加载失败回滚 —— 从前这三处各写着
/// `host::release_scheduler` 与 `shutdown_pomodoro_if_owned_by`（第三处还漏了番茄钟），
/// 加第四份共享资源时就要三处各补一行，早晚有一处漏。现在都收成 `release_all`，
/// 而"名册里每份都被叫到"由 `resources` 自己的用例钉。
#[test]
fn every_recycle_path_releases_the_whole_roster() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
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
