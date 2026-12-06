#![allow(unused_imports)]

use super::super::*;

/// 往 `plugins/` 里放一个插件文件（路径按 `discover()` 的口径来）。
pub(super) fn write_lua(dir: &Path, file: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(format!("{file}.lua"));
    std::fs::write(&p, body).unwrap();
    p
}

/// 一个用到调度线程、并按 `host.rs` 的说明在 cleanup 里归还的插件。
pub(super) fn scheduler_user(name: &str) -> String {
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
pub(super) fn view_only(name: &str) -> String {
    format!(
        "PLUGIN_NAME = \"{name}\"\nfunction get_view() return {{ title = \"{name}\", \
         widgets = {{ {{type=\"label\", text=\"v\"}} }} }} end\n"
    )
}

/// 每个用例一套**自己的** config：`config::instance()` 是另一个进程级全局，
/// 一旦被哪个用例初始化，后面任何一次 `config.set` 都会把盘写到它那个已经删掉的
/// 临时目录里（`%TEMP%` 就是这么堆起来的）。这里只 `load`，且用例一律不碰 `set`。
pub(super) fn manager_in(tmp: &Path) -> PluginManager {
    db::queries::invalidate_years_cache();
    let config: &'static FocusFlowConfig = Box::leak(Box::new(
        FocusFlowConfig::load(tmp.join("config.ini")).expect("临时配置应能载入"),
    ));
    manager_in_with(config, tmp)
}

/// 同上，但配置由调用方给（回滚开关那条用例要在载入之后再改口一次）。
pub(super) fn manager_in_with(config: &'static FocusFlowConfig, _tmp: &Path) -> PluginManager {
    PluginManager::new(config, db::Database::init_readonly())
}

/// 展示名固定、只换 `get_view` 标题的插件：条目在表里的键不变，
/// 断言就不必去管 `load_plugin` 的改名退休逻辑。
pub(super) fn view_with_name(display: &str, title: &str) -> String {
    format!(
        "PLUGIN_NAME = \"{display}\"\nfunction get_view() return {{ title = \"{title}\", \
         widgets = {{ {{type=\"label\", text=\"v\"}} }} }} end\n"
    )
}
