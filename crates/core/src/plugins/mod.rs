//! 插件系统（Lua 脚本）。
//!
//! 镜像 Python 版 `plugins.py` 的插件协议，但用 Lua 脚本替代 Python：
//! - 插件是 `plugins/*.lua` 文件
//! - 声明元数据：PLUGIN_NAME / PLUGIN_DESC / PLUGIN_VERSION / PLUGIN_AUTHOR
//! - 可选函数：init() / cleanup()
//! - UI：get_view() 返回声明式 UI 描述表（宿主 Rust 渲染为 egui）
//!
//! 宿主向 Lua 环境注册 API 表 `focusflow`，插件通过它访问核心功能
//! （键鼠统计、番茄钟、定时任务、记账等）。
//!
//! 一条容易踩的约束：**顶层只能声明元数据常量与函数，不要调用 `focusflow.*`**。
//! 宿主 API 只在插件真正加载时注册，而列出插件页读元数据（PLUGIN_NAME 等）用的是
//! 另一个只带空 `focusflow` 占位表的环境 —— 那里调用会报 "attempt to call a nil
//! value"，插件直接加载失败。这是有意的：读名字这一步必须没有副作用，否则扫一次
//! 插件列表就会把调度线程拉起、把已停用插件的附属库建出来。初始化请放进 init()。

pub mod host;
pub mod install;
pub mod manager;
pub mod package;
pub mod permissions;
pub mod plugin_events;
pub mod plugin_health;
pub mod plugin_refresh;
pub mod plugin_store;
pub mod plugin_timers;
pub mod resources;
pub mod validate;
pub mod view_json;

pub use manager::{
    Discovered, DiscoveredPlugin, PluginInfo, PluginLifecycle, PluginManager, PluginManifest,
    PluginSource,
};

pub use crate::ui_model::{FormField, PluginView, Widget, MAX_CHART_POINTS};

pub use crate::ui_model::Widget as WidgetT;
