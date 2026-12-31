use super::*;
use crate::paths;

/// `-wal` 搬不动时，主库必须原样留在原地：留档要么整套搬走，要么一步都不动。
///
/// 旧写法先 `rename` 主库、再搬附属。附属失败那一刻，目录里躺着的是「主库已被改名带走、
/// 它那份 `-wal` 还在原位」的半套状态，而调用方只看到一句错误文案，不知道目录被动过。
/// 下一次重试时目标名已经空了 ⇒ 源的副本被直接盖在那份旧 `-wal` 上，SQLite 按错配的
/// WAL 恢复；而这次搬运随后还要删源 —— 唯一一份好数据就在被删的那个目录里。
#[test]
fn a_sidecar_that_will_not_move_leaves_the_main_db_where_it_was() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("keep_aside_order");
    let dst = app.path().join("focusflow_2099.db");
    std::fs::write(&dst, "主库原本的字节").unwrap();
    // 把 `-wal` 做成一个"里面有打开句柄"的目录：Windows 上搬这种名字必失败，
    // 而随机时间戳的留档名没法提前占住
    let wal = with_suffix(&dst, "-wal");
    std::fs::create_dir_all(&wal).unwrap();
    let _hold = std::fs::File::create(wal.join("holding.bin")).unwrap();

    let err = keep_aside(&dst).expect_err("附属搬不动时整次留档必须失败，不许只记一句就当搬过了");
    let shown = err.to_string();
    assert!(shown.contains("-wal"), "要点名是哪一个搬不动: {shown}");
    assert!(
        dst.exists(),
        "主库不许在半套状态里被搬走: {}",
        dst.display()
    );
    let leftovers: Vec<String> = std::fs::read_dir(app.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".pre-switch-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "失败那一次不该留下半个留档（那意味着主库已被改名）: {leftovers:?}"
    );
}

/// 确认没有这个东西时才是 No-op —— 而「说不准」不是「没有」。
#[test]
fn only_a_confirmed_missing_target_is_a_no_op() {
    let missing = paths::data_dir().join("focusflow_2098.db");
    let _ = std::fs::remove_file(&missing);
    assert!(
        keep_aside(&missing).unwrap().is_none(),
        "确认不在 ⇒ 什么都不做"
    );
    // 两个错误码各管一头：2/3 是"确实没有"，5 是"查不动"，后者不许折成前者
    for code in [2, 3] {
        let e = std::io::Error::from_raw_os_error(code);
        assert!(is_confirmed_absent(&e), "code {code} 该算「确实没有」: {e}");
    }
    for code in [5, 32] {
        let e = std::io::Error::from_raw_os_error(code);
        assert!(
            !is_confirmed_absent(&e),
            "code {code}（受限或被握着）说不准，不能当「没有」就去覆盖: {e}"
        );
    }
}

/// 接线腿：这一步现在靠 `metadata()` 的三态，而不是把「查不动」折成「没有」的
/// `exists()`；附属文件也必须在主库之前搬。这两件事都是字节顺序上的约束，
/// 行为用例只挡住其中一半（附属搬不动那条），所以这里把形状钉住。
#[test]
fn keep_aside_reads_metadata_and_moves_sidecars_first() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod.find("fn keep_aside(").expect("keep_aside 找不到了");
    let rest = &prod[at..];
    let end = rest.find("\n}\n").expect("函数切不出来");
    let code: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut bad: Vec<String> = Vec::new();
    if code.contains(".exists()") {
        bad.push(
            "又用 `exists()` 判断在不在：查不动会被折成「没有」，随后就是截断覆盖".to_string(),
        );
    }
    let sidecars_first = match (
        code.find("for suffix in [\"-wal\", \"-shm\"]"),
        code.find("std::fs::rename(dst, &kept)"),
    ) {
        (Some(side), Some(main)) => side < main,
        _ => false,
    };
    if !sidecars_first {
        bad.push("主库必须在附属文件之后搬：先搬主库就会留下半套状态".to_string());
    }
    // 外层那一问也要钉住：`keep_aside` 里面的三态挡不住"外面先判成没有、整段保护被绕过"
    let cf_rest = &prod[prod.find("fn copy_file(").expect("copy_file 找不到了")..];
    let cf_code: String = cf_rest[..cf_rest.find("\n}\n").expect("copy_file 函数体切不出来")]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    if cf_code.contains(".exists()") {
        bad.push("覆盖前那一问又用 exists()：保护段会被它整段绕过".to_string());
    }
    if !cf_code.contains("probe_open(to)") {
        bad.push("保护段必须走那把三态尺子".to_string());
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[cfg(windows)]
#[test]
fn a_failed_sidecar_keep_aside_restores_the_whole_set() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("keep_aside_sidecar_rollback");
    let dst = app.path().join("focusflow_accounting.db");
    let wal = with_suffix(&dst, "-wal");
    let shm = with_suffix(&dst, "-shm");
    write_file(&dst, "main");
    write_file(&wal, "wal");
    write_file(&shm, "shm");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&shm)
        .unwrap();
    assert!(keep_aside(&dst).is_err());
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "main");
    assert_eq!(std::fs::read_to_string(&wal).unwrap(), "wal");
    assert_eq!(std::fs::read_to_string(&shm).unwrap(), "shm");
    assert!(!std::fs::read_dir(app.path())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".pre-switch-")));
    drop(holder);
}

fn write_file(p: &Path, content: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

/// 写一个 `[paths] data_home` 并让 paths 重新解析一次。
///
/// 生产上没有"重新解析"这一步（换目录靠重启，见模块注释），唯一的入口就是
/// `set_app_dir` 顺带作废缓存 —— 测试借它触发，正好也把"切 app_dir 必然连带
/// 重解析数据目录"这条不变量按住。
fn configure_data_home(app: &Path, value: &str) {
    std::fs::write(
        app.join("config.ini"),
        format!("[database]\nflush_interval = 10\n\n[paths]\ndata_home = {value}\n"),
    )
    .unwrap();
    paths::set_app_dir(app);
}

#[test]
fn data_home_defaults_to_app_dir_and_program_files_stay_put() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dh_default");
    // 没有 config.ini、或有文件而没这个键时，数据目录 = 程序目录。
    // 便携包"拷走整个文件夹即迁移"和整套靠 set_app_dir 做的测试隔离都靠这一点。
    assert_eq!(paths::data_home(), app.path().to_path_buf());
    configure_data_home(app.path(), "");
    assert_eq!(paths::data_home(), app.path().to_path_buf());

    let target = paths::test_app_dir("dh_target");
    paths::set_app_dir(app.path());
    configure_data_home(app.path(), &target.path().to_string_lossy());

    assert_eq!(paths::data_home(), target.path().to_path_buf());
    assert!(paths::data_dir().starts_with(target.path()));
    assert!(paths::backup_dir().starts_with(target.path()));
    // 分工的另一半：程序本体相关文件一律不跟着搬走
    assert_eq!(paths::config_path(), app.path().join("config.ini"));
    assert_eq!(
        paths::window_state_path(),
        app.path().join("window_state.ini")
    );
    assert!(paths::log_dir().starts_with(app.path()));
    assert!(paths::plugins_dir().starts_with(app.path()));
}

#[test]
fn relative_data_home_is_expanded_against_app_dir() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dh_rel");
    configure_data_home(app.path(), "MyData");
    let expect = app.path().join("MyData");
    assert_eq!(paths::data_home(), expect);
    // 相对形式也该有个明确基准，且用的时候才建目录（不是填了个不存在的目录就坏）
    assert!(expect.is_dir());
    assert!(paths::data_dir().starts_with(&expect));
}

#[test]
fn unusable_data_home_falls_back_to_app_dir() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dh_fallback");
    // 指到一个已存在的**普通文件**上：create_dir_all 必然失败（移动盘没插、
    // OneDrive 占位、权限不足都是这一类），此时必须回落而不是硬失败。
    let blocker = app.path().join("not_a_dir");
    write_file(&blocker, "x");
    configure_data_home(app.path(), &blocker.to_string_lossy());
    assert_eq!(paths::data_home(), app.path().to_path_buf());
    // 回落后仍能正常写数据
    assert!(paths::data_dir().starts_with(app.path()));
    assert!(paths::data_dir().is_dir());
}

/// 已存在但拒绝写入的目录：`create_dir_all` 仍回 Ok，不能据此就把它当成可用数据目录。
/// 放行的话库/备份/截图全在主进程里写入失败，用户只看到历史不见了。
#[cfg(windows)]
#[test]
fn an_existing_but_unwritable_data_home_falls_back_to_app_dir() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dh_fallback_acl");
    let blocked = app.path().join("blocked");
    std::fs::create_dir_all(&blocked).unwrap();
    struct AclGuard(std::path::PathBuf);
    impl Drop for AclGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .arg("/reset")
                .output();
        }
    }
    let _acl = AclGuard(blocked.clone());
    let applied = std::process::Command::new("icacls")
        .arg(&blocked)
        .args(["/deny", "*S-1-1-0:(OI)(CI)(W)"])
        .output();
    if !applied.as_ref().is_ok_and(|o| o.status.success()) {
        eprintln!("icacls 不可用，跳过（夹具做不出不可写目录）");
        return;
    }
    // 前提：目录确实存在，但往里建文件会被拒。设不上就跳过，不让空跑骗人。
    if std::fs::write(blocked.join("precondition.tmp"), b"x").is_ok() {
        eprintln!("无法在临时目录上拒绝写入，跳过（ACL 可能被继承覆盖）");
        return;
    }
    assert!(
        std::fs::create_dir_all(&blocked).is_ok(),
        "前提：目录已存在时 create_dir_all 本身回 Ok（这正是旧实现的盲点）"
    );
    configure_data_home(app.path(), &blocked.to_string_lossy());
    assert_eq!(
        paths::data_home(),
        app.path().to_path_buf(),
        "已存在但写不进去的数据目录必须回落，不能等库写失败才发现"
    );
    assert!(
        paths::data_home_fallback_notice().is_some_and(|n| n.contains("不可用")),
        "回落事实要能递给启动状态行，不能只有日志"
    );
    assert!(paths::data_dir().starts_with(app.path()));
}

#[test]
fn copy_data_tree_moves_data_and_backup_but_not_program_files() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("cp_src");
    let dst = paths::test_app_dir("cp_dst");
    paths::set_app_dir(src.path());

    write_file(&src.path().join("data/focusflow_2026.db"), "year-db-bytes");
    write_file(&src.path().join("data/reports/week.md"), "report");
    // 截图目录：它和 reports 一样是"用户产物"，必须跟着 data/ 一起走。
    // 这条断言盯的是搬家只认 `data`/`backup` 两棵子树这个口径 —— 一旦有人把
    // `screenshots_dir()` 挪到 data_home 根下，这里会从 4 变回 3 并且读不到文件。
    write_file(&src.path().join("data/screenshots/snip_a.png"), "png-bytes");
    // 应用归类（F-3）也是用户数据：随 data/ 整体迁移，不该留在旧目录。
    write_file(
        &src.path().join("data/app_categories.json"),
        "{\"code.exe\":\"productive\"}",
    );
    write_file(&src.path().join("backup/focusflow_2026.db"), "backup-bytes");
    // 留在程序目录的两样：日志与插件，不该被这次复制带过去
    write_file(&src.path().join("logs/2026-09-27"), "log");
    write_file(&src.path().join("plugins/a.lua"), "lua");

    let s = copy_data_tree(src.path(), dst.path());
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!(s.copied, 5);
    assert!(s.bytes > 0);
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/reports/week.md")).unwrap(),
        "report"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/screenshots/snip_a.png")).unwrap(),
        "png-bytes",
        "截图没被带走：说明 screenshots 不在 data/ 下面，或者搬家漏了新目录"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/app_categories.json")).unwrap(),
        "{\"code.exe\":\"productive\"}",
        "应用归类没被带走：搬家只认 data/ 两棵子树的口径破了"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("backup/focusflow_2026.db")).unwrap(),
        "backup-bytes"
    );
    assert!(!dst.path().join("logs/2026-09-27").exists());
    assert!(!dst.path().join("plugins/a.lua").exists());
    // "拷贝而非移动"的命门：源目录一字不动，它是这次操作的备份
    assert!(src.path().join("data/focusflow_2026.db").exists());
    assert!(src.path().join("backup/focusflow_2026.db").exists());
}

#[test]
fn copy_data_tree_refuses_same_or_nested_destination() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("gd_src");
    let db = src.path().join("data/focusflow_2026.db");
    write_file(&db, "x");

    // 挑到自己当前的数据根目录上
    let s = copy_data_tree(src.path(), src.path());
    assert_eq!(s.copied, 0);
    assert_eq!(s.errors.len(), 1, "一次拒绝只该有一条话: {:?}", s.errors);
    // 顺着路径点进当前 data/ 里面：照做会复制出一份套一层的自嵌套树
    let nested = src.path().join("data").join("sub");
    let s2 = copy_data_tree(src.path(), &nested);
    assert_eq!(s2.copied, 0);
    assert_eq!(
        s2.errors.len(),
        1,
        "`data` 与 `backup` 各报一遍同样的句子，读起来像出了两次故障"
    );
    // 同一件事换成带 `..` 的写法也必须拦住：这条路径上的目录都还不存在，
    // 靠的是 stable_abs 的词法折叠（canonicalize 那种情况根本用不上）。
    let via_dotdot = src.path().join("data").join("x").join("..").join("y");
    let s3 = copy_data_tree(src.path(), &via_dotdot);
    assert_eq!(s3.copied, 0);
    assert_eq!(s3.errors.len(), 1);
    // 拒绝必须发生在动手之前：源文件在原地，一个新目录也没建出来
    assert!(db.exists());
    assert!(!nested.join("data").exists());
    assert!(!src.path().join("data/y").exists());
}

/// 目标是当前数据根的上一级（当前数据根叫 `data`，真实年度库在 `data/data/`）：
/// 目标/data 正是当前源根，旧实现放行后在"留档目标旧文件"那一步把源文件改名成
/// `.pre-switch-*`，复制/核对/删源却一路走完，新目录里只剩留档、程序认不出历史。
/// 必须在动手之前就以「目标会把源数据子树包进去」拒绝。
#[test]
fn a_destination_containing_the_source_data_tree_is_refused_before_copying() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("gd_ancestor");
    let src = app.path().join("data");
    write_file(&src.join("data/focusflow_2026.db"), "history");
    write_file(&src.join("backup/focusflow_2026.db"), "bk");

    assert!(
        validate_new_data_home(&src, app.path()).is_err(),
        "目标不能把当前数据子树包进去"
    );
    let s = copy_data_tree(&src, app.path());
    assert_eq!(s.copied, 0);
    assert_eq!(s.errors.len(), 1, "一次拒绝只该有一条话: {:?}", s.errors);
    assert_eq!(
        std::fs::read_to_string(src.join("data/focusflow_2026.db")).unwrap(),
        "history",
        "源主库一个字都不能动"
    );
    assert_eq!(
        std::fs::read_to_string(src.join("backup/focusflow_2026.db")).unwrap(),
        "bk"
    );
    let kept_aside: Vec<String> = std::fs::read_dir(&src)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".pre-switch-"))
        .collect();
    assert!(
        kept_aside.is_empty(),
        "拒绝之前不许把源文件改名留档: {kept_aside:?}"
    );
}

/// 用户实测的那个手势：`data_home` 没设时程序目录**就是**数据根目录，而他选的
/// `程序目录\123` 是一个正当的新数据根 —— 既不是同一个目录，也不在 `data/`、
/// `backup/` 任何一棵子树里面。上一版的兜底判定的条件是"落在 src_root 里"，
/// 于是把它当套娃拒了；前端紧接着又用 `renderSettings()` 把那句错误抹掉，
/// 用户看到的就是"点了没反应、数据还在原地"。两个环节一起按住。
#[test]
fn sibling_folder_inside_program_dir_is_a_valid_target() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("sib_app");
    write_file(&app.path().join("data/focusflow_2026.db"), "year-db");
    write_file(&app.path().join("backup/focusflow_2026.db"), "bk");
    // 前提就是没配 data_home：数据根 == 程序目录，此时兄弟目录的判定才最容易误伤
    assert_eq!(paths::data_home(), app.path().to_path_buf());

    let dst = app.path().join("123");
    let s = copy_data_tree(&paths::data_home(), &dst);
    assert!(
        !s.has_errors(),
        "程序目录里的兄弟目录必须能当选: {:?}",
        s.errors
    );
    assert_eq!(s.copied, 2);
    assert_eq!(
        std::fs::read_to_string(dst.join("data/focusflow_2026.db")).unwrap(),
        "year-db"
    );
    assert_eq!(
        std::fs::read_to_string(dst.join("backup/focusflow_2026.db")).unwrap(),
        "bk"
    );
    // copy_data_tree 本身只复制；删源是 migrate_data_tree 的事，两层的职责不同
    assert!(app.path().join("data/focusflow_2026.db").exists());
}

/// 回归（账 31）：`run_pending_migration` 那道 `from == to` 是 `PathBuf` 的字节比较，
/// 而 Windows 上 `C:\data` 与 `C:\data\` 是同一个目录的两种写法 ⇒ 过了闸以后
/// `migrate_data_tree` 一路走到 `remove_source_trees(from)`，删掉的正是**活目录**。
#[test]
fn same_directory_in_two_spellings_deletes_nothing() {
    let _lock = paths::test_app_dir_lock();
    let dir = paths::test_app_dir("mv_same");
    write_file(&dir.path().join("data/focusflow_2026.db"), "history");
    write_file(&dir.path().join("backup/keep.db"), "bk");
    let spelled = format!(
        "{}{}",
        dir.path().to_string_lossy(),
        std::path::MAIN_SEPARATOR
    );
    let rep = migrate_data_tree(dir.path(), std::path::Path::new(&spelled))
        .expect("同一个目录应按「没有可搬的东西」成功");
    assert_eq!(rep.summary.copied, 0, "自己搬自己不该复制任何文件");
    assert!(
        dir.path().join("data/focusflow_2026.db").is_file(),
        "源侧就是目标侧，主库一个字都不能少"
    );
    assert!(dir.path().join("backup/keep.db").is_file(), "backup 侧同理");
}

/// 删源那一步也要分得清「确认没有」与「问不出」：只有 `NotFound` 能当"没有"。
///
/// 旧写法 `!dir.exists()` 只有布尔值，受限/被握着/路径形状不对统统折成"没有"，
/// 回执就会说旧目录已经清干净，而它整棵还在。
#[test]
fn only_not_found_counts_as_absent_when_cleaning_source() {
    let _lock = paths::test_app_dir_lock();
    let dir = paths::test_app_dir("mv_remove_state");

    let missing = Err::<std::fs::Metadata, _>(std::io::Error::from_raw_os_error(2));
    assert_eq!(
        entry_state(&missing),
        EntryState::Absent,
        "NotFound 才是确认没有"
    );
    let denied = Err::<std::fs::Metadata, _>(std::io::Error::from_raw_os_error(5));
    assert_eq!(
        entry_state(&denied),
        EntryState::Unknown,
        "受限/被握着不许折成没有"
    );

    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    assert_eq!(
        entry_state(&std::fs::metadata(dir.path().join("data"))),
        EntryState::Dir
    );
    std::fs::write(dir.path().join("backup"), b"x").unwrap();
    assert_eq!(
        entry_state(&std::fs::metadata(dir.path().join("backup"))),
        EntryState::NotDir
    );

    // 同名普通文件不是可删的子树，但确实没清掉：回执要记这一条（data/ 正常删）。
    assert_eq!(remove_source_trees(dir.path()), 1);
    assert!(!dir.path().join("data").exists(), "能删的那棵要删掉");
    assert!(dir.path().join("backup").is_file(), "普通文件不能被误删");
}

/// Windows 大小写不敏感：`d:\…\data\inside` 仍落在 `D:\…\data` 里面。
///
/// 旧判据按字节比 `starts_with`，大小写一变就放行；校验那一步还会先
/// `create_dir_all` 把目标目录造进源子树，迁移时再往里递归复制（自我套娃）。
#[test]
fn a_case_variant_nested_target_is_still_rejected() {
    let _lock = paths::test_app_dir_lock();
    let dir = paths::test_app_dir("mv_case_nested");
    write_file(&dir.path().join("data/focusflow_2026.db"), "history");
    let src = dir.path().to_path_buf();
    let mut spelled = src.to_string_lossy().to_string();
    let first = spelled.chars().next().unwrap_or('?');
    if !first.is_ascii_alphabetic() {
        return; // 不是盘符路径（非 Windows），这条只考 Windows 的大小写口径
    }
    let flipped = if first.is_ascii_uppercase() {
        first.to_ascii_lowercase()
    } else {
        first.to_ascii_uppercase()
    };
    spelled.replace_range(0..1, &flipped.to_string());
    let nested = Path::new(&spelled).join("data").join("inside");

    let err = validate_new_data_home(&src, &nested)
        .expect_err("大小写不同的嵌套目标仍要被拒（本机文件系统不区分大小写）");
    assert!(err.contains("内部"), "{err}");
    assert!(
        !src.join("data").join("inside").exists(),
        "校验就该停下：目标目录不许先被造进源子树"
    );

    let summary = copy_data_tree(&src, &nested);
    assert!(summary.has_errors(), "复制那一层也要拒绝自我嵌套");
    assert_eq!(summary.copied, 0, "一个字都不该复制");
    assert!(
        !src.join("data").join("inside").exists(),
        "复制这一层同样不许把目标目录造进源子树"
    );
}

#[test]
fn migrate_data_tree_moves_both_trees_and_empties_source() {
    let _lock = paths::test_app_dir_lock();
    let from = paths::test_app_dir("mv_from");
    let to = paths::test_app_dir("mv_to");
    paths::set_app_dir(from.path());
    write_file(&from.path().join("data/focusflow_2026.db"), "year-db-bytes");
    write_file(&from.path().join("data/reports/week.md"), "report");
    write_file(&from.path().join("backup/focusflow_2026.db"), "bk");
    // 程序本体不该跟着搬走的两样
    write_file(&from.path().join("logs/2026-09-27"), "log");
    write_file(&from.path().join("config.ini"), "[paths]\ndata_home = x\n");

    let rep = migrate_data_tree(from.path(), to.path()).expect("该搬成功");
    assert_eq!(rep.summary.copied, 3);
    assert_eq!(rep.leftover_in_source, 0);
    assert_eq!(
        std::fs::read_to_string(to.path().join("data/reports/week.md")).unwrap(),
        "report"
    );
    // 源侧两棵子树都没了 —— 这就是"转移"而不是"复制"的地方
    assert!(!from.path().join("data").exists());
    assert!(!from.path().join("backup").exists());
    // 但日志、配置、插件一样不少：搬运只管 data 与 backup
    assert!(from.path().join("logs/2026-09-27").is_file());
    assert!(from.path().join("config.ini").is_file());
}

/// 目标目录若装过旧版 FocusFlow：源里没有的旧年度库、旧备份与孤立 -wal/-shm
/// 不能在迁移后留在活动 data/backup 里混进新数据；必须逐个改名留档，且内容保留。
#[test]
fn migrate_archives_target_only_files_and_orphan_sidecars() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("mix_src");
    let dst = paths::test_app_dir("mix_dst");
    paths::set_app_dir(src.path());
    write_file(&src.path().join("data/focusflow_2026.db"), "fresh-year");
    write_file(&src.path().join("backup/focusflow_2026.db"), "fresh-bk");
    // 目标旧安装独有的内容 + 同名新库旁的孤立 WAL
    write_file(&dst.path().join("data/focusflow_2025.db"), "old-year");
    write_file(&dst.path().join("data/focusflow_2025.db-wal"), "old-wal");
    write_file(&dst.path().join("data/focusflow_2026.db-wal"), "orphan-wal");
    write_file(&dst.path().join("backup/focusflow_2025.db"), "old-bk");
    write_file(
        &dst.path().join("backup/focusflow_2025.db-wal"),
        "old-bk-wal",
    );

    let rep = migrate_data_tree(src.path(), dst.path()).expect("该搬成功");
    assert_eq!(rep.leftover_in_source, 0);
    assert!(
        !src.path().join("data/focusflow_2026.db").exists(),
        "核对通过后源侧才删"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/focusflow_2026.db")).unwrap(),
        "fresh-year"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("backup/focusflow_2026.db")).unwrap(),
        "fresh-bk"
    );
    for gone in [
        "data/focusflow_2025.db",
        "data/focusflow_2025.db-wal",
        "data/focusflow_2026.db-wal",
        "backup/focusflow_2025.db",
        "backup/focusflow_2025.db-wal",
    ] {
        assert!(
            !dst.path().join(gone).exists(),
            "{gone} 是目标旧文件/孤立边车，不能留在活动目录里混进新数据"
        );
    }
    for (dir, old_main, old_content) in [
        ("data", "focusflow_2025.db", "old-year"),
        ("backup", "focusflow_2025.db", "old-bk"),
    ] {
        let kept: Vec<(String, String)> = std::fs::read_dir(dst.path().join(dir))
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.contains(".pre-switch-")
                    .then(|| (name, std::fs::read_to_string(e.path()).unwrap_or_default()))
            })
            .collect();
        assert!(
            kept.iter()
                .any(|(n, c)| n.starts_with(&format!("{old_main}.pre-switch-"))
                    && c == old_content),
            "{old_main} 的主库原文必须留档: {kept:?}"
        );
        assert!(
            kept.iter()
                .any(|(n, _)| n.contains(".pre-switch-") && n.contains("-wal")),
            "{old_main} 的旧 WAL 必须跟着留档，不能留在原位给新库套上: {kept:?}"
        );
    }
    let kept_data: Vec<(String, String)> = std::fs::read_dir(dst.path().join("data"))
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.contains(".pre-switch-")
                .then(|| (name, std::fs::read_to_string(e.path()).unwrap_or_default()))
        })
        .collect();
    assert!(
        kept_data.iter().any(|(n, c)| {
            n.starts_with("focusflow_2026.db-wal.pre-switch-") && c == "orphan-wal"
        }),
        "同名新库的孤立旧 -wal 必须单独留档: {kept_data:?}"
    );
}

#[test]
fn migrate_data_tree_keeps_source_when_copy_cannot_run() {
    let _lock = paths::test_app_dir_lock();
    let from = paths::test_app_dir("mf_from");
    let to = paths::test_app_dir("mf_to");
    paths::set_app_dir(from.path());
    write_file(&from.path().join("data/focusflow_2026.db"), "year-db-bytes");
    // 目标里的 `data` 是个**普通文件**：建目录必失败 → 复制出错 → 绝不允许删源
    let dst = to.path().join("dst");
    write_file(&dst.join("data"), "not-a-dir");

    let e = migrate_data_tree(from.path(), &dst).expect_err("该失败");
    assert!(
        e.contains("创建失败") || e.contains("复制失败"),
        "错误文案该说清为什么没搬成: {e}"
    );
    assert!(
        from.path().join("data/focusflow_2026.db").exists(),
        "没核对通过时源必须原样留着"
    );
}

#[test]
fn migrate_data_tree_refuses_a_source_root_that_cannot_be_read() {
    let _lock = paths::test_app_dir_lock();
    let from = paths::test_app_dir("mr_from");
    let to = paths::test_app_dir("mr_to");
    paths::set_app_dir(from.path());

    // 旧根读不出来（U 盘/网络盘没挂上、data_home 回退、相对路径撞上别的 CWD 都是
    // 这一类）：旧实现里 copy_data_tree 零错误、verify_copy 零核对项、删源零可删，
    // 于是返回 Ok(copied: 0) → 调用方把 data_migrate_from 标记清掉 ⇒
    // "这次没搬成"升级成"永远不再搬"，历史留在旧目录、新目录开始攒第二份。
    let not_mounted = from.path().join("not-mounted");
    let e = migrate_data_tree(&not_mounted, to.path()).expect_err("源根读不出来时必须失败");
    assert!(
        e.contains("读不出来"),
        "文案要说清是「没搬成」而不是「搬完了」: {e}"
    );
    // 目标侧必须是干净的：`test_app_dir` 自己会建出空的 `data/`，所以判"有没有
    // 落下半截东西"要看条目数，不能判目录在不在。
    let landed = std::fs::read_dir(to.path().join("data"))
        .map(|it| it.flatten().count())
        .unwrap_or(0);
    assert_eq!(landed, 0, "失败不该在新目录里留下半截东西");

    // 反向腿：旧根读得出来、里面确实没有历史（刚装完就改数据目录）必须成功，
    // 否则这个用户会被标记钉在旧目录上永远搬不完
    let fresh = from.path().join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    let rep = migrate_data_tree(&fresh, to.path()).expect("空的旧根不该卡住迁移");
    assert_eq!(rep.summary.copied, 0);
}

/// 目标那份**问不出在不在**时，`copy_file` 不许往下覆盖 —— 保护段不许被这一问绕过。
///
/// 旧写法 `if to.exists() { …保护… }` 在属性问不出的那一刻连 `keep_aside` 都不进，直接落到
/// 最后一句 `fs::copy` 把目标截断。`keep_aside` 上面那句"说不准就不覆盖"是同一件事，
/// 只是原先写在了里面那一层、外面这一问先把它短路掉了。
#[cfg(windows)]
#[test]
fn an_unanswerable_target_is_not_overwritten_when_switching_dirs() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("cow_src");
    let dst = paths::test_app_dir("cow_dst");
    let from = src.path().join("focusflow_2026.db");
    let to = dst.path().join("focusflow_2026.db");
    write_file(&from, "new-copy");
    write_file(&to, "the-only-copy");
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&to)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&to).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );

    let mut summary = CopySummary::default();
    copy_file(&from, &to, &mut summary).expect("说不准的那一格是停手，不是崩");
    assert!(
        summary.errors.iter().any(|e| e.contains("说不出")),
        "要说清是哪一问没答上，而不是「留档失败」那种猜出来的话: {:?}",
        summary.errors
    );
    assert_eq!(summary.copied, 0, "问不出就不许算搬过来了");

    drop(_holder);
    assert_eq!(
        std::fs::read_to_string(&to).expect("目标必须还在"),
        "the-only-copy",
        "被拒绝的那一步绝不能截断目标"
    );

    // 对照腿：读得动之后同一次复制要照常留档再覆盖（防修法做成"永远不搬"）
    let mut again = CopySummary::default();
    copy_file(&from, &to, &mut again).expect("读得动时照常搬");
    assert_eq!(again.copied, 1, "撤掉占用后要真的搬过去: {again:?}");
    assert!(
        again.backed_up.len() == 1 && again.backed_up[0].contains(".pre-switch-"),
        "覆盖前那份留档不许丢: {:?}",
        again.backed_up
    );
}

#[test]
fn the_migration_report_names_the_files_it_kept_aside() {
    let with_backup = MigrationReport {
        from: std::path::PathBuf::from(r"D:\old"),
        to: std::path::PathBuf::from(r"E:\new"),
        summary: CopySummary {
            copied: 2,
            bytes: 4096,
            skipped_existing: Vec::new(),
            backed_up: vec![r"E:\new\data\focusflow_2025.db.pre-switch-20260101".to_string()],
            errors: Vec::new(),
        },
        leftover_in_source: 0,
    };
    let line = with_backup.summary_line();
    assert!(line.contains("2 个文件"), "要念搬了多少: {line}");
    assert!(line.contains("旧目录已清空"), "要念旧目录的下场: {line}");
    assert!(
        line.contains("pre-switch-20260101"),
        "目标里被改名留档的文件必须念出路径，否则用户以为那份历史没了: {line}"
    );

    let clean = MigrationReport {
        from: std::path::PathBuf::from(r"D:\old"),
        to: std::path::PathBuf::from(r"E:\new"),
        summary: CopySummary {
            copied: 1,
            bytes: 10,
            ..CopySummary::default()
        },
        leftover_in_source: 3,
    };
    let line = clean.summary_line();
    assert!(
        line.contains("还剩 3 项删不掉"),
        "旧目录没清干净要说: {line}"
    );
    assert!(!line.contains("留档"), "没有留档时不要凭空念一句: {line}");
}

#[test]
fn keeping_aside_a_conflicting_target_takes_its_wal_sidecars_too() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("ksw_src");
    let dst = paths::test_app_dir("ksw_dst");
    paths::set_app_dir(src.path());
    write_file(
        &src.path().join("data/focusflow_2026.db"),
        "fresh-from-source",
    );
    // 目标目录里那份是**别人**的一套库，还带着自己没 checkpoint 完的 WAL
    write_file(
        &dst.path().join("data/focusflow_2026.db"),
        "older-other-data",
    );
    write_file(
        &dst.path().join("data/focusflow_2026.db-wal"),
        "someone-elses-wal",
    );
    write_file(
        &dst.path().join("data/focusflow_2026.db-shm"),
        "someone-elses-shm",
    );

    let s = copy_data_tree(src.path(), dst.path());
    assert!(s.errors.is_empty(), "{:?}", s.errors);

    let dir = dst.path().join("data");
    let archived = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".pre-switch-"))
        .count();
    assert_eq!(
        archived,
        3,
        "主库与它的 -wal/-shm 必须成套留档，不该只搬主库: {:?}",
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect::<Vec<_>>()
    );
    // 原位一份都不该剩：新主库 + 别人的旧 wal = SQLite 照错配的 wal 恢复
    assert!(
        !dir.join("focusflow_2026.db-wal").exists(),
        "孤儿 -wal 不该留在原位"
    );
    assert!(
        !dir.join("focusflow_2026.db-shm").exists(),
        "孤儿 -shm 不该留在原位"
    );
}

/// 「更改数据目录」的提前校验必须照**调用方给的那个源**判，而不是自己再解析一次全局。
///
/// 原先函数内部现读 `paths::data_home()`：那是第二个读点 —— 调用方前一行刚用
/// `current_data_home()` 算出要搬走的目录，校验时读的却可能是另一个时刻解析出来的值。
/// 在测试里这一点尤其要命：并行的别的用例会改写进程级 app_dir，于是
/// 「嵌套目标该被拒」这几条断言偶发红（本仓多次把它记成 env flake，
/// 现量：单跑本模块 6/6 绿、全量 4 次里红 2 次，红点是
/// `validate_new_data_home(&app/data/sub).is_err()`）。src 由调用方交进来之后，
/// 这条用例只依赖自己的临时目录。
#[test]
fn validate_new_data_home_rejects_bad_choices_up_front() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("va_app");
    let src = app.path().to_path_buf();
    write_file(&src.join("data/focusflow_2026.db"), "x");

    // 就是当前数据根
    assert!(validate_new_data_home(&src, &src).is_err());
    // 选进了正在被搬的子树里
    assert!(validate_new_data_home(&src, &src.join("data/sub")).is_err());
    // 目标建不出来（路径中间是个普通文件）
    let blocker = src.join("not_a_dir");
    write_file(&blocker, "x");
    assert!(validate_new_data_home(&src, &blocker.join("inner")).is_err());
    // 目标里已经有无关内容
    let messy = src.join("messy");
    write_file(&messy.join("notes.txt"), "hi");
    assert!(validate_new_data_home(&src, &messy).is_err());

    // 干净的兄弟目录 = 用户实测的那个手势，必须放行
    assert!(validate_new_data_home(&src, &src.join("123")).is_ok());
    // `data`/`backup` 是搬运自己的产物，不该被算作"无关内容"（重放第二次也要能过）
    let next = src.join("next");
    write_file(&next.join("data/keep.db"), "k");
    assert!(validate_new_data_home(&src, &next).is_ok());

    // 目标里 `data`/`backup` 若只是同名**普通文件**，不是搬运自己的目录：
    // 放行的话真正复制时 create_dir_all/read_dir 会失败，数据仍留在旧目录。
    let data_is_file = src.join("data_is_file");
    write_file(&data_is_file.join("data"), "这是别的文件，不是目录");
    let err =
        validate_new_data_home(&src, &data_is_file).expect_err("同名普通文件必须当陌生内容拒绝");
    assert!(err.contains("data"), "要说出撞上的名字: {err}");

    // src 真的被用上了：换一个源，同一个目标就不再是"套在自己里面"
    let elsewhere = src.join("elsewhere");
    write_file(&elsewhere.join("data/x.db"), "y");
    assert!(
        validate_new_data_home(&elsewhere, &src.join("data/sub")).is_ok(),
        "校验必须用调用方交进来的 src：源换成别处，这个目标就没有套进自己"
    );
}

/// 「目标目录列不出来」不许折成"里面是空的"，那等于放行一次看不清内容的搬家。
///
/// 这条只能走纯函数：`create_dir_all` 刚成功、紧接着 `read_dir` 就失败的形态
/// （受限 ACL、杀软握着目录、位置被同步盘换成别的东西）在测试里造不出来 ——
/// 把那个位置做成同名**文件**会先落进前一条「目标目录建不出来」那一支。
#[test]
fn an_unreadable_destination_is_not_reported_as_empty() {
    let dst = std::path::Path::new("E:/wherever");
    let msg = strangers_verdict(Err(std::io::Error::from_raw_os_error(5)), dst)
        .expect_err("列不出目标里有什么，不能当成「里面没有别的内容」放行");
    assert!(msg.contains("读不出"), "拒绝的理由要说清是读不出来: {msg}");
    assert!(msg.contains("wherever"), "得说清是哪个目录读不出来: {msg}");

    // 同一个判据另外三支也要继续成立，免得这条修复把正常路径一起挡掉
    assert!(
        strangers_verdict(Ok(vec![]), dst).is_ok(),
        "空目录本来就该放行"
    );
    assert!(
        strangers_verdict(
            Ok(vec![
                ("data".to_string(), true),
                ("backup".to_string(), true)
            ]),
            dst
        )
        .is_ok(),
        "data/backup 是搬运自己的产物，不该算无关内容"
    );
    let many: Vec<(String, bool)> = (0..9).map(|i| (format!("z{i:0>2}"), true)).collect();
    let msg = strangers_verdict(Ok(many), dst).expect_err("有陌生内容必须拒");
    assert!(
        !msg.contains("z06"),
        "名单要照原来的规矩截到六个，别把整页名字塞进提示: {msg}"
    );
    assert!(
        msg.contains("z00") && msg.contains("z05"),
        "截断后留前六个: {msg}"
    );
}

/// Windows 上 `Data` / `BACKUP` 与 `data` / `backup` 是同一格目录：它们是搬运自己的
/// 产物，不能因为大小写不同被当成"目标里已经有别的内容"。
#[cfg(windows)]
#[test]
fn windows_spelling_of_data_and_backup_is_not_a_stranger() {
    let dst = std::path::Path::new("E:/wherever");
    assert!(
        strangers_verdict(
            Ok(vec![
                ("Data".to_string(), true),
                ("BACKUP".to_string(), true)
            ]),
            dst
        )
        .is_ok(),
        "Windows 的 Data/BACKUP 就是 data/backup"
    );
    // 不能放宽成"名字像就放行"：data2 仍是陌生内容。
    assert!(strangers_verdict(Ok(vec![("data2".to_string(), true)]), dst).is_err());
    // 同名文件不是子目录：即便叫 data/backup，也必须当陌生内容拒绝。
    assert!(strangers_verdict(Ok(vec![("data".to_string(), false)]), dst).is_err());
}

/// 接线腿：校验必须把 `read_dir` 的**结果**交给判据，不许再把失败折成空名单。
///
/// 上面那条测的是判据本身；调用点退回 `if let Ok(..)` 时判据照样全绿，
/// 而"看不清也放行"这个症状只会在调用点上发生。
#[test]
fn the_destination_check_feeds_the_real_listing_to_the_verdict() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let at = src
        .find("pub fn validate_new_data_home(")
        .expect("校验函数找不到了");
    let end = src[at..].find("\n}\n").expect("函数切不出来");
    let body = &src[at..at + end + 3];
    assert!(
        body.contains("strangers_verdict("),
        "判据没接上真实的列目录结果"
    );
    for fold in ["if let Ok(", ".unwrap_or_default(", ".unwrap_or(", ".ok()"] {
        assert!(
            !body.contains(fold),
            "列目录的失败被折成「名单为空」（{fold}）= 校验在看不清目标时静默放行"
        );
    }
}

#[test]
fn copy_keeps_aside_conflicting_target_then_skips_same_size() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("ks_src");
    let dst = paths::test_app_dir("ks_dst");
    paths::set_app_dir(src.path());
    write_file(
        &src.path().join("data/focusflow_2026.db"),
        "fresh-from-source",
    );
    // 目标目录里已经有一份别的数据库（选了个装过旧版 FocusFlow 的目录）
    write_file(
        &dst.path().join("data/focusflow_2026.db"),
        "older-other-data",
    );

    let s = copy_data_tree(src.path(), dst.path());
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!(s.copied, 1);
    assert_eq!(
        s.backed_up.len(),
        1,
        "目标原有那份必须留档: {:?}",
        s.backed_up
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/focusflow_2026.db")).unwrap(),
        "fresh-from-source"
    );
    let kept = Path::new(&s.backed_up[0]);
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "older-other-data");

    // 再点一次"更改"：同大小的文件不该再搬一遍（否则每次都整份重写一年库），
    // 也不该因此又留一份档
    let again = copy_data_tree(src.path(), dst.path());
    assert_eq!(again.copied, 0);
    assert!(again.backed_up.is_empty());
    assert!(again
        .skipped_existing
        .iter()
        .any(|p| p.contains("focusflow_2026.db")));
}

/// 目标上那份"大小刚好相同、内容不同"的库，绝不能被当成上一轮已经搬好的自己人。
///
/// 年度库按页分配，两份内容不同的库撞出同一个字节数是常事（没写过几行的库更是
/// 天生同尺寸）。上一版只比大小：这种巧合会被跳过，而删源前的核对同样只比大小，
/// 于是两道关用同一条弱判据互相背书 —— 结果是旧目录被删、新目录里留着别人的那份。
#[test]
fn same_size_different_content_is_not_mistaken_for_an_already_copied_file() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("sc_src");
    let dst = paths::test_app_dir("sc_dst");
    paths::set_app_dir(src.path());
    write_file(&src.path().join("data/focusflow_2026.db"), "AAAA");
    write_file(&dst.path().join("data/focusflow_2026.db"), "BBBB");

    let s = copy_data_tree(src.path(), dst.path());
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!(s.copied, 1, "同大小不同内容就该搬过去，不是跳过");
    assert_eq!(s.backed_up.len(), 1, "目标原有那份是唯一副本，必须留档");
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/focusflow_2026.db")).unwrap(),
        "AAAA"
    );
    assert_eq!(
        std::fs::read_to_string(Path::new(&s.backed_up[0])).unwrap(),
        "BBBB"
    );

    // 放行到删源这一步：新目录里躺着的确实是自己那份，删旧目录才安全
    let rep = migrate_data_tree(src.path(), dst.path()).expect("该搬成功");
    assert_eq!(rep.leftover_in_source, 0);
    assert!(!src.path().join("data").exists());
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/focusflow_2026.db")).unwrap(),
        "AAAA"
    );
}

/// 删源前的最后一道闸：核对要到内容级，不是"看着差不多大"。
#[test]
fn verify_copy_demands_identical_content_not_just_equal_size() {
    let _lock = paths::test_app_dir_lock();
    let from = paths::test_app_dir("vc_from");
    let to = paths::test_app_dir("vc_to");
    paths::set_app_dir(from.path());
    write_file(&from.path().join("data/focusflow_2026.db"), "1234");
    write_file(&to.path().join("data/focusflow_2026.db"), "abcd");
    let e = verify_copy(from.path(), to.path()).expect_err("同大小不同内容不许放行");
    assert!(e.contains("内容"), "文案该说清为什么不敢删源: {e}");

    // 大小不同同样不许（既有行为的回归位）
    write_file(&to.path().join("data/focusflow_2026.db"), "abc");
    assert!(verify_copy(from.path(), to.path()).is_err());

    // 逐字节相同才放行
    write_file(&to.path().join("data/focusflow_2026.db"), "1234");
    assert!(verify_copy(from.path(), to.path()).is_ok());
}

/// 目标子树是源子树的 junction/符号链接别名时，复制层会把同一批文件当成「已存在」跳过，
/// 核对也因此通过，最后删源删掉的正是那份唯一数据，而目标只剩一条悬空链接。
#[cfg(windows)]
#[test]
fn a_target_subtree_junction_to_the_source_is_refused_and_keeps_the_source() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("alias_src");
    write_file(&src.path().join("data/focusflow_2026.db"), "only-copy-data");
    write_file(
        &src.path().join("backup/focusflow_2026.db"),
        "only-copy-backup",
    );

    for (src_sub, dst_sub) in [
        ("data", "data"),
        ("backup", "backup"),
        ("backup", "data"),
        ("data", "backup"),
    ] {
        let tag = format!("dl_alias_dst_{dst_sub}_{src_sub}");
        let dst = paths::test_app_dir(&tag);
        let link = dst.path().join(dst_sub);
        if link.is_dir() {
            // test_app_dir 自带一个空的 data/；换成指向源子树的 junction。
            std::fs::remove_dir(&link).expect("清掉自动创建的空 data");
        }
        if std::fs::symlink_metadata(&link).is_ok() {
            std::fs::remove_dir(&link).expect("清掉同名空目录");
        }
        let link_s = link.to_string_lossy().replace('/', "\\");
        let target_s = src
            .path()
            .join(src_sub)
            .to_string_lossy()
            .replace('/', "\\");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &link_s, &target_s])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !made {
            eprintln!("这台机器建不出 junction ⇒ {dst_sub} -> {src_sub} 这一条跳过，不算通过");
            continue;
        }

        let bad = validate_new_data_home(src.path(), dst.path())
            .expect_err("目标子树实际指向源子树，提前校验必须拒绝");
        assert!(
            bad.contains(src_sub) && bad.contains(dst_sub),
            "错误文案要点名是哪两棵子树: {bad}"
        );

        let err = migrate_data_tree(src.path(), dst.path())
            .expect_err("目标子树是源子树别名时整笔迁移必须失败，不许删源");
        assert!(
            err.contains(src_sub) && err.contains(dst_sub),
            "错误文案要点名是哪两棵子树: {err}"
        );
        let want = format!("only-copy-{src_sub}");
        assert_eq!(
            std::fs::read_to_string(src.path().join(src_sub).join("focusflow_2026.db")).unwrap(),
            want,
            "拒绝之后源侧 {src_sub} 的那份数据必须原样留着"
        );
        assert_eq!(
            std::fs::read_to_string(link.join("focusflow_2026.db")).unwrap(),
            want,
            "目标这一侧还应该通过 junction 看得到原数据，而不是悬空"
        );
        std::fs::remove_dir(&link).expect("摘掉 junction 本身");
    }
}

/// 更隐蔽的一层：目标子树根本身是普通目录，但**里面某个子目录**是指向源子树对应位置的
/// junction（dst/data/foo -> src/data/foo）。复制阶段会把同一批文件认成“已存在”跳过，
/// 核对也通过，删源后目标只剩悬空 junction。这种也必须提前拒绝，且不许先动源侧。
#[cfg(windows)]
#[test]
fn a_nested_target_junction_to_the_source_is_refused() {
    let _lock = paths::test_app_dir_lock();
    let src = paths::test_app_dir("nested_alias_src");
    write_file(
        &src.path().join("data/foo/focusflow_2026.db"),
        "nested-only-copy",
    );
    let dst = paths::test_app_dir("nested_alias_dst");
    let link = dst.path().join("data/foo");
    let link_s = link.to_string_lossy().replace('/', "\\");
    let target_s = src
        .path()
        .join("data/foo")
        .to_string_lossy()
        .replace('/', "\\");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J", &link_s, &target_s])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !made {
        eprintln!("这台机器建不出 junction ⇒ 这条嵌套 junction 用例跳过，不算通过");
        return;
    }

    let bad = validate_new_data_home(src.path(), dst.path())
        .expect_err("目标子树里有指向源子树的嵌套 junction，提前校验必须拒绝");
    assert!(
        bad.contains("junction") || bad.contains("符号链接") || bad.contains("重解析点"),
        "错误文案要说清是遇到链接/重解析点: {bad}"
    );
    let err = migrate_data_tree(src.path(), dst.path())
        .expect_err("嵌套 junction 会把源文件当成已存在跳过，整笔迁移必须失败");
    assert!(
        err.contains("junction") || err.contains("符号链接") || err.contains("重解析点"),
        "错误文案要说清拒绝原因: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(src.path().join("data/foo/focusflow_2026.db")).unwrap(),
        "nested-only-copy",
        "拒绝之后源侧那份唯一数据必须还在"
    );
    assert_eq!(
        std::fs::read_to_string(link.join("focusflow_2026.db")).unwrap(),
        "nested-only-copy",
        "目标通过 junction 仍应看得到原数据，而不是悬空"
    );
    std::fs::remove_dir(&link).expect("摘掉嵌套 junction 本身");
}
