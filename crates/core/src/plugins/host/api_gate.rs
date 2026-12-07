//! 插件 API 的版本 / 归属收口（从 `plugins/host/mod.rs` 抽出，逻辑未改）。
//!
//! 两件事：哪些名字是内置模块专属（运行时按前缀摘、用例按清单核），以及剪贴板那一格按
//! `PLUGIN_API` 版本摘。判据与「为什么按前缀而不是抄清单」都写在各自的注释里。

use mlua::Table;

/// 内置模块专属 API 的名字前缀（方案 3.4）。
///
/// 判据用前缀而不是把 45 个名字抄成清单：抄的那一份加一个漏一个是必然的，而漏掉那一条的
/// 症状是「用户装的脚本照样调得动 `accounting_add`」—— 权限模型第一天就失效，且没有一条
/// 用例说得清它坏在哪。前缀这一条规则 + 一条「扩展视图的键集必须等于通用清单」的用例
/// （`plugin_api_wiring.rs`）把这件事变成"新增 API 时必须当场回答它属于哪一侧"。
pub const BUILTIN_ONLY_API_PREFIXES: &[&str] = &["pomodoro_", "accounting_", "scheduler_", "edge_"];

/// 扩展插件（用户自己装的那些）允许看见的通用能力 —— 方案 3.4 那棵树的第一到第五枝。
///
/// 这一份是**审计用的那一面**，不是运行时的白名单：运行时按前缀摘，用例按这份核。
/// 两边不一致（例如新加一个既不带内置前缀、又不该给扩展用的 API）由
/// `the_extension_view_leaves_only_the_general_apis` 逮住，而不是靠读代码的人记得。
pub const EXTENSION_API_NAMES: &[&str] = &[
    "after",
    "app_info",
    "available_years",
    "cancel",
    "clipboard",
    "config_get",
    "daily_counts",
    "every",
    "invalidate",
    "log",
    "now",
    "off",
    "on",
    "query",
    "stats",
    "store",
    "timers",
    "today_count",
];

/// 剪贴板 API 要求的最低 `PLUGIN_API`。
///
/// 为什么光有权限闸不够：`PLUGIN_API <= 1` 的存量插件走 `GateMode::Free`，闸根本**不装**
/// （见 `Manager::authorization_for`）。剪贴板是隐私面最大的一格，不能因为"老插件没写
/// PLUGIN_API"就变成谁都能读。所以这一格按版本从表里摘掉：低版本插件取到的是 `nil`，
/// 与内置专属 API 同一套机制。
pub const CLIPBOARD_MIN_PLUGIN_API: u32 = 3;

/// 低于 [`CLIPBOARD_MIN_PLUGIN_API`] 的插件看不见 `focusflow.clipboard`。交回"摘没摘"。
pub fn hide_clipboard_api(host: &Table, api_version: u32) -> mlua::Result<bool> {
    if api_version >= CLIPBOARD_MIN_PLUGIN_API {
        return Ok(false);
    }
    if host.contains_key("clipboard")? {
        host.set("clipboard", mlua::Value::Nil)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// 这个名字是不是内置模块专属（扩展插件看不见）。
pub fn is_builtin_only_api(name: &str) -> bool {
    BUILTIN_ONLY_API_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// 把 `focusflow` 收口成扩展视图：摘掉 [`BUILTIN_ONLY_API_PREFIXES`] 命中的那些键。
///
/// 摘掉之后插件取到的是 `nil`，与"压根没注册"在 Lua 那一头是同一个观测结果（方案 3.4 要的就是
/// 这个：`focusflow.pomodoro_start()` 在第三方插件里就是 nil，不是靠文档劝阻）。
/// 刻意不做成"注册时按视图分支"：注册这一步现在没有任何副作用（建库与 spawn 都推迟到首次调用，
/// 见 `ensure_pomodoro_db` / `claim_scheduler` 那一族），而分支要动十几处调用点 ——
/// 那些点位以后还会新增，漏改一处的代价是"悄悄少摘一组"，屏上什么都正常。
///
/// 交回摘掉的名字，让调用方与用例能核对**摘了几组**，而不是只信"这个函数跑过了"。
pub fn hide_builtin_only_api(host: &Table) -> mlua::Result<Vec<String>> {
    let doomed: Vec<String> = host
        .clone()
        .pairs::<mlua::Value, mlua::Value>()
        .filter_map(|item| item.ok())
        .filter_map(|(key, _)| match key {
            mlua::Value::String(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .filter(|name| is_builtin_only_api(name))
        .collect();
    for name in &doomed {
        host.set(name.as_str(), mlua::Value::Nil)?;
    }
    Ok(doomed)
}
