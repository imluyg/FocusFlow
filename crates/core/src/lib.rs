//! FocusFlow 核心库：配置、日志、路径管理。
//!
//! 对应 Python 版 `config.py`、`logger.py` 的功能，后续数据库/统计/监听
//! 等纯逻辑模块也将放在此 crate 中（无 GUI 依赖，可被 CLI 与 GUI 复用）。

pub mod accounting;
pub mod app_categories;
pub mod app_stats;
pub mod autostart;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod data_location;
pub mod db;
pub mod device_alias;
pub mod device_stats;
pub mod edge_history;
pub mod format;
pub mod hanzi;
pub mod instance_lock;
pub mod listener;
mod local_time;
pub mod logger;
pub mod migration;
pub mod panels;
pub mod paths;
pub mod pomodoro;
pub mod rest;
pub mod reveal;
pub mod scheduler;
pub mod screenshots;
pub mod script_launcher;
pub mod startup;
pub mod stats;
pub mod ui_model;
pub mod window_state;

pub use config::FocusFlowConfig;
pub use logger::init_logging;
