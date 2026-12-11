#![allow(unused_imports)]

use super::super::*;
use super::support::*;

/// 目录分离这两步的接线形状：清单来自两处、旧目录只当迁移的源、开关是那条唯一的分支。
///
/// 行为用例已经各自钉住了自己那一块，这里防的是**换法**：把内置目录改成又去读平铺目录、
/// 或者把迁移偷偷变成移动，行为用例可能照样绿（夹具刚好都在），而产品语义已经换了。
#[test]
fn the_two_dirs_are_the_only_things_the_new_layout_reads() {
    // O1.2：发现域（目录/清单/元数据）已抽到 `discover.rs`，生产段拼起来扫。
    let mut src = include_str!("../mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("../discover.rs").replace("\r\n", "\n"));
    let prod = &src[..];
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

/// 数据目录那一格问不出来时，不许照旧 `fs::copy` 把用户那份盖掉。
///
/// 文档写的是「同名不覆盖：数据目录那一份赢」。这一问现在走三态尺子：`dst.exists()`
/// 只答"在/不在"，而"这一刻打不开"必须走"不搬、并记一条原因"，不能落到复制那一步
/// —— 复制是覆盖写。夹具用别的程序独占打开（share=0）；真正的 stat 失败走同一分支。
#[test]
#[cfg(windows)]
fn a_target_whose_presence_cannot_be_told_is_never_overwritten() {
    use std::os::windows::fs::OpenOptionsExt;

    let _lock = paths::test_app_dir_lock();
    let tmp = paths::test_app_dir("legacy_target_unreadable");
    let legacy = tmp.path().join("plugins");
    let user = tmp.path().join("data").join("plugins");
    write_lua(&legacy, "mytool", "PLUGIN_NAME = \"旧目录那份\"\n");
    std::fs::create_dir_all(&user).unwrap();
    let dst = user.join("mytool.lua");
    let mine = "PLUGIN_NAME = \"用户自己那份\"\n";
    std::fs::write(&dst, mine).unwrap();
    // 别的程序握着目标那一份（share=0）：`probe_open` 交回 Unreadable，
    // 而旧写法 `dst.exists()` 此刻**为真**、照样跳过；真正危险的是"属性问不出"
    // 那一档——这里用"打不开"把同一臂走满。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dst)
        .expect("先占住数据目录那一份");
    let report = migrate_legacy_plugins(&legacy, &user);
    assert!(
        report.copied.is_empty(),
        "目标问不出来时不许声称搬成功了: {report:?}"
    );
    assert_eq!(
        report.failed.iter().map(|(s, _)| s).collect::<Vec<_>>(),
        vec!["mytool"],
        "这一格该落 failed（不搬、带原因），不是 conflicts 也不是 copied"
    );
    assert!(
        report.failed[0].1.contains("问不出来"),
        "原因要点名是'问不出来': {:?}",
        report.failed[0].1
    );
    drop(held);
    assert_eq!(
        std::fs::read_to_string(&dst).unwrap(),
        mine,
        "数据目录那一份被旧目录顶掉了 —— 12.2 说的是以数据目录为准"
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
