use super::*;
use std::sync::Arc;

/// 落盘失败要留下那句能给人看的原因，落成之后要把它清掉。
///
/// 为什么值得单独钉：`set_config` 那条命令**永远返回 Ok** —— 真正写盘的是 300ms
/// 之后的去抖线程，命令返回时盘上还没动过。所以"设置写好了"在界面上从来不是证据，
/// 这条记录是设置页唯一拿得到的东西。以前失败只有 `tracing::error!` 一行，
/// 用户改完一切看着都对、重启后全部回到旧值。
///
/// 夹具是本仓那一族的常用造法：把目标位置换成**同名目录**，rename 必然失败。
#[test]
fn a_failed_save_leaves_the_reason_the_settings_page_shows() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_save_err");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.last_save_error(), None, "还没试过盘，不该有话");

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let err = cfg
        .save()
        .expect_err("config.ini 的位置上是一个目录，落盘应当失败");
    let shown = cfg.last_save_error().expect("失败必须留下给人看的那一句");
    assert!(
        !shown.trim().is_empty(),
        "留了个空字符串等于什么都没留（OS 原因: {err}）"
    );

    // 障碍清掉之后落成功了 ⇒ 那句话必须跟着消失，否则红字会一辈子挂在设置页上
    std::fs::remove_dir_all(&path).unwrap();
    cfg.save().expect("目录挪走之后应当写得出去");
    assert_eq!(
        cfg.last_save_error(),
        None,
        "落成了还留着失败原因＝界面永远红着"
    );
}

/// 截图热键整组收回到 shift+f1/f2/f3：两种旧默认都迁、自定义值原样保留。
///
/// 三件事必须同时成立：新装直接拿到新默认（`snip_pin = shift+f2`）、老装里仍是旧默认的
/// 自动跟着改并被 `save()` 落盘、用户改过的键位不被覆盖（把迁移条件写宽就会冲掉自定义值）。
#[test]
fn snip_hotkeys_migrate_from_the_old_defaults() {
    let _lock = crate::paths::test_app_dir_lock();

    // 场景 A：很早的默认（shift+f1 / shift+f2，没有 snip_pin）。
    // snip 保持 shift+f1；snip_annotate 必须从 shift+f2 挪到 shift+f3（否则和 pin 撞）；
    // snip_pin 拿默认 shift+f2。
    let app = crate::paths::test_app_dir("cfg_snip_migrate_old");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[hotkey]\nsnip = shift+f1\nsnip_annotate = shift+f2\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.get("hotkey", "snip"), "shift+f1", "snip 不该被动");
    assert_eq!(
        cfg.get("hotkey", "snip_annotate"),
        "shift+f3",
        "很旧的 snip_annotate=shift+f2 应挪到 shift+f3"
    );
    assert_eq!(
        cfg.get("hotkey", "snip_pin"),
        "shift+f2",
        "新装应拿到并贴图默认 shift+f2"
    );
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.contains("shift+f3"),
        "迁移只改了内存、没落盘: {on_disk}"
    );

    // 场景 B：中间版默认（ctrl+f1 / ctrl+f2 / ctrl+f3）→ 全部收回 shift。
    let app2 = crate::paths::test_app_dir("cfg_snip_migrate_ctrl");
    let path2 = app2.path().join("config.ini");
    std::fs::write(
        &path2,
        "[hotkey]\nsnip = ctrl+f1\nsnip_pin = ctrl+f2\nsnip_annotate = ctrl+f3\n",
    )
    .unwrap();
    let cfg2 = FocusFlowConfig::load(&path2).unwrap();
    assert_eq!(cfg2.get("hotkey", "snip"), "shift+f1", "中间版 snip 没收回");
    assert_eq!(
        cfg2.get("hotkey", "snip_pin"),
        "shift+f2",
        "中间版 snip_pin 没收回"
    );
    assert_eq!(
        cfg2.get("hotkey", "snip_annotate"),
        "shift+f3",
        "中间版 snip_annotate 没收回"
    );

    // 场景 C：自定义值不许动（alt+q / alt+w 不命中任何旧默认）。
    let app3 = crate::paths::test_app_dir("cfg_snip_migrate_custom");
    let path3 = app3.path().join("config.ini");
    std::fs::write(&path3, "[hotkey]\nsnip = alt+q\nsnip_annotate = alt+w\n").unwrap();
    let cfg3 = FocusFlowConfig::load(&path3).unwrap();
    assert_eq!(
        cfg3.get("hotkey", "snip"),
        "alt+q",
        "自定义 snip 被迁移冲掉了"
    );
    assert_eq!(
        cfg3.get("hotkey", "snip_annotate"),
        "alt+w",
        "自定义 snip_annotate 被迁移冲掉了"
    );
}

/// `set_now` 交回的是"文件真拿到这个值没有"，而 `set()` 问不出来（它恒回 `Ok`）。
///
/// 夹具与上面那条同一族：把目标位置换成**同名目录**，rename 必然失败。三条腿各盯一件事：
/// 落不了盘必须回错误、那一句不许是空串（空串到界面上等于什么都没说）、
/// 障碍清掉之后同一句调用要成功**并且文件里读得到新值** —— 只断"回 `Ok`"的判据
/// 盯不住"内存改了而盘上没动"那一半，而那一半正是这处缺陷的病状。
#[test]
fn set_now_reports_whether_the_file_got_the_value() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_set_now");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let err = cfg
        .set_now("gui", "theme", "light")
        .expect_err("config.ini 的位置上是一个目录，set_now 不许回 Ok");
    assert!(
        !err.trim().is_empty(),
        "回了错误但那是个空串，屏上拿它拼不出话（OS 原因: {err}）"
    );

    std::fs::remove_dir_all(&path).unwrap();
    cfg.set_now("gui", "theme", "light")
        .expect("障碍挪走之后同一句调用应当成功");
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.contains("light"),
        "set_now 说成功了，文件里却读不到那个新值（屏上从此以为改完了）: {on_disk}"
    );
}

/// 迟到的保存不许把已经删掉的目录凭空建回来。
///
/// 写点原先是 `create_dir_all(parent).ok()`，于是"目录被删了之后才落地的那一次保存"
/// 会把它复活成一个只装 `config.ini` 的空壳，而 `atomic_write` 照样报成功 ——
/// 产品上这正是"换目录留档 / 拔掉移动盘后手工清理过"那些路径上凭空多出来的目录，
/// 测试上则是每跑一次全套留一个 `%TEMP%` 目录（本仓的泄漏判据要求跑完回到跑前状态）。
#[test]
fn a_late_save_does_not_resurrect_a_deleted_directory() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_no_resurrect");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    // 正向腿：目录还在 ⇒ 照常落地，且成功后不许留着失败原因
    cfg.set_local("gui", "theme", "light");
    cfg.save().expect("目录还在时这一次就该写成");
    assert!(
        cfg.last_save_error().is_none(),
        "落成了还留着原因＝界面永远红着"
    );

    // 目录没了 ⇒ 这次不能报成功，也不能把目录变回来
    std::fs::remove_dir_all(app.path()).expect("先把目录删掉");
    let err = cfg.save().expect_err("父目录已经不在了，这一次不能算写成");
    assert!(
        err.to_string().contains("配置目录不存在"),
        "要说是哪个目录不在了: {err}"
    );
    assert!(
        !app.path().exists(),
        "一次失败的保存不该把删掉的目录建回来: {}",
        app.path().display()
    );
    assert!(
        cfg.last_save_error().is_some(),
        "失败要留下设置页能看见的那一句"
    );
}

/// 保存线程死了这条路径也必须留痕：那条路上**不会再有一次 save**，
/// 只靠 `save()` 里的记录等于什么都没记。
#[test]
fn the_dead_saver_path_records_its_own_reason() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_saver_dead");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.record_save_error("配置保存线程不可用：本次运行的设置改动不会落盘（重启程序可恢复）");
    let shown = cfg.last_save_error().expect("这一条路径也要有话");
    assert!(
        shown.contains("不会落盘"),
        "要说清后果，不只是「出错了」: {shown}"
    );
}

#[test]
fn defaults_and_overrides() {
    let dir = std::env::temp_dir().join("ff_rs_cfg_test");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\nactive_refresh_interval = 5\n").unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    // 覆盖值
    assert_eq!(cfg.get("gui", "theme"), "dark");
    assert_eq!(cfg.get_int("gui", "active_refresh_interval", 0), 5);
    // 默认值补齐
    assert!(cfg.get_bool("listener", "ignore_key_repeat", false));
    assert_eq!(cfg.get("hotkey", "toggle_window"), "ctrl+shift+f");
    assert_eq!(cfg.get_int("pomodoro", "work_minutes", 0), 25);
    // 「代码在读、但默认值里没有」的键必须也能在这里看到：它们在界面上是
    // 真开关，藏在 config.ini 里不可发现就是文档缺失（floating_metric 之前
    // 就是这种状态，UI 里那个口径切换只有会改文件的人才用得到）。
    assert_eq!(cfg.get("gui", "floating_metric"), "times");
    // R-05：`[database] backup_disabled_plugins` 已退场 —— 默认值里没有它，
    // 旧文件里的那一行仍被读进 map（未知键回写保留），但不再影响备份。
    assert_eq!(cfg.get("database", "backup_disabled_plugins"), "");
    assert!(cfg.get_bool("device_stats", "enabled", false));
    // 截图期间藏满悬浮窗是默认口径（关掉它才回到旧观感），这一行必须在文件里看得见
    assert!(cfg.get_bool("snip", "hide_floating", false));

    let _ = Arc::new(());
    std::fs::remove_dir_all(&dir).ok();
}

/// 程序运行期间用户手改 config.ini 的那一行，绝不能被下一次落盘盖掉。
///
/// `[scheduler] allow_extra`、`[stats] cpm_window`、`[database] flush_interval`、
/// `[gui] floating_metric`、`[pomodoro] *` 都还没有界面入口，
/// 手改文件是唯一写法，而程序是常驻后台的
/// ⇒ 他永远是在"运行中"改的。旧写法对"文件与内存都有这个键"一律写内存值（启动时
/// 那份快照），退出前的强制 save 就把那一行还原了，一行日志都没有 ——
/// `app_stats.rs`/`stats.rs` 注释里"改文件立刻生效"因此从来没成立过。
/// （`[app_stats] exclude`、`[device_stats] enabled` 这几个从前也在名单里，现在设置页能改了；
/// `[rest] *` 的老五格按 `DEPRECATED_CONFIG` 清掉，但 `enabled` / `after_minutes` /
/// `break_gap_minutes` 是正式键，手改仍会被采纳。这条用例保护的仍然是"任何手改的行都不许被盖掉"。）
#[test]
fn an_external_edit_survives_the_next_save() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_edit");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[app_stats]\nexclude = psafe.exe\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.get("app_stats", "exclude"), "psafe.exe");

    // 程序还在跑，用户用记事本又加了一个密码管理器
    std::fs::write(&path, "[app_stats]\nexclude = psafe.exe, keepass.exe\n").unwrap();
    cfg.save().unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("exclude = psafe.exe, keepass.exe"),
        "运行期手改的那一行被启动时的值盖掉了: {text}"
    );
    // 内存也必须跟上：热路径读的是 `values`，只改文件的话"每次判定现读"的那批键
    // 这一轮还是旧值（而 `load_config` 那边的注释承诺的是立刻生效）。
    assert_eq!(
        cfg.get("app_stats", "exclude"),
        "psafe.exe, keepass.exe",
        "采纳只落到文件、没落到内存 ⇒ 两份真相"
    );
}

/// 运行中从 config.ini 删掉一行也是一次外部修改：内置键回默认值，运行期自定义键消失。
///
/// 旧实现只遍历盘上仍存在的键，被删的键从内存快照里原样追加回去 —— 用户既不能靠删行
/// 恢复默认，也无法撤销自己手加的自定义项。
#[test]
fn an_external_delete_restores_defaults_and_drops_deleted_custom_keys() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_delete");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[gui]\ntheme = dark\n[floating]\npos_x = 12\nwidth = 90\n[scheduler]\nallow_extra = foo.exe\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.get("gui", "theme"), "dark");
    assert_eq!(cfg.get("floating", "pos_x"), "12");
    assert_eq!(cfg.get("scheduler", "allow_extra"), "foo.exe");

    // 外部编辑器删掉 theme、pos_x、allow_extra；width 仍留在盘上，必须原样保留。
    std::fs::write(
        &path,
        "[database]\nflush_interval = 15\n[floating]\nwidth = 90\n",
    )
    .unwrap();
    cfg.save().unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        cfg.get("gui", "theme"),
        "light",
        "删掉改过的主题行应恢复内置默认值"
    );
    assert!(
        text.contains("theme = light"),
        "文件里应落回默认主题: {text}"
    );
    assert!(!text.contains("theme = dark"), "旧值不许被追加回来: {text}");
    assert!(!text.contains("pos_x"), "删掉的运行期键不许写回: {text}");
    assert!(!cfg.has_key("floating", "pos_x"), "内存里也要删掉 pos_x");
    assert_eq!(cfg.get("floating", "width"), "90");
    assert!(
        text.contains("width = 90"),
        "盘上仍有的自定义键要保留: {text}"
    );
    assert!(
        !cfg.has_key("scheduler", "allow_extra"),
        "内存里也要撤销 allow_extra"
    );
    assert!(
        !text.contains("allow_extra"),
        "删掉的自定义键不许写回: {text}"
    );
    assert_eq!(cfg.get("database", "flush_interval"), "15");
}

/// 外部删除同一项时，本进程还没落盘的设置必须继续赢，不能被"恢复默认"盖掉。
#[test]
fn an_external_delete_cannot_overwrite_a_pending_write_while_other_deletions_apply() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_delete_pending");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[gui]\ntheme = dark\n[scheduler]\nallow_extra = foo.exe\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.set_local("gui", "theme", "solarized");

    // 外部把两行都删了（只剩 database 一节）。待写的 theme 仍应落成 solarized；
    // 没有待写的 allow_extra 则按删除采纳。
    std::fs::write(&path, "[database]\nflush_interval = 17\n").unwrap();
    cfg.save().unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(cfg.get("gui", "theme"), "solarized");
    assert!(text.contains("theme = solarized"), "待写的值必须赢: {text}");
    assert!(
        !text.contains("theme = light"),
        "不能用默认值盖掉待写值: {text}"
    );
    assert!(
        !text.contains("allow_extra"),
        "没有待写的自定义键应随删除消失: {text}"
    );
    assert!(!cfg.has_key("scheduler", "allow_extra"));
    assert_eq!(cfg.get("database", "flush_interval"), "17");
}

/// 反面对照（这一半才是这条修改真正的风险）：UI 刚改、还没落盘的键必须继续赢。
///
/// 上一场修过"两个并发 save 让设置静默丢失"，如果这里让文件上的旧值赢，
/// 那个形状就回来了 —— 所以判据是"差异是谁改的"，不是"谁在文件上"。
#[test]
fn a_pending_ui_write_beats_a_stale_disk_value() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_race");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    // 用户在设置页把主题改成 light（去抖还没落盘），同一时刻文件又被外部改成别的值
    cfg.set_local("gui", "theme", "light");
    std::fs::write(&path, "[gui]\ntheme = solarized\n").unwrap();
    cfg.save().unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("theme = light"),
        "本进程刚做的设置被文件里的旧值顶掉了: {text}"
    );
    assert_eq!(cfg.get("gui", "theme"), "light");
}

/// 落盘成功之后"待写"集合要清空：否则那个键一辈子不再接受外部改动
/// （UI 改过一次主题之后，用户就再也改不动这一行了）。
#[test]
fn the_pending_set_clears_after_a_successful_save() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_after_save");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    cfg.set_local("gui", "theme", "light");
    cfg.save().unwrap();
    assert_eq!(cfg.get("gui", "theme"), "light");

    // 这次改动已经在文件上了 ⇒ 之后的差异只能来自外部
    std::fs::write(&path, "[gui]\ntheme = solarized\n").unwrap();
    cfg.save().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("theme = solarized"),
        "已落盘的键此后再被外部改动应当采纳，而不是永久停在 UI 那次值: {text}"
    );
    assert_eq!(cfg.get("gui", "theme"), "solarized");
}

/// 留档只留第一份：改前的原貌一旦留下，后面每次保存都不许再盖它。
#[test]
fn the_first_backup_survives_later_saves() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_bak_first_wins");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let bak = path.with_file_name("config.ini.bak");
    let cfg = FocusFlowConfig::load(&path).unwrap();

    cfg.set_local("gui", "theme", "light");
    cfg.save().unwrap();
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        "[gui]\ntheme = dark\n",
        "第一次逐行重写之前，必须把改前的原貌留在 .bak"
    );

    // 中间态（上一次写出去的内容）绝不能顶掉那份原貌
    std::fs::write(&path, "[gui]\ntheme = solarized\n").unwrap();
    cfg.save().unwrap();
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        "[gui]\ntheme = dark\n",
        "只留第一份：第二次保存不许把原貌盖成中间态"
    );
}

/// 整份配置读不出来 ⇒ 本次跑默认值，而这份降级必须留一句**能上屏**的话。
///
/// 旧形状里这条路径只有 `tracing::error!` 一行，屏上零信号；而默认值里
/// `[hotkey] enabled` 是关的，用户看到的全部症状就是"截图热键按了没反应"，
/// 既不知道自己的配置没生效，也不知道原文件被保留成了什么名字。
/// 探针：把 `corrupt_note = Some(...)` 那两行摘掉 ⇒ 这条红在"要留下那句能上屏的话"。
#[test]
fn a_config_that_cannot_be_read_leaves_a_notice_the_screen_can_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_corrupt_note");
    let path = app.path().join("config.ini");
    // 非 UTF-8 的四个字节：`read_to_string` 在这一份上直接失败（编码损坏同形）
    std::fs::write(&path, [0xFFu8, 0xFE, 0xFF, 0xC0]).unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    let note = cfg
        .corrupt_note()
        .expect("读不出配置这件事不能只留在日志里");
    assert!(note.contains("默认值"), "要说清本次按什么跑: {note}");
    let kept = std::fs::read_dir(app.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.starts_with("config.ini.corrupt-"))
        .expect("原文件该被改名保留下来");
    assert!(
        note.contains(&kept),
        "那句要指向保留下来的文件名: {note} 里没有 {kept}"
    );

    // 读得出来那一种不许挂着这句：否则屏上永远念着一句不属于本次的降级。
    let good = app.path().join("good.ini");
    std::fs::write(&good, "[gui]\ntheme = dark\n").unwrap();
    assert!(
        FocusFlowConfig::load(&good)
            .unwrap()
            .corrupt_note()
            .is_none(),
        "配置正常读出来时不该有那句"
    );
}

/// 配置文件这一刻打不开时，不许当成「还没有配置」。
///
/// 这一支要留下 `.corrupt-` 的保留机会与 `corrupt_note()`（唯一能上屏那句）；
/// 折成"没有配置"就只剩"本进程跑默认值"——默认里 `[app_stats] exclude` 是空，
/// 隐私保险丝一个会话内失效。夹具用别的程序独占打开（share=0）；真正的 stat 失败
/// 走同一个分支，源码形状由 `the_config_loader_does_not_ask_exists` 钉住。
#[test]
#[cfg(windows)]
fn a_config_whose_presence_cannot_be_told_is_not_read_as_no_config_yet() {
    use std::os::windows::fs::OpenOptionsExt;

    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_presence_unknown");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[app_stats]\nexclude = secret.exe\n").unwrap();
    // 别的程序握着它（share=0）：`File::open` 报 os error 32，取不到句柄。
    // 「问不出来」不是「还没有配置」——旧写法 `path.exists()` 在这一刻回 true，
    // 但 `File::open` 失败；而我们要钉的是"没有 `.corrupt-` 保留与那句能上屏的话"。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("先占住这份配置");
    let cfg = FocusFlowConfig::load(&path).unwrap();
    let note = cfg
        .corrupt_note()
        .expect("问不出来不等于「还没有配置」：这一轮降级必须有能上屏的一句话");
    assert!(note.contains("默认值"), "要说清本次按什么跑: {note}");
    drop(held);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap_or_default()
            .contains("secret.exe"),
        "被占住的那一份不该被默认值盖掉"
    );
}

/// 加载那一步不许再问 `path.exists()`。
///
/// `exists()` 把 stat 的任何一次失败折成"没有"，于是整段读取被跳过、本进程跑默认值，
/// 而 `.corrupt-` 保留与 `corrupt_note()` 这两件"为什么降级"的交代也一起不发生。
/// 判据是源码形状：这一支必须走三态尺子 `probe_open`。
#[test]
fn the_config_loader_does_not_ask_exists() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let at = src.find("pub fn load(").expect("load 不见了");
    let end = src[at..]
        .find("\n    /// 保存当前配置到文件")
        .map(|n| at + n)
        .unwrap_or(src.len());
    let body = &src[at..end];
    assert!(
        !body.contains(".exists()"),
        "load 又折回 exists()：stat 一失败就会把「问不出来」念成「还没有配置」"
    );
    assert!(
        body.contains("probe_open("),
        "「有没有配置文件」这一问要走三态尺子"
    );
}

/// `.bak` 这个名字被**目录**占住时，这份原貌其实没留下来 —— 必须出声。
///
/// 旧写法是 `if bak.exists() { return }` 再 `fs::write`：那条路上"名字被占着"与
/// "留档真的在"长成同一个样子，安静返回等于让人以为最坏情况还有退路。改成
/// `create_new` 之后占位那一支分得出来。
/// ⚠ 实测（本机 Windows）：名字是目录时 `create_new` 报的是 **os error 5 拒绝访问**，
/// 不是 `AlreadyExists`；`AlreadyExists` 走的是"已存在但不是文件/问不出"那两支。
/// 所以断言按两支共用的前缀「配置留档」，不锁某一句措辞。
/// 探针：把 `create_new` 换回 `exists()` + `fs::write` ⇒ 这条红（旧写法安静返回，
/// 一行都不出声），而"只留第一份"那条照样绿 —— 区分度全在出声这一臂上。
#[test]
fn an_occupied_backup_name_is_reported_instead_of_silently_skipped() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_bak_name_taken");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let bak = path.with_file_name("config.ini.bak");
    std::fs::create_dir_all(&bak).expect("用目录占住留档的名字");

    let ((), logs) = crate::logger::capture_logs(|| {
        let cfg = FocusFlowConfig::load(&path).unwrap();
        cfg.set_local("gui", "theme", "light");
        cfg.save().unwrap();
    });
    let text = logs.join("\n");
    assert!(
        text.contains("配置留档"),
        "留档没做成不该安静，实得: {text}"
    );
    assert!(bak.is_dir(), "不该去动占着名字的那个目录");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("theme = light"),
        "留档没做成不许顺手把本次设置也弄丢"
    );
}

/// 快照取完之后才落进来的 `set()`：那次 save 写出去的是旧值，标记必须留下。
///
/// 真实竞态要卡在两个 clone 之间，单测里做不到；这里把"写出去的那份快照"
/// 直接交给收尾函数，代表 save 在 `set()` 之前取到的值。收尾若按名单一律摘掉，
/// 下一笔 save 会把文件里的 dark 当成外部改动采纳回来，用户在设置页选的 light
/// 静默回退 —— 重启后又变回去。
#[test]
fn a_set_that_landed_mid_save_keeps_its_pending_mark() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_mid_save_pending");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    cfg.set_local("gui", "theme", "light");
    let mut written: HashMap<String, HashMap<String, String>> = HashMap::new();
    written.insert(
        "gui".to_string(),
        HashMap::from([("theme".to_string(), "dark".to_string())]),
    );
    cfg.settle_pending_after_write(&written);

    cfg.save().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("theme = light"),
        "中途落下那一笔的待写标记被摘掉了，下一笔保存把盘上的旧值当外部改动采纳回来: {text}"
    );
    assert_eq!(cfg.get("gui", "theme"), "light");
}

/// 采纳在落地前必须再看一眼待写集合：`set()` 若落在"读盘后的 pending 快照"
/// 与"写内存"之间，盘上的旧值既不能盖掉用户刚写的新值，也不能被写进这次文件
/// （退出前那次强制 save 之后没有下一笔去抖保存替它补上）。
#[test]
fn an_adoption_cannot_overwrite_a_value_set_after_its_first_look() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_adopt_apply");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();

    cfg.set_local("gui", "theme", "light");
    let mut snapshot: HashMap<String, HashMap<String, String>> = HashMap::new();
    snapshot.insert(
        "gui".to_string(),
        HashMap::from([("theme".to_string(), "solarized".to_string())]),
    );
    let adopted = cfg.apply_adopted_changes(
        &mut snapshot,
        vec![(
            ("gui".to_string(), "theme".to_string()),
            Some("solarized".to_string()),
        )],
    );
    assert_eq!(
        cfg.get("gui", "theme"),
        "light",
        "盘上的旧值盖掉了刚设置的新值"
    );
    assert_eq!(
        snapshot
            .get("gui")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("light"),
        "这次文件仍会写出旧值，退出前那次强制 save 之后就没有下一笔了"
    );
    assert!(
        adopted.is_empty(),
        "这一项没有采纳，日志里不许列它: {adopted:?}"
    );
}

/// 采纳“外部删除”时也要在落地前重看待写集合：待写的键不能被删掉，其余删除照常生效。
#[test]
fn an_adoption_delete_cannot_remove_a_pending_write() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_adopt_delete_pending");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[gui]\ntheme = dark\n[scheduler]\nallow_extra = foo.exe\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.set_local("gui", "theme", "solarized");
    let mut snapshot: HashMap<String, HashMap<String, String>> = HashMap::new();
    snapshot.insert(
        "gui".to_string(),
        HashMap::from([("theme".to_string(), "solarized".to_string())]),
    );
    snapshot.insert(
        "scheduler".to_string(),
        HashMap::from([("allow_extra".to_string(), "foo.exe".to_string())]),
    );

    let adopted = cfg.apply_adopted_changes(
        &mut snapshot,
        vec![
            (("gui".to_string(), "theme".to_string()), None),
            (("scheduler".to_string(), "allow_extra".to_string()), None),
        ],
    );

    assert_eq!(
        cfg.get("gui", "theme"),
        "solarized",
        "待写的值不能被外部删除动作抹掉"
    );
    assert_eq!(
        snapshot
            .get("gui")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("solarized"),
        "这次要写出的快照也必须是待写值"
    );
    assert!(!cfg.has_key("scheduler", "allow_extra"));
    assert!(
        snapshot.get("scheduler").is_none_or(|m| m.is_empty()),
        "没有待写的自定义键应真正从写盘快照里删掉: {snapshot:?}"
    );
    assert_eq!(adopted, vec!["scheduler.allow_extra".to_string()]);
}

/// 竞态本身没法在用例里确定性复现（要 `set()` 正好落进 save 快照与写盘之间），
/// 所以钉语句顺序：新值和新值标记必须**在同一段值锁持有期内**写入。
/// 旧形态先放掉值锁再单独记标记，save 若在两者之间取快照，写出去的是旧值、
/// 收尾却按标记当它已落盘 —— 下一笔就把文件里的旧值采纳回来（本文件另外两条
/// 用例分别钉住了收尾与采纳那一半，这条钉的是窗口本身不回来）。
#[test]
fn a_local_set_keeps_the_value_lock_through_the_pending_mark() {
    // 换行先统一：CRLF 检出时 `"\n    }\n"` 切不出函数体（与 `main.rs` 那批源码守卫同一条口径）。
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod.find("fn set_local(").expect("set_local 不见了");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n    }\n").expect("函数体切不出来")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let values_at = code.find("self.values.lock()").expect("这一处没拿值锁");
    let pending_at = code
        .find("self.pending_writes.lock()")
        .expect("这一处没拿待写锁");
    assert!(
        values_at < pending_at,
        "锁序必须是 values → pending（save 侧同向）"
    );
    let between = &code[values_at..pending_at];
    assert!(
        !between.contains('}'),
        "值锁在记下待写标记之前就放了：save 会在两者之间看到新值却没有标记"
    );
    assert!(
        !between.contains(".clone()"),
        "值锁只 clone 了一份就放掉：标记落下之前 save 仍能取到不一致的两半"
    );
    assert!(
        !between.contains("drop("),
        "值锁在记下待写标记之前就被显式放掉了：save 仍能取到不一致的两半"
    );
    assert!(
        code[pending_at..].contains("pending.insert"),
        "待写标记没有写进集合"
    );
}

/// 废弃键不采纳：`load()` 刻意把它们清掉，采纳等于让它们复活。
#[test]
fn a_deprecated_key_on_disk_is_not_adopted() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_ext_deprecated");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[stats]\ntoday_count_cache_ttl = 999\n[snip]\nloupe = true\nhide_floating = true\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.save().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("today_count_cache_ttl") && !text.contains("loupe"),
        "废弃键被采纳回内存又写回文件了: {text}"
    );
    assert!(
        text.contains("hide_floating = true"),
        "同一节的活跃配置被误删了: {text}"
    );
}

/// `[rest]` 重建为三键后：老五格清掉，`enabled` 与两个新键留下，别的节不许被牵连。
///
/// 这条守的是两件事同时成立：① 老文件里那五个没人读的键不会继续假装成开关；
/// ② 新三键所在的节**不能**被 `flush_section` 当成"整节废弃"收掉 —— 那正是只改
/// `DEPRECATED_CONFIG` 一半（把整节的键都列进去）时最容易犯的错。
#[test]
fn the_rest_section_keeps_only_the_three_live_keys() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_rest_section_pruned");
    let path = app.path().join("config.ini");
    std::fs::write(
        &path,
        "[rest]\nenabled = true\nwindow_minutes = 5\nkey_threshold = 20\ncooldown_minutes = 1\nrest_seconds = 30\ncheck_interval = 5\n[gui]\ntheme = dark\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.save().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(cfg.get("gui", "theme"), "dark", "别的节不许被牵连");
    assert_eq!(cfg.get("rest", "enabled"), "true", "老开关要继续沿用");
    assert_eq!(cfg.get("rest", "after_minutes"), "50", "新键要有默认值");
    assert_eq!(cfg.get("rest", "break_gap_minutes"), "5");
    assert!(
        text.contains("[rest]"),
        "三键所在的节头不许被整块收掉: {text}"
    );
    for key in [
        "window_minutes",
        "key_threshold",
        "cooldown_minutes",
        "rest_seconds",
        "check_interval",
    ] {
        assert!(!text.contains(key), "老键没被清掉: {key} 在\n{text}");
    }
    assert!(text.contains("after_minutes = 50"), "新键没落盘: {text}");
    assert!(text.contains("break_gap_minutes = 5"), "新键没落盘: {text}");
}

#[test]
fn runtime_keys_preserved_and_deprecated_removed() {
    // 模拟真实 config.ini：含运行时动态键（悬浮窗位置/尺寸）
    // 与已废弃键（today_count_cache_ttl）。
    let dir = std::env::temp_dir().join("ff_rs_cfg_prune_test");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("config.ini");
    std::fs::write(
        &path,
        "[stats]
today_count_cache_ttl = 10
         [floating]
pos_x = 1488
pos_y = 165
width = 90
height = 46
opacity = 0.5
         [gui]
theme = light
refresh_interval = 3
show_key_groups = false
font = hei
         [tray]
tooltip_interval = 5
         [pomodoro]
enabled = false
work_minutes = 45
         [pin]
renderer = webview
",
    )
    .unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();

    // 运行时合法键必须被保留（否则悬浮窗位置/尺寸无法持久化）
    assert_eq!(cfg.get_float("floating", "pos_x", f64::NAN), 1488.0);
    assert_eq!(cfg.get_float("floating", "pos_y", f64::NAN), 165.0);
    assert_eq!(cfg.get_float("floating", "width", f64::NAN), 90.0);
    assert_eq!(cfg.get_float("floating", "height", f64::NAN), 46.0);

    // 已废弃键应从内存移除
    assert!(cfg.get("stats", "today_count_cache_ttl").is_empty());
    // 「写进文件却全仓没人读」的假开关同族：读不到，也不许被回填
    for (section, key) in [
        ("floating", "opacity"),
        ("gui", "refresh_interval"),
        ("gui", "show_key_groups"),
        ("gui", "font"),
        ("tray", "tooltip_interval"),
        ("pomodoro", "enabled"),
        // 2026-10-28 收掉的那几行「屏上点得到、原生端没人读」：读不到，也不许被默认值回填
        ("gui", "full_refresh_interval"),
        ("gui", "unload_hidden"),
        ("gui", "unload_hidden_delay"),
        ("gui", "suspend_hidden"),
        ("gui", "floating_renderer"),
        ("gui", "default_period"),
        // 贴图那套"用哪个绘制器"的同族：旧前端删了，原生端只有一套，
        // 而它此前还天天写进新装的文件（值 = 已经不存在的 webview）
        ("pin", "renderer"),
    ] {
        assert!(
            cfg.get(section, key).is_empty(),
            "{section}.{key} 已无读点，必须被清掉"
        );
    }
    // 同前缀的活键不能被顺手带走：active_refresh_interval 是快照线程真的在读的那一行（设置页
    // 明面上也有它），work_minutes 是番茄钟真正生效的时长
    assert_eq!(cfg.get_int("pomodoro", "work_minutes", 0), 45);
    assert_eq!(cfg.get_int("gui", "active_refresh_interval", 0), 2);

    // 而且不能只清内存：load() 结尾无条件 save()，文件里也不该再留着它们
    let on_disk = std::fs::read_to_string(&path).unwrap();
    let dead: Vec<&str> = on_disk
        .lines()
        .map(str::trim)
        .filter(|l| {
            [
                "opacity",
                "refresh_interval",
                "tooltip_interval",
                "show_key_groups",
                "font",
                "today_count_cache_ttl",
                "renderer",
            ]
            .iter()
            .any(|k| l.starts_with(k))
        })
        .collect();
    assert!(dead.is_empty(), "回写的文件里还留着死键: {dead:?}");
    assert!(
        on_disk.contains("work_minutes = 45"),
        "活键必须照旧留在文件里: {on_disk}"
    );
    assert!(
        !on_disk.contains("[tray]"),
        "清空之后的 [tray] 节不该被回写"
    );
    assert!(
        !on_disk.contains("[pin]"),
        "清空之后的 [pin] 节不该被回写（贴图只剩一套绘制器）: {on_disk}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// BOM 不许吃掉第一个 section —— 吃掉之后还会被回写坐实成"配置没了"。
///
/// PowerShell 5.1 的 `>` / `Out-File`、记事本的"另存为 UTF-8"都会写 BOM，
/// 而 `[database]` 正好是本项目 config.ini 的第一个 section。
#[test]
fn utf8_bom_does_not_eat_the_first_section() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("cfg_bom");
    let path = dir.path().join("config.ini");
    std::fs::write(
        &path,
        "\u{feff}[database]\nmax_backups = 99\n[gui]\ntheme = dark\n",
    )
    .unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(
        cfg.get_int("database", "max_backups", 0),
        99,
        "BOM 之后第一个 section 的键必须读得到"
    );
    assert_eq!(cfg.get("gui", "theme"), "dark");
    // load() 结尾会 save() 一次：读不到就会被默认值覆盖回写进文件，
    // 所以这里查的是**文件**而不是内存 —— 用户下次打开看到的正是它。
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("max_backups = 99"),
        "用户配置不该被默认值盖掉:\n{after}"
    );
    assert!(
        !after.starts_with('\u{feff}'),
        "回写不必再把 BOM 带回去:\n{after}"
    );
}

/// 用户照提示语手加的行，必须活得过程序自己的每一次保存。
///
/// `save()` 写的是内存快照，而代码里到处是"去 config.ini 加一行"的提示
/// （`[scheduler] allow_extra` 就是 scheduler 拒绝启动某程序时给的话）。
#[test]
fn hand_added_keys_survive_program_saves() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("cfg_handedit");
    let path = dir.path().join("config.ini");
    std::fs::write(&path, "[stats]\ntoday_count_cache_ttl = 10\n").unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    // 关键在"启动之后"：程序已经在跑了，用户这才照提示语往文件里加一行
    // （另开一个 CLI 进程写文件是同一形状）。load 时见过的键本来就在内存里，
    // 验不到回填这条路。
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("[scheduler]\nallow_extra = mytool.exe\n");
    std::fs::write(&path, &text).unwrap();

    // 触发一次整文件重写。刻意不调 `set()`：它把信号发给**全局**去抖保存线程，
    // 那个线程在 300ms 后才写 `instance()` 的路径 —— 而 instance 的 app_dir
    // 可能是别的用例已经删掉的临时目录，写它等于把目录建回来（实测每个全量
    // 跑完 %TEMP% 多一个 ff_archive_*/config.ini）。
    cfg.save().unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("allow_extra = mytool.exe"),
        "手加的白名单不该被保存抹掉:\n{after}"
    );
    assert!(
        after.contains("theme = light"),
        "内存里已有的默认键照旧要写进去（证明文件真被重写过）:\n{after}"
    );
    assert!(
        !after.contains("today_count_cache_ttl"),
        "废弃键不该靠回填复活:\n{after}"
    );
}

/// save() 必须逐行重写：注释、空行、节序、未知键逐字保留，认识的键只换值、
/// 原位不动。旧实现（从快照整份重建）会把这条用例里的注释与节序全部抹掉 ——
/// 他文件里暂时还没有注释行（所以一直没咬到人），但"你去 config.ini 加一行"
/// 的提示语到处都是，注释与手写行迟早出现。
#[test]
fn save_preserves_comments_blank_lines_and_unknown_keys() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("cfg_comments");
    let path = dir.path().join("config.ini");
    std::fs::write(
        &path,
        concat!(
            "# 顶部的用户注释\n",
            "[listener]\n",
            "; 分号注释：滚轮节奏自己调过\n",
            "scroll_burst_window = 0.8\n",
            "mouse_enabled = true\n",
            "\n",
            "[custom]\n",
            "my_note = hello\n",
        ),
    )
    .unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    // 改一个值再保存。走 `set_local`（= `set()` 的前半步）：直接写 `values` 的话
    // 这次改动没进 `pending_writes`，`save()` 会把它当成"文件被外部改了"而把内存
    // 采纳回旧值 —— 那正是 `an_external_edit_survives_the_next_save` 要的行为。
    // 刻意不走完整 `set()`：它把信号发给全局去抖保存线程，
    // 那个线程写的是 instance() 的路径，不是这里的临时目录。
    cfg.set_local("listener", "scroll_burst_window", "0.25");
    cfg.save().unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("# 顶部的用户注释") && after.contains("; 分号注释：滚轮节奏自己调过"),
        "注释必须逐字活着:\n{after}"
    );
    assert!(
        after.contains("scroll_burst_window = 0.25") && !after.contains("= 0.8"),
        "认识的键要换成内存的新值:\n{after}"
    );
    assert!(
        after.contains("my_note = hello"),
        "内存不认识的键（整个 [custom] 节）必须原样保留:\n{after}"
    );
    let listener = after.find("[listener]").expect("listener 节头还在");
    let custom = after.find("[custom]").expect("custom 节头还在");
    assert!(listener < custom, "文件里原有的节序不许被重排:\n{after}");
    assert!(
        after.contains("mouse_enabled = true"),
        "同节没动过的键不许被新键挤掉:\n{after}"
    );
    assert!(
        after.contains("ignore_function_keys"),
        "快照里有、文件里没有的键要追加到节尾（证明确实重写过）:\n{after}"
    );
}

/// 运行期已有 config.ini 但这次读不出来（被 ANSI/GBK 编辑器改成非 UTF-8、被占用/权限）：
/// save() 必须失败并原样保留磁盘文件，不能把读失败当成「没有旧文件」用内存快照重建覆盖。
#[test]
fn a_save_never_overwrites_a_config_that_cannot_be_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("cfg_unreadable_save");
    let path = app.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    cfg.set_local("gui", "theme", "light");

    // GBK 中文注释：read_to_string 报 InvalidData，但原子替换完全写得进去。
    let external: &[u8] =
        b"[gui]\ntheme = dark\n# \xd6\xd0\xce\xc4\n[app_stats]\nexclude = secret.exe\n";
    std::fs::write(&path, external).unwrap();
    let err = cfg.save().expect_err("读不出来的已有配置不能被重建覆盖");
    let shown = format!("{err:#}");
    assert!(
        shown.contains("读不出来") && shown.contains("config.ini"),
        "错误要说清是哪个文件读不出来、没覆盖: {shown}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        external,
        "外部保存的非 UTF-8 配置字节（含 exclude）必须一份不动"
    );
    assert!(
        cfg.last_save_error().is_some(),
        "失败也要记在 last_save_error 里给界面"
    );

    // 反向腿：文件恢复为可读 UTF-8 后，这次挂起的主题改动仍能落盘，外部的 exclude 保留。
    std::fs::write(
        &path,
        "[gui]\ntheme = dark\n[app_stats]\nexclude = secret.exe\n",
    )
    .unwrap();
    cfg.save().expect("文件恢复可读后应当能保存");
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("theme = light"),
        "挂起的 UI 改动不能丢:\n{after}"
    );
    assert!(
        after.contains("exclude = secret.exe"),
        "外部改的 exclude 必须保留:\n{after}"
    );
}

/// 点叉清空一条热键，要能**跨重启**还是空的。
///
/// 这条不是顺手加的：`get_or` 把"没这一行"与"这行是空的"捏成同一个默认值，所以落盘
/// 或读回里只要有一环把空值丢了，症状就是"重启之后那条热键又活了"——而屏上那行明明
/// 写着未启用。三环一起钉：内存里存在且为空、写出去还是那一行、重新 load 之后仍然
/// 存在且为空。
#[test]
fn an_emptied_key_stays_present_and_empty_through_a_save_and_reload() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("cfg_emptied_key");
    let path = dir.path().join("config.ini");
    std::fs::write(
        &path,
        concat!(
            "[hotkey]\n",
            "enabled = true\n",
            "toggle_window = ctrl+shift+f\n"
        ),
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert!(
        !cfg.has_key("hotkey", "no_such_key"),
        "夹具里没这一行，它不许算存在"
    );
    cfg.set_local("hotkey", "toggle_window", "");
    assert!(
        cfg.has_key("hotkey", "toggle_window"),
        "清空之后这一行还得在（这就是'不注册'与'没配过'的分别）"
    );
    assert_eq!(cfg.get("hotkey", "toggle_window"), "");
    cfg.save().unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("toggle_window =") && !after.contains("toggle_window = ctrl"),
        "空值要原样写出去，不能退回默认串:\n{after}"
    );
    let back = FocusFlowConfig::load(&path).unwrap();
    assert!(
        back.has_key("hotkey", "toggle_window"),
        "重启后这一行还在 ⇒ 还是'不注册'"
    );
    assert_eq!(back.get("hotkey", "toggle_window"), "");
}

/// 回归：`load()` 结尾那次"补齐默认键"的回写失败，原来会把**已经读好的**配置
/// 整个推翻（`cfg.save()?` ⇒ `load` 报 `Err`），而 `instance()` 的兜底臂是
/// `in_memory(path)` = `default_config()` ⇒ 本次运行跑默认值，下一笔成功的
/// `save()`（退出前强制落盘、改数据目录、任意 `set` 的去抖保存）就拿默认快照
/// 逐行重写真实的 `config.ini`：`data_home` 写空、`[app_stats] exclude`
/// 那道隐私保险丝失效、`[plugins] disabled` 复原。
///
/// 夹具用**只读属性**让落盘失败（正是"另一个实例开着 / 记事本开着 / 杀软首扫"
/// 那一类写不进去的形态），并先断言这一步真的写不进去 —— 否则整条用例只是空跑。
/// （先试的是"握着另一个读句柄"，实测走不通：Rust 的 `File::open` 连
/// `FILE_SHARE_DELETE` 一起给，rename 照样成功。是前提断言把它否掉的。）
#[cfg(windows)]
#[test]
fn a_failed_rewrite_at_load_time_does_not_degrade_to_defaults() {
    // 只读位用 `attrib` 设：`PermissionsExt::set_readonly` 在本工具链还没稳定
    // （E0658，issue #152956），而 `std::fs::set_permissions` 没有别的法子置它。
    // 仓库里已有起外部进程的测试先例（autostart 那组跑 powershell 造 .lnk）。
    let attrib_ro = |p: &std::path::Path, on: bool| {
        let flag = if on { "+R" } else { "-R" };
        let out = std::process::Command::new("cmd")
            .args(["/C", "attrib", flag, &p.to_string_lossy()])
            .output();
        out.map(|o| o.status.success()).unwrap_or(false)
    };
    // panic 路径也要把只读位撤掉，否则 TestAppDir::drop 删不动这个目录
    // （%TEMP% 泄漏这条账记过好几轮）
    struct RoGuard<'a>(
        &'a std::path::Path,
        &'a dyn Fn(&std::path::Path, bool) -> bool,
    );
    impl Drop for RoGuard<'_> {
        fn drop(&mut self) {
            let _ = (self.1)(self.0, false);
        }
    }

    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("cfg_write_fails");
    let path = tmp.path().join("config.ini");
    std::fs::write(
        &path,
        "[gui]\ntheme = dark\n\n[paths]\ndata_home = X:\\我的数据\\123\n\n\
         [app_stats]\nenabled = true\nexclude = secret.exe\n",
    )
    .unwrap();
    // 只读位是这台机器上唯一稳定的"写得动读得动、就是 rename 不进去"的形态；
    // 设不上就直接跳过（不是失败：CI 上没有 cmd/attrib 时不该骗人）
    if !attrib_ro(&path, true) {
        eprintln!("attrib +R 没生效，跳过（夹具做不出来）");
        return;
    }
    let _ro = RoGuard(&path, &attrib_ro);

    // 前提：只读文件上，落盘确实会失败
    let probe = FocusFlowConfig::in_memory(path.clone());
    assert!(
        probe.save().is_err(),
        "夹具没让写失败：这条用例照不出「读成功、写失败」那一支"
    );

    // 读成功 ⇒ 写失败不能让 load 报错，也不能把用户那份换成默认值
    let cfg = FocusFlowConfig::load(&path).expect("补齐键的回写失败不该让加载失败");
    assert_eq!(cfg.get("gui", "theme"), "dark", "读出来的值必须留着");
    assert_eq!(cfg.get("paths", "data_home"), "X:\\我的数据\\123");
    assert_eq!(cfg.get("app_stats", "exclude"), "secret.exe");

    // 只读位撤掉之后正常落盘：用户那三样一个字都不能少
    assert!(attrib_ro(&path, false), "撤掉只读位该成功");
    let _ro_off = RoGuard(&path, &attrib_ro);
    cfg.save().expect("解锁后应该写得动");
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("theme = dark"),
        "默认值不许盖掉用户配置:\n{after}"
    );
    assert!(
        after.contains(r"data_home = X:\我的数据\123"),
        "data_home 被写空就等于把数据根搬回程序目录:\n{after}"
    );
    assert!(
        after.contains("exclude = secret.exe"),
        "隐私 exclude 不许被抹掉:\n{after}"
    );
}

/// 写失败的那一次不能顺手把"本进程改过"的身份也丢掉。
///
/// ⚠ 这条**不是**"回退旧写法就红"的区分性用例：旧写法（成功后整表 `clear()`）在
/// `atomic_write` 失败时靠 `?` 提前返回，同样不会摘除，所以这一支两版都绿。
/// 它钉的是那条不变量本身 —— 将来谁把摘除挪到写盘**之前**、或改成失败也清，
/// 这条就会红。上面代码注释里那半条真正的差异（`set()` 正好夹在"取快照"与
/// "摘除"之间）需要 interleaving，headless 造不出来 ⇒ 登记为逻辑核过、无守卫视角。
#[test]
fn a_failed_save_keeps_the_pending_marks() {
    // 只读位是这台机器上唯一稳定的"读得动、就是 rename 不进去"的形态；
    // 设不上就直接跳过（CI 上没有 cmd/attrib 时不该骗人）
    let attrib_ro = |p: &std::path::Path, on: bool| {
        let flag = if on { "+R" } else { "-R" };
        std::process::Command::new("cmd")
            .args(["/C", "attrib", flag, &p.to_string_lossy()])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    // panic 路径也要把只读位撤掉，否则 TestAppDir::drop 删不动这个目录（%TEMP% 泄漏）
    struct RoGuard<'a>(
        &'a std::path::Path,
        &'a dyn Fn(&std::path::Path, bool) -> bool,
    );
    impl Drop for RoGuard<'_> {
        fn drop(&mut self) {
            let _ = (self.1)(self.0, false);
        }
    }

    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("cfg_failed_save_pending");
    let path = tmp.path().join("config.ini");
    std::fs::write(&path, "[gui]\ntheme = dark\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.get("gui", "theme"), "dark");

    if !attrib_ro(&path, true) {
        eprintln!("attrib +R 没生效，跳过（夹具做不出来）");
        return;
    }
    let _ro = RoGuard(&path, &attrib_ro);

    // ① UI 改了主题，而这一次落盘被只读位挡住
    cfg.set_local("gui", "theme", "light");
    assert!(
        cfg.save().is_err(),
        "夹具没让写失败：这条用例照不出「写失败还要保住待写身份」那一支"
    );

    // ② 解锁之后文件被外部改成另一个值：那次没落盘的 UI 写入必须还赢一次
    assert!(attrib_ro(&path, false), "撤掉只读位该成功");
    std::fs::write(&path, "[gui]\ntheme = solarized\n").unwrap();
    cfg.save().expect("解锁后应该写得动");
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("theme = light"),
        "写失败把\"本进程改过\"的身份一起摘掉了 ⇒ UI 那次设置两头落空:\n{after}"
    );
    assert_eq!(cfg.get("gui", "theme"), "light");
}

/// 回归（第八扫 A3）：节头带尾注（`[gui] # 界面`）时，两处判据原来都要求
/// `ends_with(']')` ⇒ 那一行不算节头：紧随其后的 `theme = dark` 被记进**上一节**
/// （`database.theme`），回写又把那一行原样留在上一节的缓冲里，再在文件末尾
/// 另起一节写默认值 `theme = light` —— 用户的键被复制进错误的节并被盖掉，
/// 下次 parse 后写的赢。Python 的 `configparser` 用 `re.match`，尾注是接受的，
/// 而本文件的承诺是"同格式、兼容用户既有配置"。
#[test]
fn section_header_with_trailing_comment_stays_its_own_section() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("cfg_section_tail_note");
    let path = tmp.path().join("config.ini");
    std::fs::write(
        &path,
        "[database]\nmax_backups = 99\n[gui] # 界面\ntheme = dark\nunload_hidden = true\n",
    )
    .unwrap();

    let cfg = FocusFlowConfig::load(&path).expect("带尾注的节头该能读");
    assert_eq!(
        cfg.get("gui", "theme"),
        "dark",
        "theme 不该被记到 database 那一节去"
    );
    assert_eq!(
        cfg.get("database", "max_backups").parse::<i64>().unwrap(),
        99,
        "上一节自己的键要照旧"
    );

    // 落盘之后：那一行逐字保留、gui 节里还是 dark，且全文件不许出现第二份 theme
    cfg.save().expect("保存该成功");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("[gui] # 界面"),
        "尾注节头该行该逐字留着:\n{text}"
    );
    let gui_block = text
        .split("\n[")
        .find(|b| b.starts_with("gui]"))
        .unwrap_or_default();
    assert!(
        gui_block.contains("theme = dark"),
        "gui 节里必须还是 dark:\n{text}"
    );
    assert_eq!(
        text.matches("theme = ").count(),
        1,
        "不许再冒出一份默认值的 theme:\n{text}"
    );
}

/// 金标准：`crates/core/tests/default_config_keys.txt` 记着「新装程序第一次落盘会写
/// 哪些节/键」。这条用例保证那份文件跟着**程序的序列化器**走，改默认值时它会红。
///
/// 为什么要这份金标准：发布用的 zip 模板（`.scratch/make_zip.sh` 的 `CFG_SRC`）每版都可能
/// 是"上一版跑出来的那一份"，本版新增的默认键不在里面 —— v0.4.3 就缺 `[hotkey] snip`，
/// 新装用户拿到的 config.ini 少一行，而用例、编译、门禁全都不会红（模板是 `.scratch/`
/// 里的发布工件，不在仓库里）。`make_zip.sh` 拿这份文件对拍，本用例保证文件没跟丢代码。
///
/// 只钉键集合、不钉值：默认值常年调（`scroll_burst_window` 就从 0.8 调到 0.25），
/// 钉住值会让每次调参都得重新生成一份文件。
///
/// 更新方式：把失败消息里印出的「应有清单」原样写回那份文件（注释头保留）。
#[test]
fn default_config_keys_match_golden() {
    let defaults = default_config();
    let rendered = serialize_rebuilt(&defaults);

    // 从渲染文本里抠出 节/键。serialize_rebuilt 不写注释，所以这里不必处理 # 行。
    let mut rendered_keys: Vec<String> = Vec::new();
    let mut section = String::new();
    for line in rendered.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(rest) = t.strip_prefix('[') {
            section = rest
                .split(']')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
        } else if let Some(eq) = t.find('=') {
            let key = t[..eq].trim();
            if !key.is_empty() {
                rendered_keys.push(format!("{section}/{key}"));
            }
        }
    }
    rendered_keys.sort();

    // 第一条腿：default_config() 里每一个键都必须真的出现在渲染里。
    // 光跟金标准比看不出来 —— serialize_rebuilt 会把**整节为空**的节跳过（金标准跟着
    // 一起少），而"这一节配了默认值却没落盘"正是新装用户少一行的形态。
    let mut declared: Vec<String> = Vec::new();
    for (section, keys) in &defaults {
        for key in keys.keys() {
            declared.push(format!("{section}/{key}"));
        }
    }
    declared.sort();
    assert_eq!(
        declared, rendered_keys,
        "default_config() 有键没被写进渲染（多半是那一节一个键都没有，被整节跳过了）"
    );

    // 第二条腿：渲染结果与仓库里那份金标准一致 ⇒ 金标准没跟丢代码。
    let golden: Vec<String> = include_str!("../../tests/default_config_keys.txt")
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let mut golden_sorted = golden.clone();
    golden_sorted.sort();
    if golden_sorted != rendered_keys {
        let want = rendered_keys.join("\n");
        let got = golden_sorted.join("\n");
        panic!(
            "金标准与程序的渲染不一致，请更新 crates/core/tests/default_config_keys.txt\n\
             应有清单（{} 条）:\n{want}\n文件里现有（{} 条）:\n{got}",
            rendered_keys.len(),
            golden_sorted.len()
        );
    }
}

/// 两条落盘路必须用**同一份**节序，而 `default_config()` 的每一节都要在那份清单里。
///
/// 这条盯的是"数组抄两份"的回潮：`serialize_preserving_structure`（原文件读得到，
/// 逐行重写）与 `serialize_rebuilt`（读不到，整份重建）以前各写一遍同样的数组。
/// 只改一处时症状是"config.ini 的节顺序自己变了"—— 而走到整份重建那一条的时机
/// 恰恰是文件被杀软/同步盘握着句柄的时候，普通人根本对不上是哪一次保存改的。
/// 两个方向的判据都要：节序两边相等（`HashMap` 迭代序每进程随机，所以这条不是在
/// 比"插进去的顺序"），以及新增一节时不会悄悄掉到清单外。
#[test]
fn both_serializers_use_the_same_single_section_order() {
    let sections_of = |text: &str| -> Vec<String> {
        text.lines()
            .filter_map(|line| {
                let t = line.trim();
                t.strip_prefix('[')
                    .and_then(|rest| rest.strip_suffix(']'))
                    .map(|name| name.to_string())
            })
            .collect()
    };
    let defaults = default_config();
    let rebuilt = sections_of(&serialize_rebuilt(&defaults));
    let appended = sections_of(&serialize_preserving_structure(&defaults, ""));
    assert!(
        rebuilt.len() >= 2,
        "夹具前提：没抠出节头，上面两条比较是空转"
    );
    assert_eq!(
        rebuilt, appended,
        "同一份内存快照在两条落盘路上给出两种节序（清单抄回两份了）"
    );

    let mut missing: Vec<String> = defaults
        .keys()
        .filter(|s| !SECTION_ORDER.contains(&s.as_str()))
        .cloned()
        .collect();
    missing.sort();
    assert!(
        missing.is_empty(),
        "这些节在 default_config() 里但没进 SECTION_ORDER ⇒ 会掉到清单外: {missing:?}"
    );

    // 清单外的节（将来新增、或用户手写的节）也必须有个定数：按名字。
    let mut odd: HashMap<String, HashMap<String, String>> = HashMap::new();
    for name in ["zzeta", "aalpha", "database", "mmiddle"] {
        let mut kv = HashMap::new();
        kv.insert("k".to_string(), "1".to_string());
        odd.insert(name.to_string(), kv);
    }
    assert_eq!(
        sections_of(&serialize_rebuilt(&odd)),
        vec!["database", "aalpha", "mmiddle", "zzeta"],
        "整份重建那条对清单外的节要按名字排，不能退回 HashMap 的每进程随机序"
    );
    assert_eq!(
        sections_of(&serialize_rebuilt(&odd)),
        sections_of(&serialize_preserving_structure(&odd, "")),
        "同一条规则在两条路上得给同一个答案"
    );
}

/// 回写失败那句话只能说**当前状态成立的事**。
///
/// 旧写法对"读成功／没有文件／读失败"三种状态共用一句「配置已读出来…本次运行仍按
/// 读出来的值」—— 后两种恰恰跑的是默认值，而这句会被界面当作"保存出过错"显示出去，
/// 于是把"正在跑默认值"讲成"你的配置还在用"。
#[test]
fn the_rewrite_note_only_claims_what_the_current_state_supports() {
    let mut wrong: Vec<String> = Vec::new();
    let read_ok = rewrite_failure_note(LoadedFrom::ReadFromFile, "夹具原因");
    if !(read_ok.contains("配置已读出来") && read_ok.contains("夹具原因")) {
        wrong.push(format!("读成功那一支要说\"按读出来的值\"，实得 {read_ok}"));
    }
    for (from, what) in [
        (LoadedFrom::ReadFailed, "文件读不出来"),
        (LoadedFrom::NoFileYet, "还没有配置文件"),
    ] {
        let note = rewrite_failure_note(from, "夹具原因");
        if note.contains("配置已读出来") || note.contains("仍按读出来的值") {
            wrong.push(format!("{what}那一支不许声称读出来了: {note}"));
        }
        if !note.contains("默认值") {
            wrong.push(format!("{what}那一支要说清本次跑的是默认值: {note}"));
        }
        if !note.contains("夹具原因") {
            wrong.push(format!("{what}那一支要带上失败原因: {note}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 三种状态各由"文件在不在、读没读成"决定，别的组合不许存在。
#[test]
fn the_state_comes_from_the_file_and_the_read() {
    assert_eq!(
        loaded_from_after_read(false, true),
        LoadedFrom::NoFileYet,
        "文件不在就是没得读，read_ok 是什么都不算"
    );
    assert_eq!(loaded_from_after_read(true, true), LoadedFrom::ReadFromFile);
    assert_eq!(loaded_from_after_read(true, false), LoadedFrom::ReadFailed);
}

/// 接线守卫：那句 warn 必须**经过**上面两个函数，读成功与否也必须真的被记下来。
///
/// 纯函数写得再对，调用点退回一句写死的话就白搭 —— 而 `load()` 要弹不了的东西
/// 太多（真实文件 + 让它失败 + 再让回写也失败），只能钉形状。
#[test]
fn load_routes_the_note_through_the_actual_read_outcome() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let prod = src[..cut]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut wrong: Vec<String> = Vec::new();
    for (needle, what) in [
        (
            "loaded_from_after_read(file_exists, read_ok)",
            "那句 warn 没按真实的读取结局选说法",
        ),
        ("read_ok = true;", "读成功那一臂没把结局记下来"),
        (
            "let mut file_exists = match crate::data_location::probe_open(&path)",
            "没文件那一支的来源被绕开了（「在不在」必须问成三态，不许折回 exists()）",
        ),
    ] {
        if !prod.contains(needle) {
            wrong.push(format!("{what}（少了「{needle}」）"));
        }
    }
    let n = prod.matches("&format!(\"{rewrite:#}\")").count();
    if n != 1 {
        wrong.push(format!("失败原因该恰好交给那句话一次，实得 {n} 次"));
    }
    assert!(
        wrong.is_empty(),
        "配置回写的接线守卫红:\n{}",
        wrong.join("\n")
    );
}

/// Python configparser 的键名不区分大小写（optionxform 默认小写化）。旧版用户手写的
/// `Work_Minutes = 45` 必须在 Rust 侧生效，回写时归一成小写且只留一行。
#[test]
fn mixed_case_keys_are_read_and_rewritten_lowercase() {
    let dir = std::env::temp_dir().join("ff_rs_cfg_case_key");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("config.ini");
    std::fs::write(&path, "[pomodoro]\nWork_Minutes = 45\nBreak_Minutes = 10\n").unwrap();

    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(
        cfg.get_int("pomodoro", "work_minutes", 0),
        45,
        "手写的大写键必须生效"
    );
    assert_eq!(
        cfg.get_int("pomodoro", "WORK_MINUTES", 0),
        45,
        "读取侧也不该区分大小写"
    );
    assert_eq!(cfg.get_int("pomodoro", "break_minutes", 0), 10);

    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        disk.matches("work_minutes = 45").count(),
        1,
        "归一后只许留一行: {disk}"
    );
    assert!(
        !disk.contains("Work_Minutes"),
        "大小写混写的旧行应被改写: {disk}"
    );

    // 同一节里同时有大写与小写两份：Python 是“后写的赢”，回写后只留生效的那一份。
    std::fs::write(&path, "[pomodoro]\nWork_Minutes = 45\nwork_minutes = 30\n").unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    assert_eq!(cfg.get_int("pomodoro", "work_minutes", 0), 30);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        disk.matches("work_minutes").count(),
        1,
        "重复大小写键回写后只留一行: {disk}"
    );
}
