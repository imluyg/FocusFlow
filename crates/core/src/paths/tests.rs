use super::*;

/// 截图目录必须落在 `data_home()/data/screenshots`。
///
/// 这不是审美问题：搬家逻辑（`data_location.rs`）有四处硬编码只走 `data` 与 `backup`
/// 两棵子树（复制 `:98`、逐字节核对 `:502`、删源 `:572`），而目标目录根下出现任何
/// 别的条目都会被 `validate_new_data_home:67` 当成"陌生人"拒绝切换。
/// 放到 `data_home` 根下的后果是二选一：截图被落在旧目录，或"更改数据文件夹"不能用了。
#[test]
fn screenshots_dir_is_inside_data_so_migration_carries_it() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("shot_dir");
    set_app_dir(app.path());
    let dir = screenshots_dir();
    assert_eq!(dir, app.path().join("data").join("screenshots"));
    assert!(
        dir.starts_with(data_home().join("data")),
        "screenshots 不在 data/ 下面：{dir:?}"
    );
    assert!(dir.is_dir(), "取用时该已经把目录建好");
}

/// 目录建不出来时不能只 `.ok()`：设置页拿到的路径看起来是好的，写入却会失败。
///
/// 夹具把 `data/` 换成同名普通文件（只读卷、同步盘占位、同名文件都是这个形状）。
/// 成功路径也必须安静 —— 这些函数在热路径上被反复调用。
#[test]
fn a_failed_directory_creation_is_reported_with_its_path() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("dir_fail");
    set_app_dir(app.path());
    let blocked = data_dir();
    assert!(blocked.is_dir(), "正常时该建好");
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&blocked, b"not a directory").unwrap();

    let (got, logs) = crate::logger::capture_logs(data_dir);
    assert_eq!(got, blocked, "失败时仍把路径交回去，行为不变");
    let shown = logs.join("\n");
    assert!(shown.contains("目录建不出来"), "建不成必须出声: {shown}");
    assert!(
        shown.contains(&blocked.display().to_string()),
        "要点名哪个目录: {shown}"
    );
    assert!(shown.contains("写入"), "要说出后果: {shown}");

    std::fs::remove_file(&blocked).unwrap();
    let (made, logs) = crate::logger::capture_logs(data_dir);
    assert_eq!(made, blocked);
    assert!(made.is_dir());
    assert!(
        logs.iter().all(|l| !l.contains("目录建不出来")),
        "成功不该报警: {logs:?}"
    );
}

/// `[paths] data_home` 用不了 ⇒ 本次回落到程序目录继续记账。这件事原先只有
/// `tracing::error!` 一行，而它的用户侧症状是"我的历史没了"：真库在原地不被使用，
/// 安装目录里另起一套空库，读数全报 0 而退出码 0。这里钉的是**屏上拿得到那句**
/// （`desktop-native` 的启动状态行读 [`data_home_fallback_notice`]）。
#[test]
fn the_data_home_fallback_leaves_a_notice_the_screen_can_read() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_fallback");
    set_app_dir(app.path());
    // 夹具取"被同名普通文件占住"这一形（移动盘没插、OneDrive 占位是同一支）
    let blocked = app.path().join("elsewhere_home");
    std::fs::write(&blocked, b"not a directory").unwrap();
    std::fs::write(
        app.path().join("config.ini"),
        format!("[paths]\ndata_home = {}\n", blocked.display()),
    )
    .unwrap();
    assert!(
        data_home_fallback_notice().is_none(),
        "还没解析过，不该挂着上一轮的句子"
    );

    let home = data_home();
    assert_eq!(home, app.path(), "该回落到程序目录");
    let note = data_home_fallback_notice().expect("回落这件事要留下一句能上屏的话");
    assert!(
        note.contains(&blocked.display().to_string()),
        "要点名是哪个目录用不了: {note}"
    );
    assert!(note.contains("回落到程序目录"), "要说清现在记在哪: {note}");

    // 那句描述的是"这一次解析"的结果：换了 app_dir 就等于换了一份配置，
    // 留着它会让下一个进程状态读到一句不属于它的话。
    set_app_dir(app.path().join("second_home"));
    assert!(
        data_home_fallback_notice().is_none(),
        "换目录之后旧的那句必须作废"
    );
}

/// 配置文件**在、但读不出来**时不许当成"没有配置"。
///
/// 整份 `config.ini` 可能设过 `[paths] data_home`；折成"没有"会让本次运行把程序目录
/// 当成数据根 —— 界面读一套空库、写入也落在这一套里，与真实历史分裂，而日志与启动
/// 状态行一个字都没有。只有 `NotFound` 才是正常的"首启还没写配置"。
#[test]
fn an_unreadable_config_is_not_read_as_no_custom_data_home() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_cfg_unreadable");
    set_app_dir(app.path());
    let custom = app.path().join("custom_home");
    std::fs::create_dir_all(&custom).unwrap();
    let cfg = app.path().join("config.ini");
    std::fs::write(&cfg, format!("[paths]\ndata_home = {}\n", custom.display())).unwrap();
    assert!(data_home_fallback_notice().is_none());

    // share_mode(0)：这一刻别人读不到它（另一个进程独占、同步盘占位是同一支）。
    // 句柄必须活过整个断言段 —— 提前 drop 就又把文件读回来了。
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&cfg)
            .expect("按住配置文件")
    };
    assert!(
        std::fs::read_to_string(&cfg).is_err(),
        "前提：这一刻配置文件真的读不出来"
    );

    assert_eq!(data_home(), app.path(), "读不出来时仍按程序目录继续跑");
    let note =
        data_home_fallback_notice().expect("读不出配置不许静默回落：屏上要说清数据根换成了哪里");
    assert!(note.contains("配置读不出来"), "要点名是哪一步失败: {note}");
    assert!(
        note.contains(&cfg.display().to_string()),
        "要带上配置文件的位置: {note}"
    );
    assert!(note.contains("回落到程序目录"), "要说清现在记在哪: {note}");
    drop(held);
}

/// 目录修好之后，下一次解析要真的用回配置里那一枚，而不是停在回落后的程序目录。
/// 那句降级也跟着换目录一起作废（`set_app_dir` 那一步），所以屏上不会念一句过期的话。
#[test]
fn a_working_data_home_clears_the_fallback_notice() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_recovered");
    set_app_dir(app.path());
    let blocked = app.path().join("recoverable_home");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let cfg = app.path().join("config.ini");
    std::fs::write(
        &cfg,
        format!("[paths]\ndata_home = {}\n", blocked.display()),
    )
    .unwrap();
    assert_eq!(data_home(), app.path());
    assert!(data_home_fallback_notice().is_some(), "先让它回落一次");

    std::fs::remove_file(&blocked).unwrap();
    set_app_dir(app.path());
    assert_eq!(data_home(), blocked, "现在该用配置里那一枚");
    assert!(
        data_home_fallback_notice().is_none(),
        "重新解析过一轮，那句回落该跟着作废"
    );
}

/// 迁移失败时 core 会把数据根**钉回**旧目录（[`force_data_home`]）。钉死之后生效的
/// 就是那一枚，之前那句"回落到程序目录"不再描述本进程 —— 屏上念一句过期的降级，
/// 比念不出降级更容易把人引到错的目录上去找库。
#[test]
fn pinning_the_data_home_retires_the_fallback_notice() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_pinned");
    set_app_dir(app.path());
    let blocked = app.path().join("pinnable_home");
    std::fs::write(&blocked, b"not a directory").unwrap();
    std::fs::write(
        app.path().join("config.ini"),
        format!("[paths]\ndata_home = {}\n", blocked.display()),
    )
    .unwrap();
    assert_eq!(data_home(), app.path(), "先让它回落到程序目录");
    assert!(
        data_home_fallback_notice().is_some(),
        "回落得先留下一句，这条才有东西可作废"
    );

    let pinned = app.path().join("old_home");
    force_data_home(&pinned);
    assert_eq!(data_home(), pinned, "钉死的那一枚要生效");
    assert!(
        data_home_fallback_notice().is_none(),
        "钉死之后不许再念那句回落"
    );
}

/// 换 app_dir 不是原子操作：先切目录、再清 data_home 缓存。另一个线程若刚好用旧
/// app_dir（哨兵）解析了一次并在清缓存之后写回，旧实现会把那份目录当成新 app_dir 的
/// 数据根。2026-12-21 实测 CLI `the_stats_command_refuses_a_reading_it_cannot_finish`
/// 随机读到哨兵下残留的库（打印全 0，或 open_rw 报 file is not a database + 哨兵路径）。
/// 缓存必须记住自己是按哪个 app_dir 解析的，对不上就重新解析。
#[test]
fn data_home_cache_resolved_for_an_old_app_dir_does_not_leak_into_the_new_one() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_stale_key");
    let custom = app.path().join("custom_home");
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::write(
        app.path().join("config.ini"),
        format!("[paths]\ndata_home = {}\n", custom.display()),
    )
    .unwrap();
    // 模拟并发读者在 set_app_dir 清完缓存之后，用旧的哨兵 app_dir 写回解析结果。
    let stale_app = test_scratch_app_dir();
    *data_home_cache().lock().unwrap() = Some(DataHomeCache {
        app: stale_app.clone(),
        dir: stale_app,
    });
    assert_eq!(
        data_home(),
        custom,
        "按旧 app_dir 写回的缓存不能当成当前 app_dir 的数据根"
    );
}

/// 与 data_home 缓存同一条竞态：旧 app_dir 的解析者写回的「配置读不出来/数据目录不可用」
/// 回落提示，不能念给刚切过去、配置完全正常的新 app_dir。
#[test]
fn a_fallback_notice_resolved_for_an_old_app_dir_does_not_leak_into_the_new_one() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("home_stale_notice");
    let custom = app.path().join("custom_home");
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::write(
        app.path().join("config.ini"),
        format!("[paths]\ndata_home = {}\n", custom.display()),
    )
    .unwrap();
    let stale_app = test_scratch_app_dir();
    *data_home_fallback_slot().lock().unwrap() = Some(DataHomeFallback {
        app: stale_app,
        note: "旧哨兵的回落提示".to_string(),
    });
    assert_eq!(data_home(), custom);
    assert!(
        data_home_fallback_notice().is_none(),
        "新 app_dir 的数据目录正常，旧 app_dir 的回落提示不能漏出来"
    );
}

/// 两处插件目录的归属：内置跟程序目录，用户装的跟数据目录，运行时数据在数据目录的 `state/` 下。
///
/// 这不是审美问题，是三条后果：
/// · 用户插件落在程序目录 ⇒ 安装版写 Program Files 要管理员权限、升级会清掉它、备份扫不到；
/// · 内置模块落在数据目录 ⇒ 重装程序不会恢复它，而它是程序的一部分；
/// · 用户插件必须在 `data_home()/data/` **里面** ⇒ 搬家逻辑只走 `data` 与 `backup` 两棵子树，
///   放在 `data_home` 根下要么被落在旧目录，要么直接把「更改数据文件夹」挡死
///   （与 [`screenshots_dir`] 同一条理由，那条已有用例钉着）。
/// 换数据目录时内置不跟着走：那一处仍是程序目录下面的 `plugins/builtin/`。
/// 配置里的目录展开：普通相对路径以程序目录为基准；`C:foo`/`\foo` 带盘符或根，
/// `Path::join` 会把基准整段替换掉，必须先按盘根补齐（否则落点随 CWD/机器变）。
#[test]
fn configured_dirs_with_a_prefix_do_not_replace_the_app_dir() {
    let app = Path::new(r"D:\Apps\FocusFlow");
    assert_eq!(expand_configured_dir("Data", app), app.join("Data"));
    if cfg!(windows) {
        assert_eq!(
            expand_configured_dir(r"E:\Focus", app),
            PathBuf::from(r"E:\Focus"),
            "绝对路径原样"
        );
        let drive_rel = expand_configured_dir("C:Focus", app);
        assert_eq!(drive_rel, PathBuf::from(r"C:\Focus"));
        assert!(drive_rel.is_absolute(), "盘符相对的路径不能原样交回去");
        assert_eq!(
            expand_configured_dir(r"\Focus", app),
            PathBuf::from(r"D:\Focus"),
            "根相对用程序目录所在盘的根"
        );
    }
}

#[test]
fn builtin_plugins_follow_the_app_dir_while_user_plugins_follow_the_data_dir() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("plugin_dirs");
    set_app_dir(app.path());
    assert_eq!(
        plugins_builtin_dir(),
        app.path().join("plugins").join("builtin")
    );
    assert_eq!(
        plugins_user_dir(),
        app.path().join("data").join("plugins"),
        "用户插件必须在 data/ 里面，否则「更改数据文件夹」扫不到它"
    );
    assert_eq!(plugins_dir(), app.path().join("plugins"));
    assert!(
        !plugins_dir().exists(),
        "旧目录不再被顺手建出来：P5 之后没有任何代码扫它，只作为历史路径留在文档里"
    );
    assert!(
        !plugins_builtin_dir().exists(),
        "内置目录也不在建目录的手上：安装版落在 Program Files 时这里写不进去，\
         而插件清单每秒扫一次，建不出的那句 warn 会变成刷不完的日志"
    );

    // 数据目录换走之后，内置留在程序目录、用户插件跟着搬
    let elsewhere = app.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(
        app.path().join("config.ini"),
        format!("[paths]\ndata_home = {}\n", elsewhere.display()),
    )
    .unwrap();
    set_app_dir(app.path());
    assert_eq!(
        plugins_builtin_dir(),
        app.path().join("plugins").join("builtin"),
        "内置是程序的一部分，不跟着数据目录搬"
    );
    assert_eq!(
        plugins_user_dir(),
        elsewhere.join("data").join("plugins"),
        "用户插件是用户数据，跟着 data_home 走"
    );
    assert!(
        plugins_user_dir().is_dir(),
        "取用时该已经把目录建好（用户往里放 .lua 才有地方）"
    );
}

/// 插件的私有数据目录：一处一个子目录，名字不合法时不许跑到别处去。
///
/// `state/` 与插件包（`plugins/`）分居两处是刻意的：内容哈希只扫包，运行时文件不会被
/// 算进去，卸载插件也不会顺手删掉数据。
/// 名字那一格是这条路径上唯一可能被外部字符串喂到的地方（store 的键、config.ini 里
/// 手改过的 `disabled` 项都会往这儿流），一个 `../` 就能从"自己的目录"走到"别人的授权"。
#[test]
fn the_plugin_state_dir_is_one_per_stem_and_cannot_walk_out() {
    let _lock = test_app_dir_lock();
    let app = test_app_dir("state_dir");
    set_app_dir(app.path());
    let root = plugins_state_dir();

    let mine = plugin_state_dir("mytool");
    assert_eq!(mine, root.join("mytool"));
    assert!(mine.is_dir(), "取用时该已经把目录建好");
    // 读的一侧不 mkdir：`plugin_state_path` 只算位置。少了这一分，插件页每刷一次就给
    // 每个从不存东西的插件造出一格空目录（在真程序里现量到 5 个空目录、0 个文件）。
    let quiet = plugin_state_path("quiet");
    assert_eq!(quiet, root.join("quiet"), "两处算的必须是同一格");
    assert!(!quiet.exists(), "只是算了一下位置，目录不该被建出来");
    assert_eq!(plugin_state_dir("quiet"), quiet, "落盘那一侧才建");
    assert!(quiet.is_dir(), "落盘那一侧确实把目录建出来了");
    assert_eq!(
        plugin_state_dir("mytool"),
        mine,
        "同一个名字每次算出来是同一处"
    );
    assert_ne!(plugin_state_dir("other"), mine, "两个插件不共享一个目录");

    // 越界的名字不落盘、只出声，交回去的路径就是 state/ 那一格本身（不是某个插件的目录）。
    // `C:evil` 与 `.` 是同一族的另外两个口子：前者带 Windows 盘符前缀，join 会整段替换
    // 基路径；后者会算回 `state/` 根。两者都必须交回根、并点名。
    for evil in [
        "../grants",
        "..\\x",
        "a/b",
        "..",
        ".",
        "C:evil",
        "",
        "tail.",
        "tail ",
    ] {
        let (got, logs) = crate::logger::capture_logs(|| plugin_state_dir(evil));
        assert_eq!(
            got, root,
            "越界的名字 {evil} 不该给出一个像样插件目录的路径"
        );
        assert!(
            logs.iter()
                .any(|l| l.contains("不合法") && l.contains(evil)),
            "越界的名字要点名是哪个、并出声（静默给一个能用的路径等于让它下次真写进去）: {logs:?}"
        );
    }

    // Windows 会把结尾的点和空格吞掉，并把大小写当同一格：两个不同的 stem 可能落到
    // 同一个状态目录（`p..lua` 的 stem 是 `p.`）。扫描判重必须按这个键算。
    assert_eq!(
        state_stem_collision_key("p."),
        state_stem_collision_key("p"),
        "结尾的点会被 Windows 吞掉，两个名字是同一格目录"
    );
    assert_eq!(
        state_stem_collision_key("Stats_Overview"),
        state_stem_collision_key("stats_overview"),
        "文件系统不区分大小写"
    );
    assert_ne!(
        state_stem_collision_key("mine"),
        state_stem_collision_key("other")
    );
}

/// 年度库名只认 1000..=9999：四位数字里的 `0000`/`0999` 不是年份，不能被统计、
/// 迁移、备份当成真年份库去打开（陌生文件恰好叫这个名字时，面板会长期报读不全）。
#[test]
fn year_db_names_are_limited_to_four_digit_years() {
    use std::path::Path as P;
    assert_eq!(is_year_db_file(P::new("focusflow_2026.db")), Some(2026));
    assert_eq!(
        is_year_db_file(P::new(r"C:\data\focusflow_1969.db")),
        Some(1969),
        "跨年归档会生产 1970 之前的真实年份库"
    );
    assert_eq!(is_year_db_file(P::new("focusflow_1000.db")), Some(1000));
    assert_eq!(is_year_db_file(P::new("focusflow_9999.db")), Some(9999));
    for bad in [
        "focusflow_0000.db",
        "focusflow_0999.db",
        "focusflow_202.db",
        "focusflow_20266.db",
        "focusflow_2026.db-wal",
        "focusflow_2026.DB",
        "FocusFlow_2026.db",
    ] {
        assert_eq!(is_year_db_file(P::new(bad)), None, "{bad} 不该被认成年度库");
    }
}

/// `test_app_dir()` 自己就握着串行锁：调用方忘了 `test_app_dir_lock()`，两个用例的
/// 「切目录 → 建库 → 读库 → 删目录」也不会交错。
///
/// 这条钉的是 2026-12-09 实测过的一次 5% 概率假红：一个**已经拿锁**的用例在
/// `init_db` 与读库之间，被另一个切目录的用例换掉了全局 `app_dir`，于是读到的是刚
/// 建出来、还没建表的空库（`no such table: clipboard_items`）。串行由 `TestAppDir`
/// 自己保证之后，这一类"忘记拿锁"的串台从结构上不可能再发生。
///
/// ⚠ 这条**故意不拿锁**（子线程直接调 `test_app_dir` 看它会不会等）。门禁的
/// `audit_app_dir_lock.mjs` 按名字把它列进 `SELF_LOCK_TESTS`：拿了锁反而测不到这条。
#[test]
fn test_app_dir_serializes_without_an_explicit_lock() {
    use std::sync::mpsc;
    use std::time::Duration;

    let outer = test_app_dir("serialize_outer");
    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        // 故意不拿 test_app_dir_lock()：能不能进来全靠 test_app_dir 自己那把锁。
        let inner = test_app_dir("serialize_inner");
        let name = inner
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _ = tx.send(name);
        drop(inner);
    });

    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "上一个 TestAppDir 还没放手，第二个用例就换了全局 app_dir"
    );
    drop(outer);
    let name = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("上一个用例放手之后，第二个该能进去");
    assert!(
        name.starts_with("ff_serialize_inner_"),
        "进去的是另一个目录：{name}"
    );
    waiter.join().unwrap();
}
