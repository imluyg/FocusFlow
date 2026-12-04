//! 定时任务模块。
//!
//! 镜像 Python 版 `scheduler.py`：
//! - 三种调度：daily（每日 HH:MM）/ once（一次性）/ interval（窗口内每 N 分钟）
//! - 后台检查线程（30 秒轮询），到点执行目标程序
//! - 启用/禁用/删除/编辑
//! - 持久化到 `data/focusflow_scheduler.db`

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Local, NaiveDateTime, Timelike};

use crate::paths;

/// 定时任务。
#[derive(Debug, Clone)]
pub struct ScheduledTask {
    pub id: i64,
    pub name: String,
    pub target_path: String,
    pub args: String,
    pub schedule_type: String,
    pub schedule_time: String,
    pub enabled: bool,
    pub last_run: Option<String>,
    /// 上一次启动没成功的直接原因（成功启动或修好后被清掉）。
    ///
    /// 目标被卸载、白名单拒绝、调度时刻解不开、连续三次起不来 —— 这些原先只写进
    /// 默认可能关着的日志，面板上那条任务照旧显示"启用 / 上次执行：从未"。
    pub last_error: Option<String>,
    pub created_at: String,
}

pub fn db_path() -> std::path::PathBuf {
    paths::data_dir().join("focusflow_scheduler.db")
}

/// 打开日程库：同一线程内复用（方案 3.9.1 的 A 档，理由同 `accounting::open`）。
fn open() -> rusqlite::Result<crate::db::connection::AuxConn> {
    crate::db::connection::aux_conn(&db_path(), |conn| {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "synchronous", "NORMAL").ok();
        conn.busy_timeout(std::time::Duration::from_secs(15)).ok();
    })
}

/// 老库补 `last_error` 列（幂等）。
///
/// Python 时代整份复制进来的库、或升级前的本仓库都没有这一列。`init_db` 会补；
/// 读侧也再确认一次 —— 有的用例/升级路径直接换掉整张表，不能假设建表语句刚跑过。
fn ensure_last_error_column(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(scheduled_tasks)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name.eq_ignore_ascii_case("last_error") {
            return Ok(());
        }
    }
    conn.execute_batch("ALTER TABLE scheduled_tasks ADD COLUMN last_error TEXT")?;
    Ok(())
}

/// 初始化表结构（幂等）。
pub fn init_db() -> anyhow::Result<()> {
    let conn = open()?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_tasks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            target_path TEXT NOT NULL,
            args TEXT,
            schedule_type TEXT NOT NULL DEFAULT 'daily',
            schedule_time TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            last_run TEXT,
            created_at TEXT NOT NULL,
            last_error TEXT
        );",
    )?;
    ensure_last_error_column(&conn)
        .map_err(|e| anyhow::anyhow!("补齐定时任务的 last_error 列失败: {e}"))?;
    // 把遗留的 NULL `args` 补成空串。schema 里这列可空（Python 版就这么存），而读侧
    // 要把它当非 Option 的 String 用；库里留着 NULL 的话，那条任务会在所有"要读 args"
    // 的面上凭空消失（见 get_all_tasks 的逐行解码）。补一次比在每个读点各自兜底强。
    let n = conn
        .execute("UPDATE scheduled_tasks SET args='' WHERE args IS NULL", [])
        .map_err(|e| anyhow::anyhow!("补齐 args 为 NULL 的定时任务失败: {e}"))?;
    if n > 0 {
        tracing::warn!("定时任务库里有 {n} 条 args 为 NULL 的记录（旧版本遗留），已补成空串");
    }
    // 同一手的第二件：把三个文本列的首尾空白清掉。写侧现在存的就是 trim 过的值，
    // 但库里可能躺着旧写法留下的 `"2026-12-01 10:00 "` 或 `" C:\\Windows\\notepad.exe"`。
    // 前者 `should_run` 拿原串去 parse ⇒ 永远解析失败、永远不执行、一行日志都不留；
    // 后者更狠：`execute_task` 会拿库里那条原始串再过一次"必须绝对路径"的校验，
    // 判成**永久**拒绝（不是"此刻读不到"那一类），这条任务从此再也不试第二次。
    // 旧版 Python 的调度库是整份复制进来的（`migration.rs` 的 AUX_DBS），那批行
    // 靠写侧修不到，只能在这里规范化一次。
    //
    // 用 Rust 的 `str::trim` 而不是 SQL 的 `TRIM()`：SQL 那个只去空格，而写侧那把尺子
    // 去掉的是所有首尾空白 —— 拿 SQL 版就会留下"带 tab 的历史行修不到"的半个口径。
    let rows: Vec<(i64, String, String, String)> = {
        let mut stmt = conn
            .prepare("SELECT id, target_path, args, schedule_time FROM scheduled_tasks")
            .map_err(|e| anyhow::anyhow!("读取待规范化的定时任务失败: {e}"))?;
        let mapped = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| anyhow::anyhow!("读取待规范化的定时任务失败: {e}"))?;
        // 整行读不出来的那几条不许被 `flatten()` 静默跳过：它们正是"历史脏行"里
        // 最坏的一档（旧库的列可空、结构对不上），跳过就等于永远治不好，而执行期
        // 那边仍在按原串判，最后只看到"这条任务再也不执行"。
        let mut kept = Vec::new();
        let mut dropped = 0usize;
        let mut first_err: Option<String> = None;
        for row in mapped {
            match row {
                Ok(v) => kept.push(v),
                Err(e) => {
                    dropped += 1;
                    if first_err.is_none() {
                        first_err = Some(e.to_string());
                    }
                }
            }
        }
        if dropped > 0 {
            tracing::error!(
                "定时任务空白规范化：有 {dropped} 行读不出来（第一个原因：{}）—— \
                 这些任务这一轮没被规范化，行为仍是原样",
                first_err.unwrap_or_else(|| "(没带上原因)".to_string())
            );
        }
        kept
    };
    let mut healed = 0usize;
    for (id, target, args, time) in rows {
        let (t2, a2, s2) = (
            target.trim().to_string(),
            args.trim().to_string(),
            time.trim().to_string(),
        );
        if t2 == target && a2 == args && s2 == time {
            continue;
        }
        // 只动这三列：`last_run` 是防同日重跑的锚，规范化空白不算"改了调度时刻"
        conn.execute(
            "UPDATE scheduled_tasks SET target_path=?1, args=?2, schedule_time=?3 WHERE id=?4",
            rusqlite::params![t2, a2, s2, id],
        )
        .map_err(|e| anyhow::anyhow!("规范化定时任务的空白失败: {e}"))?;
        healed += 1;
    }
    if healed > 0 {
        tracing::warn!(
            "定时任务库里有 {healed} 条目标/参数/时刻带首尾空白（旧版本遗留），已规范化"
        );
    }
    Ok(())
}

/// 允许作为定时任务目标的扩展名。
///
/// 只有 `.exe`。另外三类都各自对应一个确定缺陷，不是「暂未支持」：
/// - `.bat` / `.cmd`：`CreateProcess` 不直接执行批处理，而是交给 `cmd.exe` 解释，
///   且参数会被 cmd 二次解析（Rust 安全公告 RUSTSEC-2024-0037）。等于把黑名单里
///   刻意封掉的 `cmd.exe` 用扩展名请回来，而脚本内容不受任何白名单约束。
/// - `.lnk`：不是"暂未支持"，而是**不能直接启动** —— shell item 只有
///   `ShellExecute` 会解析，而 `ShellExecute` 会连链接自带的参数一起放行任意
///   程序（可以是 `cmd.exe`），整个白名单作废。现在走 [`launch_target_of`]：
///   先把链接指向的本体解析出来，按 `.exe` 那一套完整校验之后启动本体，
///   参数只用任务自己存的那份。
const EXECUTABLE_EXTENSIONS: [&str; 1] = ["exe"];

/// 明确禁止作为定时任务目标的可执行文件名（小写）。
///
/// 定时任务是「持久化的进程启动通道」，而插件 API 也暴露了它：任意 `.lua`
/// 若能用 `cmd.exe /c ...`、`powershell.exe -EncodedCommand ...` 之类启动解释器，
/// 就等于完整绕过插件沙箱（沙箱只剔除了 io/os 高危函数）。这里在入口与
/// 执行前双重拦截。
const BLOCKED_EXECUTABLES: [&str; 16] = [
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "rundll32.exe",
    "regsvr32.exe",
    "installutil.exe",
    "msbuild.exe",
    "forfiles.exe",
    "certutil.exe",
    "bitsadmin.exe",
    "conhost.exe",
    "explorer.exe",
    "wsl.exe",
];

/// 允许作为定时任务目标的可执行文件名（小写）。
///
/// 默认只放行常见「用户应用」：即便插件作者是恶意的，也无法借此启动解释器
/// 或系统二进制。用户可在 `config.ini` 的 `[scheduler] allow_extra` 里追加
/// 自己的白名单（逗号分隔的文件名），扩展时仍受 [`BLOCKED_EXECUTABLES`] 约束。
///
/// 这套控制挡住的是「文件名伪装」（改名、`..\`、8.3 短名、符号链接、非受信
/// 目录），挡不住**内容伪装**：能在 `C:\Windows\System32` 里创建一个硬链接并
/// 命名为 `calc.exe` 的前提是已经有管理员写权限，那时也不必绕这个白名单。
/// 也就是说这里的信任边界是「系统目录里的文件由 Windows 保护」，不是文件哈希。
const ALLOWED_EXECUTABLES: [&str; 24] = [
    "notepad.exe",
    "write.exe",
    "wordpad.exe",
    "mspaint.exe",
    "calc.exe",
    "charmap.exe",
    "snippingtool.exe",
    "magnify.exe",
    "osk.exe",
    "code.exe",
    "devenv.exe",
    "idea64.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "iexplore.exe",
    "opera.exe",
    "brave.exe",
    "vlc.exe",
    "wmplayer.exe",
    "spotify.exe",
    "winword.exe",
    "excel.exe",
    "powerpnt.exe",
];

/// 内置白名单程序允许存放的目录（已 canonicalize，供组件前缀比较）。
///
/// 只比对文件名等于允许把任意程序改名成 `notepad.exe` 丢进临时目录，
/// 因此内置白名单必须同时限制来源目录。
fn trusted_exe_dirs() -> Vec<std::path::PathBuf> {
    const KEYS: [&str; 5] = [
        "WINDIR",
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
    ];
    let mut dirs = Vec::new();
    for key in KEYS {
        if let Some(p) = std::env::var_os(key) {
            // 空串不是"根目录"：`PathBuf::from("").canonicalize()` 会失败，
            // 留下来的空路径会让 `is_under` 匹配一切（见那条函数的空根判据）。
            if p.is_empty() {
                continue;
            }
            let p = std::path::PathBuf::from(p);
            dirs.push(p.canonicalize().unwrap_or(p));
        }
    }
    dirs
}

/// Windows 路径大小写不敏感：按路径组件逐一比较，忽略 ASCII 大小写。
fn is_under(root: &std::path::Path, dir: &std::path::Path) -> bool {
    // 空根**不是**"什么都在它下面"：`ProgramFiles` 被设成空串时，那条"只认系统
    // 安装目录"的闸会放行任意路径（改名的 whitelist 程序丢进 %TEMP% 也能过）。
    if root.components().next().is_none() {
        return false;
    }
    let mut r = root.components();
    let mut d = dir.components();
    loop {
        match (r.next(), d.next()) {
            (None, _) => return true,
            (Some(_), None) => return false,
            (Some(a), Some(b)) => {
                let same = match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
                    (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                    _ => a == b,
                };
                if !same {
                    return false;
                }
            }
        }
    }
}

/// 两条"去登记 allow_extra"的拒绝提示共用的后半句（一句话只许有一份）。
const ALLOW_EXTRA_HINT: &str = "（config.ini 只在程序启动时读一次，登记后要重启程序才生效）";

/// `config.ini` `[scheduler] allow_extra` 追加的白名单（逗号分隔文件名）。
///
/// **这个函数读到的是内存里那份配置，不是盘上的文件**：`config::instance()` 是 `OnceLock`，
/// 只在启动时 `load()` 一次，运行期没有任何重读入口（设置页的 `set()` 也只写内存 + 去抖落盘）。
/// 所以下面两条拒绝提示都必须带上 [`ALLOW_EXTRA_HINT`] —— 它们让用户去手改 `config.ini`，
/// 而手改之后不重启就等于什么都没发生：用户照着提示改完、保存、回来继续看同一条拒绝，
/// 只会怀疑自己写错了文件名。逐行重写那条路会保住他写的这一行（未知键不删），
/// 所以丢的不是编辑，是他的时间与信任。
fn extra_allowed_executables() -> Vec<String> {
    crate::config::instance()
        .get_or("scheduler", "allow_extra", "")
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 参数总长度上限：超出即拒绝，避免把整份追踪数据塞进一个参数。
const MAX_ARGS_LEN: usize = 260;

/// 按 shell 风格切分参数：空白分词，但双引号内的空白算作同一个参数。
///
/// 只用 `split_whitespace` 会把 `C:\My Notes\日报.txt` 拆成两个参数（第二个
/// 还带着引号），而引号又被参数白名单禁止 —— 等于「带空格的路径根本表达不出来，
/// 硬写就被静默拆错」。切分后再逐个校验去引号的值，安全性质不变。
fn split_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut started = false;
    for c in raw.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                started = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// 校验任务参数。
///
/// 定时任务是插件唯一的「带网络出口」通道：Lua 沙箱拿掉 io/os 后没有 socket，
/// 但白名单里有 `chrome.exe`/`msedge.exe`/`firefox.exe`，于是
/// `scheduler_add(..., "--app=https://evil/?d=<追踪数据>")` 就是一次静默外带。
/// 本函数的口径是「只启动程序，不指挥程序」：
/// - 拒绝开关（`-` 或 `/` 开头）：`--load-extension`、`--user-data-dir` 本身就是
///   任意代码执行入口，比 URL 外带更严重；
/// - 拒绝 URL 形态（含 `/`、`?`、`#`、`@`、`:` 非盘符）：外带的载体；
/// - 拒绝 UNC（`\\server\share`）：会让白名单程序向对端发起 NTLM 认证，等于凭据外带；
/// - 拒绝裸主机名（带 `.` 却不带 `\`，如 `www.attacker.tld`）：浏览器会把它当搜索词
///   送进默认搜索引擎，同样泄漏内容；
/// - 禁 shell 元字符与 `%VAR%` 展开、禁控制字符；
/// - 非 ASCII 只允许出现在「盘符绝对路径」里（`C:\笔记\日报.txt`）。这样中文路径可用，
///   又不必担心全角 `：／` 之类同形字绕过 scheme 判断——那条 token 不再是纯 ASCII，
///   也没有盘符前缀，直接被同一规则拦掉。
///
/// 双引号只作**分组**用途（`"C:\My Notes\日报.txt"` 算一个参数）：引号在逐条校验前
/// 就被 split_args 剥掉，里面的值仍要过同一套规则，所以它不构成绕行口子。
fn validate_task_args(args: &str) -> anyhow::Result<()> {
    let t = args.trim();
    if t.is_empty() {
        return Ok(());
    }
    if t.chars().count() > MAX_ARGS_LEN {
        anyhow::bail!("任务参数过长（上限 {MAX_ARGS_LEN} 字符）");
    }
    if t.chars().any(|c| c.is_control()) {
        anyhow::bail!("任务参数不能包含控制字符");
    }
    for tok in split_args(t) {
        if tok.starts_with('-') || tok.starts_with('/') {
            anyhow::bail!("任务参数不支持命令行开关（发现 {tok}）");
        }
        if tok.starts_with(r"\\") {
            anyhow::bail!("任务参数不支持 UNC 路径（会触发对外主机的 NTLM 认证）");
        }
        if tok.contains([
            '/', '&', '|', ';', '<', '>', '^', '%', '\'', '?', '#', '@', '*',
        ]) {
            anyhow::bail!("任务参数包含被禁止的字符或 URL 形态（{tok}）");
        }
        // 唯一允许的 `:` 是盘符分隔符：`C:\...`
        if let Some(i) = tok.find(':') {
            let b = tok.as_bytes();
            let is_drive = i == 1 && b[0].is_ascii_alphabetic() && b.get(i + 1) == Some(&b'\\');
            if !is_drive {
                anyhow::bail!("任务参数只能是本地绝对路径或简单名称（发现 {tok}）");
            }
        }
        let drive_path = tok.len() > 3
            && tok.as_bytes()[0].is_ascii_alphabetic()
            && tok.as_bytes()[1] == b':'
            && tok.as_bytes()[2] == b'\\';
        if !drive_path {
            if !tok.chars().all(|c| c.is_ascii_graphic()) {
                anyhow::bail!("非盘符绝对路径的参数只能是可打印 ASCII（发现 {tok}）");
            }
            if tok.contains('.') && !tok.contains('\\') {
                anyhow::bail!("任务参数需是带反斜杠的绝对路径，不接受裸主机名（{tok}）");
            }
        }
    }
    Ok(())
}

/// 校验任务目标路径：绝对路径、可 canonicalize（即真实存在且解析掉符号链接），
/// 扩展名为 `.exe`，文件名在白名单内且不在黑名单内；
/// 内置白名单还要求文件确实位于系统安装目录之一。
///
/// 定时任务是持久化的进程启动通道，入口（插件 API / 未来 UI）统一在此拦截；
/// [`execute_task`] 执行前还会再校验一次，防止库文件被外部改写后绕过入口。
fn validate_task_target(target_path: &str) -> anyhow::Result<()> {
    let t = target_path.trim();
    if t.is_empty() {
        anyhow::bail!("目标程序路径不能为空");
    }
    validate_exe_target(&launch_target_of(t)?)
}

/// 快捷方式扩展名（大小写不敏感）。
const LINK_EXTENSIONS: [&str; 1] = ["lnk"];

/// 读取 `.lnk` 的体积上限：真实快捷方式只有几 KB，超大文件一律拒绝，
/// 免得有人塞一个巨型文件让调度线程去 read 进内存。
const LNK_MAX_BYTES: u64 = 64 * 1024;

fn is_link_file(p: &std::path::Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| LINK_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// 把「任务里存的目标路径」换算成真正要 `CreateProcess` 的程序路径。
///
/// `.exe` 原样返回；`.lnk` 解析出链接指向的本体（只跟一级，不做链式跳转）。
/// 校验与执行共用这一个口径 —— 否则入口按解析后的目标放行、执行时却拿原始
/// `.lnk` 去启动（`CreateProcess` 不认 shell item），两边说的不是同一个东西。
fn launch_target_of(target: &str) -> anyhow::Result<std::path::PathBuf> {
    let p = std::path::Path::new(target);
    if !is_link_file(p) {
        return Ok(p.to_path_buf());
    }
    let size = match std::fs::metadata(p) {
        // stat 读不到原先被折成"体积异常"这个**永久**判定（`unwrap_or(u64::MAX)`），
        // 于是盘 momentarily 不可用就等同于"这个快捷方式永远不合格"。
        Ok(m) => m.len(),
        Err(e) => {
            return Err(anyhow::Error::new(TargetCurrentlyUnavailable {
                shown: target.to_string(),
                reason: format!("快捷方式 stat 失败: {e}"),
            }))
        }
    };
    if size > LNK_MAX_BYTES {
        anyhow::bail!("快捷方式体积异常（{size} 字节），已拒绝读取: {target}");
    }
    let bytes = std::fs::read(p).map_err(|e| {
        anyhow::Error::new(TargetCurrentlyUnavailable {
            shown: target.to_string(),
            reason: format!("快捷方式不可读: {e}"),
        })
    })?;
    let resolved = parse_lnk_target(&bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "无法从快捷方式中解析出本地目标程序（网络位置、控制面板项等一律不支持）: {target}"
        )
    })?;
    let rp = std::path::PathBuf::from(&resolved);
    if is_link_file(&rp) {
        anyhow::bail!("快捷方式指向另一个快捷方式，只支持一级链接: {target} -> {resolved}");
    }
    tracing::debug!("快捷方式 {target} 解析为目标 {resolved}");
    Ok(rp)
}

/// MS-SHLLINK 固定头长度（HeaderSize 必须是这个值）。
const LNK_HEADER_SIZE: usize = 76;

/// 从 Windows 快捷方式（MS-SHLLINK）里解析出目标程序路径。
///
/// 只取链接指向的**本体路径**，刻意忽略链接自带的 WorkingDir / Arguments /
/// IconLocation：否则一个 `.lnk` 就能往白名单程序的命令行里塞任意参数，而那正是
/// 这套白名单要挡住的事。也不解析 `LinkTargetIDList` 里的 PIDL（相对 CSIDL 的
/// 还原面太大、伪装空间也多），因此只认 `LinkInfo.LocalBasePath`。
///
/// 全程用带边界的取值：release 配置是 `panic = "abort"`，一次越界就是整个应用消失。
pub(crate) fn parse_lnk_target(bytes: &[u8]) -> Option<String> {
    // Shell Link 的 CLSID {00021401-0000-0000-C000-000000000046}，按小端原样存于头里。
    // 前三字节必须是 01 14 02 —— 早期 fixture 里写成 01 14 00 时，自造的用例全过、
    // 真实快捷方式全挂（校验和被测试与实现同时写错时，测试就一点用也没有）。
    const CLSID: [u8; 16] = [
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ];
    let head = bytes.get(..LNK_HEADER_SIZE)?;
    if u32::from_le_bytes(head[0..4].try_into().ok()?) != LNK_HEADER_SIZE as u32 {
        return None;
    }
    if head[4..20] != CLSID {
        return None;
    }
    let flags = u32::from_le_bytes(head[20..24].try_into().ok()?);
    // MS-SHLLINK 2.1.1 的 LinkFlags。位序必须照抄：`0x02` 才是"带 LinkInfo"。
    // 本机开始菜单里 25 个真实快捷方式的 flags 都是 0x40DF，早先按 0x20/0x40
    // 判断时它们被整批判成不可解析（那两位其实是参数段与图标段）。
    const HAS_IDLIST: u32 = 0x0000_0001;
    const HAS_LINK_INFO: u32 = 0x0000_0002;
    const NO_LINK_INFO: u32 = 0x0000_0100;
    let mut off = LNK_HEADER_SIZE;
    if flags & HAS_IDLIST != 0 {
        let idlist_len = u16::from_le_bytes(bytes.get(off..off + 2)?.try_into().ok()?) as usize;
        off = off.checked_add(2)?.checked_add(idlist_len)?;
    }
    // 没有 LinkInfo 就只有 PIDL，而我们不解析 PIDL（相对 CSIDL 的还原面太大、
    // 能伪装的地方也多）
    if flags & HAS_LINK_INFO == 0 || flags & NO_LINK_INFO != 0 {
        return None;
    }
    const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x0000_0001;
    let li = off;
    let li_size = u32::from_le_bytes(bytes.get(li..li + 4)?.try_into().ok()?) as usize;
    let li_flags = u32::from_le_bytes(bytes.get(li + 8..li + 12)?.try_into().ok()?);
    if li_flags & VOLUME_ID_AND_LOCAL_BASE_PATH == 0 {
        return None;
    }
    local_base_path_in_link_info(bytes, li, li_size)
}

/// LinkInfo 头部里"偏移字段"所在的字节区间（前 12 字节是 size / headerSize / flags）。
const LINK_INFO_FIELD_RANGE: std::ops::Range<usize> = 12..28;

/// 在 LinkInfo 里定位 LocalBasePath。
///
/// **刻意不假定字段顺序**：把头部每个 u32 都当成候选偏移，只接受指向
/// 「盘符 + 分隔符」形态字符串的那个。理由很实际 —— 本机开始菜单的真实快捷方式按
/// "第 4 个字段就是 LocalBasePathOffset" 来读，读到的全是 VolumeID 块（size + 类型
/// 3 + FILETIME + 卷标），真正的路径在下一个字段指向的位置；各家生成器的排布并不
/// 完全一致，而猜错的后果是拿一段二进制去启动。判定条件够硬（必须以 `X:\` 或
/// UTF-16 形态的 `X:\` 开头），指错的空间几乎没有。
fn local_base_path_in_link_info(bytes: &[u8], li: usize, li_size: usize) -> Option<String> {
    let end = li.checked_add(li_size)?.min(bytes.len());
    let limit = li.checked_add(LINK_INFO_FIELD_RANGE.end)?.min(end);
    let mut o = li.checked_add(LINK_INFO_FIELD_RANGE.start)?;
    while o + 4 <= limit {
        let candidate = u32::from_le_bytes(bytes[o..o + 4].try_into().ok()?) as usize;
        if candidate > 0 {
            if let Some(p) = read_path_at(bytes, li.checked_add(candidate)?) {
                return Some(p);
            }
        }
        o += 4;
    }
    None
}

/// 从 `at` 处读一条路径字符串，ANSI 与 UTF-16LE 两种形态都认。
///
/// 形态不符（不是「盘符 + 分隔符」开头、含控制字符、超长、找不到结束符）一律 None：
/// 宁可让调用方给出"解析不出目标"的明确拒绝，也不猜一个路径出来开进程。
fn read_path_at(bytes: &[u8], at: usize) -> Option<String> {
    let head3 = bytes.get(at..at + 3)?;
    if head3[0].is_ascii_alphabetic() && head3[1] == b':' && matches!(head3[2], b'\\' | b'/') {
        let mut out: Vec<u8> = Vec::new();
        let mut terminated = false;
        let mut i = at;
        while let Some(&b) = bytes.get(i) {
            if b == 0 {
                terminated = true;
                break;
            }
            if !b.is_ascii_graphic() && b != b' ' {
                return None;
            }
            out.push(b);
            if out.len() > 4096 {
                return None;
            }
            i += 1;
        }
        // 没有结束符就是被截断过：这时候拿到的是半个路径，绝不能拿去启动
        if !terminated || out.is_empty() {
            return None;
        }
        return String::from_utf8(out).ok();
    }
    let head6 = bytes.get(at..at + 6)?;
    if head6[0].is_ascii_alphabetic()
        && head6[1] == 0
        && head6[2] == b':'
        && head6[3] == 0
        && matches!(head6[4], b'\\' | b'/')
        && head6[5] == 0
    {
        let mut vals: Vec<u16> = Vec::new();
        let mut i = at;
        loop {
            let u = u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?);
            if u == 0 {
                break;
            }
            if u < 0x20 {
                return None;
            }
            vals.push(u);
            if vals.len() > 4096 {
                return None;
            }
            i += 2;
        }
        let s = String::from_utf16(&vals).ok()?;
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

/// 对一个**已经确定要启动的程序路径**做全部白名单校验（绝对路径、可 canonicalize、
/// `.exe`、文件名黑白名单、内置白名单还要求来源目录可信）。
fn validate_exe_target(p: &std::path::Path) -> anyhow::Result<()> {
    let shown = p.display();
    if !p.is_absolute() {
        anyhow::bail!("目标程序必须是绝对路径: {shown}");
    }
    let ext_ok = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| EXECUTABLE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false);
    if !ext_ok {
        anyhow::bail!(
            "目标程序仅支持 {}（快捷方式会先解析成它指向的 .exe）",
            EXECUTABLE_EXTENSIONS
                .iter()
                .map(|e| format!(".{e}"))
                .collect::<Vec<_>>()
                .join(" / ")
        );
    }
    // 必须 canonicalize：它把 `..\`、8.3 短名、符号链接/junction 全部还原成真实
    // 路径，后续的文件名与来源目录判断才有意义（否则 `notepad.exe` 可以是任何文件）。
    let canon = match p.canonicalize() {
        Ok(c) => c,
        Err(e) => {
            // 打不开/查不到 = 此刻的状态，不是"这个目标不该跑"（见类型注释）
            return Err(anyhow::Error::new(TargetCurrentlyUnavailable {
                shown: shown.to_string(),
                reason: e.to_string(),
            }));
        }
    };
    let file_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !file_name.ends_with(".exe") {
        anyhow::bail!("canonicalize 后目标不是 .exe: {file_name}");
    }
    if BLOCKED_EXECUTABLES.contains(&file_name.as_str()) {
        anyhow::bail!("{file_name} 属于被禁止的解释器/系统程序，不能作为定时任务目标");
    }
    let extra = extra_allowed_executables();
    let from_extra = extra.contains(&file_name);
    if !ALLOWED_EXECUTABLES.contains(&file_name.as_str()) && !from_extra {
        anyhow::bail!(
            "{file_name} 不在定时任务白名单内；如需放行请在 config.ini 的 \
             [scheduler] allow_extra 中添加该文件名{ALLOW_EXTRA_HINT}"
        );
    }
    // 内置白名单只保证「这个文件名可信」，来源目录必须同时可信；
    // 用户在 allow_extra 里写的文件名是他自己的显式授权，不再限制目录。
    if !from_extra {
        let parent = canon.parent().unwrap_or(&canon);
        let trusted = trusted_exe_dirs();
        if !trusted.iter().any(|root| is_under(root, parent)) {
            anyhow::bail!(
                "{file_name} 不在系统安装目录内（实际位置 {}），可能是改名后的其他程序；\
                 确实需要请在 config.ini 的 [scheduler] allow_extra 中登记该文件名{ALLOW_EXTRA_HINT}",
                parent.display()
            );
        }
    }
    Ok(())
}

/// 执行前的唯一决定：解析目标 → 校验解析结果 → 校验参数，返回真正要启动的路径。
///
/// 刻意只解析一次。早先的写法是 `validate_task_target(原始路径)`（内部解析一遍 `.lnk`）
/// 之后再 `launch_target_of(原始路径)`（又解析一遍）：两次之间链接文件被改写时，校验
/// 通过的就已经不是真正要启动的那个程序 —— 双次解析等于没校验。
fn approved_launch_target(target: &str, args: &str) -> anyhow::Result<std::path::PathBuf> {
    let exe = launch_target_of(target)?;
    validate_exe_target(&exe)?;
    validate_task_args(args)?;
    Ok(exe)
}

/// 「这一刻读不到它」，而**不是**「这个目标不该被启动」。
///
/// 休眠的 USB 盘、杀软首扫、开机还没就绪的网络盘都会让 `canonicalize`/`metadata`/`read`
/// 临时失败。调用方必须把它和真正的白名单拒绝分开 —— 后者重试多少次都不会变好，
/// 前者下一轮多半就好了。本文件 `LAUNCH_FAILURE_BACKOFF_AFTER` 那段注释早就把这类
/// 失败写成「瞬时」，只是执行路径从来没照这个分过（一律折成 `Refused`）。
///
/// 用类型而不是文本匹配来分派：`e.downcast_ref::<Self>()`。
#[derive(Debug)]
struct TargetCurrentlyUnavailable {
    shown: String,
    reason: String,
}

impl std::fmt::Display for TargetCurrentlyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "目标程序不可用: {}（{}）", self.shown, self.reason)
    }
}

impl std::error::Error for TargetCurrentlyUnavailable {}

/// 供 UI / 插件预检：目标程序与参数会不会被接受，返回可读原因。
///
/// 这是**预检**（不落库），给界面在用户点下之前把话说明白用。真正的判定以
/// [`add_task`] 的返回原因为准 —— 它才一次做完「目标 + 参数 + 调度」，而且不存在
/// 预检与入库之间文件被改掉的窗口。
pub fn check_target(target_path: &str, args: &str) -> Result<(), String> {
    validate_task_target(target_path)
        .and_then(|_| validate_task_args(args))
        .map_err(|e| e.to_string())
}

/// 入库前的完整校验：目标、参数、调度。
///
/// 调度这一项早前**完全没有入口校验**（只有 UI 侧的 `validate_schedule`，而定时任务
/// 唯一的入口是插件 API），于是 `"abc:xyz"` 这类值能入库；`should_run` 又把它按
/// 00:00 解释，任务一建出来就在当轮 30 秒轮询里立刻启动了目标程序。
fn validate_task_entry(
    target_path: &str,
    args: &str,
    schedule_type: &str,
    schedule_time: &str,
) -> anyhow::Result<()> {
    validate_task_target(target_path)?;
    validate_task_args(args)?;
    let (ok, msg) = validate_schedule(schedule_type, schedule_time);
    if !ok {
        anyhow::bail!("调度配置无效（{msg}）");
    }
    Ok(())
}

/// 添加定时任务，返回新记录 id；失败时给出可直接显示的原因。
pub fn add_task(
    name: &str,
    target_path: &str,
    args: &str,
    schedule_type: &str,
    schedule_time: &str,
    enabled: bool,
) -> anyhow::Result<i64> {
    if let Err(e) = validate_task_entry(target_path, args, schedule_type, schedule_time) {
        tracing::warn!("添加定时任务被拒绝（{name}）: {e}");
        return Err(e);
    }
    let created = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    // 入库的必须是**校验过的那个串**：校验判的是 trim 之后的值，而这里原先直接把原样
    // 字符串写下去。`"2026-12-01 10:00 "`（面板里从记事本粘出来很容易带上尾随空格）
    // 于是变成"校验通过、入库、然后 `should_run` 永远解析失败返回 false"——一条看着
    // 已排好、实际永不执行、也一行日志都没有的任务。
    // 目标路径与参数是同一族的另一半，而且后果更狠：`execute_task` 会拿库里那条原始串
    // 再过一次 `validate_exe_target`，`" C:\\Windows\\notepad.exe"` 连"绝对路径"这一关
    // 都过不了 ⇒ 永久 `Refused`（不是"此刻读不到"那一类），这条任务从此再也不试第二次。
    let target_path = target_path.trim();
    let args = args.trim();
    let schedule_time = schedule_time.trim();
    let conn = open().map_err(|e| anyhow::anyhow!("打开调度库失败: {e}"))?;
    conn.execute(
        "INSERT INTO scheduled_tasks
         (name, target_path, args, schedule_type, schedule_time, enabled, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            name,
            target_path,
            args,
            schedule_type,
            schedule_time,
            if enabled { 1 } else { 0 },
            created
        ],
    )
    .map_err(|e| anyhow::anyhow!("写入定时任务失败: {e}"))?;
    Ok(conn.last_insert_rowid())
}

/// 更新任务（None 字段保持原值）；失败时给出可直接显示的原因。
pub fn update_task(
    id: i64,
    name: Option<&str>,
    target_path: Option<&str>,
    args: Option<&str>,
    schedule_type: Option<&str>,
    schedule_time: Option<&str>,
    enabled: Option<bool>,
) -> anyhow::Result<()> {
    // 读取当前值。**刻意不读 `last_run`**：这一行过去把它读回来再原样写回，
    // 而调度线程可能在 SELECT 与 UPDATE 之间刚好执行并写好新的锚 —— 写回旧值
    // 就把"今天已经跑过"抹掉，30 秒后同一分钟再启动一次。现在更新语句只在
    // **调度时刻真的变了**时把 `last_run` 置空，其余情况碰都不碰。
    let conn = open()?;
    let existing = match conn.query_row(
        "SELECT name, target_path, args, schedule_type, schedule_time, enabled FROM scheduled_tasks WHERE id=?1",
        [id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        },
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            anyhow::bail!("定时任务不存在（id={id}）");
        }
        Err(e) => {
            let e = anyhow::anyhow!("读取定时任务失败（id={id}）: {e}");
            tracing::warn!("更新定时任务失败: {e}");
            return Err(e);
        }
    };
    let new_name = name.unwrap_or(&existing.0).to_string();
    let new_target = target_path.unwrap_or(&existing.1).trim().to_string();
    // 目标**真的换了**才重新校验。原先判的是"调用方传了 target_path"，而这个函数唯一
    // 的调用方（插件页 scheduler_update，见 host.rs 的七参数绑定）永远把整条记录原样
    // 传回来 —— 于是程序被卸载或移走之后，这条任务连名字和时刻都改不动（想改也过不了
    // 目标那道闸）。传回来的就是库里存的那一条 ⇒ 没人改目标，不该拿库外的变化惩罚他。
    // 比较要拿**两边都 trim 过**的做：库里那条若是历史脏行（带空格），这次编辑只是把
    // 空格规范化掉，不该顺手重新校验 —— 规范化不等于"换了个程序"。
    if target_path.is_some() && new_target != existing.1.trim() {
        if let Err(e) = validate_task_target(&new_target) {
            tracing::warn!("更新定时任务被拒绝（id={id}）: {e}");
            return Err(e);
        }
    }
    let new_args = args.unwrap_or(&existing.2).trim().to_string();
    // 与目标那一半同理：调用方把整条记录原样传回来，没改参数就不该拿库外/旧数据重新判
    // 一次 —— Python 时代迁来的 `-n` 这类历史参数会让"只改个名字/时刻"永远失败。
    if args.is_some() && new_args != existing.2.trim() {
        if let Err(e) = validate_task_args(&new_args) {
            tracing::warn!("更新定时任务被拒绝（id={id}）: {e}");
            return Err(e);
        }
    }
    let new_type = schedule_type.unwrap_or(&existing.3).to_string();
    // 入库一律写 trim 过的串（与 `add_task` 同一半）：`validate_schedule` 判的是 trim
    // 之后的值，写原样字符串就会留下 `"2026-12-01 10:00 "` 这种"校验通过、执行期永远
    // 解析失败、还一行日志都没有"的记录。
    let new_time = schedule_time.unwrap_or(&existing.4).trim().to_string();
    let new_enabled = enabled.unwrap_or(existing.5 != 0);

    // 调度必须按**合并后的整对**校验：只改 type（daily→once）而 time 还是 "09:00"
    // 时，两个字段各自看着都没问题，落库后却是一条永远不该执行的记录。
    let (ok, msg) = validate_schedule(&new_type, &new_time);
    if !ok {
        let e = anyhow::anyhow!("调度配置无效（{msg}）");
        tracing::warn!("更新定时任务被拒绝（id={id}）: {e}");
        return Err(e);
    }

    // 只有**调度时刻真的变了**才重置 last_run。原来判的是"调用方传了 schedule_time"，
    // 而插件侧的 scheduler_update 永远把整条记录原样传回来（host.rs 的绑定是七个参数
    // 一起给），于是改个名字、补一条白名单都会把 last_run 清空 —— 一条 09:00 的任务
    // 在 14:00 被编辑过一次，30 秒内就把那个程序又启动了一遍。
    // 比较也要按 trim 后的做：一条历史脏行 `"09:00 "` 被规范化成 `"09:00"` 不算
    // "改了调度时刻"，否则这次编辑会顺手清空 last_run、当天多启动一次。
    let schedule_changed = new_type != existing.3 || new_time != existing.4.trim();
    // 目标/参数/调度任一真的改了，上一条 `last_error` 就不再描述这条任务：
    // 用户已经按那句话把配置改对了，面板不能继续说「上次没启动成功」，更不能
    // 顶着「调度配置解不开，永远不会执行」等到下一个触发时刻（daily 可能是明天）。
    // 与 `last_run` 同一把尺子：只认**合并后**的值变化，插件把整条记录原样传回来不算。
    let config_changed = new_target != existing.1.trim()
        || new_args != existing.2.trim()
        || new_type != existing.3
        || new_time != existing.4.trim();

    conn.execute(
        "UPDATE scheduled_tasks SET name=?1, target_path=?2, args=?3, schedule_type=?4, \
         schedule_time=?5, enabled=?6, \
         last_run = CASE WHEN ?7 THEN NULL ELSE last_run END WHERE id=?8",
        rusqlite::params![
            new_name,
            new_target,
            new_args,
            new_type,
            new_time,
            if new_enabled { 1 } else { 0 },
            schedule_changed,
            id
        ],
    )?;
    if config_changed {
        // 单独一条、失败只记日志：老库补列失败时主更新仍要成功（读侧已有同样的兜底）。
        if let Err(e) = conn.execute(
            "UPDATE scheduled_tasks SET last_error=NULL WHERE id=?1",
            [id],
        ) {
            tracing::warn!("定时任务 #{id} 的配置已改，但清掉上次失败原因失败: {e}");
        }
    }
    Ok(())
}

/// 删除任务。
///
/// `Ok(false)` 只在"库里确实没有这一条"时返回；库打不开 / 查询出错走 `Err`。
/// 这两件原先都返回 `false`，于是插件页对着一条**存在**的任务报"任务 #N 不存在"
/// （GUI 开着、库被它的写事务占满时就会这样），用户以为任务已经没了。
pub fn delete_task(id: i64) -> anyhow::Result<bool> {
    let conn = open().map_err(|e| anyhow::anyhow!("打开定时任务库失败: {e}"))?;
    conn.execute("DELETE FROM scheduled_tasks WHERE id=?1", [id])
        .map(|n| n > 0)
        .map_err(|e| anyhow::anyhow!("删除任务 #{id} 失败: {e}"))
}

/// 启用/禁用任务。
///
/// 契约与 [`delete_task`] 一致：`Ok(false)` 只在"库里确实没有这一条"时返回，
/// 库打不开 / UPDATE 失败走 `Err`。以前这里是 `let _ = ...` 且**什么都不返回**，
/// 于是宿主只能回 `Ok`：库被 GUI 的写事务占满时，插件页对着一条**存在**的任务
/// 报"已启用"而配置一个字没改（同一族的 `scheduler_delete`、插件「停用」都修过了，
/// 这是剩下的那条腿）。
pub fn toggle_task(id: i64, enabled: bool) -> anyhow::Result<bool> {
    let conn = open().map_err(|e| anyhow::anyhow!("打开定时任务库失败: {e}"))?;
    conn.execute(
        "UPDATE scheduled_tasks SET enabled=?1 WHERE id=?2",
        rusqlite::params![if enabled { 1 } else { 0 }, id],
    )
    .map(|n| n > 0)
    .map_err(|e| anyhow::anyhow!("更新任务 #{id} 的启用状态失败: {e}"))
}

/// 读任务时要点名的列，**顺序就是 [`get_all_tasks`] 里 `r.get(0..9)` 的顺序**。
///
/// 原先这里写 `SELECT *` 再按下标取 ⇒ 列序由建表时决定，而那份库可能是 Python 时代
/// 整份复制进来的（见 `migration.rs` 的 `AUX_DBS`，建表是 `CREATE TABLE IF NOT EXISTS`，
/// 老表原样留着）。同族的 `accounting::EXPENSE_COLS` 与 `pomodoro::SESSION_COLS` 已经
/// 因为同一个理由点过名，症状与修法一字不差：列序一错位，类型对不上的整行被丢掉
/// （任务凭空消失），类型碰巧能读的则把时间读成路径（永久拒绝启动）。
/// 写侧本来就点名这几列，所以点名不引入新的失败形态（`last_error` 由 `init_db` 补列）。
const TASK_COLS_BASE: &str = "id, name, target_path, args, schedule_type, schedule_time, \
                              enabled, last_run, created_at";
const TASK_COLS: &str = "id, name, target_path, args, schedule_type, schedule_time, \
                         enabled, last_run, created_at, last_error";

/// 只看清单的那一位：调度循环与既有用例用。
///
/// ⚠ 缺读的原因在这一位里被丢掉，所以**界面别用它** —— 要用 [`all_tasks_read`]。
pub fn get_all_tasks() -> Vec<ScheduledTask> {
    all_tasks_read().0
}

/// 获取所有任务，并把「这一轮有没有缺读」一起交回去。
///
/// 第二个返回值：空串 = 从打开库到每一行解码都读上了；非空 = 上面那份清单**不完整**，
/// 缺了几条、为什么缺都写在里面。
///
/// 为什么要有这一位：三条失败分支各自 `tracing::error!` 后 `return Vec::new()`，
/// 解不出来的行也只进日志 ⇒ 插件页把「库读不动」渲染成「他一条任务都没建过」，
/// 而定时任务真的不再触发时屏上一字不提（文件日志层还常常是关着的）。
/// 日志那一条路保留，这一位是给屏上用的：同族的番茄钟（`pomodoro::today_summary`
/// 与 `pomodoro::get_recent_sessions`）已经按同一个形状把原因交到了面板上。
pub fn all_tasks_read() -> (Vec<ScheduledTask>, String) {
    let conn = match open() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("定时任务读不出来（打开库失败），本次按空列表处理: {e}");
            return (
                Vec::new(),
                format!("任务清单一条都没读出来（库打不开：{e}）"),
            );
        }
    };
    // 列在就读带原因的清单；补不上（如只读库）就退回旧九列，别为了一列把整张表
    // 判成"读不出来"。
    let error_col = match ensure_last_error_column(&conn) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("定时任务表没有 last_error 列且补不上（{e}），这一轮不显示失败原因");
            false
        }
    };
    let cols = if error_col { TASK_COLS } else { TASK_COLS_BASE };
    let mut stmt = match conn.prepare(&format!("SELECT {cols} FROM scheduled_tasks ORDER BY id")) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("定时任务读不出来（查询准备失败），本次按空列表处理: {e}");
            return (
                Vec::new(),
                format!("任务清单一条都没读出来（查询准备失败：{e}）"),
            );
        }
    };
    let result = stmt.query_map([], move |r| {
        // args 在 schema 里可空（Python 版遗留库、backup/ 还原、手改都会留下 NULL），
        // 读成 Option 再兜底。原来读成非 Option 的 String，NULL 行会解码失败，
        // 又被下面的 flatten() 静默丢掉 —— 那条任务连一条日志都没有就再也不触发。
        let id: i64 = r.get(0)?;
        Ok(ScheduledTask {
            id,
            name: r.get(1)?,
            target_path: r.get(2)?,
            args: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            schedule_type: r.get(4)?,
            schedule_time: r.get(5)?,
            enabled: r.get::<_, i64>(6)? != 0,
            last_run: r.get(7)?,
            created_at: r.get(8)?,
            last_error: if error_col {
                r.get::<_, Option<String>>(9)?
            } else {
                None
            },
        })
    });
    let mut out: Vec<ScheduledTask> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    match result {
        Ok(rows) => {
            for row in rows {
                match row {
                    Ok(t) => out.push(t),
                    Err(e) => dropped.push(e.to_string()),
                }
            }
        }
        Err(e) => {
            tracing::error!("定时任务读不出来（查询失败），本次按空列表处理: {e}");
            return (
                Vec::new(),
                format!("任务清单一条都没读出来（查询失败：{e}）"),
            );
        }
    }
    // 逐行报错而不是整体吞掉：rusqlite 的错误串带列号与列名（如
    // `InvalidColumnType(3, "args", Null)`），够定位是哪一条、哪一列。
    for d in &dropped {
        tracing::error!(
            "定时任务有一行解不出来，已跳过（这条不会参与调度，请在插件页删掉重建）: {d}"
        );
    }
    let gap = if dropped.is_empty() {
        String::new()
    } else {
        format!(
            "有 {} 行任务读不出来（第一个原因：{}），它们不参与调度，请在插件页删掉重建",
            dropped.len(),
            dropped.first().map(|s| s.as_str()).unwrap_or("没带上原因")
        )
    };
    (out, gap)
}

/// [`parse_interval_checked`] 解不开时的分别，与 [`ClockErr`] 同一口径：
/// 屏上那句要能指出败在哪一步，而不是把所有败法都念成「格式应为 …」。
#[derive(Debug, PartialEq, Eq)]
enum IntervalErr {
    /// 不是「HH:MM-HH:MM|分钟数」这个形状（缺 `|`、缺 `-`、某一段多了截）
    NotShape,
    /// 形状对，但开始时刻那一段不是合法时钟
    StartClock(ClockErr),
    /// 形状对，但结束时刻那一段不是合法时钟
    EndClock(ClockErr),
    /// 形状对，但结束时刻早于开始时刻：这一档不认跨午夜的窗口
    EndBeforeStart,
    /// 形状对，但竖线后面不是纯十进制数字
    NotMinutes,
    /// 数字解得出来，但不是正数
    MinutesNotPositive,
}

/// 一个时钟位错法的说法，daily 与 interval 两个臂共用（同一条规则只写一遍）。
///
/// `subject` 说的是"哪一段时钟"：daily 传「每日定时」，interval 传「间隔执行的开始
/// 时刻」这一类。形状不对的那句不带"超出范围"字样，免得用户去改一个根本不成立的数字。
fn clock_err_hint(subject: &str, e: ClockErr) -> String {
    match e {
        ClockErr::NotClock => format!("{subject}格式应为 HH:MM"),
        ClockErr::HourOut => format!("{subject}的小时要在 00~23 之间"),
        ClockErr::MinuteOut => format!("{subject}的分钟要在 00~59 之间"),
    }
}

/// [`IntervalErr`] 的一句话说法，给面板与日志共用。
fn interval_err_hint(e: IntervalErr) -> String {
    match e {
        IntervalErr::NotShape => {
            "间隔执行格式应为 HH:MM-HH:MM|分钟数（开始、结束各一段，竖线后是分钟）".into()
        }
        IntervalErr::StartClock(c) => clock_err_hint("间隔执行的开始时刻", c),
        IntervalErr::EndClock(c) => clock_err_hint("间隔执行的结束时刻", c),
        IntervalErr::EndBeforeStart => {
            "间隔执行的结束时刻早于开始时刻，这一档不认跨午夜的窗口（要拆成两段写）".into()
        }
        IntervalErr::NotMinutes => "间隔执行竖线后面的分钟数得是纯数字".into(),
        IntervalErr::MinutesNotPositive => "间隔执行的分钟数要大于 0".into(),
    }
}

/// 解析 interval 格式 'HH:MM-HH:MM|N'，返回 (start_min, end_min, interval)；
/// 失败时说明败在哪一步（见 [`IntervalErr`]）。
fn parse_interval_checked(s: &str) -> Result<(i64, i64, i64), IntervalErr> {
    let (time_part, n_part) = s.split_once('|').ok_or(IntervalErr::NotShape)?;
    let (start_str, end_str) = time_part.split_once('-').ok_or(IntervalErr::NotShape)?;
    // 两个时刻走的是与 daily 同一个解析器。原来这里另写了一份闭包，而且那份
    // **不 trim**（外层 `parse_hhmm_checked` trim 了）：于是 `validate_schedule` 先 trim 后判
    // 通过、入库的却是带空格的 `" 07:00-23:00|30"`，这里解析成 None ⇒
    // `should_run` 永远 false —— 一条看着合法、实际永不执行、也一行日志都没有的任务。
    let start = parse_hhmm_checked(start_str.trim()).map_err(IntervalErr::StartClock)?;
    let end = parse_hhmm_checked(end_str.trim()).map_err(IntervalErr::EndClock)?;
    if end < start {
        return Err(IntervalErr::EndBeforeStart);
    }
    let interval = digits_only(n_part.trim()).ok_or(IntervalErr::NotMinutes)?;
    if interval <= 0 {
        return Err(IntervalErr::MinutesNotPositive);
    }
    Ok((start, end, interval))
}

/// 只要结论、不要说法的调用点（退避窗口、既有判据）用的那层包装。
fn parse_interval(s: &str) -> Option<(i64, i64, i64)> {
    parse_interval_checked(s).ok()
}

/// [`parse_hhmm_checked`] 解不开时的三种分别，让校验侧能说清败在哪一步。
#[derive(Debug, PartialEq, Eq)]
enum ClockErr {
    /// 不是「数字:数字」这个形状（缺冒号、多了段、带符号、非数字、位数超过两位）
    NotClock,
    /// 形状对，但小时越过 23
    HourOut,
    /// 形状对，但分钟越过 59
    MinuteOut,
}

/// 解析 'HH:MM' 为「当日第几分钟」，失败时说明败在哪一步。
///
/// 刻意不写成 `parse().unwrap_or(0)`：那种写法下 `"abc:xyz"` 等于 00:00，而
/// daily 的判定是 `now_min >= target_min`，于是"非法时间"实际含义是"任何时刻都该跑"，
/// 任务一入库就立刻启动目标程序。`"25:00"` 反过来永远跑不了。两种都比拒绝更糟。
///
/// 原先校验侧（`validate_schedule` 的 daily 臂）自己另数了一遍冒号，与这里不是同一把
/// 尺子：`"abc:00"` 在面板上被报成「时间超出范围」，用户去改一个根本不成立的数字。
fn parse_hhmm_checked(s: &str) -> Result<i64, ClockErr> {
    let (h, m) = s.split_once(':').ok_or(ClockErr::NotClock)?;
    let h = parse_clock_number(h.trim()).ok_or(ClockErr::NotClock)?;
    let m = parse_clock_number(m.trim()).ok_or(ClockErr::NotClock)?;
    if !(0..=23).contains(&h) {
        return Err(ClockErr::HourOut);
    }
    if !(0..=59).contains(&m) {
        return Err(ClockErr::MinuteOut);
    }
    Ok(h * 60 + m)
}

/// 只认纯十进制（`+9`、`-0`、空白、任何非数字字符都是 None），溢出也 None。
///
/// 加这一层是因为 `"-0".parse::<i64>()` 是 `Ok(0)`、`"+9"` 是 `Ok(9)`：于是
/// `"-0:00"` 一路通过校验、存进库、被判成 00:00 —— 而 daily 的判据是
/// `now_min >= target_min`，"非法时间"就又变成"任何时刻都该跑"，任务落库后
/// 30 秒内启动目标程序（`parse_hhmm_checked` 头那段防的是同一件事，只是从符号这个门进来）。
/// 那句"原样交下来"说的是旧 WebView 面板的时刻输入框（`el.value` 直接交下来，手抖多带一个
/// `-` 就进得来）；那一屏随前端删了之后，今天走到这条校验的是插件那边（`host.rs` 点
/// `validate_schedule`）与 core 自己的 add_task / update_task。
fn digits_only(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// 时钟位（时 / 分）用的数字：纯十进制且最多两位。
///
/// 分钟**间隔**不这走这条：`07:00-23:00|120`、`|1440` 都是正当写法，
/// 那里只要求"纯十进制 + > 0"（见 `parse_interval`）。
fn parse_clock_number(s: &str) -> Option<i64> {
    if s.len() > 2 {
        return None;
    }
    digits_only(s)
}

/// 判断任务是否应执行（镜像 `_should_run`）。
/// 一次判定的结论。`Wait` 与 `BadConfig` 的分别是给日志用的：前者是正常的"还没到点"，
/// 后者是"这条任务永远不会到点"（配置根本解不开）。
#[derive(Debug)]
enum RunDecision {
    Run,
    Wait,
    BadConfig(String),
}

/// [`should_run`] 的判定过程。拆成两层的理由：原先四个"解不开"的臂都只
/// `return false`、一行日志都没有 —— 用户想知道"为什么这条任务从来不跑"只能翻源码。
fn run_check(t: &ScheduledTask, now: &chrono::DateTime<Local>) -> RunDecision {
    if !t.enabled {
        return RunDecision::Wait;
    }
    let now_min = now.hour() as i64 * 60 + now.minute() as i64;
    let last_run = t.last_run.as_deref();

    match t.schedule_type.as_str() {
        "daily" => {
            // 格式 HH:MM
            let target_min = match parse_hhmm_checked(&t.schedule_time) {
                Ok(v) => v,
                Err(e) => {
                    return RunDecision::BadConfig(format!(
                        "daily 的时刻「{}」读不出：{}",
                        t.schedule_time,
                        clock_err_hint("该时刻", e)
                    ))
                }
            };
            if now_min < target_min {
                return RunDecision::Wait;
            }
            match last_run {
                Some(lr) => {
                    // 今天（或"比今天还晚"的那一次）已执行过则不重复。
                    //
                    // 判据原来是 `== now.date_naive()`，那把时钟**往回**跨过午夜这件事
                    // 变成放行器：任务在 10-02 09:00 跑过，随后时钟被调回 10-01 23:30
                    // （NTP 校正、手工对表、向东跨时区），`10-02 != 10-01` ⇒ 判定为
                    // "今天还没跑"，于是所有 daily 任务在回拨后的那一刻一起启动一遍；
                    // 而这一遍又把 `last_run` 盖成 10-01 23:30，等时钟真的走到 10-02
                    // 又会再启动一次 —— 一次回拨换来两次弹出。
                    // 与同文件 `interval` 那一支（用 `<` 放行、往回跳时算出负数于是闭嘴）
                    // 以及 `effective_last_run` 取两个戳里**较晚**的那个是同一个口径：
                    // 戳记只会来自过去，来自"未来"的那次一定已经跑过了。
                    if let Ok(lr_dt) = NaiveDateTime::parse_from_str(lr, "%Y-%m-%d %H:%M:%S") {
                        if lr_dt.date() >= now.date_naive() {
                            return RunDecision::Wait;
                        }
                    }
                    RunDecision::Run
                }
                None => RunDecision::Run,
            }
        }
        "once" => {
            // 格式 YYYY-MM-DD HH:MM
            let target = match NaiveDateTime::parse_from_str(&t.schedule_time, "%Y-%m-%d %H:%M") {
                Ok(dt) => dt,
                Err(_) => {
                    return RunDecision::BadConfig(format!(
                        "once 的时刻「{}」不是 YYYY-MM-DD HH:MM",
                        t.schedule_time
                    ))
                }
            };
            if now.naive_local() < target {
                return RunDecision::Wait;
            }
            match last_run {
                None => RunDecision::Run,
                Some(lr) => {
                    // 到点之后只问一句：这条跑过没有。判据原来是 `last_run.is_none()` ⇒ Run、
                    // 否则 Wait —— 库里那格写着「不是时间」时它既不启动、也一行日志都没有，
                    // 而同一个坏戳在 daily/interval 两支是按「没跑过」重新放行。
                    // 这里刻意不跟着重跑：once 的语义是一辈子只启一次，程序多弹一遍比不弹
                    // 更糟；要补的只是"为什么它永远不跑"这一句。
                    match NaiveDateTime::parse_from_str(lr, "%Y-%m-%d %H:%M:%S") {
                        Ok(_) => RunDecision::Wait,
                        Err(e) => RunDecision::BadConfig(format!(
                            "once 记录的上次执行时刻「{lr}」不是 YYYY-MM-DD HH:MM:SS（{e}）：\
                             按已经跑过处理，不再启动"
                        )),
                    }
                }
            }
        }
        "interval" => {
            let (start_min, end_min, interval) = match parse_interval_checked(&t.schedule_time) {
                Ok(v) => v,
                Err(e) => {
                    return RunDecision::BadConfig(format!(
                        "interval 的时刻「{}」读不出：{}",
                        t.schedule_time,
                        interval_err_hint(e)
                    ))
                }
            };
            if now_min < start_min || now_min > end_min {
                return RunDecision::Wait;
            }
            match last_run {
                None => RunDecision::Run,
                Some(lr) => {
                    if let Ok(lr_dt) = NaiveDateTime::parse_from_str(lr, "%Y-%m-%d %H:%M:%S") {
                        if lr_dt.date() < now.date_naive() {
                            return RunDecision::Run;
                        }
                        // 同一天：检查间隔
                        let elapsed = now.naive_local().signed_duration_since(lr_dt).num_minutes();
                        if elapsed >= interval {
                            RunDecision::Run
                        } else {
                            RunDecision::Wait
                        }
                    } else {
                        RunDecision::Run
                    }
                }
            }
        }
        other => RunDecision::BadConfig(format!("调度类型「{other}」不是 daily/once/interval")),
    }
}

/// 一次启动尝试的结果。
///
/// 刻意分三态。原来 `execute_task` 返回 `Option<String>`，把"目标为空 / 被白名单拒绝"
/// （重试多少次都不会变好）与 `CreateProcess` 失败（休眠的 USB 盘、杀软首扫这类
/// **瞬时**问题）并成一件 —— 调用方拿不到这个区分，就只能对所有失败用同一套退避，
/// 于是"该再试的不再试、不该再试的每 30 秒试一次"两头都错。
#[derive(Debug)]
enum LaunchOutcome {
    /// 真的启动起来了，带回填 `last_run` 的时刻
    Fired(String),
    /// 永久拒绝：目标为空或不在白名单里
    Refused(String),
    /// 瞬时失败：目标此刻读不到，或进程创建本身没成功
    Transient(String),
}

fn record_fired_if_current(t: &ScheduledTask, at: &str) -> anyhow::Result<bool> {
    let conn = open().map_err(|e| anyhow::anyhow!("打开定时任务库失败: {e}"))?;
    let changed = conn
        .execute(
            "UPDATE scheduled_tasks SET last_run=?1 WHERE id=?2 AND target_path=?3 \
             AND COALESCE(args,'')=?4 AND schedule_type=?5 AND schedule_time=?6",
            rusqlite::params![
                at,
                t.id,
                t.target_path,
                t.args,
                t.schedule_type,
                t.schedule_time
            ],
        )
        .map_err(|e| anyhow::anyhow!("写定时任务 last_run 失败: {e}"))?;
    Ok(changed > 0)
}

/// 本轮快照里的这条任务**此刻**还能不能启动。
///
/// 调度循环先一次性取快照，再逐条判断、逐条启动；中间可能隔着前几条的目标校验
/// （`validate_task_target` 要读文件/解快捷方式）。用户在这个窗口里删掉或停用任务，
/// 旧快照仍会走到 `execute_task` —— 回写那一侧有 [`record_fired_if_current`] 挡着，
/// 但程序已经弹出去了。启动前按主键再问一次：行还在、仍启用、配置指纹没变。
///
/// 读库失败按"不启动"处理：这一刻无法确认用户意图，宁可晚 30 秒再试。
fn still_launchable(t: &ScheduledTask) -> bool {
    let Ok(conn) = open() else {
        return false;
    };
    match conn.query_row(
        "SELECT 1 FROM scheduled_tasks WHERE id=?1 AND enabled=1 AND target_path=?2 \
         AND COALESCE(args,'')=?3 AND schedule_type=?4 AND schedule_time=?5",
        rusqlite::params![
            t.id,
            t.target_path,
            t.args,
            t.schedule_type,
            t.schedule_time
        ],
        |_| Ok(()),
    ) {
        Ok(()) => true,
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(e) => {
            tracing::warn!("定时任务 #{} 启动前复核读不出来，本轮不启动: {e}", t.id);
            false
        }
    }
}

/// 执行任务（启动目标程序，DETACHED_PROCESS）。
///
/// 只有 [`LaunchOutcome::Fired`] 意味着"这次真的启动了"；两个失败臂都无时刻。
/// 调用方（调度循环）按三态决定退避策略，见 [`check_loop`]。
fn execute_task(t: &ScheduledTask) -> LaunchOutcome {
    if t.target_path.is_empty() {
        return LaunchOutcome::Refused("目标路径为空".into());
    }
    // 先解析、再校验**解析出来的那个路径**，最后启动同一个路径 —— 见
    // [`approved_launch_target`]。
    let exe = match approved_launch_target(&t.target_path, &t.args) {
        Ok(p) => p,
        Err(e) => {
            // 这一支原先一律 `Refused`：一次瞬时 IO（休眠的 USB 盘、杀软首扫、网络盘
            // 开机没就绪）就让这条任务在整个进程生命周期里不再尝试 —— 而本文件
            // `LAUNCH_FAILURE_BACKOFF_AFTER` 的注释早就把这些情形写成"瞬时"。
            // 按错误类型分派（见 `TargetCurrentlyUnavailable`）。
            if e.downcast_ref::<TargetCurrentlyUnavailable>().is_some() {
                tracing::warn!(
                    "定时任务这次量不到目标（按瞬时处理，本时段内还会再试）: {} — {e}",
                    t.name
                );
                return LaunchOutcome::Transient(e.to_string());
            }
            tracing::warn!("定时任务被拒绝执行（{}）: {e}", t.name);
            return LaunchOutcome::Refused(e.to_string());
        }
    };
    let mut cmd = std::process::Command::new(&exe);
    if !t.args.is_empty() {
        // 与校验用的是同一个切分器：校验的是「带空格的一个路径」，启动时也必须
        // 把它当成一个 argv 传下去（Rust 会自己加引号）。
        for arg in split_args(&t.args) {
            cmd.arg(arg);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000008); // DETACHED_PROCESS
    }
    match cmd.spawn() {
        Ok(_) => {
            tracing::info!("定时任务已执行: {} -> {}", t.name, exe.display());
            let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            // 写库失败也必须把"这次已经启动过"带回去。原来这里 `let _ =` 吞掉错误：
            // 库里 last_run 还是空 → 30 秒后 `should_run` 又说该跑 → 程序一遍遍地开，
            // 表现是"我设的定时任务弹了一窗口"。（库 BUSY 超过 15 秒、表不可用时就会这样。）
            match record_fired_if_current(t, &now_str) {
                Ok(true) => {}
                Ok(false) => tracing::info!(
                    "定时任务已启动，但任务配置在启动后被修改或删除，丢弃旧快照的 last_run 回写"
                ),
                Err(e) => tracing::error!(
                    "定时任务已启动，但 last_run 没写进库（本进程内先记着，不会再启一次）: {e}"
                ),
            }
            LaunchOutcome::Fired(now_str)
        }
        Err(e) => {
            tracing::error!("定时任务执行失败: {} -> {}: {e}", t.name, exe.display());
            LaunchOutcome::Transient(e.to_string())
        }
    }
}

/// 调度线程的检查间隔。
const CHECK_INTERVAL_MS: u64 = 30_000;

/// 同一个调度窗口内连续启动失败到这个次数就退到**下一个窗口**再试。
///
/// 留三次而不是立刻放弃：目标在休眠的 USB 盘上、被杀软扫第一个瞬间这类**瞬时**失败
/// 下一轮（30 秒后）多半就好了。烧满三次就在本窗口内停手：这类任务原来每 30 秒重试
/// 一次、每次一条 error，一天两万八千条，而且真的哪天忽然能启动就会在一个谁也没
/// 预期的时刻弹出来。
/// 刻意**不**写 `last_run`：那字段的语义是"执行过了"，插件页会把它显示成"上次执行"，
/// 拿一次失败的尝试去填等于对用户撒谎。
const LAUNCH_FAILURE_BACKOFF_AFTER: u32 = 3;

/// 一条任务的退避状态（只在进程内，重启即清零）。
#[derive(Debug)]
struct Backoff {
    /// 本窗口内已经烧掉的次数
    count: u32,
    /// 这份计数属于哪个调度窗口（见 [`backoff_window`]）
    window: String,
    /// 计数建立时这条任务的配置指纹（见 [`task_stamp`]）
    stamp: String,
    /// 被**永久**拒绝（目标为空/白名单外）：跨窗口也不重试，直到配置改动
    given_up: bool,
}

/// 配置指纹：目标、参数、调度类型、调度时刻里任何一样变了，老的失败计数与老的
/// "永久拒绝"判定就都不算数（用户在插件页改正了目标，就该重新试一次）。
/// `\u{1}` 作分隔符：路径与参数里不可能出现该字符，拼接不会与另一条配置撞车。
fn task_stamp(t: &ScheduledTask) -> String {
    format!(
        "{}\u{1}{}\u{1}{}\u{1}{}",
        t.target_path, t.args, t.schedule_type, t.schedule_time
    )
}

/// 这条任务此刻所处的调度窗口 —— 退避按窗口复位，粒度与 [`should_run`] 的判定对齐：
/// - `interval`：`"YYYY-MM-DD#第n步"`，一个 interval 步就是一个时段
/// - `daily` / `once` / 其余：日历日（"下一个时段" = 明天）
fn backoff_window(t: &ScheduledTask, now: &chrono::DateTime<Local>) -> String {
    let day = now.format("%Y-%m-%d").to_string();
    if t.schedule_type == "interval" {
        if let Some((start_min, _end_min, interval)) = parse_interval(&t.schedule_time) {
            let now_min = now.hour() as i64 * 60 + now.minute() as i64;
            let slot = (now_min - start_min).max(0) / interval.max(1);
            return format!("{day}#{slot}");
        }
    }
    day
}

/// 这一轮该不该跳过这条任务。窗口换了、配置改了都算重新武装。
fn in_backoff(seen: Option<&Backoff>, window: &str, stamp: &str) -> bool {
    match seen {
        None => false,
        Some(b) if b.stamp != stamp => false,
        Some(b) if b.given_up => true,
        Some(b) => b.count >= LAUNCH_FAILURE_BACKOFF_AFTER && b.window == window,
    }
}

/// 库里那次与本轮兜底记忆里取更新的一个（时间串是 `%Y-%m-%d %H:%M:%S`，定长，
/// 字典序即时间序）。
fn effective_last_run(db: Option<&str>, memo: Option<&str>) -> Option<String> {
    match (db, memo) {
        (Some(a), Some(b)) => Some(if a >= b { a.to_string() } else { b.to_string() }),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    }
}

/// 进程内那份"这条已经在本次运行里起过了"的兜底记录。
///
/// 带着配置指纹是必需的，不是顺手：`fired_memo` 拦的是"**这一份配置**在库里还写着
/// 没跑过（那次 UPDATE 失败）时别再起第二遍"。用户在插件页改了调度时刻之后，
/// 库里那条的 `last_run` 已经按新时刻重置，这条兜底就不再属于当前配置。
#[derive(Debug, Clone)]
struct Memo {
    /// 启动成功的时刻（`%Y-%m-%d %H:%M:%S`，与库里那格同格式）
    at: String,
    /// 记下它时的 [`task_stamp`]
    stamp: String,
}

/// 取这条任务的进程内兜底时刻；配置指纹与记录时不一致就**当场作废并从表里删掉**。
///
/// 原先读的是 `fired_memo.get(&task.id).cloned()`：改过时刻的任务在这一轮之后
/// 仍然带着上一个时刻的戳，于是新时刻到点也不起程序 —— 而面板那一格显示
/// "上次执行＝空"、日志一个字没有（插件页那句"改了时刻会连同「上次执行」一起重置"
/// 只对了一半：库里重置了，本进程没有）。同文件的退避表早就按 `task_stamp`
/// 作废自己（见 [`in_backoff`]：配置一换就重新武装），这里补的是同一条规则缺的另一半。
/// 作废之后本进程的行为与重启一次完全一致 —— 这张表本来就不跨进程。
fn take_memo(
    memo: &mut std::collections::HashMap<i64, Memo>,
    id: i64,
    stamp: &str,
) -> Option<String> {
    match memo.get(&id) {
        Some(m) if m.stamp == stamp => Some(m.at.clone()),
        Some(_) => {
            memo.remove(&id);
            None
        }
        None => None,
    }
}

/// 后台检查循环。
///
/// 30 秒的间隔按 500ms 小片睡：`stop()` 置位后最多 500ms 就能退出，
/// 不必等满一整轮间隔（停用插件时若等它睡满，会把调用方挂住半分钟）。
/// 保证 `scheduled_tasks` 表存在，且**只在成功时落闩**。
///
/// `Scheduler::start()` 那一次失败不该钉死整个进程：数据目录可能在开机之后才出现
/// （USB / 网络盘 —— 会等它的人正是把数据放那种盘上的人）、杀软可能正占着 `-wal`、
/// 第二个实例正在退出。番茄钟与记账两条兄弟路径都是这个形状（`ensure_pomodoro_db`、
/// `ensure_accounting_db`），本文件此前只有"启动时试一次"。
///
/// 闩刻意做成调用方传进来的 `AtomicBool`（而不是进程级 static）：调度线程与
/// `start()` 各持一份克隆，测试能在自己的隔离目录里重跑这套判定。
fn ensure_schema_ready(ready: &AtomicBool) -> bool {
    if ready.load(Ordering::Relaxed) {
        return true;
    }
    match init_db() {
        Ok(()) => {
            ready.store(true, Ordering::Relaxed);
            true
        }
        Err(e) => {
            tracing::error!("定时任务表初始化失败，下次调用会重试: {e}");
            false
        }
    }
}

fn check_loop(stop: Arc<AtomicBool>, schema_ready: Arc<AtomicBool>) {
    // 两张只在本进程有效的兜底表（重启即清零，库里那份才是准）：
    // last_run 写库失败时记下的启动时刻、以及连续启动失败的次数。
    let mut fired_memo: std::collections::HashMap<i64, Memo> = std::collections::HashMap::new();
    let mut backoffs: std::collections::HashMap<i64, Backoff> = std::collections::HashMap::new();
    // 配置解不开的任务：每个调度窗口只说一次（30 秒一条会把日志本身刷成噪声，
    // 与本文件对退避日志的口径一致）
    let mut bad_config_window: std::collections::HashMap<i64, String> =
        std::collections::HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        for _ in 0..(CHECK_INTERVAL_MS / 500) {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        // `start()` 那一次建表失败不该钉死一辈子（见 `ensure_schema_ready`）
        ensure_schema_ready(&schema_ready);
        let now = Local::now();
        let tasks = get_all_tasks();
        for task in &tasks {
            let window = backoff_window(task, &now);
            let stamp = task_stamp(task);
            if in_backoff(backoffs.get(&task.id), &window, &stamp) {
                continue;
            }
            // 条数就几条，克隆一份把兜底时刻套上去，比到处传参数好读
            let memo = take_memo(&mut fired_memo, task.id, &stamp);
            let mut t = task.clone();
            t.last_run = effective_last_run(task.last_run.as_deref(), memo.as_deref());
            match run_check(&t, &now) {
                RunDecision::Run => {
                    record_launch(&t, &mut fired_memo, &mut backoffs, &window, &stamp);
                }
                RunDecision::BadConfig(why) => {
                    if bad_config_window
                        .get(&task.id)
                        .map(|seen| *seen != window)
                        .unwrap_or(true)
                    {
                        tracing::warn!(
                            "定时任务 #{} 的调度配置解不开，它永远不会执行（{why}）；\
                             在插件页改正这一条的时刻即可恢复",
                            task.id
                        );
                        record_last_error(
                            task.id,
                            Some(&format!("调度配置解不开，永远不会执行：{why}")),
                        );
                        bad_config_window.insert(task.id, window.clone());
                    }
                }
                RunDecision::Wait => {}
            }
        }
    }
}

/// 把这一次没能启动/不会执行的原因写进任务行（`None` = 这次成功，清掉旧账）。
///
/// 库里存一份而不是只留内存：插件页刷新时读的就是这一行，进程重启后也还看得见
/// 上次为什么没起来。写失败只记日志 —— 不能因为"记不下原因"把调度本身搞红。
fn record_last_error(id: i64, why: Option<&str>) {
    let Ok(conn) = open() else { return };
    if let Err(e) = conn.execute(
        "UPDATE scheduled_tasks SET last_error=?1 WHERE id=?2",
        rusqlite::params![why, id],
    ) {
        tracing::warn!("记录定时任务 #{id} 的失败原因失败: {e}");
    }
}

/// 启动一次并把结果记进两张兜底表。
fn record_launch(
    t: &ScheduledTask,
    fired_memo: &mut std::collections::HashMap<i64, Memo>,
    backoffs: &mut std::collections::HashMap<i64, Backoff>,
    window: &str,
    stamp: &str,
) {
    // 快照之后、真正 spawn 之前再复核一次：删掉/停用/改过配置的任务不许按旧快照启动。
    if !still_launchable(t) {
        tracing::info!(
            "定时任务 #{} 在本轮快照之后被删除、停用或改动，本次不启动",
            t.id
        );
        return;
    }
    let outcome = execute_task(t);
    // 面板上"启用 / 上次执行：从未"分不出"还没到点"与"每次都被拒"。把原因写回任务行，
    // 成功启动时清掉；写失败只留日志，不能因为记不下原因把调度本身搞红。
    match &outcome {
        LaunchOutcome::Fired(_) => record_last_error(t.id, None),
        LaunchOutcome::Refused(why) | LaunchOutcome::Transient(why) => {
            record_last_error(t.id, Some(why))
        }
    }
    let fired_at = apply_attempt(backoffs, t.id, window, stamp, &outcome);
    if let Some(at) = fired_at {
        // 连配置指纹一起记：改了这条任务的时刻之后，这个戳就不再代表当前配置
        // （见 [`take_memo`]）
        fired_memo.insert(
            t.id,
            Memo {
                at,
                stamp: stamp.to_string(),
            },
        );
    }
}

/// 把一次尝试的结果记进退避表，返回"真的启动了"的时刻（没有启动则 `None`）。
///
/// 纯函数（不起进程、不碰库），三个臂都能单测。
fn apply_attempt(
    backoffs: &mut std::collections::HashMap<i64, Backoff>,
    id: i64,
    window: &str,
    stamp: &str,
    outcome: &LaunchOutcome,
) -> Option<String> {
    match outcome {
        LaunchOutcome::Fired(at) => {
            backoffs.remove(&id);
            return Some(at.clone());
        }
        LaunchOutcome::Refused(why) => {
            // 永久拒绝：跨窗口也不再试。计数直接给到阈值，省掉"还剩几次"这套歧义。
            tracing::warn!(
                "定时任务 #{id} 不再重试（{why}）；在插件页改正这条任务的目标后会重新试一次"
            );
            backoffs.insert(
                id,
                Backoff {
                    count: LAUNCH_FAILURE_BACKOFF_AFTER,
                    window: window.to_string(),
                    stamp: stamp.to_string(),
                    given_up: true,
                },
            );
        }
        LaunchOutcome::Transient(why) => {
            let b = backoffs.entry(id).or_insert(Backoff {
                count: 0,
                window: window.to_string(),
                stamp: stamp.to_string(),
                given_up: false,
            });
            // 窗口或配置换过 ⇒ 这份计数属于上一个时段，重新武装
            if b.window != window || b.stamp != stamp {
                b.count = 0;
                b.window = window.to_string();
                b.stamp = stamp.to_string();
                b.given_up = false;
            }
            b.count += 1;
            tracing::debug!("定时任务 #{id} 本时段第 {} 次启动没成功: {why}", b.count);
            if b.count == LAUNCH_FAILURE_BACKOFF_AFTER {
                tracing::warn!(
                    "定时任务 #{id} 连续 {} 次没能启动，本时段内不再重试，下一个时段再试一次；\
                     目标已卸载或不在白名单里的话，请直接删掉或改正这条任务",
                    b.count
                );
            }
        }
    }
    None
}

/// 后台调度线程句柄。
pub struct Scheduler {
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Scheduler {
    pub fn start() -> Arc<Self> {
        // 建表失败不再只是"记一笔然后放弃"：同一份闩交给调度线程，它每轮还会再试
        let schema_ready = Arc::new(AtomicBool::new(false));
        ensure_schema_ready(&schema_ready);
        let s = Arc::new(Self {
            stop: Arc::new(AtomicBool::new(false)),
            handle: Mutex::new(None),
        });
        let stop = Arc::clone(&s.stop);
        let handle = std::thread::Builder::new()
            .name("scheduler".into())
            .spawn(move || check_loop(stop, Arc::clone(&schema_ready)))
            .map_err(|e| tracing::error!("启动调度线程失败: {e}"))
            .ok();
        // spawn 失败时 .ok() 已经是 None：调度线程没起来，句柄留 None
        *s.handle.lock().unwrap_or_else(|e| e.into_inner()) = handle;
        // spawn 失败时上面已 error，别再谎报「已启动」
        if s.handle.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            tracing::info!("定时任务调度线程已启动");
        }
        s
    }

    /// 请求停止：置位后由调度线程自行在下一个 500ms 分片退出。
    ///
    /// 刻意不 `join()`：调用方是主线程（插件 cleanup），而线程此刻可能正在
    /// 拉起目标程序，等它会卡住界面。取走句柄即 detach。
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        tracing::info!("定时任务调度线程已请求停止");
    }
}

/// 调度描述（用于显示）。
pub fn describe_schedule(schedule_type: &str, schedule_time: &str) -> String {
    match schedule_type {
        "daily" => format!("每日 {schedule_time}"),
        "once" => format!("一次性 {schedule_time}"),
        "interval" => match parse_interval_checked(schedule_time) {
            Ok((s, e, n)) => {
                format!(
                    "每 {n} 分钟 ({:02}:{:02} ~ {:02}:{:02})",
                    s / 60,
                    s % 60,
                    e / 60,
                    e % 60
                )
            }
            Err(err) => format!(
                "间隔执行（{schedule_time} 读不出：{}）",
                interval_err_hint(err)
            ),
        },
        _ => format!("{schedule_type} {schedule_time}"),
    }
}

/// 校验调度配置。返回 (ok, error_msg)。
pub fn validate_schedule(schedule_type: &str, schedule_time: &str) -> (bool, String) {
    let t = schedule_time.trim();
    if t.is_empty() {
        return (false, "执行时间不能为空".into());
    }
    match schedule_type {
        "daily" => match parse_hhmm_checked(t) {
            Ok(_) => (true, String::new()),
            Err(e) => (false, clock_err_hint("每日定时", e)),
        },
        "once" => {
            if NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M").is_ok() {
                (true, String::new())
            } else {
                (false, "一次性格式应为 YYYY-MM-DD HH:MM".into())
            }
        }
        "interval" => match parse_interval_checked(t) {
            Ok(_) => (true, String::new()),
            Err(e) => (false, interval_err_hint(e)),
        },
        _ => (false, format!("未知调度类型: {schedule_type}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// 串行锁 + 隔离目录；返回值活着期间两者都在，离开作用域删目录。
    ///
    /// 原来只回锁不回目录，`ff_sched_*` 每个用例每跑一次就在 %TEMP% 留一份
    /// （调度器有 8 个用例 → 每轮 +8）。目录删除前先清只读连接池，
    /// 否则 Windows 下句柄未放，remove_dir_all 静默失败。
    /// 判定入口的布尔视图：产品侧只看 [`RunDecision`]（调度线程据此分派日志），
    /// 这里给既有那批"该不该跑"的用例留着原来的写法，别把它们全改一遍。
    fn should_run(t: &ScheduledTask, now: &chrono::DateTime<Local>) -> bool {
        matches!(run_check(t, now), RunDecision::Run)
    }

    /// 调度用例的隔离守卫。**字段顺序有牙齿**，不要换成元组：
    ///
    /// `TestAppDir::drop` 会 `set_app_dir(哨兵)` 并 `clear_ro_cache()` —— 那是**进程级全局**
    /// 的改写。元组 `(MutexGuard, TestAppDir)` 按字段序析构，等于"先放锁、后改全局"：
    /// 隔壁用例可能就在这两步之间拿到锁、把自己的目录设上去，然后被这次收尾一脚改成
    /// 哨兵 ⇒ 它的库开在 `target/ff_restore_sentinel/` 下，表现成一堆不相干的调度用例
    /// 随机红（`no such table`／看到别人的行），而 `--test-threads=1` 永远全绿。
    /// 结构体按声明序析构：`dir` 先（仍在锁里），`_lock` 后。
    struct Isolated {
        dir: crate::paths::TestAppDir,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn isolate_app_dir(tag: &str) -> Isolated {
        let lock = crate::paths::test_app_dir_lock();
        let dir = crate::paths::test_app_dir(&format!("sched_{tag}"));
        let _ = crate::config::instance();
        // 生产路径上 `Scheduler::start()` 一定会先建表，隔离目录里没有这一步时
        // 任何"成功入库"的写法都会撞上 no such table。
        let _ = init_db();
        Isolated { dir, _lock: lock }
    }

    /// 老库的列序不许参与读取。
    ///
    /// 为什么不是假想敌：`migration.rs` 的 `AUX_DBS` 把 Python 时代的
    /// `focusflow_scheduler.db` **整份文件复制**进 data/，而这里的建表是
    /// `CREATE TABLE IF NOT EXISTS` ⇒ 那张表的列序由当年建表决定，本仓无从保证。
    /// 按下标取列在这种库上不是"读错一点"：`name` 那一格落到 INTEGER 列 ⇒ 每行解码
    /// 失败被丢掉 ⇒ 任务从列表上安静消失；类型碰巧能读的（`target_path` 吃进一个时间串）
    /// 更狠 —— `approved_launch_target` 判成**永久**拒绝，这条任务再也不试第二次。
    /// 同族的两处（`accounting.rs` 的 `EXPENSE_COLS`、`pomodoro.rs` 的 `SESSION_COLS`）
    /// 已经按同一把尺子改成点名列，这是最后一处 `SELECT *`。
    #[test]
    fn a_legacy_column_order_does_not_shift_which_field_is_which() {
        let _g = isolate_app_dir("legacy_col_order");
        {
            // 夹具只负责把"老库长什么样"摆出来：同一批列名、另一种列序。
            // "按名字读"是产品的事，摘掉点名列清单这条判据就必须红。
            let conn = rusqlite::Connection::open(db_path()).expect("打开调度库");
            conn.execute_batch(
                "DROP TABLE scheduled_tasks;
                 CREATE TABLE scheduled_tasks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL,
                    name TEXT NOT NULL,
                    schedule_time TEXT NOT NULL,
                    target_path TEXT NOT NULL,
                    schedule_type TEXT NOT NULL DEFAULT 'daily',
                    last_run TEXT,
                    args TEXT
                 );
                 INSERT INTO scheduled_tasks
                    (id, enabled, created_at, name, schedule_time, target_path, schedule_type, last_run, args)
                    VALUES (7, 1, '2026-01-01 00:00:00', '早间记事本', '08:30',
                            'C:\\Windows\\notepad.exe', 'daily', NULL, '-n');",
            )
            .expect("写入老列序的夹具库");
        }
        let tasks = get_all_tasks();
        assert_eq!(
            tasks.len(),
            1,
            "老列序的库里这一行没被读出来（按下标取列 ⇒ 整行解码失败被丢掉）"
        );
        let t = &tasks[0];
        assert_eq!(t.id, 7);
        assert_eq!(
            t.name, "早间记事本",
            "id 之后那一列是 enabled，按位置读会把数字读成名字"
        );
        assert_eq!(t.target_path, r"C:\Windows\notepad.exe");
        assert_eq!(t.args, "-n");
        assert_eq!(t.schedule_type, "daily");
        assert_eq!(t.schedule_time, "08:30");
        assert!(t.enabled);
        assert_eq!(t.last_run, None);
        assert_eq!(t.created_at, "2026-01-01 00:00:00");
    }

    /// 失败原因要落到任务行上，成功启动时清掉。
    #[test]
    fn a_failed_launch_is_remembered_on_the_task_row() {
        let _g = isolate_app_dir("last_error");
        let id = add_task(
            "每日记事本",
            &daily_task("23:59").target_path,
            "",
            "daily",
            "23:59",
            true,
        )
        .expect("夹具任务应能建起来");
        record_last_error(id, Some("目标程序不见了"));
        let t = get_all_tasks().into_iter().find(|t| t.id == id).unwrap();
        assert_eq!(
            t.last_error.as_deref(),
            Some("目标程序不见了"),
            "失败原因必须随清单一起读回来"
        );
        record_last_error(id, None);
        let t = get_all_tasks().into_iter().find(|t| t.id == id).unwrap();
        assert_eq!(t.last_error, None, "成功启动后旧账要清掉");
    }

    /// 接线守卫：那条读路必须走点名列清单。
    ///
    /// 上面那条用例钉的是"读出来的值对不对"，它盯不到有人把 SQL 改回 `SELECT *` ——
    /// 只要本机这张表恰好是本仓建的那份（列序对得上），用例照样绿，而用户那份复制
    /// 进来的老库又开始错位。所以按 `pomodoro.rs` 同一把尺子再钉一条字面判据。
    #[test]
    fn the_task_read_names_its_columns() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        let cut = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
        let prod: String = src[..cut]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(|l| l.chars())
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(
            prod.matches("SELECT*FROMscheduled_tasks").count(),
            0,
            "又有查询用 SELECT * 猜列的位置（老库列序由建表决定）"
        );
        assert_eq!(
            prod.matches("SELECT{cols}FROMscheduled_tasksORDERBYid")
                .count(),
            1,
            "这一条读路不见了、或被改写成两份（列清单与下标顺序必须一对一）"
        );
        assert!(
            TASK_COLS.ends_with("last_error") && !TASK_COLS_BASE.contains("last_error"),
            "带原因的清单必须把 last_error 放在末尾；兜底清单不许带它（老库没这列）"
        );
    }

    /// 回归：插件可通过 `scheduler_add` 启动任意程序，绕过 io/os 沙箱。
    /// 解释器与系统二进制必须在白名单校验处被拒绝。
    #[test]
    fn blocked_interpreters_are_rejected() {
        let _g = isolate_app_dir("blocked");
        // 目标文件确实存在（否则会先被"不存在"分支拦下，测不到黑名单逻辑）
        let cmd = r"C:\Windows\System32\cmd.exe";
        if !std::path::Path::new(cmd).is_file() {
            return; // 非 Windows 或无该系统路径：跳过
        }
        assert!(
            validate_task_target(cmd).is_err(),
            "cmd.exe 绝不能作为定时任务目标"
        );
        assert!(
            validate_task_target(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
                .is_err(),
            "powershell.exe 绝不能作为定时任务目标"
        );

        // 入口（add_task）必须同样拒绝，且不产生任何记录
        let e = add_task("evil", cmd, "/c calc.exe", "once", "2000-01-01 00:00", true)
            .expect_err("被拒绝的任务不应返回有效 id");
        assert!(
            e.to_string().contains("禁止") || e.to_string().contains("白名单"),
            "原因要说清楚为什么被拒，实得: {e}"
        );
        assert!(get_all_tasks().is_empty(), "被拒绝的任务不应入库");
    }

    /// 启用/禁用必须分得清"改成没改成"。以前 `toggle_task` 是 `let _ = ...` 且什么都不
    /// 返回，宿主那一层只能恒回成功 —— 于是库被写事务占满时，插件页对着一条**存在**的
    /// 任务报"已启用"而配置一个字没改（`scheduler_delete`、插件「停用」都修过这一族，
    /// 这是剩下的那条腿）。三条腿要分开：真改成 / 没这一条 / 库开不出来。
    #[test]
    fn toggle_separates_changed_missing_and_unwritable() {
        let _g = isolate_app_dir("toggle_contract");
        // ① 库里没有这一条 → Ok(false)，既不是 Err 也不是"成功"
        assert!(
            !toggle_task(999_999, true).unwrap(),
            "不存在的 id 不该被报成改成功"
        );

        // 直接插一行，不走 add_task：它要求目标存在且在白名单内，而这里既不关心目标
        // 校验，也不想给任何游离的调度线程留下真去启动进程的机会。
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (424242, 't', ?1, '', 'daily', '23:59', 0, NULL, '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        // ② 真存在 → Ok(true)，且状态确实写进了库
        assert!(toggle_task(424242, true).unwrap(), "改成了就该回 true");
        assert!(
            get_all_tasks().iter().any(|t| t.id == 424242 && t.enabled),
            "报 true 就得真的落库"
        );
        assert!(toggle_task(424242, false).unwrap());
        assert!(
            get_all_tasks().iter().any(|t| t.id == 424242 && !t.enabled),
            "反向也要能改回去"
        );

        // ③ 库根本开不出来 → Err，且原因说清是"打不开库"（不能说成"没这条任务"）
        let path = db_path();
        // 先放掉本线程池里那份句柄：句柄握着的时候 Windows 上删不掉，同名目录也就摆不出来
        crate::db::connection::clear_aux_cache();
        let _ = std::fs::remove_file(&path);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        std::fs::create_dir_all(&path).expect("把库路径换成一个目录，open 就该失败");
        let e = toggle_task(424242, true).expect_err("库打不开必须是 Err");
        assert!(
            e.to_string().contains("打开定时任务库失败"),
            "应说明是打不开库，而不是任务不存在，实际: {e}"
        );
    }

    /// 白名单外的普通程序也会被拒绝（默认只放行常见用户应用）。
    #[test]
    fn non_whitelisted_binary_is_rejected() {
        let _g = isolate_app_dir("notlisted");
        let weird = r"C:\Windows\System32\where.exe";
        if !std::path::Path::new(weird).is_file() {
            return;
        }
        assert!(validate_task_target(weird).is_err());
    }

    /// 白名单内的目标 + 合法路径仍可通过（确保收敛没有把功能改死）。
    #[test]
    fn whitelisted_notepad_is_accepted() {
        let _g = isolate_app_dir("notepad");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        assert!(validate_task_target(notepad).is_ok());
    }

    /// 回归：只比对文件名等于允许把任意程序改名成 `calc.exe` 丢进临时目录。
    /// canonicalize 后必须同时校验来源目录，且 `..\` 写法不能成为漏网或误杀。
    #[test]
    fn renamed_copy_in_untrusted_dir_is_rejected() {
        let _g = isolate_app_dir("untrusted");
        let Some(windir) = std::env::var_os("WINDIR") else {
            return; // 无系统目录概念（非 Windows）
        };
        let windir = windir.to_string_lossy().to_string();
        let dir = std::env::temp_dir().join(format!("ff_sched_untrusted_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("calc.exe");
        std::fs::write(&fake, b"MZ\x90\x00not a real calculator").unwrap();

        let e = validate_task_target(&fake.to_string_lossy())
            .expect_err("改名成白名单名字、但位于临时目录的程序必须被拒绝");
        assert!(
            e.to_string().contains("不在系统安装目录"),
            "错误信息应说明被拒原因，实际: {e}"
        );
        // 同一文件换成 `..\` 写法同样被拦：证明校验的是解析后的真实位置
        let smuggled = dir.join("..").join("calc.exe");
        assert!(validate_task_target(&smuggled.to_string_lossy()).is_err());

        // 系统目录内的 `..\` 写法不该被误杀（canonicalize 后仍在受信目录）
        let plain = format!("{windir}\\System32\\notepad.exe");
        if validate_task_target(&plain).is_ok() {
            let traversed = format!("{windir}\\..\\Windows\\System32\\notepad.exe");
            assert!(
                validate_task_target(&traversed).is_ok(),
                "{traversed} 解析后就是 notepad.exe，不应因写法被拒绝"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 空根不是"什么都在它下面"：`ProgramFiles` 被设成空串时，`canonicalize` 失败会把
    /// 空路径留下来，旧写法 `(None, _) => true` 于是放行任意目录 —— 改名成白名单名字的
    /// 程序丢进 `%TEMP%` 也能过那道"来源目录必须可信"的闸。
    #[test]
    fn an_empty_trusted_root_matches_nothing() {
        use std::path::Path;
        assert!(
            !is_under(Path::new(""), Path::new(r"C:\Users\Public\AppData\Temp")),
            "空根匹配了一切 ⇒ 来源目录那道闸等于不存在"
        );
        assert!(is_under(
            Path::new(r"C:\Program Files"),
            Path::new(r"c:\program files\SomeApp\bin")
        ));
        assert!(!is_under(
            Path::new(r"C:\Program Files"),
            Path::new(r"C:\Program Files (x86)\SomeApp")
        ));
    }

    /// 回归：`.bat`/`.cmd` 经被禁的 `cmd.exe` 解释、`.txt` 根本不是程序，三者都
    /// 必须在入口被拒绝。`.lnk` 现在会被解析，但一个内容不是合法 shell link 的
    /// `.lnk`（这里就是一字节 `x`）同样起不来 —— 拒绝理由从"扩展名"变成了
    /// "解析不出目标"，安全结论不变。
    #[test]
    fn script_and_shell_link_targets_are_rejected() {
        let g = isolate_app_dir("script");
        let dir = &g.dir;
        for name in ["daily.bat", "daily.cmd", "notepad.txt"] {
            let p = dir.path().join(name);
            std::fs::write(&p, b"x").unwrap();
            let e = validate_task_target(&p.to_string_lossy())
                .expect_err("{name} 不能作为定时任务目标");
            assert!(
                e.to_string().contains("仅支持 .exe"),
                "{name} 应被扩展名拦下，实际: {e}"
            );
        }
        let p = dir.path().join("notepad.lnk");
        std::fs::write(&p, b"x").unwrap();
        let e = validate_task_target(&p.to_string_lossy())
            .expect_err("内容不是合法 shell link 的 .lnk 不能起任何程序");
        assert!(
            e.to_string().contains("快捷方式"),
            "假 .lnk 应被解析环节拦下，实际: {e}"
        );
    }

    /// 回归：插件可用 `scheduler_add` 给白名单浏览器传任意参数，而 Lua 沙箱没有
    /// socket —— 浏览器就是它的网络出口，追踪数据会被拼进 URL 外带。
    #[test]
    fn exfil_shaped_args_are_rejected() {
        let _g = isolate_app_dir("args");
        for bad in [
            "--app=https://evil.example/?keys=1234",
            "https://evil.example/a",
            "www.evil.example",
            r"\\evil.example\share\x",
            "--user-data-dir=C:\\ev",
            "C:\\a.txt&calc",
            "C:\\%TEMP%\\x",
            "mailto:x@evil.example",
            // 全角同形字：Chromium 的 scheme 解析只认 ASCII `:`，但仍应被拒
            "https：／／evil.example",
            "ｅｖｉｌ．ｅxample",
        ] {
            assert!(validate_task_args(bad).is_err(), "可疑参数应被拒绝: {bad}");
        }
        // 合法用法不能一并打死
        for ok in [
            "",
            "C:\\notes\\日报.txt",
            "C:\\Windows\\System32\\config.ini",
        ] {
            assert!(validate_task_args(ok).is_ok(), "合法参数应放行: {ok}");
        }
    }

    /// 对抗性输入清单：白名单收紧后能想到的绕过与误杀形态。
    ///
    /// 期望值分两类写死：**必须拒**的（各种绕过尝试）与**必须放行**的
    /// （只是写法不同、实际就是受信程序的那些，拒了就是误伤用户）。
    #[test]
    fn adversarial_target_shapes() {
        let _g = isolate_app_dir("adversarial");
        let sys32 = std::path::Path::new(r"C:\Windows\System32");
        if !sys32.is_dir() {
            return; // 非 Windows
        }
        let deny = [
            // 各种指向 cmd.exe 的写法
            r"C:\Windows\System32\cmd.exe",
            r"C:\Windows\..\Windows\System32\cmd.exe",
            r"\\?\C:\Windows\System32\cmd.exe",
            r"C:\Windows\Temp\..\System32\cmd.exe",
            // 改名伪装：白名单名字出现在非受信目录
            r"C:\Users\Public\calc.exe",
            r"C:\Windows\Temp\notepad.exe",
            // 链接目标不可控 / 经不起 canonicalize
            r"C:\Users\Public\anything.lnk",
            r"C:\Users\Public\daily.bat",
            r"C:\Users\Public\daily.cmd",
            r"C:\Users\Public\notes.txt",
            // 目录、UNC、不存在的文件
            r"C:\Windows\System32",
            r"\\localhost\C$\Windows\System32\notepad.exe",
            r"C:\Windows\System32\definitely_not_here_9x.exe",
            // 相对路径
            r"notepad.exe",
        ];
        for t in deny {
            let e = validate_task_target(t);
            assert!(e.is_err(), "该被拒绝却放行了: {t}");
        }
        // 同一批真实程序，只是写法不同：拒了就是误伤
        let allow = [
            r"C:\Windows\System32\notepad.exe",
            r"C:/Windows/System32/notepad.exe",
            r"C:\Windows\System32\NOTEPAD.EXE",
            r"C:\Windows\..\Windows\System32\notepad.exe",
            r"C:\Windows\SysWOW64\..\System32\notepad.exe",
        ];
        for t in allow {
            if let Err(e) = validate_task_target(t) {
                // 只允许因为「这个文件在这台机器上确实不在」而失败
                let msg = e.to_string();
                assert!(
                    msg.contains("不可用") || msg.contains("不在定时任务白名单"),
                    "合法写法被规则拒绝: {t} -> {msg}"
                );
            }
        }
    }

    /// 参数侧的对抗形态：全角同形字、多参数、控制字符、长度上限。
    #[test]
    fn adversarial_arg_shapes() {
        let _g = isolate_app_dir("adversarial_args");
        let deny = [
            "https：／／evil.example", // 全角冒号斜杠
            "http://evil.example\\@ok.com",
            "C:\\a.txt\nD:\\b.txt",            // 换行造出第二个参数
            "C:\\a.txt\r\n--app=https://evil", // 回车换行同上
            "\u{0}C:\\a.txt",                  // NUL
            "\u{7}C:\\a.txt",                  // DEL
            "--",
            "-",
            "C:\\a.txt\tD:\\b.txt", // Tab 分词
            "https:/evil.example",
            "file:C:\\Windows\\System32\\cmd.exe",
        ];
        for a in deny {
            assert!(validate_task_args(a).is_err(), "该被拒绝却放行了: {a:?}");
        }
        // 超长（查询字符串正是外带的常见形态）
        let long = format!("C:\\a.txt?d={}", "k".repeat(300));
        assert!(validate_task_args(&long).is_err(), "超长参数应被拒");
        for a in [
            "",
            "C:\\a.txt",
            "\"C:\\My Notes\\日报.txt\"",
            "C:\\a.txt C:\\b.txt",
        ] {
            assert!(validate_task_args(a).is_ok(), "合法参数被拒: {a:?}");
        }
    }

    /// 入口与执行前两道校验都要挡下坏参数（库被外部改写的情形）。
    /// 回归：编辑一条任务不该让它当天再被执行一次。
    ///
    /// 判"要不要重置 last_run"原来看的是"调用方传没传 schedule_time"，而插件侧的
    /// `scheduler_update` 永远把七个字段整条传回来（host.rs）—— 于是改个名字、补一条
    /// 参数，都会把今天的执行记录清空，30 秒后那个程序又弹一次。
    #[test]
    fn editing_a_task_keeps_todays_last_run() {
        let _g = isolate_app_dir("edit_keeps_last_run");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return; // 与既有测试同口径：没有 notepad 的机器跳过建任务
        }
        let id = add_task("每日记事本", notepad, "", "daily", "00:01", true).unwrap();
        let today = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        {
            let conn = open().unwrap();
            conn.execute(
                "UPDATE scheduled_tasks SET last_run=?1 WHERE id=?2",
                rusqlite::params![today.clone(), id],
            )
            .unwrap();
        }

        // 只改名字，时刻一字未动
        update_task(
            id,
            Some("改名后的记事本"),
            Some(notepad),
            Some(""),
            Some("daily"),
            Some("00:01"),
            Some(true),
        )
        .unwrap();
        let t = get_all_tasks().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!(
            t.last_run.as_deref(),
            Some(today.as_str()),
            "只改名字不该把今天的执行记录清掉"
        );
        assert!(
            !should_run(&t, &Local::now()),
            "今天已经跑过的任务，改完名字不该立刻又该跑"
        );

        // 反向腿：真的改了时刻，必须清掉，否则新的时刻今天再也不触发
        update_task(
            id,
            Some("改名后的记事本"),
            Some(notepad),
            Some(""),
            Some("daily"),
            Some("00:02"),
            Some(true),
        )
        .unwrap();
        let t2 = get_all_tasks().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!(t2.last_run, None, "改了调度时刻就该重新计一次");
        assert!(should_run(&t2, &Local::now()), "改到新时刻后要能重新触发");
    }

    /// 编辑任务的 UPDATE 不许把读到的 `last_run` 原样写回。
    ///
    /// 调度线程可能在 SELECT 与 UPDATE 之间刚好执行并写好新的锚：写回旧值就把
    /// "今天已经跑过"抹掉，下一轮同一分钟再启动一次。只有调度时刻真的变了才置空，
    /// 其余情况由 SQL 自己保留库里的现值。
    #[test]
    fn update_task_never_writes_back_a_stale_last_run() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块起点找不到了")];
        let at = prod
            .find("pub fn update_task(")
            .expect("update_task 不见了");
        let body = &prod[at..];
        assert!(
            !body.contains("last_run=?7"),
            "更新语句又把读到的 last_run 原样写回了（会抹掉并发的执行锚）"
        );
        assert!(
            body.contains("CASE WHEN ?7 THEN NULL ELSE last_run END"),
            "只有调度时刻真的变了才该把 last_run 置空"
        );
    }

    /// 快照之后被删除/停用/改配置的任务不许启动：回写那一侧只挡得住 `last_run`，
    /// 挡不住已经弹出去的程序。复核按主键 + 启用位 + 配置指纹。
    #[test]
    fn a_snapshot_task_that_was_deleted_or_disabled_does_not_launch() {
        let _g = isolate_app_dir("stale_launch_guard");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        let id = add_task("快照后改动", notepad, "", "daily", "00:01", true).unwrap();
        let snap = get_all_tasks()
            .into_iter()
            .find(|t| t.id == id)
            .expect("刚建好的任务应当读得回来");
        assert!(still_launchable(&snap), "启用且配置一致时应当可启动");

        toggle_task(id, false).unwrap();
        assert!(!still_launchable(&snap), "停用之后旧快照不许启动");

        toggle_task(id, true).unwrap();
        assert!(still_launchable(&snap), "重新启用后同一份快照又可启动");

        update_task(id, None, None, None, None, Some("00:02"), None).unwrap();
        assert!(
            !still_launchable(&snap),
            "调度时刻改了，旧快照不能按旧配置启动"
        );

        delete_task(id).unwrap();
        assert!(!still_launchable(&snap), "删除之后旧快照不许启动");
    }

    #[test]
    fn an_old_launch_snapshot_cannot_overwrite_a_new_schedule() {
        let _g = isolate_app_dir("stale_launch_write");
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks \
                 (id, name, target_path, args, schedule_type, schedule_time, enabled, last_run, created_at) \
                 VALUES (5150, '旧快照', ?1, '', 'once', '2000-01-01 00:00', 1, NULL, '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        let snapshot = get_all_tasks().into_iter().find(|t| t.id == 5150).unwrap();
        update_task(
            5150,
            None,
            None,
            None,
            Some("once"),
            Some("2000-01-02 00:00"),
            None,
        )
        .unwrap();
        assert!(!record_fired_if_current(&snapshot, "2026-01-01 12:00:00").unwrap());
        let current = get_all_tasks().into_iter().find(|t| t.id == 5150).unwrap();
        assert_eq!(current.last_run, None, "旧快照不能清掉新计划的执行锚");
        assert!(should_run(&current, &Local::now()), "新计划必须仍可触发");
        assert!(record_fired_if_current(&current, "2026-01-01 12:00:00").unwrap());
        assert_eq!(
            get_all_tasks()
                .into_iter()
                .find(|t| t.id == 5150)
                .unwrap()
                .last_run
                .as_deref(),
            Some("2026-01-01 12:00:00")
        );
    }

    /// 把导致失败的配置改对之后，面板不许继续念旧的失败原因。
    ///
    /// `last_error` 描述的是**改之前**那条配置；若等到下次真的启动成功才清，daily
    /// 任务可能要带着「调度配置解不开，永远不会执行」过一整天。改名/改备注不算
    /// "修好了配置"，旧原因仍要留着 —— 它还没被验证过。
    #[test]
    fn fixing_the_config_clears_the_stale_failure_reason() {
        let _g = isolate_app_dir("edit_clears_last_error");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return; // 与既有测试同口径：没有 notepad 的机器跳过建任务
        }
        let id = add_task("改坏的任务", notepad, "", "daily", "00:01", true).unwrap();
        record_last_error(id, Some("目标程序不见了"));

        update_task(id, Some("只改个名字"), None, None, None, None, None).unwrap();
        let t = get_all_tasks().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!(
            t.last_error.as_deref(),
            Some("目标程序不见了"),
            "只改名不算修好配置，旧原因要留着等下一次启动验证"
        );

        update_task(id, None, None, None, None, Some("00:02"), None).unwrap();
        let t = get_all_tasks().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!(
            t.last_error, None,
            "调度时刻已改对，面板不能继续念旧配置的失败原因"
        );
    }

    /// 写库失败时，本轮兜底记忆必须顶得上；重启后则以库里那次为准。
    #[test]
    fn launch_memo_only_adds_what_the_db_lost() {
        assert_eq!(
            effective_last_run(None, Some("2026-09-23 10:00:00")).as_deref(),
            Some("2026-09-23 10:00:00"),
            "库里没写进去（BUSY/表不可用）时要靠内存那次"
        );
        assert_eq!(
            effective_last_run(Some("2026-09-23 09:00:00"), Some("2026-09-23 10:00:00")).as_deref(),
            Some("2026-09-23 10:00:00"),
            "内存里那次更新"
        );
        assert_eq!(
            effective_last_run(Some("2026-09-23 11:00:00"), Some("2026-09-23 10:00:00")).as_deref(),
            Some("2026-09-23 11:00:00"),
            "库里更全时不能被旧记忆盖掉"
        );
        assert_eq!(effective_last_run(None, None), None);
    }

    /// 改了这条任务的调度时刻，进程内那份"已经起过了"的兜底必须跟着作废。
    ///
    /// 回归：`check_loop` 读兜底时只认任务 id，不认配置 —— 库里那条 `last_run`
    /// 已经被 `update_task` 按新时刻重置（面板上"上次执行"是空的），本进程却还带着
    /// 旧时刻的戳 ⇒ 新时刻到点也不起程序，日志一行都没有。插件页那句
    /// "改了时刻会连同「上次执行」一起重置"在这种情形下只对了一半。
    #[test]
    fn editing_the_schedule_time_clears_the_in_process_launch_memo() {
        let mut memo: std::collections::HashMap<i64, Memo> = std::collections::HashMap::new();
        let old = sched_task(31, "daily", "09:00");
        let old_stamp = task_stamp(&old);
        memo.insert(
            31,
            Memo {
                at: "2026-10-21 09:00:03".into(),
                stamp: old_stamp.clone(),
            },
        );

        // 配置一个字没动：兜底照旧算数（库里那次 UPDATE 失败时靠它拦第二次启动）
        assert_eq!(
            take_memo(&mut memo, 31, &old_stamp).as_deref(),
            Some("2026-10-21 09:00:03"),
            "同一份配置里必须仍然拦得住重复启动"
        );
        assert_eq!(memo.len(), 1, "配置没动时不该把兜底擦掉");

        // 改了时刻：这一条既不能再被当成"跑过"，也必须**真的从表里删掉**
        let edited = sched_task(31, "daily", "14:00");
        let edited_stamp = task_stamp(&edited);
        let mut wrong: Vec<String> = Vec::new();
        let got = take_memo(&mut memo, 31, &edited_stamp);
        if got.is_some() {
            wrong.push(format!("改了时刻还带着旧戳：{got:?}"));
        }
        if !memo.is_empty() {
            wrong.push(format!("作废的兜底没从表里删掉，还剩 {} 条", memo.len()));
        }
        // 观察量要能看见"重跑一次"：后面三次询问都得是同一个结论
        if take_memo(&mut memo, 31, &edited_stamp).is_some() {
            wrong.push("第二次读又把作废的戳捞回来了".to_string());
        }
        if take_memo(&mut memo, 31, &old_stamp).is_some() {
            wrong.push("换回原来那份配置也不该让那条兜底复活".to_string());
        }
        if take_memo(&mut memo, 41, &old_stamp).is_some() {
            wrong.push("别的任务 id 不该看到这条兜底".to_string());
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        // 用户看得见的那一半：兜底作废之后，库里那条 NULL 就是全部事实
        // ⇒ 新时刻一到，程序会起一次（与重启一次完全一致）
        let mut t = edited.clone();
        t.last_run = effective_last_run(None, take_memo(&mut memo, 31, &edited_stamp).as_deref());
        assert!(
            matches!(run_check(&t, &at(2026, 10, 21, 14, 30)), RunDecision::Run),
            "改了时刻就该按新时刻重新计一次，实得 {:?}",
            run_check(&t, &at(2026, 10, 21, 14, 30))
        );
    }

    /// 兜底的作废必须住在**调度线程读它的那一步**，不能只是多一个函数。
    ///
    /// 上面那条纯用例把 `take_memo` 换成任何写法都是绿的 —— `check_loop` 在线程里
    /// 睡 30 秒、还起真进程，没有用例能进得去。所以这里钉调用形态：读兜底那一行
    /// 必须经过 `take_memo`，而老的 `fired_memo.get(&task.id).cloned()` 不许回来。
    #[test]
    fn the_scheduler_thread_reads_its_memo_through_the_staleness_check() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        let mut wrong: Vec<String> = Vec::new();
        let n = prod.matches("take_memo(&mut fired_memo").count();
        if n != 1 {
            wrong.push(format!(
                "调度线程读兜底必须恰好一处经过作废检查，实得 {n} 处"
            ));
        }
        if prod.contains("let memo = fired_memo.get(&task.id)") {
            wrong.push("读兜底又退回成只看任务 id 的老写法".to_string());
        }
        // 写侧也得带着指纹，否则读侧比的是两个空串。这一腿按**折叠空白后**的字节找：
        // 结构体字面量会被 rustfmt 拆成多行，拿原始行文本当针脚就是一条永远
        // 不可能被满足的断言。
        let rec_at = prod
            .find("fn record_launch(")
            .expect("record_launch 不见了");
        let rec = &prod[rec_at..];
        let rec_body = &rec[..rec.find("\nfn ").map(|n| n + 1).unwrap_or(rec.len())];
        let flat: String = rec_body.split_whitespace().collect::<Vec<_>>().join(" ");
        if !(flat.contains("fired_memo.insert(")
            && flat.contains("Memo {")
            && flat.contains("stamp: stamp.to_string()"))
        {
            let head: String = flat.chars().take(200).collect();
            wrong.push(format!("记兜底那一笔必须带上配置指纹，实得片段: {head}"));
        }
        assert!(wrong.is_empty(), "接线守卫红:\n{}", wrong.join("\n"));
    }

    /// 「库里没有这一条」与「库读不出来」必须是两种回报。
    ///
    /// 两者都返回 `false` 时，插件页对着一条**还在**的任务说"任务 #N 不存在"，
    /// 用户以为删掉了，其实下次到点它照样启动。
    #[test]
    fn delete_task_separates_missing_row_from_unreadable_db() {
        let _g = isolate_app_dir("delete_shapes");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        let id = add_task("留着", notepad, "", "daily", "09:00", true).unwrap();
        assert!(matches!(delete_task(id), Ok(true)), "存在的任务应报删到了");
        assert!(
            matches!(delete_task(id + 4242), Ok(false)),
            "没有这一条才该是 Ok(false)"
        );

        // app_dir 指向一个普通文件 → 附属库根本开不了：这必须是 Err，不能是 false
        let scratch = crate::paths::test_app_dir("delete_unreadable");
        let file = scratch.path().join("not_a_dir");
        std::fs::write(&file, b"x").unwrap();
        crate::paths::set_app_dir(&file);
        let e = delete_task(id).expect_err("读不出库不能被说成「没有这条」");
        assert!(e.to_string().contains("打开定时任务库失败"), "{e}");
        assert!(
            get_all_tasks().is_empty(),
            "读不出来时列表为空是既有口径（会留 error 日志）"
        );
        crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
    }

    #[test]
    fn add_task_rejects_bad_args_without_storing() {
        let _g = isolate_app_dir("args_entry");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        let e = add_task(
            "exfil",
            notepad,
            "--app=https://evil.example/?d=1",
            "daily",
            "09:00",
            true,
        )
        .expect_err("坏参数不应入库");
        assert!(e.to_string().contains("开关"), "原因应可显示，实得: {e}");
        assert!(get_all_tasks().is_empty());
    }

    /// 回归：入口从来不校验调度配置（只有 UI 侧的 `validate_schedule`，而定时任务
    /// 唯一的入口是插件 API），于是 `"abc:xyz"` 能入库；`should_run` 又按
    /// `unwrap_or(0)` 把它当 00:00 —— daily 的判定是 `now_min >= target_min`，
    /// 结果"建了个坏时间的任务"等于"立刻启动目标程序"。
    #[test]
    fn invalid_schedules_are_rejected_at_entry() {
        let _g = isolate_app_dir("sched_entry");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        for (stype, stime) in [
            ("daily", "abc:xyz"),
            ("daily", "25:00"),
            ("daily", "09:70"),
            ("daily", "9"),
            // 符号那一门：`"-0".parse::<i64>()` 是 Ok(0)，不收就等于"任何时刻都该跑"
            ("daily", "-0:00"),
            ("daily", "+9:00"),
            ("once", "bad"),
            ("interval", "23:00-07:00|30"),
            ("interval", "07:00-23:00|0"),
            ("interval", "07:00-23:00|+30"),
            ("weekly", "09:00"),
        ] {
            let e = add_task("t", notepad, "", stype, stime, true)
                .expect_err("非法调度不该入库: {stype} {stime}");
            assert!(
                e.to_string().contains("调度配置无效"),
                "应说明是调度问题，实得: {e}"
            );
        }
        assert!(get_all_tasks().is_empty(), "被拒的调度不该留下记录");
        assert!(add_task("t", notepad, "", "daily", "09:00", true).is_ok());
    }

    /// 构造一条 daily 任务骨架，便于按字段覆盖出各种调度配置。
    fn daily_task(time: &str) -> ScheduledTask {
        ScheduledTask {
            id: 1,
            name: "t".into(),
            target_path: r"C:\Windows\notepad.exe".into(),
            args: String::new(),
            schedule_type: "daily".into(),
            schedule_time: time.into(),
            enabled: true,
            last_run: None,
            last_error: None,
            created_at: String::new(),
        }
    }

    /// 已在库里的非法 daily 时间绝不能被当成 00:00（那就是"什么时候都该跑"）。
    #[test]
    fn unparseable_daily_time_never_fires() {
        let noon = Local.with_ymd_and_hms(2026, 3, 5, 12, 0, 0).unwrap();
        for bad in ["abc:xyz", "25:00", "09", "09:70", "", "0:0:0", "  "] {
            let t = daily_task(bad);
            assert!(
                !should_run(&t, &noon),
                "非法时间 {bad:?} 不能被解释成 00:00 然后在 12:00 触发"
            );
        }
        // 合法值照旧：09:00 的任务在 12:00 且今天没跑过 → 该跑
        assert!(should_run(&daily_task("09:00"), &noon));
        assert!(should_run(&daily_task("9:05"), &noon));
        assert!(!should_run(&daily_task("12:30"), &noon));
        // 今天已跑过就不再跑
        let done = ScheduledTask {
            last_run: Some("2026-03-05 09:00:12".into()),
            ..daily_task("09:00")
        };
        assert!(!should_run(&done, &noon));
        // 昨天跑过的，今天到点还要跑
        let stale = ScheduledTask {
            last_run: Some("2026-03-04 09:00:12".into()),
            ..daily_task("09:00")
        };
        assert!(should_run(&stale, &noon));
        // last_run 写成非法格式时按"没跑过"处理，但不能因此放行非法调度
        let junk = ScheduledTask {
            last_run: Some("不是时间".into()),
            ..daily_task("abc:xyz")
        };
        assert!(!should_run(&junk, &noon));
    }

    /// 时钟**往回**跨过午夜，不能把"今天已经跑过"变成放行器。
    ///
    /// 判据原来是 `lr.date() == now.date()`：任务在 10-02 09:00 跑过之后把表调回
    /// 10-01 23:30（NTP 校正、手工对表、向东跨时区），两个日期不再相等 ⇒ 所有到点的
    /// daily 任务当场又启动一遍；而这一遍把 `last_run` 盖成 10-01 23:30，等时钟真的
    /// 走到 10-02 还会再启动第二次 —— 一次回拨换来两次弹出。与同文件
    /// `effective_last_run`「取两个戳里较晚的那个」、`interval` 那一支「往回跳时算出
    /// 负数于是闭嘴」是同一个口径：戳记只会来自过去，来自"未来"的那次一定已经跑过了。
    #[test]
    fn a_backward_clock_jump_does_not_refire_todays_task() {
        let back = Local.with_ymd_and_hms(2026, 10, 1, 23, 30, 0).unwrap();
        let ran_after_the_jump = ScheduledTask {
            last_run: Some("2026-10-02 09:00:12".into()),
            ..daily_task("09:00")
        };
        assert!(
            !should_run(&ran_after_the_jump, &back),
            "戳记比今天还晚 = 那一刻已经跑过了，回拨不该把它变成放行"
        );

        // 反向腿：别把正常节奏一起夹死
        let yesterday = ScheduledTask {
            last_run: Some("2026-09-30 09:00:12".into()),
            ..daily_task("09:00")
        };
        assert!(
            should_run(&yesterday, &back),
            "昨天那次不该挡住 10-01 23:30 这一轮"
        );
        let same_day = Local.with_ymd_and_hms(2026, 10, 1, 9, 0, 30).unwrap();
        let just_ran = ScheduledTask {
            last_run: Some("2026-10-01 09:00:12".into()),
            ..daily_task("09:00")
        };
        assert!(!should_run(&just_ran, &same_day), "同一分钟内跑过就不再跑");
        let before_target = Local.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).unwrap();
        assert!(
            !should_run(&yesterday, &before_target),
            "09:00 的任务不该在 08:00 跑"
        );
    }

    /// 带符号的时钟字段必须拒掉，而**间隔的分钟数**不能被同一层"最多两位"误伤。
    ///
    /// `"-0".parse::<i64>()` 是 `Ok(0)`、`"+9"` 是 `Ok(9)`，于是 `"-0:00"` 一路通过
    /// 校验、存进库、被判成 00:00 —— daily 的判据是 `now_min >= target_min`，
    /// "非法时间"就又等于"任何时刻都该跑"（`unparseable_daily_time_never_fires` 防的
    /// 是同一件事，只是从符号这个门进来）。那个把 `el.value` 原样交下来的时刻输入框属于
    /// 旧 WebView 面板（已随前端删掉），今天这条路从插件与 core 自己的写入函数走进来。
    ///
    /// 第二条腿是给我自己新加的判据兜底的：`07:00-23:00|120`（每 2 小时）与 `|1440`
    /// 都是正当写法，收紧时钟位时把它们一起夹掉就是修一个洞开一个洞。
    #[test]
    fn signed_clock_fields_are_rejected_without_breaking_long_intervals() {
        for bad in ["-0:00", "+9:00", "-1:30", "09:0 0", "9999:00"] {
            assert!(
                parse_hhmm_checked(bad).is_err(),
                "{bad:?} 不该被当成合法时刻"
            );
        }
        for good in ["09:00", "9:05", "0:00", "23:59", " 09:00 "] {
            // 首尾空格是合法写法：`validate_schedule` 判的是 trim 后的值，写侧现在也存
            // trim 后的串，这一层再 trim 一次只是把同一把尺子用到最后一处。
            assert!(parse_hhmm_checked(good).is_ok(), "{good:?} 是合法写法");
        }
        assert_eq!(
            parse_interval("07:00-23:00|120"),
            Some((420, 1380, 120)),
            "间隔可以是三位数"
        );
        assert_eq!(
            parse_interval("07:00-23:00|1440"),
            Some((420, 1380, 1440)),
            "间隔甚至可以是四位"
        );
        assert!(
            parse_interval("07:00-23:00|+30").is_none(),
            "带符号的间隔要拒（同一个 `+` 门）"
        );
        assert!(parse_interval("07:00-23:00|-30").is_none());
        // 外层带空格的串现在也能解析：以前 `parse_interval` 里另写了一份**不 trim** 的
        // 解析器，于是"校验通过、入库、执行期永远 None"（见下面那条 trim 用例）
        assert_eq!(
            parse_interval(" 07:00-23:00|30 "),
            Some((420, 1380, 30)),
            "首尾空格不该让一条合法任务永远不执行"
        );
    }

    /// 入库的必须是**校验过的那个串**：校验判 trim 之后的值，写侧原先写的是原样字符串。
    ///
    /// `"2026-12-01 10:00 "`（从记事本粘时刻很容易带上尾空格）于是变成"校验通过、
    /// 落库、然后 `should_run` 永远解析失败返回 false"——一条看着已排好、实际永不执行、
    /// 也一行日志都没有的任务。
    #[test]
    fn stored_schedule_time_is_the_validated_string() {
        let _g = isolate_app_dir("sched_trim");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        add_task("粘来的", notepad, "", "once", " 2026-12-01 10:00 ", true).unwrap();
        let t = &get_all_tasks()[0];
        assert_eq!(
            t.schedule_time, "2026-12-01 10:00",
            "入库的必须是校验过的那个串"
        );
        let later = Local.with_ymd_and_hms(2026, 12, 1, 10, 30, 0).unwrap();
        assert!(should_run(t, &later), "规范化之后这一条才真的到点会跑");
    }

    /// 目标路径与参数也必须是"校验过的那个串"—— 后果比时刻那一半严重得多。
    ///
    /// `" C:\\Windows\\notepad.exe"` 过得了入口（`validate_task_target` 先 trim），入库
    /// 却是带空格的原始串，而 `execute_task` 拿库里那条再过一次绝对路径校验：带前导
    /// 空格的路径 `is_absolute()` 为假 ⇒ 判成**永久**拒绝（不是"此刻读不到"那一类，
    /// 见 `TargetCurrentlyUnavailable` 的分工），这条任务显示"已排好"却永远不会再试。
    #[test]
    fn stored_target_path_keeps_the_task_launchable() {
        let _g = isolate_app_dir("sched_trim_target");
        let notepad = r"C:\Windows\notepad.exe";
        // 参数也有自己的口径（非开关的参数必须是带反斜杠的绝对路径），夹具照这个形状给
        const ARG: &str = r"C:\Users\Public\report.txt";
        // 夹具前提由 `add_task(...).unwrap()` 自己守住：notepad 要是不在白名单里，
        // 那句 unwrap 就红了，不需要再拿"文件在不在"当借口静默跳过整个用例。
        add_task(
            "粘来的路径",
            &format!(" {notepad} "),
            &format!(" {ARG} "),
            "daily",
            " 09:00 ",
            true,
        )
        .expect("带首尾空格的目标应当过入口校验（校验判的是 trim 之后的值）");
        let tasks = get_all_tasks();
        // 先数行数再取第一条：并行跑时这条用例偶发会看到别人的行（全量红、单跑绿的
        // 那一族）。取 `[0]` 断言到别人的路径只会红得看不懂，行数先行才说得出"多了行"。
        assert_eq!(tasks.len(), 1, "隔离目录里该只有刚加的那一条");
        let t = &tasks[0];
        assert_eq!(t.target_path, notepad, "入库的必须是校验过的那个串");
        assert_eq!(t.args, ARG, "参数是同一把尺子的另一半");
        assert_eq!(t.schedule_time, "09:00");
        // 真正的判据不是字符串好看，而是执行期那一次校验过得去
        approved_launch_target(&t.target_path, &t.args).expect("规范化之后这条任务必须真的启得动");
    }

    /// 历史脏行由 `init_db` 一次治好，而且按写侧那同一把尺子（tab 也是首尾空白）。
    ///
    /// 这条钉的是"用 SQL 的 `TRIM()` 就够了"那个念头：SQL 那个只去空格，写侧 `.trim()`
    /// 去的是所有首尾空白 —— 拿 SQL 版就会留下"带 tab 的历史行永远治不好"的半个口径，
    /// 而那种行照样在执行期被永久拒绝。
    #[test]
    fn init_db_heals_legacy_whitespace_in_all_three_columns() {
        let _g = isolate_app_dir("sched_trim_legacy3");
        let notepad = r"C:\Windows\notepad.exe";
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7301, 'legacy', ?1, ?2, 'daily', ?3, 1, '2026-10-01 09:00:00', \
                 '2026-01-01 00:00:00')",
                rusqlite::params![
                    format!(" {notepad} "),
                    "\tC:\\Users\\Public\\report.txt\t",
                    "\t09:00 "
                ],
            )
            .unwrap();
        }
        init_db().expect("init_db 必须幂等");
        init_db().expect("重复调用也得幂等");
        let t = get_all_tasks()
            .into_iter()
            .find(|x| x.id == 7301)
            .expect("那条历史任务还在");
        assert_eq!(t.target_path, notepad, "目标路径的两头空白必须被清掉");
        assert_eq!(
            t.args, r"C:\Users\Public\report.txt",
            "tab 也算首尾空白，不许漏（SQL 的 TRIM() 就漏这一手）"
        );
        assert_eq!(t.schedule_time, "09:00");
        assert_eq!(
            t.last_run.as_deref(),
            Some("2026-10-01 09:00:00"),
            "规范化空白不算改了调度时刻，防同日重跑的锚要留着"
        );
        approved_launch_target(&t.target_path, &t.args).expect("治好之后这条启得动");
    }

    /// 读不出来的一行要**点名**，但不许连累其他脏行：旧库的列可空/结构对不上时，
    /// `flatten()` 会把它静默跳过 —— 那一条永远治不好，执行期仍按原串判，
    /// 用户只看到"这条任务再也不执行"，日志里没有前因。
    #[test]
    fn an_undecodable_legacy_row_is_named_instead_of_being_skipped() {
        let _g = isolate_app_dir("sched_trim_badrow");
        {
            let conn = open().unwrap();
            conn.execute_batch(
                "DROP TABLE IF EXISTS scheduled_tasks;
                 CREATE TABLE scheduled_tasks (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     name TEXT NOT NULL,
                     target_path TEXT,
                     args TEXT,
                     schedule_type TEXT NOT NULL DEFAULT 'daily',
                     schedule_time TEXT,
                     enabled INTEGER NOT NULL DEFAULT 1,
                     last_run TEXT,
                     created_at TEXT NOT NULL,
                     last_error TEXT
                 );
                 INSERT INTO scheduled_tasks
                     (id, name, target_path, args, schedule_type, schedule_time, enabled, created_at)
                 VALUES (7401, '坏的', 'C:\\Windows\\notepad.exe', '', 'daily', NULL, 1,
                         '2026-01-01 00:00:00');
                 INSERT INTO scheduled_tasks
                     (id, name, target_path, args, schedule_type, schedule_time, enabled, created_at)
                 VALUES (7402, '脏的', ' C:\\Windows\\notepad.exe ', '', 'daily', ' 09:00 ', 1,
                         '2026-01-01 00:00:00');",
            )
            .unwrap();
        }
        let (result, logs) = crate::logger::capture_logs(init_db);
        result.expect("坏行只点名，别把整次初始化拖失败：好行还要治");
        assert!(
            logs.iter().any(|l| l.contains("1 行读不出来")),
            "读不出来的那一行必须点名: {logs:?}"
        );
        let t = get_all_tasks()
            .into_iter()
            .find(|x| x.id == 7402)
            .expect("能读出来的那条脏行还在");
        assert_eq!(t.schedule_time, "09:00", "好行照常规范化");
    }

    /// 只是把手上的脏空格规范化掉，不算"换了目标"，不许顺手重新校验。
    ///
    /// 目标程序被卸载或移走之后，插件页把整条记录原样传回来改个名字 —— 库里那条若是
    /// 带空格的脏行，而比较拿**原始**串做，规范化就被判成"换了目标"，于是这次编辑撞上
    /// 绝对路径/存在性校验被拒（用户什么都没改）。比较必须两边都 trim。
    #[test]
    fn a_whitespace_only_target_edit_does_not_revalidate() {
        let _g = isolate_app_dir("sched_trim_edit");
        let gone = r"C:\focusflow-test-dir\不存在的目标.exe";
        let dirty = format!(" {gone}");
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7311, 'ghost', ?1, '', 'daily', '09:00', 1, NULL, \
                 '2026-01-01 00:00:00')",
                [&dirty],
            )
            .unwrap();
        }
        // 注意这里**不**先跑 init_db：要测的就是库里那条还脏着的时候，用户原样传回来
        update_task(
            7311,
            Some("改个名字"),
            Some(&dirty),
            None,
            None,
            Some("09:00"),
            None,
        )
        .expect("目标没真的换，不该拿库外的变化把这次编辑拒掉");
        let t = get_all_tasks()
            .into_iter()
            .find(|x| x.id == 7311)
            .expect("那条任务还在");
        assert_eq!(t.name, "改个名字");
        assert_eq!(
            t.target_path, gone,
            "顺手把空格规范化掉是对的，但它不构成重新校验的理由"
        );
    }

    /// 库里躺着带空格的旧行时：编辑只规范化空格，不算"改了调度时刻"。
    ///
    /// `schedule_changed` 原来拿新串与**原始**库值比，于是 `" 09:00 "` → `"09:00"`
    /// 这一纯规范化会被判成改了时刻 ⇒ 清空 `last_run` ⇒ 当天那个程序又被启动一遍。
    /// `init_db` 那一次性 `TRIM` 规范化也在这里钉住（旧版 Python 的调度库是整份
    /// 复制进来的，`migration.rs` 的 AUX_DBS，那种行靠写侧修不到）。
    #[test]
    fn normalizing_spaces_alone_does_not_reset_the_anchor() {
        let _g = isolate_app_dir("sched_trim_legacy");
        let legacy = r"C:\focusflow-test-dir\不存在的目标.exe";
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7201, 'legacy', ?1, '', 'daily', ' 09:00 ', 1, \
                 '2026-10-01 09:00:00', '2026-01-01 00:00:00')",
                [legacy],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7202, 'legacy2', ?1, '', 'daily', ' 08:00 ', 1, NULL, \
                 '2026-01-01 00:00:00')",
                [legacy],
            )
            .unwrap();
        }

        // 只改名字、并把手上的 `"09:00"` 传回去：空格被规范化，但锚必须留着
        // （参数顺序是 id, name, target_path, args, schedule_type, schedule_time, enabled）
        update_task(7201, Some("改名"), None, None, None, Some("09:00"), None).unwrap();
        let t = get_all_tasks().into_iter().find(|x| x.id == 7201).unwrap();
        assert_eq!(t.schedule_time, "09:00", "编辑应当顺手把空格规范化");
        assert_eq!(
            t.last_run.as_deref(),
            Some("2026-10-01 09:00:00"),
            "只是规范化空格不该重置防同日重跑的锚（那会当天多启动一次）"
        );

        // 另一条没人碰它：`init_db` 把库里的历史脏行一次性洗干净
        init_db().expect("init_db 必须幂等");
        init_db().expect("重复调用也得幂等");
        let raw: String = {
            let conn = open().unwrap();
            conn.query_row(
                "SELECT schedule_time FROM scheduled_tasks WHERE id=7202",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            raw, "08:00",
            "init_db 的一次性规范化要覆盖没被编辑过的旧行: {raw:?}"
        );
    }

    /// 只改调度类型时，必须按**合并后的整对**判定：daily `09:00` 改成 once 而
    /// time 不动，两个字段各自都"没被改坏"，落库后却是一条永不执行的记录。
    #[test]
    fn update_validates_the_merged_schedule_pair() {
        let _g = isolate_app_dir("sched_update_pair");
        let notepad = r"C:\Windows\notepad.exe";
        if !std::path::Path::new(notepad).is_file() {
            return;
        }
        let id = add_task("t", notepad, "", "daily", "09:00", true).unwrap();
        let e = update_task(id, None, None, None, Some("once"), None, None)
            .expect_err("daily 的时间配不上 once，必须拒绝");
        assert!(e.to_string().contains("调度配置无效"), "实得: {e}");
        let t = &get_all_tasks()[0];
        assert_eq!(t.schedule_type, "daily", "被拒的更新不该落库");

        // 同时给出两个字段则合法
        assert!(update_task(
            id,
            None,
            None,
            None,
            Some("once"),
            Some("2026-12-01 10:00"),
            None
        )
        .is_ok());
        assert_eq!(get_all_tasks()[0].schedule_type, "once");
        // 不存在的 id 也要说清楚，而不是静默 false
        let e = update_task(9999, Some("x"), None, None, None, None, None)
            .expect_err("不存在的任务不该更新成功");
        assert!(e.to_string().contains("不存在"), "实得: {e}");
    }

    /// 引号只做分组：`"C:\My Notes\日报.txt"` 是一个参数，不是两个。
    /// 只用 split_whitespace 会把它劈成 `C:\My` + `Notes\日报.txt`，后者不是盘符
    /// 路径 → 被拒；而引号本身又被字符黑名单禁止 → 带空格的路径根本没法用。
    #[test]
    fn quoted_arg_with_spaces_is_one_token() {
        assert_eq!(
            split_args(r#""C:\My Notes\日报.txt" other"#),
            vec![r"C:\My Notes\日报.txt".to_string(), "other".to_string()]
        );
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(split_args("   "), Vec::<String>::new());
        // 引号不闭合也不丢参数（宁可少放行，也不能把后半段漏掉）
        assert_eq!(
            split_args(r#""C:\a b.txt"#),
            vec![r"C:\a b.txt".to_string()]
        );
        assert!(validate_task_args(r#""C:\My Notes\日报.txt""#).is_ok());
    }

    /// 分组能力不能变成绕行口子：引号内的开关、URL、UNC 一样被拒。
    #[test]
    fn quoting_does_not_bypass_arg_rules() {
        for bad in [
            r#""--app=https://evil.example/?d=1""#,
            r#""https://evil.example""#,
            r#""\\evil.example\share\x""#,
            r#""C:\a.txt" "--user-data-dir=C:\ev""#,
        ] {
            assert!(
                validate_task_args(bad).is_err(),
                "加引号不该绕过参数校验: {bad}"
            );
        }
    }

    // ---- .lnk 快捷方式解析 ----

    fn u16z(s: &str) -> Vec<u8> {
        let mut v: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        v.extend_from_slice(&0u16.to_le_bytes());
        v
    }

    fn ansi_z(s: &str) -> Vec<u8> {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    }

    /// 造一个 .lnk，结构照本机真实快捷方式：LinkInfo 头 7 个 u32，头后先是
    /// VolumeID（含 "system" 卷标），再是 ANSI 编码的 LocalBasePath。
    ///
    /// `slot` 决定 LocalBasePathOffset 落在头部哪个 u32（4 = 文档里的位置，
    /// 5 = 真实文件里的位置），用来证明解析不依赖字段顺序。
    fn make_lnk_at(target: &str, slot: usize) -> Vec<u8> {
        make_lnk_enc(target, slot, false)
    }

    /// `wide` = 路径按 UTF-16LE 存（各家生成器 ANSI / UTF-16 两种都有）。
    fn make_lnk_enc(target: &str, slot: usize, wide: bool) -> Vec<u8> {
        const LI_HEADER: usize = 28;
        let mut volid: Vec<u8> = Vec::new();
        volid.extend_from_slice(&23u32.to_le_bytes()); // VolumeIDSize
        volid.extend_from_slice(&3u32.to_le_bytes()); // DRIVE_FIXED
        volid.extend_from_slice(&0x0000_1010_9fbf_84d7u64.to_le_bytes()); // 卷创建时间
        volid.extend_from_slice(b"system\0"); // 卷名，正好凑满 23 字节
        assert_eq!(volid.len(), 23);
        let path = if wide { u16z(target) } else { ansi_z(target) };
        let li_size = LI_HEADER + volid.len() + path.len();
        let vol_off = LI_HEADER as u32;
        let base_off = (LI_HEADER + volid.len()) as u32;
        let offsets: [u32; 4] = if slot == 4 {
            [base_off, vol_off, 0, 0]
        } else {
            [vol_off, base_off, 0, 0]
        };

        let mut v: Vec<u8> = Vec::new();
        v.extend_from_slice(&(LNK_HEADER_SIZE as u32).to_le_bytes());
        v.extend_from_slice(&[
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        // 与真实快捷方式同一组标志位，除了 HasLinkTargetIDList —— 这个 fixture 不
        // 带 IDList（LinkInfo 因此正好从第 76 字节起，测试里的字节偏移才写得清楚）。
        // 带 IDList 的情形由 idlist_prefixed_link_is_skipped 单独覆盖。
        v.extend_from_slice(&0x40DEu32.to_le_bytes());
        v.resize(LNK_HEADER_SIZE, 0);
        v.extend_from_slice(&(li_size as u32).to_le_bytes());
        v.extend_from_slice(&(LI_HEADER as u32).to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        for o in offsets {
            v.extend_from_slice(&o.to_le_bytes());
        }
        v.extend_from_slice(&volid);
        v.extend_from_slice(&path);
        v
    }

    fn make_lnk(target: &str) -> Vec<u8> {
        make_lnk_at(target, 5)
    }

    fn write_lnk(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// 核心安全点：链接目标必须过**同一套**白名单，而不是因为"用户挑的是快捷方式"
    /// 就绕过去。指向 cmd.exe 的 .lnk 依旧要被拒，否则整个黑名单等于没有。
    #[test]
    fn lnk_target_goes_through_the_same_whitelist() {
        let g = isolate_app_dir("lnk_cmd");
        let dir = &g.dir;
        let cmd = r"C:\Windows\System32\cmd.exe";
        if !std::path::Path::new(cmd).is_file() {
            return;
        }
        let p = write_lnk(dir.path(), "shell.lnk", &make_lnk(cmd));
        let e = validate_task_target(&p.to_string_lossy())
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("禁止") || e.contains("白名单"),
            "指向 cmd.exe 的快捷方式必须被拒，实得: {e}"
        );
    }

    #[test]
    fn lnk_resolves_to_the_link_body() {
        let g = isolate_app_dir("lnk_resolve");
        let dir = &g.dir;
        let p = write_lnk(
            dir.path(),
            "np.lnk",
            &make_lnk(r"C:\Windows\System32\notepad.exe"),
        );
        let got = launch_target_of(&p.to_string_lossy()).unwrap();
        assert_eq!(
            got,
            std::path::Path::new(r"C:\Windows\System32\notepad.exe")
        );
    }

    /// 字段顺序不可信：同一条路径放在头部第 4 或第 5 个 u32 指向的位置都得读出来。
    /// （本机真实快捷方式在后一种，文档写的是前一种。）
    #[test]
    fn path_is_found_whichever_header_slot_points_at_it() {
        let target = r"C:\Windows\System32\notepad.exe";
        assert_eq!(
            parse_lnk_target(&make_lnk_at(target, 4)).as_deref(),
            Some(target)
        );
        assert_eq!(
            parse_lnk_target(&make_lnk_at(target, 5)).as_deref(),
            Some(target)
        );
    }

    /// 带 LinkTargetIDList 的快捷方式也要能读出来：必须先按 IDListSize 跳过它。
    #[test]
    fn idlist_prefixed_link_is_skipped() {
        let target = r"C:\Windows\System32\notepad.exe";
        let base = make_lnk(target);
        // 一个占位 PIDL + 列表结束标记；真实文件里这一段可以有几百字节
        let idlist: Vec<u8> = vec![0x14, 0x00, b'.', 0x00, 0x00, 0x00];
        let mut v = base[..LNK_HEADER_SIZE].to_vec();
        v[20] |= 0x01; // HasLinkTargetIDList
        v.extend_from_slice(&(idlist.len() as u16).to_le_bytes());
        v.extend_from_slice(&idlist);
        v.extend_from_slice(&base[LNK_HEADER_SIZE..]);
        assert_eq!(parse_lnk_target(&v).as_deref(), Some(target));
    }

    /// 执行入口校验的必须是**解析出来的那个路径**：链接文件本身存在、也解析得动，
    /// 但目标程序不存在时要报"目标程序不可用"，而不是因为"链接没问题"就放行。
    #[test]
    fn approved_target_validates_the_resolved_path() {
        let g = isolate_app_dir("lnk_approved");
        let dir = &g.dir;
        let p = write_lnk(
            dir.path(),
            "gone.lnk",
            &make_lnk(r"C:\no-such-dir\calc.exe"),
        );
        let e = approved_launch_target(&p.to_string_lossy(), "")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("不可用"),
            "被校验的必须是解析出来的目标，实得: {e}"
        );

        // 非快捷方式走的是同一套规则（不是"只有 .lnk 才校验"）
        let note = dir.path().join("note.txt");
        std::fs::write(&note, b"hi").unwrap();
        let e = approved_launch_target(&note.to_string_lossy(), "")
            .unwrap_err()
            .to_string();
        assert!(e.contains("仅支持"), "普通文件也要过扩展名规则，实得: {e}");
    }

    /// UTF-16 形态的路径也要认（各家生成器两种都有）。
    #[test]
    fn utf16_encoded_path_is_read_too() {
        let target = r"C:\Windows\System32\notepad.exe";
        assert_eq!(
            parse_lnk_target(&make_lnk_enc(target, 5, true)).as_deref(),
            Some(target)
        );
        assert_eq!(
            parse_lnk_target(&make_lnk_enc(target, 4, true)).as_deref(),
            Some(target)
        );
    }

    /// 链接自带的 Arguments / WorkingDir 一律不参与：否则一个 .lnk 就能往白名单
    /// 程序的命令行里塞任意参数，正是这套白名单要挡的事。
    #[test]
    fn arguments_carried_by_the_link_are_ignored() {
        let target = r"C:\Windows\System32\notepad.exe";
        let mut bytes = make_lnk(target);
        // 把 HasArguments 置上，并在 LinkInfo 之后补一段真实形态的参数区
        bytes[20] |= 0x20;
        let args = u16z("/c calc.exe");
        bytes.extend_from_slice(&(args.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&args);
        assert_eq!(parse_lnk_target(&bytes).as_deref(), Some(target));
        assert_eq!(parse_lnk_target(&make_lnk(target)).as_deref(), Some(target));
    }

    /// 畸形/被截断的快捷方式必须只得到 None（走可读拒绝原因），绝不能 panic ——
    /// release 是 `panic = "abort"`，一次越界就是整个应用消失。
    #[test]
    fn malformed_lnk_is_rejected_without_panicking() {
        let good = make_lnk(r"C:\Windows\System32\notepad.exe");
        let mut cases: Vec<(&str, Vec<u8>)> = vec![
            ("空文件", vec![]),
            ("完全不是 shell link", b"not a shell link".to_vec()),
        ];
        for n in 0..good.len() {
            cases.push(("截断", good[..n].to_vec()));
        }
        let mut m = good.clone();
        m[0] = 0x4D;
        cases.push(("HeaderSize 不对", m));
        let mut m = good.clone();
        m[5] ^= 0xFF;
        cases.push(("CLSID 不对", m));
        let mut m = good.clone();
        m[20] &= !0x02;
        cases.push(("声明不带 LinkInfo", m));
        let mut m = good.clone();
        m[21] |= 0x01;
        cases.push(("NoLinkInfo", m));
        let mut m = good.clone();
        m[20] |= 0x01;
        cases.push(("声称有 IDList 但长度指向文件外", m));
        let mut m = good.clone();
        m[84] = 0;
        cases.push(("LinkInfo 里没有 VolumeIDAndLocalBasePath", m));
        let mut m = good.clone();
        m[88..104].fill(0);
        cases.push(("头部偏移字段全为零", m));
        let mut m = good.clone();
        m[88..104].fill(0xFF);
        cases.push(("头部偏移字段全是垃圾", m));
        for (label, c) in cases.iter() {
            assert!(
                parse_lnk_target(c).is_none(),
                "{label}（{} 字节）本应被拒绝，实得 {:?}",
                c.len(),
                parse_lnk_target(c)
            );
        }
    }

    /// 对着**真实文件**校验解析器：扫开始菜单里的快捷方式，要求多数能解析、
    /// 解析出的路径多数真实存在。
    ///
    /// 这条不是冗余 —— 自造 fixture 与实现共享同一个错误（CLSID 第三个字节写成
    /// 0x00、LinkFlags 位序错一位）时，那一堆合成用例照样全绿，而真实快捷方式
    /// 一个都读不出来。只有拿系统里现成的文件跑一遍才暴露得出来。
    #[test]
    fn real_start_menu_shortcuts_resolve() {
        let mut stack: Vec<std::path::PathBuf> = ["APPDATA", "ProgramData"]
            .iter()
            .filter_map(|k| {
                std::env::var_os(k).map(|v| {
                    std::path::PathBuf::from(v).join(r"Microsoft\Windows\Start Menu\Programs")
                })
            })
            .filter(|p| p.exists())
            .collect();
        let mut seen = 0usize;
        let mut parsed = 0usize;
        let mut exists = 0usize;
        while let Some(dir) = stack.pop() {
            if seen >= 40 {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let is_lnk = p
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.eq_ignore_ascii_case("lnk"))
                    .unwrap_or(false);
                if !is_lnk {
                    continue;
                }
                seen += 1;
                if let Some(t) = std::fs::read(&p).ok().and_then(|b| parse_lnk_target(&b)) {
                    parsed += 1;
                    assert!(
                        std::path::Path::new(&t).is_absolute(),
                        "解析结果必须是绝对路径，实得 {t}"
                    );
                    if std::path::Path::new(&t).is_file() {
                        exists += 1;
                    }
                }
            }
        }
        if seen == 0 {
            return; // 这台机器上没有开始菜单（非 Windows / 干净环境）
        }
        // 少数快捷方式指向 Store 应用或 KnownFolder（本机是 2 个 WSL 项），它们的
        // 目标只存在于 PIDL 里 —— 那是我们刻意不解析的部分，所以只要求多数能解析。
        assert!(
            parsed * 2 >= seen,
            "真实快捷方式应大多能解析：{seen} 个里只解析出 {parsed} 个"
        );
        assert!(
            exists * 2 >= parsed,
            "解析出的路径应大多真实存在：{parsed} 个里只有 {exists} 个存在"
        );
    }

    #[test]
    fn chained_lnk_is_not_followed() {
        let g = isolate_app_dir("lnk_chain");
        let dir = &g.dir;
        let inner = write_lnk(
            dir.path(),
            "inner.lnk",
            &make_lnk(r"C:\Windows\System32\notepad.exe"),
        );
        let outer = write_lnk(dir.path(), "outer.lnk", &make_lnk(&inner.to_string_lossy()));
        let e = launch_target_of(&outer.to_string_lossy())
            .unwrap_err()
            .to_string();
        assert!(e.contains("一级"), "不该跟着链式跳转，实得: {e}");
    }

    #[test]
    fn missing_lnk_and_non_exe_target_report_readable_reasons() {
        let g = isolate_app_dir("lnk_reasons");
        let dir = &g.dir;
        let e = validate_task_target(r"C:\no-such-dir\nope.lnk")
            .unwrap_err()
            .to_string();
        assert!(e.contains("快捷方式"), "打不开的链接要说清楚: {e}");

        let note = dir.path().join("note.txt");
        std::fs::write(&note, b"hi").unwrap();
        let p = write_lnk(dir.path(), "note.lnk", &make_lnk(&note.to_string_lossy()));
        let e = validate_task_target(&p.to_string_lossy())
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("仅支持") && e.contains(".exe"),
            "链接指向非 .exe 时要说明只支持 .exe，实得: {e}"
        );
    }

    /// 造一条内存里的任务，只给退避/窗口判定用（不落库、不起进程）。
    fn sched_task(id: i64, ty: &str, time: &str) -> ScheduledTask {
        ScheduledTask {
            id,
            name: format!("t{id}"),
            target_path: r"C:\focusflow-test-dir\不存在的目标.exe".into(),
            args: String::new(),
            schedule_type: ty.into(),
            schedule_time: time.into(),
            enabled: true,
            last_run: None,
            last_error: None,
            created_at: "2026-01-01T00:00:00".into(),
        }
    }

    fn at(y: i32, mo: u32, d: u32, hh: u32, mm: u32) -> chrono::DateTime<Local> {
        Local
            .with_ymd_and_hms(y, mo, d, hh, mm, 0)
            .single()
            .expect("构造本地时刻")
    }

    /// 回归（账 34 同族）：`args` 列可空，读侧却按非 `Option` 的 String 解码，
    /// 解码失败的行再被 `rows.flatten()` 静默丢掉。后果不是"插件页少一条"：
    /// `check_loop` 走的也是 `get_all_tasks` ⇒ 那条任务**连一条日志都没有就永远不再
    /// 触发**，而 `delete_task`/`toggle_task` 不读 args 照旧找得到它、`update_task`
    /// 又报"不存在"⇒ 三个面对同一条任务的存在性各执一词。
    /// NULL 的来源合法且常见：Python 版遗留库、`backup/` 还原、手改。
    #[test]
    fn null_args_does_not_make_a_task_invisible() {
        let _g = isolate_app_dir("null_args");
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7101, 'legacy', ?1, NULL, 'daily', '23:59', 1, NULL, \
                 '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        // ① 列表面：这一条必须在，args 兜成空串
        let all = get_all_tasks();
        assert_eq!(all.len(), 1, "NULL args 的行不能凭空消失，实得 {all:?}");
        assert_eq!(all[0].args, "", "NULL 要兜成空串而不是丢掉整条");
        // ② 编辑面：以前这里报"定时任务不存在（id=7101）"，是同一次解码失败的另一副面孔
        update_task(7101, Some("改名"), None, None, None, None, None)
            .expect("存在的任务不能因为 args 为 NULL 就改不动");
        assert!(
            get_all_tasks()
                .iter()
                .any(|t| t.id == 7101 && t.name == "改名"),
            "改完要读得回来"
        );
        // ③ 修复面：脏值不在库里长期留着，init_db 补一次
        {
            let conn = open().unwrap();
            conn.execute("UPDATE scheduled_tasks SET args=NULL WHERE id=7101", [])
                .unwrap();
        }
        init_db().expect("init_db 必须幂等");
        let raw: String = {
            let conn = open().unwrap();
            conn.query_row("SELECT args FROM scheduled_tasks WHERE id=7101", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(raw, "", "init_db 要把遗留的 NULL args 补成空串");
    }

    /// 账 34 的另一半：列表已经能读回 NULL args 的行了，但**启动前复核**与**写回 last_run**
    /// 这两条 SQL 拿 `args=?` 去比空串，SQL 里 `NULL=''` 恒为 NULL ⇒ 永远匹配不到。
    /// 后果：这条任务每 30 秒被判成"已删除/改动"、一次都不启动，last_run 也永远不落。
    /// `COALESCE(args,'')` 让两处比较都认得 NULL 行。造一条运行期才出现的 NULL 行
    /// （init_db 的自愈只在启动时跑一次），确认仍能启动、能回写 last_run。
    #[test]
    fn null_args_row_is_still_launchable_and_can_record_last_run() {
        let _g = isolate_app_dir("null_args_launch");
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7102, 'legacy-launch', ?1, NULL, 'daily', '23:59', 1, NULL, \
                 '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        let task = get_all_tasks()
            .into_iter()
            .find(|t| t.id == 7102)
            .expect("NULL args 的任务要读得回来");
        assert_eq!(task.args, "", "解码后是空串");
        assert!(
            still_launchable(&task),
            "NULL args 的行必须仍判为可启动，否则永远不会触发"
        );
        let wrote = record_fired_if_current(&task, "2026-12-04 09:00:00").unwrap();
        assert!(
            wrote,
            "NULL args 的行要能写回 last_run，否则调度会一直把它当成没跑过"
        );
        let last: Option<String> = {
            let conn = open().unwrap();
            conn.query_row(
                "SELECT last_run FROM scheduled_tasks WHERE id=7102",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(last.as_deref(), Some("2026-12-04 09:00:00"));
    }

    /// 回归（番茄钟面板同族）：`get_all_tasks` 在三条失败分支上都只 `return Vec::new()`，
    /// 解不出来的行只进日志 ⇒ 日程插件页把「库读不出来」渲染成「他一条任务都没建过」，
    /// 而定时任务真的不再触发时屏上一字不提（文件日志层常常是关着的）。
    /// 现在清单旁边必须跟着「这一轮缺了什么、为什么缺」，且**读全时那句话是空串**——
    /// 永远挂着一句"没读全"同样是缺陷。
    #[test]
    fn an_unreadable_task_list_says_so_instead_of_becoming_empty() {
        let _g = isolate_app_dir("tasks_gap");
        // ① 库好好的：那条读得回来，原因必须是空串
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7301, '好行', ?1, '', 'daily', '09:00', 1, NULL, '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        let (tasks, gap) = all_tasks_read();
        assert_eq!(tasks.len(), 1, "健康库里那条要读得回来，实得 {tasks:?}");
        assert_eq!(gap, "", "这一轮读全了不许有话，实得: {gap}");

        // ② 有一行解不出来：好行不许连累，缺的那一行要点名
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7302, '坏行', ?1, '', 'daily', '09:00', '不是整数', NULL, \
                 '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        let (tasks, gap) = all_tasks_read();
        assert_eq!(tasks.len(), 1, "坏行不能连累好行，实得 {tasks:?}");
        assert!(gap.contains("有 1 行"), "要点名缺了几行，实得: {gap}");
        assert!(
            gap.contains("enabled"),
            "rusqlite 那句带列名，一路交上来才定位得到是哪一条哪一列，实得: {gap}"
        );
        assert!(
            gap.contains("读不出来") && gap.contains("不参与调度"),
            "要说清缺的是行、且这些任务真的不再跑，实得: {gap}"
        );

        // ③ 库整个打不开：清单是空的，但那一位必须写成一句原因
        {
            let p = db_path();
            crate::db::connection::clear_aux_cache();
            std::fs::remove_file(&p).unwrap();
            // 同名目录让 `Connection::open` 直接失败（不是"给你一个空库"）
            std::fs::create_dir(&p).unwrap();
            let (tasks, gap) = all_tasks_read();
            assert!(tasks.is_empty(), "库打不开时不该有条目，实得 {tasks:?}");
            assert!(
                gap.contains("没读出来") && gap.contains("库打不开"),
                "要点名败在哪一步，不能说成「没建过任务」，实得: {gap}"
            );
            // 只看清单的那一位照旧能用（调度循环走它），但症状正是它丢了这句话
            assert!(get_all_tasks().is_empty(), "get_all_tasks 仍是那份清单");
            std::fs::remove_dir(&p).ok();
        }
    }

    /// 回归：`launch_failures >= 3` 以后**从来没有**按窗口复位（唯一的清零是启动成功），
    /// 而注释写"退到下一个调度时段"、给用户的 warn 写"到下一个时段再试一次"
    /// ⇒ 文案与实现相反。一条 09:00 的任务在睡着的 USB 盘上烧掉 3 次，就在本次进程
    /// 运行期内再也不跑，直到重启（而重启那一刻它又会在不该跑的时刻补一次）。
    #[test]
    fn transient_backoff_rearms_at_the_next_window() {
        let t = sched_task(1, "daily", "09:00");
        let stamp = task_stamp(&t);
        let day1 = backoff_window(&t, &at(2026, 9, 27, 9, 5));
        let day2 = backoff_window(&t, &at(2026, 9, 28, 9, 5));
        assert_ne!(day1, day2, "daily 的窗口必须按日历日切");

        let mut m: std::collections::HashMap<i64, Backoff> = std::collections::HashMap::new();
        let fail = || LaunchOutcome::Transient("os error 2: 系统找不到指定的文件".into());
        for _ in 0..LAUNCH_FAILURE_BACKOFF_AFTER {
            apply_attempt(&mut m, 1, &day1, &stamp, &fail());
        }
        assert!(
            in_backoff(m.get(&1), &day1, &stamp),
            "本时段烧满 {LAUNCH_FAILURE_BACKOFF_AFTER} 次就该停手"
        );
        assert!(
            !in_backoff(m.get(&1), &day2, &stamp),
            "warn 说「到下一个时段再试一次」⇒ 第二天必须重新武装"
        );
        // 新窗口里再烧满 3 次 ⇒ 又停（不会变成"每 30 秒试一次、一天两万八千条"）
        for _ in 0..LAUNCH_FAILURE_BACKOFF_AFTER {
            apply_attempt(&mut m, 1, &day2, &stamp, &fail());
        }
        assert!(
            in_backoff(m.get(&1), &day2, &stamp),
            "新窗口也是同样的三次上限"
        );
        // 成功一次就把整条退避抹掉
        apply_attempt(
            &mut m,
            1,
            &day2,
            &stamp,
            &LaunchOutcome::Fired("2026-09-28 09:00:00".into()),
        );
        assert!(m.is_empty(), "启动成功要清零计数，实得 {m:?}");
        // 用户改了调度（换时间）⇒ 老计数不算数
        apply_attempt(&mut m, 1, &day2, &stamp, &fail());
        apply_attempt(&mut m, 1, &day2, &stamp, &fail());
        apply_attempt(&mut m, 1, &day2, &stamp, &fail());
        let edited = sched_task(1, "daily", "07:30");
        assert!(
            !in_backoff(m.get(&1), &day2, &task_stamp(&edited)),
            "改过配置就是另一条任务，必须重新试"
        );
    }

    /// 三态的另一半：目标为空/白名单外是**永久**拒绝，跨窗口也不该再去启动
    /// （否则"真的哪天忽然能启动就会在一个谁也没预期的时刻弹出来"），
    /// 但用户在插件页改正目标之后必须重新武装。
    #[test]
    fn permanent_refusal_survives_window_rollover_but_not_a_config_fix() {
        let t = sched_task(2, "daily", "09:00");
        let stamp = task_stamp(&t);
        let day1 = backoff_window(&t, &at(2026, 9, 27, 9, 5));
        let day2 = backoff_window(&t, &at(2026, 9, 28, 9, 5));
        let mut m: std::collections::HashMap<i64, Backoff> = std::collections::HashMap::new();
        apply_attempt(
            &mut m,
            2,
            &day1,
            &stamp,
            &LaunchOutcome::Refused("目标不在白名单".into()),
        );
        assert!(in_backoff(m.get(&2), &day1, &stamp));
        assert!(
            in_backoff(m.get(&2), &day2, &stamp),
            "永久拒绝不该因为过了半夜又多启动一次"
        );
        let fixed = ScheduledTask {
            target_path: r"C:\Windows\notepad.exe".into(),
            ..t.clone()
        };
        assert!(
            !in_backoff(m.get(&2), &day2, &task_stamp(&fixed)),
            "改正目标之后必须再试一次"
        );
    }

    /// interval 的窗口粒度 = 一个 interval 步（不是"整个当天"），
    /// 否则一次卡住的窗口任务会把当天剩下的所有步全哑掉，与文案的"下一个时段"不符。
    #[test]
    fn interval_backoff_window_steps_with_the_schedule() {
        let iv = sched_task(3, "interval", "09:00-18:00|30");
        let early = backoff_window(&iv, &at(2026, 9, 27, 9, 5));
        let same_step = backoff_window(&iv, &at(2026, 9, 27, 9, 29));
        let next_step = backoff_window(&iv, &at(2026, 9, 27, 9, 35));
        assert_eq!(early, same_step, "同一个 30 分钟步内算同一个窗口");
        assert_ne!(early, next_step, "跨过一步就是新的时段，该重新试");
        // 解析不出来的 schedule_time 退化成日历日窗口（不能 panic）
        let broken = sched_task(4, "interval", "not-a-schedule");
        assert_eq!(
            backoff_window(&broken, &at(2026, 9, 27, 23, 0)),
            "2026-09-27",
            "坏配置要退化成日历日窗口"
        );
    }

    /// 回归（第 23 轮靶子 △）：`update_task` 曾把当前值读成两次 SELECT，第二次的
    /// `.ok().flatten()` 把"读失败"当成"这一条没有 last_run" ⇒ 更新返回 `Ok`、
    /// 顺手把防同日重跑的锚写成 NULL。合并成一次读之后，错误必须冒到调用方，
    /// 而且不能与"库里没这一条"混成一句话。
    #[test]
    fn update_task_separates_missing_row_from_unreadable_table() {
        let _g = isolate_app_dir("update_contract");
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7102, '锚', ?1, '', 'daily', '09:00', 1, '2026-09-27 09:00:05', \
                 '2026-01-01T00:00:00')",
                [r"C:\focusflow-test-dir\不存在的目标.exe"],
            )
            .unwrap();
        }
        // 只改名字：调度没动 ⇒ last_run（今天已经跑过的锚）必须原样留着
        update_task(7102, Some("改名"), None, None, None, None, None).expect("改名要成功");
        let after = get_all_tasks().into_iter().find(|t| t.id == 7102).unwrap();
        assert_eq!(
            after.last_run.as_deref(),
            Some("2026-09-27 09:00:05"),
            "改个名字不能把防同日重跑的锚抹掉"
        );

        // 库里没有这一条 ⇒ 说"不存在"
        let e = update_task(999_999, Some("x"), None, None, None, None, None)
            .expect_err("不存在的 id 不能返回 Ok");
        assert!(
            e.to_string().contains("不存在"),
            "没这一条要说「不存在」，实得: {e}"
        );
        // 表根本读不出来 ⇒ 不能说成"没这一条"（那是另一件事：库坏了）
        {
            let conn = open().unwrap();
            conn.execute_batch("DROP TABLE scheduled_tasks").unwrap();
        }
        let e = update_task(7102, Some("x"), None, None, None, None, None)
            .expect_err("读失败不能当成读成功");
        assert!(
            e.to_string().contains("读取定时任务失败"),
            "表读不出来要说清是读失败，实得: {e}"
        );
    }
    /// 「配置解不开」必须说得出是哪个臂。原先四个臂只 return false、一行日志都没有，
    /// 而它和正常的"还没到点"在调用方眼里长得一模一样 —— 用户只能翻源码才知道
    /// 为什么这条任务从来不跑。
    #[test]
    fn an_unparsable_schedule_says_which_arm_failed() {
        let noon = Local.with_ymd_and_hms(2026, 3, 5, 12, 0, 0).unwrap();

        let bad_daily = daily_task("25:99");
        assert!(
            matches!(run_check(&bad_daily, &noon), RunDecision::BadConfig(w) if w.contains("daily")),
            "daily 的时刻解不开要报 BadConfig 并点名 daily，实得 {:?}",
            run_check(&bad_daily, &noon)
        );
        let bad_once = sched_task(11, "once", "明天早上");
        assert!(
            matches!(run_check(&bad_once, &noon), RunDecision::BadConfig(w) if w.contains("once")),
            "once 同理，实得 {:?}",
            run_check(&bad_once, &noon)
        );
        let bad_interval = sched_task(12, "interval", "09:00-abc|30");
        assert!(
            matches!(
                run_check(&bad_interval, &noon),
                RunDecision::BadConfig(w) if w.contains("interval")
            ),
            "interval 同理，实得 {:?}",
            run_check(&bad_interval, &noon)
        );
        let unknown_type = sched_task(13, "weekly", "09:00");
        assert!(
            matches!(
                run_check(&unknown_type, &noon),
                RunDecision::BadConfig(w) if w.contains("weekly")
            ),
            "未知的调度类型要把那个值本身说出来的，实得 {:?}",
            run_check(&unknown_type, &noon)
        );

        // 反向腿：正常的"还没到点"不能被报成坏配置（否则日志里全是噪声）
        assert!(
            matches!(run_check(&daily_task("23:59"), &noon), RunDecision::Wait),
            "还没到点就是 Wait，不是坏配置"
        );
        // 正向腿：合法配置的结论与改造前一致
        assert!(matches!(
            run_check(&daily_task("09:00"), &noon),
            RunDecision::Run
        ));
    }

    /// 被拒的调度要说清**这条尺子真的查过的那一件事**。
    ///
    /// 回归：daily 那一臂自己数了一遍冒号，剩下的一切都回一句「时间超出范围」，
    /// 可它从头到尾没比较过任何数字。于是面板上 `"abc:00"` 写成
    /// 「调度配置无效（时间超出范围）」，用户去把一个根本不成立的问题改小；
    /// 而真正超范围的两条（`"25:00"`、`"09:70"`）拿到的却是同一句话，
    /// 分不清该动时还是该动分。现在两半都由同一个 `parse_hhmm_checked` 判定，
    /// 理由与它检查的那一步一一对应。
    #[test]
    fn a_rejected_schedule_names_the_check_that_actually_failed() {
        let mut wrong: Vec<String> = Vec::new();
        // 形状本身不对：一个数字都没解出来过，不许暗示"数字太大"
        for bad in [
            "abc:00", "09", "0:0:0", "-0:00", "+9:00", "a:b", "12:34:56", "12:3a",
        ] {
            let (ok, msg) = validate_schedule("daily", bad);
            if ok || msg != "每日定时格式应为 HH:MM" {
                wrong.push(format!("{bad:?} ⇒ ok={ok} 理由={msg:?}（应为格式问题）"));
            }
        }
        // 形状对、数字越界：要点名越的是时还是分，两者的改法不同
        for (bad, want) in [("25:00", "小时"), ("24:60", "小时"), ("09:70", "分钟")] {
            let (ok, msg) = validate_schedule("daily", bad);
            if ok || !msg.contains(want) || msg.contains("格式应为") {
                wrong.push(format!(
                    "{bad:?} ⇒ ok={ok} 理由={msg:?}（要含「{want}」且不含「格式应为」）"
                ));
            }
        }
        // 合法的一半不许被顺手改动
        for good in ["09:00", "9:05", "0:0", "23:59", " 07:30 "] {
            let (ok, msg) = validate_schedule("daily", good);
            if !ok {
                wrong.push(format!("{good:?} 本该合法，实得 {msg:?}"));
            }
        }
        assert!(wrong.is_empty(), "校验理由不合规:\n{}", wrong.join("\n"));
    }

    /// `once` 的「上次执行」读不出来时必须出声，但**不许**因此重跑。
    ///
    /// 判据原来是 `last_run.is_none()` ⇒ Run，否则 `Wait`：库里那格写着「不是时间」时
    /// 这条任务既不启动、日志也一个字没有，而同一个坏戳在 daily/interval 两支是按
    /// 「没跑过」重新放行 —— 四处判定、两种结果、零条说明。这里保持"不重跑"那一半
    /// （once 一辈子只启一次，多弹一遍程序比不弹更糟），只把为什么不说出来补上。
    #[test]
    fn an_unreadable_last_run_on_a_once_task_speaks_up() {
        let noon = Local.with_ymd_and_hms(2026, 3, 5, 12, 0, 0).unwrap();
        let past_due = |last_run: Option<&str>| ScheduledTask {
            last_run: last_run.map(|s| s.to_string()),
            ..sched_task(21, "once", "2026-03-05 09:00")
        };
        // 到点、从没跑过 → 跑
        assert!(matches!(
            run_check(&past_due(None), &noon),
            RunDecision::Run
        ));
        // 一个读得出的戳 → 正常等待。这一腿不许一起改成 BadConfig：
        // 坏配置的日志口径是"它永远不会执行"，把它套在正常跑过的 once 上就是噪声。
        assert!(
            matches!(
                run_check(&past_due(Some("2026-03-05 09:00:12")), &noon),
                RunDecision::Wait
            ),
            "跑过的 once 就是 Wait"
        );
        // 读不出来的戳：出声，点名是哪个值，但仍然不重跑
        let d = run_check(&past_due(Some("不是时间")), &noon);
        assert!(
            matches!(
                &d,
                RunDecision::BadConfig(w) if w.contains("once") && w.contains("不是时间")
            ),
            "实得 {d:?}"
        );
        assert!(!matches!(d, RunDecision::Run), "坏戳绝不能再把程序弹一遍");
    }

    /// 目标"此刻读不到"必须是 Transient，不是 Refused。
    ///
    /// 回归：approved_launch_target 的失败原先一律折成永久拒绝 ⇒ 休眠的 USB 盘、
    /// 杀软首扫一次就让这条任务在整个进程生命周期里不再尝试，而本文件
    /// LAUNCH_FAILURE_BACKOFF_AFTER 的注释早就把这些情形写成"瞬时"。
    /// 反向腿钉住"真·白名单拒绝"仍然是永久 —— 换三态不是为了放跑坏目标。
    #[test]
    fn a_target_that_cannot_be_read_now_is_transient_not_refused() {
        let _g = isolate_app_dir("transient_target");
        // 绝对路径与 .exe 都过关，卡在 canonicalize：文件此刻不在（盘没醒就是这个形状）
        let missing = sched_task(21, "daily", "23:59");
        assert!(
            matches!(execute_task(&missing), LaunchOutcome::Transient(_)),
            "读不到目标要按瞬时处理（下一轮还会再试），实得 {:?}",
            execute_task(&missing)
        );

        // 反向腿：被禁止的解释器 = 重试多少次都不会变好 ⇒ 仍然永久拒绝
        let mut forbidden = sched_task(22, "daily", "23:59");
        // 路径从环境变量拼出来，不在这里再抄一遍字面量（抄一遍就是又一处会写错的副本）
        let root = std::env::var("SystemRoot").unwrap_or_default();
        let cmd_path = std::path::Path::new(&root).join("System32").join("cmd.exe");
        assert!(
            cmd_path.is_file(),
            "夹具：这台机器上得真有 {}，反向腿不能静默跳过",
            cmd_path.display()
        );
        forbidden.target_path = cmd_path.to_string_lossy().to_string();
        assert!(
            matches!(execute_task(&forbidden), LaunchOutcome::Refused(_)),
            "黑名单里的解释器不能因为换了分派就被当成可重试，实得 {:?}",
            execute_task(&forbidden)
        );
    }

    /// 建表失败不能钉死整个进程。
    ///
    /// 番茄钟与记账两条兄弟路径都修过这一族（只在成功时落闩）：数据目录可能在
    /// 开机之后才出现（USB / 网络盘）、杀软可能正占着 -wal、第二个实例正在退出。
    /// 原先只有 Scheduler::start() 那一次机会，失败之后这个进程余生都"没有这张表"，
    /// 而添加任务持续报 no such table。
    #[test]
    fn a_failed_table_init_is_retried_instead_of_poisoned_for_good() {
        let _lock = crate::paths::test_app_dir_lock();
        let _tmp = crate::paths::test_app_dir("sched_schema_retry");
        let ready = std::sync::atomic::AtomicBool::new(false);

        let path = db_path();
        std::fs::create_dir_all(&path).expect("把库路径换成一个目录，init_db 就该失败");
        assert!(
            !ensure_schema_ready(&ready),
            "建不出表时不能落闩：落了闩就等于宣布这个进程再也不试"
        );

        // 撤掉路障（盘醒过来、杀软松手、另一个实例退出，都是这个形状）
        std::fs::remove_dir(&path).expect("移开路障目录");
        assert!(
            ensure_schema_ready(&ready),
            "路障撤掉之后下一次调用必须真去重试并成功"
        );
        let n: i64 = open()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='scheduled_tasks'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "落闩的凭据只能是「表真的建出来了」");
        assert!(ensure_schema_ready(&ready), "已成功过就不必再建一次");
    }

    /// 程序被卸载之后，这条任务还得改得动名字与时刻。
    ///
    /// 回归：update_task 原先判的是"调用方传了 target_path"，而它唯一的调用方
    /// （插件页 scheduler_update，见 host.rs 的七参数绑定）永远把整条记录原样传回来
    /// ⇒ 目标一失效，连改名都被拒，用户只能去库里删行。判据换成"传回来的这条
    /// 是不是库里存的那一条"。
    #[test]
    fn editing_a_task_still_works_after_its_program_was_uninstalled() {
        let _g = isolate_app_dir("edit_after_uninstall");
        // 目标路径取自既有夹具（`daily_task` 用的就是 notepad），不在这里再抄一遍字面量
        let notepad = daily_task("23:59").target_path;
        assert!(
            std::path::Path::new(&notepad).is_file(),
            "夹具：这台机器上得真有 {notepad}，否则这条用例什么都验不到"
        );
        let id = add_task("每日记事本", &notepad, "", "daily", "00:01", true).unwrap();

        // 卸载/移走：把库里那一行的目标换成一个此刻过不了校验的路径
        let gone = sched_task(77, "daily", "23:59").target_path;
        {
            let conn = open().unwrap();
            conn.execute(
                "UPDATE scheduled_tasks SET target_path=?1 WHERE id=?2",
                rusqlite::params![gone, id],
            )
            .unwrap();
        }
        let stored = get_all_tasks()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .target_path;
        assert!(
            validate_task_target(&stored).is_err(),
            "前提：这条目标本身现在该被校验拒掉，否则「跳过校验」什么都钉不住"
        );

        // 面板那一步：七个参数原样传回来，只有名字是新的
        update_task(
            id,
            Some("改名后的记事本"),
            Some(&stored),
            Some(""),
            Some("daily"),
            Some("00:01"),
            Some(true),
        )
        .expect("原样传回库里那条目标时，改名不该被目标校验挡住");
        let after = get_all_tasks().into_iter().find(|t| t.id == id).unwrap();
        assert_eq!(after.name, "改名后的记事本", "改名要真落库");
        assert_eq!(after.target_path, stored, "没人改的目标要原样留着");

        // 反向腿：真的换了一个非法目标 ⇒ 照旧被拒（这道闸不是被删掉，只是改了判据）
        let e = update_task(id, None, Some(""), None, None, None, None)
            .expect_err("换了非法目标必须照旧校验");
        assert!(
            e.to_string().contains("不能为空"),
            "要说清为什么被拒，实得: {e}"
        );
    }

    /// 与上一条同族：Python 时代迁来的 `-n` 参数在编辑页原样传回时不该重新判，
    /// 否则"只改个名字/时刻"也会被参数闸挡住（而这条任务本身正因该参数跑不起来，
    /// 编辑是唯一的修复路径）。
    #[test]
    fn editing_a_task_does_not_revalidate_its_unchanged_legacy_args() {
        let _g = isolate_app_dir("edit_legacy_args");
        let notepad = daily_task("23:59").target_path;
        {
            let conn = open().unwrap();
            conn.execute(
                "INSERT INTO scheduled_tasks (id, name, target_path, args, schedule_type, \
                 schedule_time, enabled, last_run, created_at) \
                 VALUES (7202, '老任务', ?1, '-n', 'daily', '08:30', 1, NULL, \
                 '2026-01-01T00:00:00')",
                [&notepad],
            )
            .unwrap();
        }
        // 面板那一步：七个参数原样传回来，只有名字是新的
        update_task(
            7202,
            Some("改名"),
            Some(&notepad),
            Some("-n"),
            Some("daily"),
            Some("08:30"),
            Some(true),
        )
        .expect("原样传回的旧参数不该挡住改名");
        let t = get_all_tasks().into_iter().find(|t| t.id == 7202).unwrap();
        assert_eq!(t.args, "-n", "没人改的参数要原样留着");

        // 反向腿：真的改了参数 ⇒ 照旧校验（这道闸不是被删掉，只是改了判据）
        let e = update_task(7202, None, None, Some("-x"), None, None, None)
            .expect_err("改了参数必须照旧校验");
        assert!(
            e.to_string().contains("命令行开关"),
            "要说清为什么被拒，实得: {e}"
        );
    }

    /// 隔离守卫必须是**结构体且 `dir` 声明在 `_lock` 之前** —— 字段顺序就是析构顺序。
    ///
    /// 写成元组 `(MutexGuard, TestAppDir)`（就是本文件以前的样子）看着等价，实际把
    /// 锁先放了、后改全局：`TestAppDir::drop` 会 `set_app_dir(哨兵)` + `clear_ro_cache()`，
    /// 那两步落在锁外，隔壁用例刚设好自己的目录就被改走 ⇒ 调度用例族随机红、
    /// `--test-threads=1` 全绿。这条按文本形状钉住声明顺序。
    #[test]
    fn the_isolation_guard_drops_the_dir_before_the_lock() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        // needle 用拼接：本用例自己的注释里就写着 `struct Isolated`，
        // 直接写常量会先匹配到注释、把比较对象换成自己的说明文字
        let at = src
            .find(&format!("{} {}", "struct", "Isolated"))
            .expect("Isolated 这个守卫结构不在了（那锁与目录的顺序就没人管了）");
        let head = &src[at..];
        let body = &head[..head.find('}').expect("Isolated 的定义没有结尾")];
        let dir_at = body
            .find("dir:")
            .expect("Isolated 里那个临时目录字段不见了");
        let lock_at = body
            .find("_lock:")
            .expect("Isolated 不再持锁（那就不叫隔离守卫了）");
        assert!(
            dir_at < lock_at,
            "`dir` 必须声明在 `_lock` 之前：先删目录（改全局）再放锁，顺序反过来就是那场随机红"
        );
        assert!(
            !src.contains(&format!(") -> ({}<", "std::sync::MutexGuard")),
            "isolate_app_dir 又返回元组了 —— 元组的字段序会先把锁放掉"
        );
    }

    /// 白名单类的拒绝必须把「改完要重启」一起说出口。
    ///
    /// `config::instance()` 是 `OnceLock`，只在启动时读一次文件，运行期没有重读入口
    /// （设置页的 `set()` 也只写内存再去抖落盘）。而这两条提示恰恰让用户去手改
    /// `config.ini` 的 `allow_extra`：不告知要重启，他照做之后看到的还是同一条拒绝，
    /// 只会怀疑自己文件名写错了。逐行重写那条路会保住他写的行（未知键不删），
    /// 所以丢掉的不是他的编辑，是他这一轮的时间与信任。
    #[test]
    fn a_whitelist_refusal_says_the_config_needs_a_restart() {
        // 这条用例走的是真校验 ⇒ 会碰 `config::instance()`。必须像本文件其它用例一样
        // 先拿 app_dir 锁并在锁内初始化那个 OnceLock：否则"配置首次加载"会发生在别的
        // 用例正切走目录的那一刻，那份 singleton 就永久指着别人的目录（并行跑时
        // 表现为一堆不相干的调度用例随机红）。
        let _g = isolate_app_dir("hint_msg");
        assert!(
            ALLOW_EXTRA_HINT.contains("重启"),
            "共用的后半句必须把重启说出口：{ALLOW_EXTRA_HINT}"
        );
        // 真文件才有真判决：`validate_exe_target` 会 canonicalize，不存在的目标走
        // "此刻读不到"那一类，拿不到白名单这句话
        let dir = std::env::temp_dir().join(format!("ff_sched_hint_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("临时目录建不出来");
        let exe = dir.join("zz_myprog.exe");
        std::fs::write(&exe, "这不是真的 exe，只是个存在的文件".as_bytes())
            .expect("写入临时目标失败");
        let e =
            validate_exe_target(&exe).expect_err("白名单外的文件名必须被拒，并且把登记办法说出来");
        let msg = e.to_string();
        std::fs::remove_dir_all(&dir).ok();
        assert!(msg.contains("allow_extra"), "要说清去哪儿登记：{msg}");
        assert!(
            msg.contains(ALLOW_EXTRA_HINT),
            "拒绝要带上「改完得重启程序」这句：{msg}"
        );
    }

    /// 两处白名单拒绝共用同一句提示，不许一份有、一份没有。
    ///
    /// 这条按源码形状钉：两条 bail 走的是不同的判定（一个管文件名不在表里、一个管
    /// 来源目录不可信），只有第一个被我上面的行为用例跑到了 —— 第二个的夹具要往
    /// 系统目录放文件，测试里不该那么做。所以第二个出口用形状钉住。
    #[test]
    fn both_whitelist_refusals_share_the_same_hint() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        assert_eq!(
            prod.match_indices("{ALLOW_EXTRA_HINT}").count(),
            2,
            "两处白名单拒绝都要接上这句提示（现在不是两处，说明有人新开了第三条拒绝或摘掉了一条）"
        );
        assert_eq!(
            prod.match_indices("const ALLOW_EXTRA_HINT").count(),
            1,
            "这句话只许有一份"
        );
    }

    /// 「间隔执行」被拒的六种败法各说各的话。
    ///
    /// 改前六个出口折成同一句「间隔执行格式应为 HH:MM-HH:MM|分钟数」，而
    /// `22:00-06:00|30` 写的恰恰就是那个格式（败因是本档不认跨午夜的窗口）：面板让用户
    /// 照着提示把同一个串再敲一遍。`07:00-23:00|0` 同理，格式对、分钟数不是正数。
    #[test]
    fn each_interval_rejection_names_which_rule_rejected_it() {
        let cases = [
            ("22:00-06:00|30", "结束时刻早于开始时刻"),
            ("07:00-23:00|0", "分钟数要大于 0"),
            ("07:00-23:00|abc", "纯数字"),
            ("25:00-23:00|30", "小时要在 00~23 之间"),
            ("07:00-23:60|30", "分钟要在 00~59 之间"),
            ("07:00|30", "应为 HH:MM-HH:MM|分钟数"),
        ];
        let mut said: Vec<String> = Vec::new();
        for (input, want) in cases {
            let (ok, msg) = validate_schedule("interval", input);
            assert!(!ok, "{input:?} 不该通过校验");
            assert!(
                msg.contains(want),
                "「{input}」的拒绝要说出「{want}」，实得：{msg}"
            );
            said.push(msg);
        }
        // 挡住「所有臂返回同一句」这种修法：六条必须互不相同。
        let mut uniq = said.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), said.len(), "每条规则得有自己的说法：{said:?}");
    }

    /// 收紧说法不能顺手收紧判据：正当写法照旧通过，且 daily 与 interval 对同一处
    /// 时钟错误给同一句后半。
    ///
    /// 后半句只许有一份（[`clock_err_hint`]）。daily 的三个臂原本把三条规则手抄在
    /// `validate_schedule` 里，interval 再接一遍就是第四份抄本。
    #[test]
    fn a_valid_interval_still_passes_and_both_arms_share_the_clock_ruler() {
        assert!(
            validate_schedule("interval", "07:00-23:00|120").0,
            "三位数间隔是正当写法，不该被时钟位的「最多两位」误伤"
        );
        assert!(
            validate_schedule("interval", "09:00-09:00|5").0,
            "起止同刻是一个一分钟的窗口，不是错"
        );
        let (_, daily_msg) = validate_schedule("daily", "25:00");
        let (_, interval_msg) = validate_schedule("interval", "25:00-23:00|30");
        let clause = "小时要在 00~23 之间";
        assert!(
            daily_msg.contains(clause) && interval_msg.contains(clause),
            "同一处时钟错误在两个臂该给同一句后半，实得 daily={daily_msg}／interval={interval_msg}"
        );
    }

    /// 任务列表那一行与调度日志也说得出拒因，不再只留一句「格式错误」。
    #[test]
    fn an_unreadable_interval_says_why_on_both_the_panel_and_the_log() {
        let described = describe_schedule("interval", "22:00-06:00|30");
        assert!(
            described.contains("结束时刻早于开始时刻"),
            "面板的任务行要带上拒因，实得：{described}"
        );
        assert!(
            !described.contains("每 30 分钟"),
            "读不出的配置不该伪装成一条正常描述：{described}"
        );

        let task = ScheduledTask {
            schedule_type: "interval".into(),
            schedule_time: "22:00-06:00|30".into(),
            ..daily_task("09:00")
        };
        let noon = Local.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap();
        assert!(
            matches!(run_check(&task, &noon), RunDecision::BadConfig(w) if w.contains("结束时刻早于开始时刻")),
            "日志里也要看出是窗口方向被拒，实得 {:?}",
            run_check(&task, &noon)
        );
    }

    /// 三个读法（校验、描述、调度判定）都从同一份带说法的解析器取结论。
    ///
    /// 按调用形状钉，不按函数名：`validate_schedule` 只要改回 `parse_interval(..).is_some()`
    /// 就又只剩一句「格式应为」，而那种写法对行为用例的另一半（判据本身）完全无害。
    #[test]
    fn all_three_readers_of_a_schedule_use_the_checked_parser() {
        let src = include_str!("scheduler.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        let at = prod
            .find("fn validate_schedule")
            .expect("校验函数的起点找不到了");
        let entry = &prod[at..];
        assert_eq!(
            entry.match_indices("parse_interval(t)").count(),
            0,
            "校验侧不许再碰只要结论、不要说法的那层包装"
        );
        assert!(
            entry.contains("parse_interval_checked(t)"),
            "校验侧要走带说法的解析器"
        );
        assert!(
            entry.contains(r#"clock_err_hint("每日定时", e)"#),
            "daily 的时钟说法要取自共用的那一份"
        );
        assert!(
            entry.contains("interval_err_hint(e)"),
            "间隔执行的说法要取自带说法的解析器"
        );
        assert_eq!(
            prod.match_indices("fn interval_err_hint(").count(),
            1,
            "这套说法只许有一份"
        );
        assert!(
            prod.contains("parse_interval_checked(&t.schedule_time)"),
            "调度判定那一步也要拿带说法的解析器"
        );
        assert!(
            prod.contains("parse_interval_checked(schedule_time)"),
            "任务列表那一行同样"
        );
    }
}
