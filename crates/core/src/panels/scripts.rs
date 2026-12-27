//! 手动脚本页：显示本地白名单里的脚本，点「运行」→ 确认 → 启动，并跟踪直接子进程。
//!
//! 清单只从数据目录的 `data/scripts.json` 读；这个页面的代码里没有任何具体脚本名或路径。
//! 页面不解析脚本输出，也不判断脚本内部的业务结果：结束只报退出码。

use std::path::{Path, PathBuf};

use super::{Panel, PANEL_CLOSED};
use crate::script_launcher::{self, ScriptEntry, ScriptLauncher};
use crate::ui_model::{PluginView, Widget};

/// 内置页面 id；注册表、日志和运行状态都以它为准。
pub const PANEL_ID: &str = "scripts";

/// 手动脚本页。状态（待确认的条目、提示、子进程）跨页面开关保留，直到进程退出或本页被关。
pub struct ScriptsPanel {
    /// 仅测试注入用；正式运行走 `script_launcher::manifest_path()`（每次都按当前数据目录现算）。
    manifest: Option<PathBuf>,
    entries: Vec<ScriptEntry>,
    problems: Vec<String>,
    has_manifest: bool,
    /// 待确认的条目快照（不是只记 id）：清单里同 id 的内容若被改写，
    /// 弹窗里的说明和确认后真正启动的命令必须是同一份。
    pending_confirm: Option<ScriptEntry>,
    notice: Option<String>,
    launcher: ScriptLauncher,
}

impl Default for ScriptsPanel {
    fn default() -> Self {
        Self::new()
    }
}

fn button(id: String, text: &str, disabled: bool) -> Widget {
    Widget::Button {
        id,
        text: text.to_string(),
        disabled,
        modal: None,
        sel: false,
        group: String::new(),
    }
}

impl ScriptsPanel {
    /// 正式入口：构造时不碰文件系统，第一次 `view()` 才按当前数据目录读清单。
    pub fn new() -> Self {
        Self {
            manifest: None,
            entries: Vec::new(),
            problems: Vec::new(),
            has_manifest: false,
            pending_confirm: None,
            notice: None,
            launcher: ScriptLauncher::new(),
        }
    }

    /// 指定清单路径（测试与嵌入用），不依赖全局 data_dir。
    pub fn with_manifest(manifest: PathBuf) -> Self {
        Self {
            manifest: Some(manifest),
            ..Self::new()
        }
    }

    fn manifest_path(&self) -> PathBuf {
        self.manifest
            .clone()
            .unwrap_or_else(script_launcher::manifest_path)
    }

    fn reload(&mut self) {
        let loaded = script_launcher::load_manifest(&self.manifest_path());
        self.has_manifest = loaded.exists;
        self.entries = loaded.entries;
        self.problems = loaded.problems;
    }

    fn find(&self, id: &str) -> Option<ScriptEntry> {
        self.entries.iter().find(|e| e.id == id).cloned()
    }

    fn open_folder(&mut self, dir: &str, what: &str) {
        if dir.trim().is_empty() {
            self.notice = Some(format!("这个脚本没有配置{what}。"));
            return;
        }
        let path = Path::new(dir);
        if !path.is_dir() {
            self.notice = Some(format!("{what}不存在；脚本第一次运行后可能才会创建。"));
            return;
        }
        match crate::reveal::open_dir(path) {
            Ok(()) => self.notice = Some(format!("已打开{what}")),
            Err(e) => self.notice = Some(format!("打开{what}失败：{e}")),
        }
    }

    fn start_after_confirm(&mut self) {
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        self.reload();
        let Some(entry) = self.find(&pending.id) else {
            self.notice = Some("清单已经变化，这个脚本不在清单里了。".to_string());
            return;
        };
        if entry != pending {
            self.notice =
                Some("清单已经变化，这个脚本的内容和刚才确认的不一样了，请重新确认。".to_string());
            return;
        }
        self.launcher.poll();
        match self.launcher.start(&entry) {
            Ok(()) => self.notice = None,
            Err(message) => self.notice = Some(format!("{}：{message}", entry.name)),
        }
    }

    /// 拼一帧页面：状态先 poll，再按当前清单现读现拼。
    fn render(&self) -> PluginView {
        let mut widgets: Vec<Widget> = Vec::new();
        if let Some(notice) = &self.notice {
            widgets.push(Widget::Label(notice.clone()));
        }
        if !self.problems.is_empty() {
            widgets.push(Widget::TextArea(format!(
                "清单里有些内容没被接受：\n{}",
                self.problems.join("\n")
            )));
        }

        if self.entries.is_empty() {
            widgets.push(Widget::Heading(
                if self.has_manifest {
                    "清单里还没有可用的脚本"
                } else {
                    "还没有登记脚本"
                }
                .to_string(),
            ));
            widgets.push(Widget::TextArea(
                "在数据目录的 data/scripts.json 登记要运行的本地脚本。\
                 清单只保存在这台电脑上，不会进入版本库。"
                    .to_string(),
            ));
            widgets.push(Widget::Label(
                "每个脚本需要 id、名称、程序、参数和工作目录；点击运行前总会先确认。".to_string(),
            ));
            return PluginView {
                title: PANEL_ID_TITLE.to_string(),
                widgets,
            };
        }

        widgets.push(Widget::Label(
            "这里只启动清单里明确登记的本地脚本；运行前会先确认。".to_string(),
        ));
        widgets.push(Widget::Separator);
        for (idx, entry) in self.entries.iter().enumerate() {
            if idx > 0 {
                widgets.push(Widget::Separator);
            }
            widgets.push(Widget::Heading(entry.name.clone()));
            if !entry.description.trim().is_empty() {
                widgets.push(Widget::TextArea(entry.description.clone()));
            }
            widgets.push(Widget::KeyValue(
                "状态".to_string(),
                self.launcher.status_text(&entry.id),
            ));

            let running = self.launcher.is_running(&entry.id);
            let mut buttons = vec![button(
                format!("run:{}", entry.id),
                if running { "运行中…" } else { "运行" },
                running,
            )];
            if !entry.log_dir.trim().is_empty() {
                buttons.push(button(format!("open_log:{}", entry.id), "打开日志", false));
            }
            if !entry.script_dir.trim().is_empty() {
                buttons.push(button(
                    format!("open_dir:{}", entry.id),
                    "打开脚本位置",
                    false,
                ));
            }
            widgets.push(Widget::Row { children: buttons });
        }

        if let Some(entry) = self.pending_confirm.as_ref() {
            let effect = if entry.confirm.trim().is_empty() {
                "将启动这个脚本。"
            } else {
                entry.confirm.trim()
            };
            let content = format!(
                "{effect}\n\n脚本：{}\n启动后由脚本自行处理；FocusFlow 只显示进程是否结束，\n不代表脚本内部每一步都成功。",
                entry.name
            );
            widgets.push(Widget::ModalForm {
                id: "confirm_run".to_string(),
                title: format!("运行「{}」？", entry.name),
                submit: "confirm_run".to_string(),
                submit_text: "运行".to_string(),
                cancel: "cancel_run".to_string(),
                content,
                open: true,
                fields: Vec::new(),
                buttons: Vec::new(),
                widgets: Vec::new(),
            });
        }

        PluginView {
            title: PANEL_ID_TITLE.to_string(),
            widgets,
        }
    }
}

const PANEL_ID_TITLE: &str = "脚本";

impl Panel for ScriptsPanel {
    fn id(&self) -> &'static str {
        PANEL_ID
    }

    fn title(&self) -> &'static str {
        PANEL_ID_TITLE
    }

    /// 500 ms：子进程退出后最迟半秒把「运行中」换成退出码；也顺手接住手改的清单。
    fn refresh_ms(&self) -> u32 {
        500
    }

    fn view(&mut self) -> PluginView {
        self.launcher.poll();
        self.reload();
        // 清单被改/删时，与确认框绑定的那一份快照对不上了：收掉确认框并说明，
        // 不能让旧确认框继续挂着、更不能在确认时启动被改写后的内容。
        if let Some(pending) = self.pending_confirm.as_ref() {
            if !self.entries.iter().any(|e| e == pending) {
                let still_there = self.entries.iter().any(|e| e.id == pending.id);
                self.pending_confirm = None;
                self.notice = Some(if still_there {
                    "清单已经变化，这个脚本的内容和刚才确认的不一样了，请重新确认。".to_string()
                } else {
                    "清单已经变化，这个脚本不在清单里了。".to_string()
                });
            }
        }
        self.render()
    }

    fn action(&mut self, id: &str) {
        if id == PANEL_CLOSED {
            self.pending_confirm = None;
            self.notice = None;
            return;
        }
        match id {
            "cancel_run" => {
                self.pending_confirm = None;
            }
            "confirm_run" => self.start_after_confirm(),
            _ => {
                if let Some(script_id) = id.strip_prefix("run:") {
                    self.reload();
                    let Some(entry) = self.find(script_id) else {
                        self.pending_confirm = None;
                        self.notice = Some("清单已经变化，这个脚本不在清单里了。".to_string());
                        return;
                    };
                    self.launcher.poll();
                    if self.launcher.is_running(&entry.id) {
                        self.notice = Some(format!("{} 还在运行，请等它结束再启动。", entry.name));
                        self.pending_confirm = None;
                        return;
                    }
                    self.pending_confirm = Some(entry);
                    self.notice = None;
                } else if let Some(script_id) = id.strip_prefix("open_log:") {
                    self.reload();
                    if let Some(entry) = self.find(script_id) {
                        self.open_folder(&entry.log_dir, "日志目录");
                    } else {
                        self.notice = Some("清单已经变化，这个脚本不在清单里了。".to_string());
                    }
                } else if let Some(script_id) = id.strip_prefix("open_dir:") {
                    self.reload();
                    if let Some(entry) = self.find(script_id) {
                        self.open_folder(&entry.script_dir, "脚本目录");
                    } else {
                        self.notice = Some("清单已经变化，这个脚本不在清单里了。".to_string());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
