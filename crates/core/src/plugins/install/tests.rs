use super::*;
use crate::plugins::manager::PluginManager;
use crate::plugins::package::Entry;

/// 程序目录是进程全局的：本套用例逐个跑，用的是**全仓同一把锁**
/// （`paths::test_app_dir_lock`）—— 另起一把私锁只挡得住自己，挡不住隔壁换目录。
fn guard() -> paths::TestDirLock {
    paths::test_app_dir_lock()
}

fn write_package(dir: &Path, stem: &str, script: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let bytes = package::pack(vec![
        Entry {
            name: package::SCRIPT_NAME.to_string(),
            data: script.as_bytes().to_vec(),
        },
        Entry {
            name: "assets/logo.txt".to_string(),
            data: b"logo".to_vec(),
        },
    ])
    .unwrap();
    let path = dir.join(format!("{stem}.zip"));
    std::fs::write(&path, bytes).unwrap();
    path
}

fn manager() -> PluginManager {
    let config: &'static crate::config::FocusFlowConfig = Box::leak(Box::new(
        crate::config::FocusFlowConfig::load(paths::data_dir().join("config.ini"))
            .expect("临时配置应能载入"),
    ));
    PluginManager::new(config, crate::db::Database::init_readonly())
}

/// 装进来的包必须出现在**发现清单**里，而且身份是用户插件。
///
/// "文件写下去了"不算装好：清单扫不到它，用户打开插件页只会看到少一条。
#[test]
fn an_installed_package_shows_up_in_the_discovery_list() {
    let _lock = guard();
    let app = paths::test_app_dir("install_discover");
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "installed_demo",
        "PLUGIN_NAME = \"装进来的\"\nfunction get_view() return { widgets = {} } end\n",
    );

    let report = install(&zip).expect("一份合法包该装得进去");
    assert_eq!(report.stem, "installed_demo");
    assert!(!report.replaced);
    assert_eq!(report.entries, 2);
    assert!(report.path.is_file(), "包要落在数据目录那一处");

    let mut pm = manager();
    let discovered = pm.discover().expect("插件目录该读得动");
    let found = discovered
        .iter()
        .find(|d| d.path == report.path)
        .expect("装好的包必须在清单里");
    assert_eq!(found.source, crate::plugins::PluginSource::User);

    // 清单里有它还不够：加载那一侧要真能从包里取出脚本、装进 VM。
    let name = pm
        .load_plugin(&report.path, crate::plugins::PluginSource::User)
        .expect("包里的脚本要装得起来");
    assert_eq!(name, "装进来的");
    assert!(pm.get_plugin(&name).is_some(), "装上之后实例表里要有它");
}

/// 回滚模式下安装必须被拒并说清原因，而不是写一份永远不会被扫到的包。
///
/// `legacy_layout = true` 只扫 `app_dir/plugins/`，安装却写 `data/plugins/` ——
/// 不拦的话回执说"已安装…重启后加载"，而插件页永远少那一条，且没有任何后续提示。
#[test]
fn install_is_refused_while_the_legacy_layout_rollback_is_on() {
    let _lock = guard();
    let app = paths::test_app_dir("install_legacy_refused");
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "legacy_blocked",
        "PLUGIN_NAME = \"回滚里装不了\"\nfunction get_view() return { widgets = {} } end\n",
    );

    let err = install_with(&zip, true).expect_err("回滚模式下安装必须被拒");
    assert!(err.contains("legacy_layout"), "要点名那个开关: {err}");
    assert!(
        err.contains(&paths::plugins_dir().display().to_string()),
        "要点名真正被扫的目录: {err}"
    );
    assert!(
        !paths::plugins_user_dir()
            .join("legacy_blocked.zip")
            .exists(),
        "被拒时不许在数据目录留下包，也不许留安装记录"
    );

    // 反向腿：同一份包在新布局下必须装得进去 —— 拒绝的是模式，不是这份包。
    let report = install_with(&zip, false).expect("新布局下同一份包该装得进去");
    assert!(report.path.is_file());
}

/// 安装记录要说清**从哪来**与**装进来的是哪一串字节**（P2 第 19 步的来源提示 + 校验和）。
///
/// 这一格是详情页的读者；没有它，"这个插件是谁给的""我手里这份和装进去的是不是同一份"
/// 就只能靠用户自己记。单文件插件没有这份记录 —— 那是 `Ok(None)`，不是错误。
#[test]
fn the_install_record_names_the_source_and_the_package_hash() {
    let _lock = guard();
    let app = paths::test_app_dir("install_meta");
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "recorded",
        "PLUGIN_NAME = \"有记录的\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let report = install(&zip).unwrap();

    let meta = meta_for("recorded")
        .expect("安装记录要读得动")
        .expect("装进来的包必须有一份安装记录");
    assert_eq!(meta.stem, "recorded");
    assert!(
        meta.source.ends_with("recorded.zip"),
        "来源要指向那一份包：{}",
        meta.source
    );
    assert!(
        !meta.source.starts_with(r"\\?\"),
        "显示用的来源不许带 Windows 的扩展长度前缀：{}",
        meta.source
    );
    assert_eq!(
        meta.content_hash,
        crate::plugins::permissions::content_hash(&std::fs::read(&zip).unwrap()),
        "校验和与授权那一头是同一把尺子（都是包字节）"
    );
    assert_eq!(meta.entries, 2);
    assert_eq!(meta.bytes, report.bytes);
    assert!(!meta.installed_at.is_empty(), "装进来的时刻要留着");

    let line = source_line("recorded");
    assert!(
        line.contains("recorded.zip") && line.contains("sha256 ") && line.contains("装于 "),
        "详情页那一句要念出来源、校验和与时刻：{line}"
    );
    let stamp = line.split("装于 ").nth(1).unwrap_or_default();
    assert_eq!(
        stamp.chars().count(),
        16,
        "时刻只留到分钟（YYYY-MM-DD HH:MM），别把纳秒与时区糊到页面上：{line}"
    );

    // 手工放进目录的单文件插件没有这份记录：三态里的"没有"，不是错误。
    std::fs::create_dir_all(paths::plugins_user_dir()).unwrap();
    std::fs::write(
        paths::plugins_user_dir().join("hand_written.lua"),
        "PLUGIN_NAME = \"手放的\"\n",
    )
    .unwrap();
    assert_eq!(meta_for("hand_written").unwrap(), None);
    assert!(
        source_line("hand_written").contains("没有安装记录"),
        "没有记录要说成没有记录，不许说成坏了：{}",
        source_line("hand_written")
    );

    // 记录被改坏：那一句要说"读不出来"，不许折成"没有记录"。
    let meta_file = meta_path("recorded");
    std::fs::write(&meta_file, "{ not json").unwrap();
    assert!(
        source_line("recorded").contains("读不出来"),
        "坏记录要念成读不出来：{}",
        source_line("recorded")
    );
    let _ = meta_file;
}

/// 第二次装同一份 = 更新：要明确说"覆盖了"，而不是静默换掉一份。
#[test]
fn installing_again_replaces_and_says_so() {
    let _lock = guard();
    let app = paths::test_app_dir("install_replace");
    let src = app.path().join("incoming");
    let first = write_package(
        &src,
        "updatable",
        "PLUGIN_NAME = \"v1\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let one = install(&first).unwrap();
    assert!(!one.replaced);

    let second = write_package(
        &src,
        "updatable",
        "PLUGIN_NAME = \"v2\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let two = install(&second).unwrap();
    assert!(two.replaced, "第二次装要说成覆盖");
    assert_eq!(two.path, one.path);
    let (text, _) = package::read_script(&two.path).expect("包里的脚本读得动");
    assert!(
        text.contains("PLUGIN_NAME = \"v2\""),
        "盘上那一份必须是新的，实得：{text}"
    );
}

/// 卸载默认保留数据；显式清除才删。
///
/// 这两档差的是用户重新启用之后设置还在不在 —— 不能靠一个布尔默认值猜。
#[test]
fn uninstall_keeps_state_unless_purged() {
    let _lock = guard();
    let app = paths::test_app_dir("install_uninstall");
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "leaver",
        "PLUGIN_NAME = \"要走的\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let installed = install(&zip).unwrap();
    drop(installed);

    let state = paths::plugin_state_path("leaver");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("state.json"), "{\"k\":1}").unwrap();

    let kept = uninstall("leaver", false).unwrap();
    assert!(!kept.removed_package.exists(), "包要删掉");
    assert_eq!(kept.state, StateAfter::Kept(state.clone()));
    assert!(state.join("state.json").is_file(), "默认保留设置");

    let zip = write_package(
        &src,
        "leaver",
        "PLUGIN_NAME = \"要走的\"\nfunction get_view() return { widgets = {} } end\n",
    );
    install(&zip).unwrap();
    // 台账那一格里有内容（页面看一眼就会建一格，跑过钩子就有数）：purge 之后
    // 它也不许留在名册里，否则退出前那一问会把刚删掉的 `state/` 写回来。
    crate::plugins::plugin_health::board_for("leaver")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(
            crate::plugins::plugin_health::HookKind::View,
            std::time::Duration::from_micros(1_000),
        );
    let purged = uninstall("leaver", true).unwrap();
    assert_eq!(purged.state, StateAfter::Purged);
    assert!(!state.exists(), "显式清除之后那一格才该没了");
    assert!(
        !crate::plugins::plugin_health::discard("leaver"),
        "purge 之后台账那一格该已经从名册上摘掉（否则退出时会把它写回来）"
    );

    // 从来没存过东西的那一格：既不是"留着"，也不是"刚删掉"。装包会留下一份安装记录，
    // 所以要先把它删掉，才轮得到"这一格根本不存在"这条腿。
    let zip = write_package(
        &src,
        "leaver",
        "PLUGIN_NAME = \"要走的\"\nfunction get_view() return { widgets = {} } end\n",
    );
    install(&zip).unwrap();
    std::fs::remove_dir_all(&state).unwrap();
    assert_eq!(
        uninstall("leaver", false).unwrap().state,
        StateAfter::NeverExisted,
        "没写过状态文件就说没写过，不许念成「删掉了」"
    );
}

/// 包这一刻打不开时，回执要点名"问不出来"，而且不许删掉它。
///
/// 这一问走三态尺子（`probe_open`）：`is_file()` 把 stat 的失败折成"没有"，
/// 报出去的不是「它不是通过安装进来的包」就是「删不掉」，都不是"问不出来"。
/// 夹具用别的程序独占打开（share=0）：`File::open` 报 os error 32 —— 正是
/// 「在、却问不出来」那一臂；真正的 stat 失败（junction/ACL）走同一个分支。
#[test]
#[cfg(windows)]
fn uninstall_refuses_to_claim_a_package_is_missing_when_the_question_cannot_be_answered() {
    use std::os::windows::fs::OpenOptionsExt;

    let _lock = guard();
    let app = paths::test_app_dir("install_uninstall_unreadable_zip");
    let _ = app;
    std::fs::create_dir_all(paths::plugins_user_dir()).unwrap();
    let target = paths::plugins_user_dir().join("ghost.zip");
    std::fs::write(&target, b"fake package").unwrap();
    // 别的程序握着它（share=0）：`File::open` 报 os error 32，而 `Path::is_file()`
    // 照样说"在"。这里要的是"问不出来"那一臂，不是"没有"。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)
        .expect("先占住这份包");
    let err = uninstall("ghost", false).expect_err("问不出来时不许当成「不存在」");
    assert!(err.contains("问不出来"), "要点名是'问不出来': {err}");
    assert!(
        !err.contains("不是通过安装进来的包"),
        "压根不知道它装没装，就不许念成没装: {err}"
    );
    drop(held);
    assert!(target.is_file(), "被拒的那一次不许删掉这份包");
}

/// 设置目录问不出来时，回执不许写「它没有留下设置目录」。
///
/// 那一句是"确认没有"的专用说法；stat 自己失败时它可能好好的。两种结局在
/// `StateAfter` 里必须分开，否则用户会以为设置已经不存在了。
#[test]
fn uninstall_reports_an_unreadable_state_dir_instead_of_never_existed() {
    let _lock = guard();
    let app = paths::test_app_dir("install_uninstall_unreadable_state");
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "ghost_state",
        "PLUGIN_NAME = \"要留设置的\"\nfunction get_view() return { widgets = {} } end\n",
    );
    install(&zip).unwrap();
    let state = paths::plugin_state_path("ghost_state");
    // 装包会写下 meta.json，所以这一格先是真的在；清掉之后再用 junction 顶替，
    // 让它"在"这件事也问不出来。
    let _ = std::fs::remove_dir_all(&state);
    if !paths::test_self_loop_junction(&state) {
        eprintln!("这台机器建不出自指 junction ⇒ 这一条没测过，只是跳过了");
        return;
    }
    let done = uninstall("ghost_state", false).expect("包本身是好的，卸载该成功");
    match done.state {
        StateAfter::Unreadable { path, .. } => assert_eq!(path, state),
        other => panic!("问不出来的设置目录不许念成「没留过」或「还在」: {other:?}"),
    }
}

/// 换包失败时，旧包与旧记录都必须原样留下。
#[cfg(windows)]
#[test]
fn a_failed_replacement_keeps_the_old_package_and_record() {
    use std::os::windows::fs::OpenOptionsExt;

    let _lock = guard();
    let app = paths::test_app_dir("install_replace_fail");
    let src = app.path().join("incoming");
    let first = write_package(
        &src,
        "sticky",
        "PLUGIN_NAME = \"v1\"\nfunction get_view() return { widgets = {} } end\n",
    );
    install(&first).unwrap();
    let target = paths::plugins_user_dir().join("sticky.zip");
    let old_bytes = std::fs::read(&target).unwrap();
    let old = meta_for("sticky")
        .expect("旧记录读得动")
        .expect("第一次装完该有记录");

    // 允许读，但不给删除共享：原子替换与旧写法的 remove_file 都必须失败。
    let _locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&target)
        .unwrap();
    let second = write_package(
        &src,
        "sticky",
        "PLUGIN_NAME = \"v2\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let err = install(&second).expect_err("旧包替换不掉时这一次安装必须失败");
    assert!(
        err.contains("原子替换失败"),
        "失败的理由要指向挡路的那一份：{err}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), old_bytes, "旧包字节被动了");
    let after = meta_for("sticky")
        .expect("记录还读得动")
        .expect("旧记录要留着");
    assert_eq!(after, old, "失败之后记录改口了");
    assert!(!paths::plugins_user_dir().join("sticky.zip.tmp").exists());
    assert!(!paths::plugins_user_dir()
        .join("sticky.zip.rollback")
        .exists());
}

#[test]
fn a_meta_failure_after_replacement_restores_the_old_package() {
    let _lock = guard();
    let app = paths::test_app_dir("install_meta_rollback");
    let src = app.path().join("incoming");
    let first = write_package(&src, "rollback", "PLUGIN_NAME = \"v1\"\n");
    install(&first).unwrap();
    let target = paths::plugins_user_dir().join("rollback.zip");
    let old_bytes = std::fs::read(&target).unwrap();
    let old_meta = meta_for("rollback").unwrap();

    // 临时记录的位置被目录占住，write_meta 必失败；此时新包已经原子换上去。
    std::fs::create_dir(meta_path("rollback").with_extension("json.tmp")).unwrap();
    let second = write_package(&src, "rollback", "PLUGIN_NAME = \"v2\"\n");
    assert!(install(&second).is_err(), "记录写不进去时安装必须失败");
    assert_eq!(std::fs::read(&target).unwrap(), old_bytes, "旧包要恢复");
    assert_eq!(meta_for("rollback").unwrap(), old_meta, "旧记录要保留");
    assert!(!paths::plugins_user_dir().join("rollback.zip.tmp").exists());
    assert!(!paths::plugins_user_dir()
        .join("rollback.zip.rollback")
        .exists());
}

#[test]
fn the_update_path_replaces_instead_of_deleting_the_old_package_first() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点")];
    let at = prod.find("pub fn install_with(").expect("安装函数不见了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| at + n + 3)
        .unwrap_or(prod.len());
    let code = &prod[at..end];
    let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("replace_file(&tmp,&target)"),
        "同名更新必须走原子替换，不能给旧包留一个删掉后的空窗"
    );
    assert!(
        !flat.contains("std::fs::rename(&tmp,&target)"),
        "Windows 的 rename 不覆盖旧包，不能回到删旧再换名"
    );
}

/// 设置目录删不干净（目录里的文件被别人占着）是**第四种结局**，不是"卸载失败"：
/// 包在那之前已经删掉了。折成 Err 会让用户以为插件还在，再点一次只会得到
/// "不是通过安装进来的包"。
#[cfg(windows)]
#[test]
fn a_purge_that_cannot_finish_says_the_package_is_already_gone() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = guard();
    let app = paths::test_app_dir("install_purge_failed");
    let src = app.path().join("incoming");
    let zip = write_package(&src, "stuck", "PLUGIN_NAME = \"卡住\"\n");
    install(&zip).unwrap();
    let state = paths::plugin_state_path("stuck");
    std::fs::create_dir_all(&state).unwrap();
    let locked = state.join("locked.json");
    std::fs::write(&locked, b"{}").unwrap();
    // 不给共享删除权：`remove_dir_all` 在这一格上必失败（实测 os error 32）。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();

    let done = uninstall("stuck", true).expect("包已经删掉了，这一问不该整体失败");
    assert!(
        matches!(&done.state, StateAfter::PurgeFailed { .. }),
        "{:?}",
        done.state
    );
    assert!(!done.removed_package.exists(), "包该真的没了");
    assert!(state.exists(), "设置目录还在，结局里要说出来");

    drop(held);
    let _ = std::fs::remove_dir_all(&state);
}

/// 没有 `plugin.lua` 的包不是插件：拒绝，并且盘上不许留下任何东西。
#[test]
fn a_zip_without_a_script_is_refused_and_writes_nothing() {
    let _lock = guard();
    let app = paths::test_app_dir("install_bad");
    let src = app.path().join("incoming");
    std::fs::create_dir_all(&src).unwrap();
    let zip = src.join("not_a_plugin.zip");
    let bytes = package::pack(vec![Entry {
        name: "assets/logo.txt".to_string(),
        data: b"logo".to_vec(),
    }])
    .unwrap();
    std::fs::write(&zip, bytes).unwrap();

    let err = install(&zip).expect_err("没有脚本的包必须被拒");
    assert!(err.contains(package::SCRIPT_NAME), "{err}");
    assert!(
        !paths::plugins_user_dir().join("not_a_plugin.zip").exists(),
        "拒绝的时候不许留下半个包"
    );
}

/// 已有同名单文件时不许装包：两份谁在跑取决于扫描顺序。
#[test]
fn a_same_stem_single_file_blocks_the_install() {
    let _lock = guard();
    let app = paths::test_app_dir("install_clash");
    let user = paths::plugins_user_dir();
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(user.join("clash.lua"), "PLUGIN_NAME = \"hand\"\n").unwrap();
    let src = app.path().join("incoming");
    let zip = write_package(
        &src,
        "clash",
        "PLUGIN_NAME = \"packed\"\nfunction get_view() return { widgets = {} } end\n",
    );
    let err = install(&zip).expect_err("同名单文件挡着，不许两边各有一份");
    assert!(err.contains("clash.lua"), "要说清挡路的是哪一份：{err}");
    assert!(!user.join("clash.zip").exists());
}

/// 安装前的三道「在不在」必须走三态尺子：`Path::exists()` 会把 stat 错误折成「没有」。
///
/// 折掉的后果不是少一个文件，而是**同 stem 两份插件同时可运行**（内置 × 用户包、
/// .lua × .zip），谁在跑只看扫描顺序，而插件页上只有一条。
#[test]
fn install_preconditions_use_the_tri_state_ruler() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("\n#[cfg(test)]").unwrap_or(src.len());
    let prod = &src[..cut];
    // 只看安装开头那一段（三问都在这里）：`replace_file` 里也有一个 target.exists()，
    // 那是「要不要走 ReplaceFileW」的判据，不属于这一族。
    let head = prod
        .find("let mut builtin_has = false;")
        .expect("内置同名那一问不见了");
    let tail = prod
        .find("let tmp = user_dir.join(")
        .expect("落盘那一步不见了");
    let preconditions = &prod[head..tail];
    assert!(
        !preconditions.contains(".exists()"),
        "安装前的「在不在」又折回 exists()：stat 一失败就会两份插件并存"
    );
    assert_eq!(
        preconditions.matches("probe_open(").count(),
        3,
        "内置、同名单文件、旧包这三道「在不在」都要走 probe_open"
    );
    assert_eq!(
        prod.matches("probe_open(").count(),
        5,
        "安装前三道 + 卸载那两道（包、设置目录）都要走 probe_open"
    );
    assert_eq!(
        prod.matches("Presence::Unreadable").count(),
        5,
        "五处都要把「问不出来」原样交出去，而不是按没有处理"
    );
}
