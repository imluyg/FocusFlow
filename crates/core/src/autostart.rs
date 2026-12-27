//! 开机自启模块（Windows）。
//!
//! 镜像 Python 版 `autostart.py`：使用"启动文件夹"快捷方式。
//! - 启用：在启动文件夹创建 FocusFlow.lnk（指向 exe，带 --hidden 参数）
//! - 禁用：删除该快捷方式
//! - 兼容清理：删除旧版注册表 Run 键与 StartupApproved 标记

use std::path::PathBuf;

use crate::paths;

const SHORTCUT_NAME: &str = "FocusFlow.lnk";
const RUN_REG_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_PATH: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// 启动文件夹那一份快捷方式的「任务管理器开关」。
///
/// 与上面那一格不是同一个键：快捷方式在任务管理器「启动」页里被关掉时，Windows 把
/// `03` 开头的二进制值写在这里，值名是快捷方式的**文件名**（本机实测：
/// `FocusFlow.lnk = 02 00 00 00 00 00 00 00 00 00 00 00`）。只看 .lnk 在不在，
/// 就会在用户关掉之后仍念「已启用」，而开机什么都不会发生。
const STARTUP_FOLDER_APPROVED_PATH: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
/// 那一格的值名就是启动文件夹里那份快捷方式的文件名。
const APPROVED_VALUE_NAME: &str = SHORTCUT_NAME;

/// 启动文件夹。
fn startup_dir() -> PathBuf {
    startup_dir_from(
        std::env::var("APPDATA").ok(),
        std::env::var("USERPROFILE").ok(),
    )
}

/// 纯函数版的启动文件夹（`APPDATA` / `USERPROFILE` 由调用方给，便于用例钉回退分支）。
///
/// 回退分支不能直接拼 `%USERPROFILE%\Microsoft\...`：真正的启动文件夹在
/// `%USERPROFILE%\AppData\Roaming\Microsoft\...` 下面，少了 `AppData\Roaming` 这一段时
/// 快捷方式照样建得成、`is_autostart_enabled` 也照样在同一个错目录里读得到它 ——
/// 于是层面报"已启用开机自启"，而 Explorer 从来不去那个目录，开机什么都不发生，
/// 且没有任何一处说谎话（这比失败更难查）。
fn startup_dir_from(appdata: Option<String>, userprofile: Option<String>) -> PathBuf {
    const REL: &str = r"Microsoft\Windows\Start Menu\Programs\Startup";
    // 环境变量存在但值为空/纯空白时不能当路径用：`PathBuf::from("").join(REL)` 是相对路径，
    // 快捷方式会建在当前工作目录下，状态又读同一个错目录，界面报「已启用」而开机不会启动。
    let non_blank = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    match non_blank(appdata) {
        Some(appdata) => PathBuf::from(appdata).join(REL),
        None => PathBuf::from(non_blank(userprofile).unwrap_or_else(|| ".".to_string()))
            .join(r"AppData\Roaming")
            .join(REL),
    }
}

fn shortcut_path() -> PathBuf {
    startup_dir().join(SHORTCUT_NAME)
}

/// 当前 exe 路径（后续打包版用 current_exe）。
fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| paths::app_dir().join("focusflow-app.exe"))
}

/// PowerShell 单引号字符串字面量。
///
/// 内部的单引号必须翻倍：路径里一个 `'` 就足以提前结束字符串，把它后面的内容
/// 当命令执行（`C:\Users\D'Angelo\FocusFlow\FocusFlow.exe` 这种带撇号的用户名
/// 并不罕见 —— 那时不只是自启动静默失败，而是把整段 `-Command` 改了形状）。
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 在启动文件夹创建自启快捷方式。
fn create_shortcut() -> anyhow::Result<PathBuf> {
    let lnk = shortcut_path();
    create_shortcut_at(&lnk)?;
    Ok(lnk)
}

/// 从 PowerShell 的两个输出流里取一条能看的失败原因。
///
/// 分两类流是必要的：解析错误只走 stderr，而 COM / .NET 异常常只留在 stdout，
/// 只看 stderr 会得到"失败但没有任何原因"。两边都只剩空白时按"没有信息"处理
/// （返回空串），调用方据此决定值不值得重试。
///
/// BOM 要单独剥：Windows PowerShell 在控制台输出编码是 UTF-8 时会先写一个
/// `\u{feff}`，而它**不属于** Unicode 的 White_Space，`trim()` 拿它没办法 ——
/// 于是"一条消息都没有"会被当成"有信息"，该重试的那一次就不重试了。
fn ps_failure_detail(stdout: &[u8], stderr: &[u8]) -> String {
    for stream in [stderr, stdout] {
        let text = String::from_utf8_lossy(stream)
            .trim_start_matches('\u{feff}')
            .trim()
            .to_string();
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

/// 在指定路径生成快捷方式（真的起 PowerShell）。
///
/// 单独收一个路径参数，是为了能在临时目录里跑完整往返：启动文件夹是用户机器的
/// 常驻状态，不该被测试写脏；而这段命令此前**从来没被执行过**，`ps_quote` 的转义
/// 也就没有任何东西在验。
fn create_shortcut_at(lnk: &std::path::Path) -> anyhow::Result<()> {
    let exe = exe_path();
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let ps_cmd = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut({}); \
         $s.TargetPath = {}; \
         $s.Arguments = '--hidden'; \
         $s.WorkingDirectory = {}; \
         $s.Description = 'FocusFlow - 效率追踪器'; \
         $s.Save()",
        ps_quote(&lnk.to_string_lossy()),
        ps_quote(&exe.to_string_lossy()),
        ps_quote(&workdir),
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &ps_cmd,
    ]);
    // 隐蔽控制台靠 CREATE_NO_WINDOW，**不要**再加 `-WindowStyle Hidden`。
    //
    // 2026-11-27 现量：父进程没有控制台窗口、子进程 stdout/stderr 又是管道时
    // （正是 `cargo test` 的形状），带 `-WindowStyle Hidden` 的 PowerShell 5.1
    // 会卡满 30 秒后以退出码 -1、两个流全空收场 —— 与"建快捷方式失败"长得一样，
    // 但重试也必然再花 30 秒。`-WindowStyle` 本来就是给"有窗口可藏"的进程用的，
    // 而 CREATE_NO_WINDOW 已经把窗口从源头掐掉（GUI 形态的桌面端实测 0.3s 建成）。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    // 最多两次：退出码非 0 且两个流都空着 = PowerShell 连报错都没来得及产生，
    // 这种"没有信息的失败"实测会在机器负载高时偶发（全量并跑测试时见过两次，
    // 报的是退出码 -1；单跑 6/6 不复现，原因没能钉死）。它跟"被明确拒绝"是两件事 ——
    // 后者一定带文字，重试只是白等，所以只对前者补一次。
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        let output = cmd.output()?;
        if output.status.success() {
            if attempt > 1 {
                tracing::info!("自启快捷方式在第 {attempt} 次尝试时建成");
            }
            return Ok(());
        }
        let code = output.status.code();
        let detail = ps_failure_detail(&output.stdout, &output.stderr);
        if detail.is_empty() && attempt == 1 {
            tracing::warn!(
                "PowerShell 建自启快捷方式失败且没有任何输出（退出码 {code:?}），再试一次"
            );
            std::thread::sleep(std::time::Duration::from_millis(150));
            continue;
        }
        anyhow::bail!(
            "PowerShell 创建快捷方式失败（退出码 {code:?}，第 {attempt} 次尝试）: {}",
            if detail.is_empty() {
                "无任何输出：多半是 PowerShell 自己没起来（机器负载高时实测出现过），稍后再试一次即可"
            } else {
                &detail
            }
        )
    }
}

/// 从 .lnk 读出它指向的目标程序路径。
///
/// 用与调度器同一个 MS-SHLLINK 解析器（见 `scheduler::parse_lnk_target`）。
/// 早先这里是在文件字节里 grep「盘符:\ … .exe」的 ASCII 明文，代价是非 ASCII 安装目录
/// （`D:\软件\FocusFlow`）的 LocalBasePath 是 GBK/UTF-16 字节，grep 什么都找不到 ——
/// 表现是自启动明明开着，设置页却显示"未启用"，而且本地文件里的路径含 NUL 分隔的
/// 多段文本，第一个"看起来存在"的候选也未必是链接目标。
fn shortcut_target() -> Option<String> {
    shortcut_target_at(&shortcut_path())
}

fn shortcut_target_at(lnk: &std::path::Path) -> Option<String> {
    let data = std::fs::read(lnk).ok()?;
    crate::scheduler::parse_lnk_target(&data)
}

/// 路径比较用的归一化：能 canonicalize 就 canonicalize（还原 `..\`、8.3 短名、
/// 符号链接），再按 Windows 习惯忽略大小写。
fn norm_path(p: &str) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| PathBuf::from(p))
        .to_string_lossy()
        .to_lowercase()
}

fn shortcut_points_to_exe() -> bool {
    match shortcut_target() {
        Some(t) => norm_path(&t) == norm_path(&exe_path().to_string_lossy()),
        None => false,
    }
}

/// 清理旧版注册表方案（Run 键 + StartupApproved 标记）。
///
/// 只有确认不存在（NotFound）才算成功；打不开键/删不掉值都交回原因，
/// 让 enable/disable 不能一边留下旧自启项一边报「已取消/已启用」。
fn remove_legacy_registry() -> Result<(), String> {
    let mut errs: Vec<String> = Vec::new();
    for path in [RUN_REG_PATH, STARTUP_APPROVED_PATH] {
        let key = match winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey_with_flags(path, winreg::enums::KEY_SET_VALUE)
        {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                errs.push(format!("打开旧版注册表项 {path} 失败：{e}"));
                continue;
            }
        };
        match key.delete_value("FocusFlow") {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errs.push(format!("删除旧版注册表值 {path}\\FocusFlow 失败：{e}")),
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("；"))
    }
}

/// 把旧版注册表清理与任务管理器禁用标记清理并成一条结果：两件都成功才算清干净。
fn combine_cleanup(legacy: Result<(), String>, clear: Result<(), String>) -> Result<(), String> {
    let mut errs: Vec<String> = Vec::new();
    if let Err(e) = legacy {
        errs.push(e);
    }
    if let Err(e) = clear {
        errs.push(format!("清除任务管理器禁用标记失败：{e}"));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("；"))
    }
}

/// `StartupApproved` 那一格的值（REG_BINARY，12 字节）说什么：第一字节偶数 = 启用、
/// 奇数 = 禁用。
///
/// 本机实测启用档是 `02 00 00 00 00 00 00 00 00 00 00 00`；任务管理器里关掉之后第一
/// 字节变成 `03`（后面跟一个 FILETIME）。同族的 `06/07` 也按奇偶读。空值/没有这一条
/// 覆盖 ⇒ `None`（系统默认允许，不是"被禁用"）。
fn approved_says_enabled(data: &[u8]) -> Option<bool> {
    data.first().map(|first| first & 1 == 0)
}

/// 这一格现在允不允许开机启动：`None` = 没有这条覆盖（按允许处理）。
fn approved_enabled(path: &str, value: &str) -> Option<bool> {
    let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags(path, winreg::enums::KEY_READ)
        .ok()?;
    // 这一格是 REG_BINARY：winreg 的 `get_value::<Vec<u8>>` 没有对应实现，读原始值。
    let raw = key.get_raw_value(value).ok()?;
    approved_says_enabled(&raw.bytes)
}

/// 把这一格里那条覆盖删掉：删了 = 回到"系统默认允许"，这正是「打开」该做的事。
///
/// 只有确认 NotFound（项/值本来就没有）才算成功；ACL 拒绝、hive 被占等失败必须
/// 交回原因 —— 旧写法 `let _ = ...` 把失败吞掉，调用方随后照样报「已启用」，
/// 而 StartApproved 禁用标记还在，下次开机根本不会启动。
fn clear_approved(path: &str, value: &str) -> Result<(), String> {
    let key = match winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags(path, winreg::enums::KEY_SET_VALUE)
    {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("打开注册表项 {path} 失败：{e}")),
    };
    match key.delete_value(value) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("删除注册表值 {path}\\{value} 失败：{e}")),
    }
}

/// 删除启动文件夹里的快捷方式：只有确认不存在（NotFound）才算「已经没了」。
///
/// 不能先 `lnk.exists()` 再删：exists 在 metadata 失败（权限/共享/同步占位）时
/// 返回 false，于是跳过删除、回报成功并顺手清掉禁用标记，下次开机反而照常启动。
fn remove_shortcut_file(lnk: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(lnk) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("删除启动快捷方式 {} 失败：{e}", lnk.display())),
    }
}

/// 快捷方式已建好之后，清禁用标记的结果 → 对外成败与文案。
fn enable_outcome(clear: Result<(), String>) -> (bool, String) {
    match clear {
        Ok(()) => (true, "已启用开机自启，开机后将自动后台运行".to_string()),
        Err(e) => {
            let msg = format!(
                "没有完全启用开机自启：快捷方式已创建，但清理旧版自启项/任务管理器禁用标记失败（{e}）；\
                 Windows 可能仍不会开机启动 FocusFlow，请重试"
            );
            tracing::error!("{msg}");
            (false, msg)
        }
    }
}

/// 是否已启用开机自启。
pub fn is_autostart_enabled() -> bool {
    if shortcut_points_to_exe() {
        // 快捷方式在、也指向本程序，但任务管理器那一格可能把这一条关掉了：此后开机
        // 不会启动，只看 .lnk 会念「已启用」。没有那条覆盖时才按允许处理。
        return approved_enabled(STARTUP_FOLDER_APPROVED_PATH, APPROVED_VALUE_NAME).unwrap_or(true);
    }
    // 兼容旧版本：Run 键仍存在且指向当前 exe
    if let Ok(key) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_REG_PATH, winreg::enums::KEY_READ)
    {
        if let Ok(val) = key.get_value::<String, _>("FocusFlow") {
            if val
                .to_lowercase()
                .contains(&exe_path().to_string_lossy().to_lowercase())
            {
                return approved_enabled(STARTUP_APPROVED_PATH, "FocusFlow").unwrap_or(true);
            }
        }
    }
    false
}

/// 启用开机自启，返回 (成功, 消息)。
pub fn enable_autostart() -> (bool, String) {
    match create_shortcut() {
        Ok(lnk) => {
            // 任务管理器里被关过的那一条要一起删掉：只重建 .lnk 的话 Windows 照旧不
            // 启动它，而这一头会报「已启用」。
            let outcome = enable_outcome(combine_cleanup(
                remove_legacy_registry(),
                clear_approved(STARTUP_FOLDER_APPROVED_PATH, APPROVED_VALUE_NAME),
            ));
            if outcome.0 {
                tracing::info!("已启用开机自启: {}", lnk.display());
            }
            outcome
        }
        Err(e) => {
            let msg = format!("启用开机自启失败: {e}");
            tracing::error!("{msg}");
            (false, msg)
        }
    }
}

/// 禁用开机自启，返回 (成功, 消息)。
pub fn disable_autostart() -> (bool, String) {
    let lnk = shortcut_path();
    if let Err(e) = remove_shortcut_file(&lnk) {
        // 快捷方式没删掉时绝不能去清禁用标记（清了下次开机就真启动了），也不能报成功。
        let msg = format!("取消开机自启失败：{e}；本次没有改动任务管理器的禁用标记");
        tracing::error!("{msg}");
        return (false, msg);
    }
    // 快捷方式没了，这一格就只剩一条陈旧标记：一并收掉，别留给下一次「打开」。
    match combine_cleanup(
        remove_legacy_registry(),
        clear_approved(STARTUP_FOLDER_APPROVED_PATH, APPROVED_VALUE_NAME),
    ) {
        Ok(()) => {
            tracing::info!("已取消开机自启");
            (true, "已取消开机自启".to_string())
        }
        Err(e) => {
            let msg = format!(
                "启动快捷方式已删除，但旧版自启项/任务管理器禁用标记没清干净（{e}）；\
                 旧项仍可能开机启动 FocusFlow，请重试或在任务管理器里确认"
            );
            tracing::error!("{msg}");
            (false, msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 失败原因的取法：两个流都要看，都空才算"没有信息"（那才是要重试的那一类）。
    #[test]
    fn ps_failure_detail_prefers_stderr_then_falls_back_to_stdout() {
        // 解析错误只走 stderr
        assert_eq!(
            ps_failure_detail(b"", b"syntax error"),
            "syntax error",
            "stderr 有内容时用它"
        );
        // COM / .NET 异常常只留在 stdout
        assert_eq!(
            ps_failure_detail(b"  Cannot set property ", b"   \n"),
            "Cannot set property",
            "stderr 全空时得回退到 stdout，并去掉首尾空白"
        );
        // 两边都只剩空白（含 BOM）：按"没有任何信息"处理
        assert_eq!(
            ps_failure_detail("\u{feff} \r\n".as_bytes(), b"\t ").len(),
            0
        );
    }

    /// 撇号必须翻倍，否则它会提前闭合 PowerShell 的字符串字面量。
    #[test]
    fn ps_quote_doubles_inner_single_quotes() {
        assert_eq!(ps_quote(r"C:\a\b.exe"), "'C:\\a\\b.exe'");
        assert_eq!(
            ps_quote(r"C:\Users\D'Angelo\FocusFlow\FocusFlow.exe"),
            r"'C:\Users\D''Angelo\FocusFlow\FocusFlow.exe'"
        );
        // 翻倍之后整段里只剩首尾两个真正的引号定界符
        let q = ps_quote("a'; Write-Host pwned; 'b");
        assert_eq!(q.matches("''").count(), 2, "原文两个撇号各自翻倍: {q}");
        assert!(q.starts_with('\'') && q.ends_with('\'') && q.len() > 2);
        let inner = &q[1..q.len() - 1];
        assert!(
            !inner.starts_with('\'') && !inner.ends_with('\''),
            "定界符不该与内容粘连: {q}"
        );
    }

    /// 真实快捷方式必须能读出目标 —— 旧实现是在字节里 grep ASCII 明文，
    /// 非 ASCII 目录与 UTF-16 字段都会读空。
    #[test]
    fn shortcut_target_reads_real_shell_links() {
        let roots: Vec<PathBuf> = ["APPDATA", "ProgramData"]
            .iter()
            .filter_map(|k| {
                std::env::var_os(k)
                    .map(|v| PathBuf::from(v).join(r"Microsoft\Windows\Start Menu\Programs"))
            })
            .filter(|p| p.is_dir())
            .collect();
        let mut stack = roots;
        let mut checked = 0usize;
        let mut hits = 0usize;
        while let Some(dir) = stack.pop() {
            if checked >= 15 {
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
                checked += 1;
                if let Some(t) = shortcut_target_at(&p) {
                    hits += 1;
                    assert!(
                        std::path::Path::new(&t).is_absolute(),
                        "解析出的目标必须是绝对路径: {t}"
                    );
                }
            }
        }
        if checked == 0 {
            return; // 这台机器上没有开始菜单
        }
        assert!(
            hits * 2 >= checked,
            "真实快捷方式大多应能读出目标：{checked} 个里只读到 {hits} 个"
        );
    }

    /// 不是 shell link 的文件（旧版注册表残留、半个文件）只能得到 None，不能 panic。
    #[test]
    fn shortcut_target_rejects_non_shell_links() {
        let _lock = crate::paths::test_app_dir_lock();
        let dir = crate::paths::test_app_dir("autostart_junk");
        let p = dir.path().join("junk.lnk");
        std::fs::write(&p, b"not a shell link at all").unwrap();
        assert_eq!(shortcut_target_at(&p), None);
        std::fs::write(&p, []).unwrap();
        assert_eq!(shortcut_target_at(&p), None);
        assert_eq!(shortcut_target_at(&dir.path().join("missing.lnk")), None);
    }

    /// B 道：`APPDATA` 没设时的回退分支必须还带 `AppData\Roaming`。
    ///
    /// 少了这一段时快捷方式建在 Explorer 永远不去的目录里，而 `is_autostart_enabled`
    /// 读的是同一个错目录 —— 于是"已启用开机自启"是真的（文件确实在），开机自启是假的，
    /// 且没有任何一处说出矛盾在哪。两条分支必须指向同一个目录（`APPDATA` 的默认值正是
    /// `%USERPROFILE%\AppData\Roaming`）。
    #[test]
    fn startup_dir_fallback_points_at_the_real_startup_folder() {
        let via_appdata = startup_dir_from(Some(r"C:\Users\t\AppData\Roaming".to_string()), None);
        let via_profile = startup_dir_from(None, Some(r"C:\Users\t".to_string()));
        assert_eq!(
            via_profile,
            PathBuf::from(
                r"C:\Users\t\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup"
            )
        );
        assert_eq!(
            via_appdata, via_profile,
            "两个环境变量必须指到同一个启动文件夹"
        );
        // 两个都没有时不能 panic（拿到 "." 也比崩好）
        assert!(startup_dir_from(None, None).is_relative());
    }

    /// APPDATA 存在但值为空/纯空白时，与「缺失」一样回退到 USERPROFILE 下的真实启动文件夹；
    /// 不能拼出一个相对路径目录，否则快捷方式建在 cwd、开机根本不启动。
    #[test]
    fn blank_appdata_falls_back_to_the_profile_startup_folder() {
        let profile = Some(r"C:\Users\t".to_string());
        let expected = startup_dir_from(None, profile.clone());
        assert!(expected.is_absolute());
        assert_eq!(
            startup_dir_from(Some(String::new()), profile.clone()),
            expected,
            "空 APPDATA 要按缺失处理，不能变成相对路径"
        );
        assert_eq!(
            startup_dir_from(Some("   ".to_string()), profile),
            expected,
            "纯空白 APPDATA 同理"
        );
    }

    /// 旧版注册表与禁用标记两边的清理结果都要保留，不能一起成功才报成功。
    #[test]
    fn cleanup_combines_legacy_and_approved_failures() {
        assert!(combine_cleanup(Ok(()), Ok(())).is_ok());
        let both = combine_cleanup(Err("旧项删不掉".to_string()), Err("拒绝访问".to_string()))
            .expect_err("两处都有失败不能报成功");
        assert!(
            both.contains("旧项删不掉")
                && both.contains("清除任务管理器禁用标记失败")
                && both.contains("拒绝访问"),
            "两边的失败原因都要带出来: {both}"
        );
        let legacy_only = combine_cleanup(Err("旧项删不掉".to_string()), Ok(()))
            .expect_err("旧版 Run 项还在也会开机启动");
        assert!(legacy_only.contains("旧项删不掉"), "{legacy_only}");
    }

    /// 端到端跑一遍**真的** PowerShell 建链接流程（此前从没执行过：测试只碰启动
    /// 文件夹外的东西，而 `4b2e923` 修的正是这条命令行里的引号转义）。
    ///
    /// 目录名带撇号，所以这一步同时验到 `ps_quote`：少翻一倍引号就是 PowerShell 报错、
    /// 或者建出一个指向别处的链接。读回再用自家解析器，等于把"写"和"读"两头对上。
    #[test]
    fn powershell_created_shortcut_roundtrips() {
        let _lock = crate::paths::test_app_dir_lock();
        let dir = crate::paths::test_app_dir("autostart_roundtrip");
        let lnk = dir.path().join("D'Angelo").join(SHORTCUT_NAME);
        create_shortcut_at(&lnk).expect("临时目录里应能建出自启快捷方式");
        assert!(lnk.is_file(), "PowerShell 报了成功却没落盘");
        let target = shortcut_target_at(&lnk).expect("刚建出的链接必须能被自家解析器读回");
        assert_eq!(
            norm_path(&target),
            norm_path(&exe_path().to_string_lossy()),
            "链接指向的本体应当就是当前 exe"
        );
    }

    /// 任务管理器那一格：第一字节偶数 = 启用、奇数 = 禁用。
    ///
    /// 启用档的字节形状是本机实测（`StartupApproved\StartupFolder\FocusFlow.lnk`），
    /// 不是照文档猜的；`None` 表示没有这条覆盖，调用方按"允许"处理。
    #[test]
    fn the_task_manager_switch_is_read_off_the_first_byte() {
        assert_eq!(
            approved_says_enabled(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Some(true),
            "实测的启用档"
        );
        assert_eq!(
            approved_says_enabled(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Some(false),
            "任务管理器关掉之后是 03 开头"
        );
        assert_eq!(approved_says_enabled(&[0x06]), Some(true), "同族启用档");
        assert_eq!(approved_says_enabled(&[0x07]), Some(false), "同族禁用档");
        assert_eq!(approved_says_enabled(&[]), None, "没有这条覆盖 ≠ 被禁用");
    }

    /// 起 PowerShell 的命令行不许再带 `-WindowStyle Hidden`。
    ///
    /// 2026-11-27 现量：无控制台窗口的父进程（`cargo test` 就是这样）里，带这个开关的
    /// PowerShell 5.1 会卡 30 秒后以退出码 -1、两个流全空收场，而重试只是再花 30 秒
    /// ——`shortcut_target_reads_real_shell_links` 那一侧没法分辨它，于是整条自启
    /// 用例在 mintty / CI 这类环境里必红。隐藏窗口已由 CREATE_NO_WINDOW 负责。
    /// 注释行要先摘掉：上面解释为什么删它的那段注释里就有这个串。
    #[test]
    fn the_hidden_window_switch_is_not_passed_to_powershell() {
        let src = include_str!("autostart.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        let code: String = prod
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !t.starts_with("//")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code.contains("WindowStyle"),
            "`-WindowStyle Hidden` 会让无控制台的父进程里的 PowerShell 卡 30 秒再失败；\
             窗口由 CREATE_NO_WINDOW 隐藏"
        );
        assert!(
            code.contains("creation_flags(0x08000000)"),
            "去掉 -WindowStyle 之后，CREATE_NO_WINDOW 必须还在，否则会闪一个控制台窗口"
        );
    }

    /// 读与清要接在「状态 / 打开 / 关闭」三条路上（注册表 I/O 本身无头测不了，
    /// 但"接没接上"能在生产段源码上问）。
    #[test]
    fn the_task_manager_switch_is_wired_into_all_three_paths() {
        // 行尾必须归一：这条守卫按 `"\n}\n"` 切函数体，而 checkout 出来的工作区是
        // CRLF（`core.autocrlf`/仓库 filter 决定），那一刻切片一个都切不出来，
        // 用例在"代码完全正确"的树上红。同文件新守卫都带这一句，这条是漏下的。
        let src = include_str!("autostart.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        let body = |head: &str| -> String {
            let at = prod.find(head).unwrap_or_else(|| panic!("{head} 不见了"));
            let rest = &prod[at..];
            let end = rest.find("\n}\n").expect("函数体切不出来");
            rest[..end].to_string()
        };
        let enabled = body("pub fn is_autostart_enabled(");
        assert!(
            enabled.contains("approved_enabled(STARTUP_FOLDER_APPROVED_PATH, APPROVED_VALUE_NAME)"),
            "状态那一头不读任务管理器的开关：被关掉之后仍会念「已启用」"
        );
        let on = body("pub fn enable_autostart(");
        assert!(
            on.split_whitespace()
                .collect::<String>()
                .replace(",)", ")")
                .contains("clear_approved(STARTUP_FOLDER_APPROVED_PATH,APPROVED_VALUE_NAME)"),
            "打开那一头不清旧标记：任务管理器关过之后，重建 .lnk 也不会真的开机启动"
        );
        let off = body("pub fn disable_autostart(");
        assert!(
            off.split_whitespace()
                .collect::<String>()
                .replace(",)", ")")
                .contains("clear_approved(STARTUP_FOLDER_APPROVED_PATH,APPROVED_VALUE_NAME)"),
            "关闭那一头留着一条陈旧标记"
        );
        assert_eq!(
            APPROVED_VALUE_NAME, SHORTCUT_NAME,
            "那一格的值名是快捷方式文件名"
        );
    }

    /// 删除快捷方式只有确认不存在（NotFound）才算「已删掉」；删不掉的文件/目录
    /// 必须交回 Err，不能像旧 `exists()` 那样跳过还报成功。
    #[test]
    fn shortcut_removal_treats_only_not_found_as_already_gone() {
        let _lock = crate::paths::test_app_dir_lock();
        let dir = crate::paths::test_app_dir("autostart_remove_result");
        let lnk = dir.path().join(SHORTCUT_NAME);
        assert!(remove_shortcut_file(&lnk).is_ok(), "本来就没有 = 已经删掉");
        std::fs::write(&lnk, b"shortcut placeholder").unwrap();
        assert!(remove_shortcut_file(&lnk).is_ok());
        assert!(!lnk.exists(), "存在且可删的快捷方式必须真被删掉");

        // 同名目录不能用 remove_file 删掉：必须 Err 并带原因，不许当成功。
        let dir_as_lnk = dir.path().join("blocked.lnk");
        std::fs::create_dir_all(&dir_as_lnk).unwrap();
        let err = remove_shortcut_file(&dir_as_lnk).expect_err("删不掉的路径不能报成功");
        assert!(
            err.contains("删除启动快捷方式") && err.contains("blocked.lnk"),
            "要说明是哪一份没删掉: {err}"
        );
    }

    /// 启用时清禁用标记失败绝不能回报「已启用」：那会让开关随后又显示未启用，
    /// 且下次开机实际不启动。只有清理成功（含本来就没有标记）才报成功。
    #[test]
    fn enable_reports_registry_clear_failure_instead_of_claiming_enabled() {
        let (ok, msg) = enable_outcome(Err("拒绝访问".to_string()));
        assert!(!ok, "清禁用标记失败不能报成功: {msg}");
        assert!(
            msg.contains("禁用标记") && msg.contains("拒绝访问") && msg.contains("仍不会"),
            "要说清哪一步失败、后果是什么并带上原因: {msg}"
        );
        let (ok, msg) = enable_outcome(Ok(()));
        assert!(ok, "{msg}");
        assert!(msg.contains("已启用开机自启"), "{msg}");
    }

    /// 接线守卫：enable/disable 不再忽略 clear_approved 的返回值；disable 不用
    /// Path::exists() 决定删不删，快捷方式删失败时绝不继续去清禁用标记。
    #[test]
    fn autostart_does_not_discard_registry_or_shortcut_failures() {
        let src = include_str!("autostart.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块起点找不到了")];
        let body = |head: &str| -> String {
            let at = prod.find(head).unwrap_or_else(|| panic!("{head} 不见了"));
            let rest = &prod[at..];
            let end = rest.find("\n}\n").expect("函数体切不出来");
            rest[..end]
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let on = body("pub fn enable_autostart(");
        assert!(
            on.contains("enable_outcome(combine_cleanup(")
                && on.contains("remove_legacy_registry()")
                && on.contains("clear_approved("),
            "enable 没把旧版注册表与 clear_approved 的结果交给成败判定（或又写回忽略返回值）"
        );
        let off = body("pub fn disable_autostart(");
        assert!(
            off.contains("remove_shortcut_file(&lnk)") && !off.contains(".exists()"),
            "disable 又用 exists() 决定删不删快捷方式：读不到时跳过删除还报成功"
        );
        assert!(
            off.contains("return (false, msg)")
                && off.contains("combine_cleanup(")
                && off.contains("remove_legacy_registry()")
                && off.contains("clear_approved("),
            "disable 删快捷方式失败必须立刻失败返回，且要检查旧版注册表与 clear_approved 的失败"
        );
        let clear = body("fn clear_approved(");
        assert!(
            clear.contains("NotFound") && !clear.contains("let _ ="),
            "clear_approved 又吞掉了注册表失败（除 NotFound 外必须 Err）"
        );
        let legacy = body("fn remove_legacy_registry(");
        assert!(
            legacy.contains("delete_value")
                && legacy.contains("NotFound")
                && !legacy.contains("let _ ="),
            "remove_legacy_registry 不能再把打不开键/删不掉值的失败吞掉"
        );
    }
}
