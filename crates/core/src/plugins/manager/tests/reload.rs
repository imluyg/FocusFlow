#![allow(unused_imports)]

use super::super::*;
use super::support::*;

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
    // O1.2：`hot_reload_loop`/`hot_reload_round`/`scan_plugin_mtimes` 已抽到 `hot_reload.rs`。
    let src = include_str!("../hot_reload.rs").replace("\r\n", "\n");
    let prod = &src[..];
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
    let mut src = std::fs::read_to_string(&path).expect("桌面端源码读不出来（路径变了？）");
    // 生产段：第一个 `#[cfg(test)]` 之前
    let cut = src
        .find("#[cfg(test)]")
        .expect("桌面端测试模块的起点找不到了");
    src.truncate(cut);
    // O1.1：插件域已从 `main.rs` 拆到 `app_plugins.rs`（新文件只有生产码），整份拼进来再判。
    let extra = std::fs::read_to_string(path.with_file_name("app_plugins.rs"))
        .expect("桌面端插件域源码读不出来（app_plugins.rs 改名了？）");
    src.push_str(&extra);
    let flat: String = src.chars().filter(|c| !c.is_whitespace()).collect();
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
    // O1.2：授权的消费点 `grant_plugin` 已抽到 `auth.rs`、发现域在 `discover.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../auth.rs").replace("\r\n", "\n"));
    src.push_str(&include_str!("../discover.rs").replace("\r\n", "\n"));
    src.push_str(&include_str!("../lifecycle.rs").replace("\r\n", "\n"));
    let prod = &src[..];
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
    // O1.2：`set_enabled` 与 `plugin_dirs` 已抽到 `discover.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../discover.rs").replace("\r\n", "\n"));
    let prod = &src[..];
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
