#![allow(unused_imports)]

use super::super::*;
use super::support::*;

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
