//! 手动脚本启动器：本机清单、进程启动与运行状态。
//!
//! 这里没有「任意命令」入口：清单只从数据目录下的 `scripts.json` 读取，字段显式、
//! 程序与参数分开保存（不经过 shell 拼串），用户还要在页面上确认后才会启动。
//!
//! 只跟踪**直接子进程**：
//! - 退出码只说明进程怎么结束的，不替脚本内部的业务结果背书（逐文件失败也可能退出 0）；
//! - 脚本若再异步派生别的进程，FocusFlow 感知不到那个进程的寿命；
//! - 退出 FocusFlow 不会结束已经启动的脚本，下次启动也不保留上一次的运行状态。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use chrono::Local;
use serde::Deserialize;

/// 数据目录下保存手动脚本清单的文件名。
pub const MANIFEST_FILE: &str = "scripts.json";
/// 清单是一份手写的小配置；超过这个大小就不再读，免得一个误放的大文件卡在页面刷新上。
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_ID_LEN: usize = 64;
const MAX_NAME_CHARS: usize = 80;

/// 一条本地登记的脚本。JSON 字段名与这里的字段一一对应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptEntry {
    /// 稳定 id，只用于动作与运行状态的键；ASCII 字母、数字、下划线、连字符。
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// 可执行文件名（走 PATH）或可执行文件的绝对路径。
    pub program: String,
    /// argv 数组：每个元素原样作为参数传给子进程，不做 shell 解析。
    #[serde(default)]
    pub args: Vec<String>,
    /// 子进程的工作目录；必须是非空的绝对路径。
    pub cwd: String,
    /// 确认框里的影响说明；留空时用通用文案。
    #[serde(default)]
    pub confirm: String,
    /// 日志目录（可选）。只用于页面上的「打开日志」按钮，FocusFlow 不解析日志内容。
    #[serde(default)]
    pub log_dir: String,
    /// 脚本所在目录（可选）。只用于页面上的「打开脚本位置」按钮。
    #[serde(default)]
    pub script_dir: String,
}

/// 顶层外壳：`scripts` 里每个元素先不解析成 `ScriptEntry`，好让**单个条目**的结构
/// 错误（缺必填字段、字段类型写错、写错字段名）只废那一项，不拖垮同一份清单里的其他条目。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    #[serde(default)]
    scripts: Vec<serde_json::Value>,
}

/// 一次读清单的结果：可用条目与不能接受的部分分开交出去，页面两样都要说。
#[derive(Debug, Default)]
pub struct LoadedScripts {
    pub entries: Vec<ScriptEntry>,
    pub problems: Vec<String>,
    /// 清单文件是否存在。文件不存在是正常空态，不是错误。
    pub exists: bool,
}

/// 当前数据目录下的 `data/scripts.json`。
///
/// 这里刻意每次现算：程序支持「更改数据文件夹」，缓存路径会让清单继续读旧位置。
pub fn manifest_path() -> PathBuf {
    crate::paths::data_dir().join(MANIFEST_FILE)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 含路径分隔符/盘符的 program 当路径处理，必须是绝对路径；否则当 PATH 里的程序名。
fn program_is_path(program: &str) -> bool {
    program.contains('/') || program.contains('\\') || program.contains(':')
}

fn validate_entry(entry: &ScriptEntry) -> Result<(), String> {
    if !valid_id(&entry.id) {
        return Err(format!(
            "id 只能由 1–{MAX_ID_LEN} 个 ASCII 字母、数字、下划线或连字符组成"
        ));
    }
    if entry.name.trim().is_empty() {
        return Err("name 不能为空".to_string());
    }
    if entry.name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name 最多 {MAX_NAME_CHARS} 个字符"));
    }
    if entry.program.trim().is_empty() {
        return Err("program 不能为空".to_string());
    }
    if program_is_path(&entry.program) && !Path::new(&entry.program).is_absolute() {
        return Err("program 只能是 PATH 中的程序名，或绝对路径".to_string());
    }
    if entry.cwd.trim().is_empty() || !Path::new(&entry.cwd).is_absolute() {
        return Err("cwd 必须是非空的绝对目录路径".to_string());
    }
    for (label, dir) in [
        ("log_dir", entry.log_dir.as_str()),
        ("script_dir", entry.script_dir.as_str()),
    ] {
        if !dir.trim().is_empty() && !Path::new(dir).is_absolute() {
            return Err(format!("{label} 必须留空或使用绝对路径"));
        }
    }
    Ok(())
}

/// 读并校验一份清单。文件不存在 ⇒ 存在的文件但为空、各项问题写进 `problems`。
///
/// 单个条目有问题只忽略那一项；整份 JSON 读不了才交回空列表 + 解析错误。
pub fn load_manifest(path: &Path) -> LoadedScripts {
    let mut out = LoadedScripts::default();
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(e) => {
            out.problems.push(format!("清单文件读不出来：{e}"));
            return out;
        }
    };
    out.exists = true;
    if !meta.is_file() {
        out.problems.push("清单路径不是一个文件".to_string());
        return out;
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        out.problems.push(format!(
            "清单文件超过 {} KiB 上限",
            MAX_MANIFEST_BYTES / 1024
        ));
        return out;
    }
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            out.problems.push(format!("清单文件读不出来：{e}"));
            return out;
        }
    };
    // 记事本等编辑器可能带 UTF-8 BOM；serde_json 自己不吃这个字符，先剥掉。
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let parsed: ManifestFile = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            out.problems.push(format!("清单 JSON 解析失败：{e}"));
            return out;
        }
    };

    let mut seen: HashSet<String> = HashSet::new();
    for (idx, raw_entry) in parsed.scripts.into_iter().enumerate() {
        let id_hint = raw_entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let label = if id_hint.is_empty() {
            format!("第 {} 项", idx + 1)
        } else {
            format!("第 {} 项（{}）", idx + 1, id_hint)
        };
        // 一条的结构解析失败只影响它自己：同清单里写着对的脚本必须照常可用。
        let entry: ScriptEntry = match serde_json::from_value(raw_entry) {
            Ok(entry) => entry,
            Err(e) => {
                out.problems
                    .push(format!("{label}：JSON 解析失败：{e}，已忽略"));
                continue;
            }
        };
        if let Err(why) = validate_entry(&entry) {
            out.problems.push(format!("{label}：{why}，已忽略"));
            continue;
        }
        if !seen.insert(entry.id.clone()) {
            out.problems
                .push(format!("{label}：id 与前面的条目重复，已忽略"));
            continue;
        }
        out.entries.push(entry);
    }
    out
}

/// 一次运行怎么结束的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    Running,
    /// 子进程已退出；`None` 表示系统没交出退出码。
    Exited(Option<i32>),
    /// 启动失败，或读进程状态失败。消息可直接上屏。
    Failed(String),
}

/// 一条脚本最近一次运行的记录（每条 id 保留一份，直到下次启动覆盖）。
#[derive(Debug, Clone)]
pub struct RunRecord {
    state: RunState,
    started_at: String,
    finished_at: Option<String>,
    started: Instant,
}

impl RunRecord {
    pub fn state(&self) -> &RunState {
        &self.state
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, RunState::Running)
    }

    /// 状态行文案。结束只报退出码，绝不写「成功」——进程退出码不证明脚本内每一步都成功。
    pub fn status_text(&self) -> String {
        match &self.state {
            RunState::Running => {
                let secs = self.started.elapsed().as_secs();
                if secs == 0 {
                    format!("运行中 · {} 启动", self.started_at)
                } else {
                    format!("运行中 · 已 {secs} 秒")
                }
            }
            RunState::Exited(code) => {
                let code = code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "不可用".to_string());
                let at = self.finished_at.as_deref().unwrap_or("—");
                format!("已结束 · 退出码 {code} · {at}")
            }
            RunState::Failed(message) => message.clone(),
        }
    }
}

/// 手动脚本页持有的运行器：同一时刻每个 id 最多一个直接子进程。
#[derive(Debug, Default)]
pub struct ScriptLauncher {
    records: HashMap<String, RunRecord>,
    children: HashMap<String, Child>,
}

impl ScriptLauncher {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取回已经结束的子进程退出状态。页面每次出图前都会先调它。
    pub fn poll(&mut self) {
        let mut done: Vec<(String, Result<Option<i32>, String>)> = Vec::new();
        for (id, child) in &mut self.children {
            match child.try_wait() {
                Ok(Some(status)) => done.push((id.clone(), Ok(status.code()))),
                Ok(None) => {}
                Err(e) => done.push((id.clone(), Err(format!("无法读取运行状态：{e}")))),
            }
        }
        for (id, result) in done {
            self.children.remove(&id);
            let Some(record) = self.records.get_mut(&id) else {
                continue;
            };
            record.finished_at = Some(Local::now().format("%H:%M:%S").to_string());
            match result {
                Ok(code) => {
                    tracing::info!("手动脚本进程已结束 id={id} code={code:?}");
                    record.state = RunState::Exited(code);
                }
                Err(message) => {
                    tracing::warn!("手动脚本 id={id} {message}");
                    record.state = RunState::Failed(message);
                }
            }
        }
    }

    /// 启动一条清单里的脚本。已经在运行时拒绝，不改变原记录。
    pub fn start(&mut self, entry: &ScriptEntry) -> Result<(), String> {
        self.poll();
        if self.is_running(&entry.id) {
            return Err("这个脚本还在运行，请等它结束再启动".to_string());
        }

        let started_at = Local::now().format("%H:%M:%S").to_string();
        let mut cmd = Command::new(&entry.program);
        cmd.args(&entry.args);
        cmd.current_dir(&entry.cwd);
        // 页内不显示控制台输出：v1 面向自带界面/自己写日志的脚本。
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW：不弹出控制台黑框，但保留脚本自己创建的 WinForms 等窗口。
            cmd.creation_flags(0x0800_0000);
        }

        let started = Instant::now();
        match cmd.spawn() {
            Ok(child) => {
                tracing::info!("手动脚本已启动 id={} pid={}", entry.id, child.id());
                self.children.insert(entry.id.clone(), child);
                self.records.insert(
                    entry.id.clone(),
                    RunRecord {
                        state: RunState::Running,
                        started_at,
                        finished_at: None,
                        started,
                    },
                );
                Ok(())
            }
            Err(e) => {
                let message = format!("启动失败：{e}");
                tracing::warn!("手动脚本启动失败 id={}: {e}", entry.id);
                self.records.insert(
                    entry.id.clone(),
                    RunRecord {
                        state: RunState::Failed(message.clone()),
                        started_at,
                        finished_at: None,
                        started,
                    },
                );
                Err(message)
            }
        }
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.records.get(id).is_some_and(RunRecord::is_running)
    }

    pub fn record(&self, id: &str) -> Option<&RunRecord> {
        self.records.get(id)
    }

    /// 页面「状态」一栏的文案；没运行过就是「尚未运行」。
    pub fn status_text(&self, id: &str) -> String {
        self.records
            .get(id)
            .map(RunRecord::status_text)
            .unwrap_or_else(|| "尚未运行".to_string())
    }
}

#[cfg(test)]
mod tests;
