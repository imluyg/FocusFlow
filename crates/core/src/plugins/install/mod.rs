//! 插件包的安装 / 卸载 / 更新（方案 P2 第 17 步）。
//!
//! 安装的产物就是**一份 `.zip`**（不是解压出来的目录）：磁盘上一格插件仍然是一个文件，
//! stem 仍是文件名，加载时才去包里取 `plugin.lua`（见 `package::read_script`）。
//! 这样热重载、停用列表、占用统计这些按"文件"写的既有逻辑一个字都不用改。
//!
//! 三条纪律：
//! · 装之前先**读一遍包**（读手在 `package`）：一个连 `plugin.lua` 都没有的 zip 不是插件，
//!   不该在盘上留下半个；
//! · 与内置模块同名的包**装不进来**：内置的位置就是身份，覆盖它等于让随包脚本被用户改掉；
//! · 卸载**默认保留** `plugins/state/<stem>/`：停用/卸载是"别再跑它"，不是"把它的设置删掉"。
//!   要删得显式传 `purge_state`（界面上是二次确认那一档）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::connection::Presence;
use crate::paths;
use crate::plugins::package;

/// `plugins/state/<stem>/meta.json` 的文件名（方案 3.5 那一格：安装来源、校验和）。
pub const META_FILE: &str = "meta.json";
/// 这份记录的格式版本（认不得的不猜）。
pub const META_VERSION: u32 = 1;

/// 安装记录：这一份包**从哪来、装进来的是哪一串字节**。
///
/// 它是「来源提示 + 校验和」那一半（P2 第 19 步）的落点：用户问"这个插件是谁给的"、
/// 或者怀疑"装进来的和我手里这份是不是同一份"时，详情页读的就是这一份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageMeta {
    pub version: u32,
    pub stem: String,
    /// 安装时给的那条路径（能规范化就规范化；失败就原样记 —— 记一个失败比记一个假的绝对路径强）。
    pub source: String,
    /// 与授权同一套 `sha256:<hex>`：装进来的是哪一串字节，这一句只说这一个事实。
    pub content_hash: String,
    pub entries: usize,
    pub bytes: usize,
    /// 装进来的时刻（本地时间，给人看的）。
    pub installed_at: String,
}

fn meta_path(stem: &str) -> PathBuf {
    paths::plugin_state_path(stem).join(META_FILE)
}

/// 同目录临时文件 → 目标的原子替换（恢复备份与插件安装共用这一份）。
///
/// 目标在 ⇒ `ReplaceFileW`（目标那一份要么原样、要么整个换成新的，没有中间态）；
/// 目标不在 ⇒ `rename`。Windows 上 rename 到已存在的文件会失败，所以两条都要。
pub(crate) fn replace_file(tmp: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};

        let wide = |path: &Path| -> Vec<u16> {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        if target.exists() {
            let target_wide = wide(target);
            let tmp_wide = wide(tmp);
            unsafe {
                ReplaceFileW(
                    PCWSTR(target_wide.as_ptr()),
                    PCWSTR(tmp_wide.as_ptr()),
                    PCWSTR(std::ptr::null()),
                    REPLACE_FILE_FLAGS(0),
                    None,
                    None,
                )
            }
            .map_err(|e| format!("{} 原子替换失败：{e}", target.display()))
        } else {
            std::fs::rename(tmp, target).map_err(|e| format!("{} 换名失败：{e}", target.display()))
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, target).map_err(|e| format!("{} 原子替换失败：{e}", target.display()))
    }
}

/// 给人看的来源路径：去掉 `canonicalize` 带出来的 `\\?\` 前缀。
///
/// 那一串是 Windows 的扩展长度写法，合法但没人认得；`\\?\UNC\srv\share` 还原成
/// `\\srv\share`。只影响**显示**，它不参与任何判定（校验和是另一格）。
fn display_source(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// 读一份安装记录。`Ok(None)` = 没有这份记录（手工放进目录的单文件插件就没有）。
pub fn meta_for(stem: &str) -> Result<Option<PackageMeta>, String> {
    let path = meta_path(stem);
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} 读不出来：{e}", path.display())),
        Ok(bytes) => {
            let meta: PackageMeta = serde_json::from_slice(&bytes)
                .map_err(|e| format!("{} 不是合法的安装记录：{e}", path.display()))?;
            if meta.version != META_VERSION {
                return Err(format!(
                    "{} 的格式版本是 {}，本宿主只认 {META_VERSION}（不猜旧格式）",
                    path.display(),
                    meta.version
                ));
            }
            Ok(Some(meta))
        }
    }
}

/// 详情页那一行「来源」：三档各说各的 —— 有记录 / 手放进目录的 / 记录读不出来。
///
/// 把格式化收在这里（而不是页面里）有两个理由：页面不在 GUI 线程之外读文件；
/// 而"没有记录"与"读不出来"必须是两句不同的话（本仓那一族缺陷的固定形状）。
pub fn source_line(stem: &str) -> String {
    source_line_of(&meta_for(stem))
}

/// [`source_line`] 的纯函数那一半：页面读一次记录，顺手把"装没装过"与那句话一起拿到，
/// 不必为同一份文件读两遍。
pub fn source_line_of(meta: &Result<Option<PackageMeta>, String>) -> String {
    match meta {
        Ok(Some(meta)) => {
            let hash = meta
                .content_hash
                .strip_prefix("sha256:")
                .unwrap_or(&meta.content_hash);
            let short: String = hash.chars().take(16).collect();
            format!(
                "来源：{} · sha256 {short}… · 装于 {}",
                meta.source,
                short_time(&meta.installed_at)
            )
        }
        Ok(None) => "来源：手放进插件目录（没有安装记录）".to_string(),
        Err(e) => format!("来源：安装记录读不出来（{e}）"),
    }
}

/// 这一格是不是**通过安装进来的**包（有安装记录 ⇒ 才有包文件可卸）。
pub fn is_installed(meta: &Result<Option<PackageMeta>, String>) -> bool {
    matches!(meta, Ok(Some(_)))
}

/// 记录里存的是完整的 RFC3339（带纳秒与时区）；页面上只留到分钟。
///
/// 认不出来的串原样交回：把"这一栏念不出来"折成空，会让那一行读起来像"没装过"。
fn short_time(rfc: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc)
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| rfc.to_string())
}

fn write_meta(meta: &PackageMeta) -> Result<(), String> {
    let path = meta_path(&meta.stem);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("{} 建不出来：{e}", parent.display()))?;
    }
    let text =
        serde_json::to_string_pretty(meta).map_err(|e| format!("安装记录序列化失败：{e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{} 写不进去：{e}", tmp.display()))?;
    if let Err(e) = replace_file(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// 装完之后的结论（页面/命令行要说的话都从这里取，不各自重算）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub stem: String,
    /// 落盘位置（`<data>/plugins/<stem>.zip`）。
    pub path: PathBuf,
    /// 这一份是覆盖安装（更新）还是第一次装。
    pub replaced: bool,
    /// 包里几个文件、解出来多少字节（页面那一格"占用"）。
    pub entries: usize,
    pub bytes: usize,
    /// 校验器说了几条"问题"（不阻塞安装，但要让人看见）。
    pub problems: usize,
}

/// 卸载之后那一格数据的下场。**每一档各说各的**：`None` 一种写法会把"从来没存过"念成
/// "刚刚删掉了"，而那两句对用户意味着完全不同的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateAfter {
    /// 它从来没写过状态文件（没什么可留的）。
    NeverExisted,
    /// 还在原处（默认那一档）。
    Kept(PathBuf),
    /// 这一次显式删掉了。
    Purged,
    /// 显式要删，但删不干净（目录里的文件被别人占着、权限不够）。
    ///
    /// **不能折成 `Err`**：包在那之前已经删掉了，报"卸载失败"会让用户以为插件还在，
    /// 而再点一次只会得到"不是通过安装进来的包"。这是第四种结局，不是第三种的一个坏版本。
    PurgeFailed { path: PathBuf, why: String },
    /// 设置目录**在不在都问不出来**（stat 自己失败：盘没挂上、被占用、ACL）。
    ///
    /// 与 [`Self::NeverExisted`] 分开说：那一档是"确认没有"，这一档是"这一次没问到"。
    /// 折成"没留过设置"等于告诉用户那份设置已经不存在，而它可能好好的。
    Unreadable { path: PathBuf, why: String },
}

/// 卸载的结论：包删没删、数据去了哪一档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uninstalled {
    pub stem: String,
    pub removed_package: PathBuf,
    pub state: StateAfter,
}

/// 安装一份 `.zip` 插件包。
///
/// 旧目录回滚模式（`[plugins] legacy_layout = true`）下**拒绝**：那一档只扫
/// `app_dir/plugins/`，而安装写的是 `data/plugins/`，发现/卸载/安装记录也都绑在后者上
/// —— 装进去的包永远不会出现在插件页，回执却说"已安装…重启后加载"。
pub fn install(package_path: &Path) -> Result<Installed, String> {
    let legacy = crate::config::instance().get_bool("plugins", "legacy_layout", false);
    install_with(package_path, legacy)
}

/// [`install`] 的判定本体：回滚开关由调用方给，好让"拒绝"这一档能单测。
pub fn install_with(package_path: &Path, legacy_layout: bool) -> Result<Installed, String> {
    if legacy_layout {
        return Err(format!(
            "当前是旧目录回滚模式（[plugins] legacy_layout = true）：这一档只扫 {}，\
             而安装写进 {} 的包不会被扫描 —— 装进去也永远不会出现在插件页。\
             要装插件请先关掉回滚开关，或把插件文件手动放到 {}",
            paths::plugins_dir().display(),
            paths::plugins_user_dir().display(),
            paths::plugins_dir().display()
        ));
    }
    if !package::is_package_path(package_path) {
        return Err(format!(
            "{} 不是 .zip 插件包：请先用 focusflow-plugin pack 打一份",
            package_path.display()
        ));
    }
    let bytes = std::fs::read(package_path)
        .map_err(|e| format!("{} 读不出来：{e}", package_path.display()))?;
    let entries = package::read(&bytes)?;
    let text = package::script_source(&entries)?.to_string();

    let stem = crate::plugins::manager::PluginManager::stem_of(package_path);
    if !paths::is_safe_state_stem(&stem) {
        return Err(format!(
            "包名 {stem:?} 不能当插件标识（不带路径分隔与 ..）：请换个文件名再打一次"
        ));
    }
    // 同一把三态尺子：内置目录里那份问不出来时不许按「没有」过去 ——
    // 否则装一份同名的用户包会与内置模块互相盖住（跑的是哪一份看扫描顺序）。
    let mut builtin_has = false;
    for ext in ["lua", "zip"] {
        let p = paths::plugins_builtin_dir().join(format!("{stem}.{ext}"));
        match crate::data_location::probe_open(&p) {
            Presence::No => {}
            Presence::Yes => builtin_has = true,
            Presence::Unreadable(why) => {
                return Err(format!(
                    "内置插件目录里的 {} 问不出来，这次先不装（同名用户包会与内置模块互相盖住）：{why}",
                    p.display()
                ));
            }
        }
    }
    if builtin_has {
        return Err(format!(
            "「{stem}」是随包内置模块的名字：内置那一份以程序目录为准，装一份同名的会互相盖住。\
             要跑自己那份请改个文件名再打包"
        ));
    }
    let user_dir = paths::plugins_user_dir();
    // 「在不在」走 `probe_open` 这把三态尺子：`Path::exists()` 会把 stat 的任何错误
    // 折成「没有」，于是同 stem 的 .lua 与 .zip 会并存（谁在跑只看扫描顺序）。
    let single = user_dir.join(format!("{stem}.lua"));
    match crate::data_location::probe_open(&single) {
        Presence::No => {}
        Presence::Yes => {
            return Err(format!(
                "{} 已经有一份同名的单文件插件：先把那一份移走（或换个包名）再装，\
                 否则两份谁在跑取决于扫描顺序",
                single.display()
            ));
        }
        Presence::Unreadable(why) => {
            return Err(format!(
                "{} 问不出来，这次先不装：磁盘上若有同名单文件插件，两份谁在跑只看扫描顺序。{why}",
                single.display()
            ));
        }
    }
    let target = user_dir.join(format!("{stem}.zip"));
    let replaced = match crate::data_location::probe_open(&target) {
        Presence::Yes => true,
        Presence::No => false,
        Presence::Unreadable(why) => {
            return Err(format!(
                "{} 问不出来，这次先不装（否则可能既不备份旧包、又直接覆盖它）：{why}",
                target.display()
            ));
        }
    };

    let tmp = user_dir.join(format!("{stem}.zip.tmp"));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("{} 写不进去：{e}", tmp.display()))?;
    let meta = PackageMeta {
        version: META_VERSION,
        stem: stem.clone(),
        source: display_source(
            &package_path
                .canonicalize()
                .unwrap_or_else(|_| package_path.to_path_buf()),
        ),
        content_hash: crate::plugins::permissions::content_hash(&bytes),
        entries: entries.len(),
        bytes: bytes.len(),
        installed_at: chrono::Local::now().to_rfc3339(),
    };

    let rollback = replaced.then(|| target.with_extension("zip.rollback"));
    if let Some(path) = &rollback {
        if path.exists() {
            std::fs::remove_file(path)
                .map_err(|e| format!("旧的回滚副本 {} 清不掉：{e}", path.display()))?;
        }
        std::fs::copy(&target, path)
            .map_err(|e| format!("旧插件 {} 留不成回滚副本：{e}", target.display()))?;
    }
    if let Err(e) = replace_file(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        if let Some(path) = &rollback {
            let _ = std::fs::remove_file(path);
        }
        return Err(e);
    }
    if let Err(e) = write_meta(&meta) {
        if let Some(path) = &rollback {
            if let Err(restore) = replace_file(path, &target) {
                return Err(format!("{e}；旧插件恢复也没成功：{restore}"));
            }
        } else {
            let _ = std::fs::remove_file(&target);
        }
        let _ = std::fs::remove_file(&tmp);
        if let Some(path) = &rollback {
            let _ = std::fs::remove_file(path);
        }
        return Err(e);
    }
    if let Some(path) = &rollback {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!(
                "新插件已装好，但旧包回滚副本 {} 没删掉：{e}",
                path.display()
            );
        }
    }

    // 校验器的结论只是"提示"（方案 3.7：漏报比误报代价低），装还是要装 ——
    // 但条数要交回调用方，别让作者以为这一份是干净的。
    let report =
        crate::plugins::validate::validate(&stem, crate::plugins::PluginSource::User, &text);
    let problems = report
        .findings
        .iter()
        .filter(|f| f.level == crate::plugins::validate::Level::Error)
        .count();
    Ok(Installed {
        stem,
        path: target,
        replaced,
        entries: entries.len(),
        bytes: bytes.len(),
        problems,
    })
}

/// 卸载一份**装进来的**包（`<data>/plugins/<stem>.zip`）。
///
/// 单文件插件不归这里管：那是用户自己放进去的文件，删它该由用户自己动手
/// （`uninstall` 只收拾"通过安装进来"的那一类，免得一个手滑把作者的工作副本删了）。
pub fn uninstall(stem: &str, purge_state: bool) -> Result<Uninstalled, String> {
    if !paths::is_safe_state_stem(stem) {
        return Err(format!("{stem:?} 不能当插件标识"));
    }
    let target = paths::plugins_user_dir().join(format!("{stem}.zip"));
    // 这一问走三态尺子（与安装前那三道同一个判据）：`is_file()` 把 stat 的任何失败都
    // 折成"没有"，于是包明明装着，用户拿到的却是一句「它不是通过安装进来的包」——
    // 而且卸载被拒绝，连重试都没有入口。
    match crate::data_location::probe_open(&target) {
        Presence::No => {
            return Err(format!(
                "{} 不在了：它不是通过安装进来的包（单文件插件请自己从插件目录移走）",
                target.display()
            ));
        }
        Presence::Unreadable(why) => {
            return Err(format!(
                "{} 这一刻问不出来，这次没有卸载（它可能还装着）：{why}",
                target.display()
            ));
        }
        Presence::Yes => {}
    }
    std::fs::remove_file(&target).map_err(|e| {
        format!(
            "{} 删不掉：{e}（程序正在用它？关掉面板再试）",
            target.display()
        )
    })?;

    let state = paths::plugin_state_path(stem);
    let state_after = match crate::data_location::probe_open(&state) {
        // 确认没有：这才是"从来没写过状态文件"
        Presence::No => StateAfter::NeverExisted,
        // 问不出来：既不能说"没留过"，也不能说"删干净了"
        Presence::Unreadable(why) => StateAfter::Unreadable { path: state, why },
        Presence::Yes if purge_state => match std::fs::remove_dir_all(&state) {
            Ok(()) => {
                // 内存里那一格也要摘掉：退出前那一问会把有内容的台账落盘，而这一格刚被删掉，
                // 留下来就会把 `state/` 目录又写回来（`discard` 不落盘）。
                crate::plugins::plugin_health::discard(stem);
                StateAfter::Purged
            }
            // 包已经删掉了：这里只能把"设置没删干净"当成一种结局交回去。报 Err 会让
            // 调用方把"插件已经不在了"念成"卸载失败"，再点一次还只会说"不是安装进来的包"。
            Err(e) => StateAfter::PurgeFailed {
                path: state.clone(),
                why: e.to_string(),
            },
        },
        Presence::Yes => StateAfter::Kept(state),
    };
    Ok(Uninstalled {
        stem: stem.to_string(),
        removed_package: target,
        state: state_after,
    })
}

#[cfg(test)]
mod tests;
