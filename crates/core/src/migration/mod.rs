//! 旧数据导入：从旧版数据目录迁移到当前数据目录。
//!
//! 场景：
//! - 从 Python 版 FocusFlow 切换到 Rust 版（schema 兼容，直接迁移）
//! - 换电脑/换目录后迁移旧数据
//!
//! 设计：
//! - 年度键鼠库 `focusflow_YYYY.db`：先写入暂存表 key_log（按 timestamp 去重，幂等），
//!   再通过聚合迁移落进 daily/hourly/key 三张聚合表并压缩文件；
//!   按天的**活跃时长**单独并（明细里没有时长信息，旧库存在 `active_seconds` 表
//!   或 `daily_counts.seconds` 里，同一天取两侧较大值 —— 幂等且不覆盖新值）
//! - 重复导入靠逻辑内容哈希（key_log 明细 + 活跃时长）跳过；旧版本留下的
//!   大小/mtime 与行数/最大时间戳标记只作兼容回退 —— 聚合是累加式，重聚会翻倍
//! - 附属库（数据目录里所有 `focusflow_<名字>.db`，年度库除外）：SQLite 在线备份覆盖，
//!   **覆盖前先做一致快照**（见 `backup_before_overwrite`）——
//!   导入目录由用户自己选，选错目录不能让当前数据凭空消失
//! - 目标库不存在时由在线备份 API 直接创建
//! - 输出导入汇总

use std::path::Path;

use rusqlite::Connection;

use crate::db::connection;
use crate::paths;

/// 导入结果汇总。
#[derive(Debug, Default)]
pub struct ImportSummary {
    /// 导入的年度库
    pub year_dbs: Vec<i32>,
    /// 各年度导入的键鼠记录数
    pub records_by_year: Vec<(i32, i64)>,
    /// 复制的附属库
    pub copied_aux: Vec<String>,
    /// 被导入覆盖、已改名留档的附属库（旧文件路径，供 UI 提示用户）
    pub backed_up_aux: Vec<String>,
    /// 目标主库不在、但之前残留的无主 WAL/SHM 边车；导入前改名留档的路径（供 UI 提示用户）
    pub archived_orphans: Vec<String>,
    /// 跳过的文件（无数据/已存在）
    pub skipped: Vec<String>,
    /// 错误
    pub errors: Vec<String>,
}

/// 附属库的发现规则：数据目录里凡是 `focusflow_<名字>.db` 且不是年度库的，都算附属库。
///
/// 以前这里是四行硬编码，代价不是"多写四行"而是**新出现的库永远导不进来**：
/// 剪贴板库（`focusflow_clipboard.db`，含置顶与图片等用户数据）就是这样被静默漏掉的，
/// 而回执照报「导入完成」—— 用户随后清掉旧目录，那份数据就没了。
/// 备份那一侧早就改成通用发现（见 `db::maintenance::aux_db_name`），两处读同一把尺子。
///
/// 返回 `(文件名清单, 读目录失败的原因)`：读不出来不能说成"旧目录里没有附属库"。
fn list_aux_dbs(dir: &Path) -> (Vec<String>, Option<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(e) => return (Vec::new(), Some(format!("{}: {e}", dir.display()))),
    };
    let (entries, unreadable, first_err) = crate::db::maintenance::collect_dir_entries(entries);
    let mut out: Vec<String> = entries
        .into_iter()
        .filter(|e| crate::db::maintenance::aux_db_name(&e.path()).is_some())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    // 顺序稳定：回执与日志要能对拍，别让目录返回顺序决定导入顺序
    out.sort();
    let why = (unreadable > 0).then(|| {
        format!(
            "{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        )
    });
    (out, why)
}

/// 从旧数据目录导入全部数据到当前数据目录。
pub fn import_legacy_data(src_dir: &Path) -> ImportSummary {
    use crate::db::connection::Presence;
    // 附属库下面要用 rename 留档：Windows 上池里还握着连接时那一步必失败。
    // 同线程的调用方（CLI/测试）靠这一句放掉；GUI 的池在 UI 线程上，调用方
    // 必须在 spawn 后台线程之前自己再清一次（见 desktop-native 的导入动作）。
    connection::clear_aux_cache();
    let mut summary = ImportSummary::default();

    // 1) 年度键鼠库
    let (src_year_dbs, listed) = list_year_dbs(src_dir);
    if let Some(why) = listed {
        summary.errors.push(format!(
            "旧目录里的年度库没列全（{why}）—— 下面这些年是**已列出**的那些，没列出的那一年不会被导入"
        ));
    }
    for year in src_year_dbs {
        match import_year_db(src_dir, year, &mut summary) {
            Ok(imported) => {
                summary.year_dbs.push(year);
                summary.records_by_year.push((year, imported));
            }
            Err(e) => summary.errors.push(format!("{year} 年度库导入失败: {e}")),
        }
    }

    // 2) 附属库：整体复制（表独立，无法按行合并）
    let (aux_dbs, aux_why) = list_aux_dbs(src_dir);
    if let Some(why) = aux_why {
        summary.errors.push(format!(
            "旧目录里的附属库没列全（{why}）—— 本次只处理已列出的那些，没列出的不会导入"
        ));
    }
    for aux in &aux_dbs {
        let aux = aux.as_str();
        let src = src_dir.join(aux);
        // 这一问也走那把三态尺子：`!src.exists()` 在"旧目录里那份正被握着、属性问不出"时同样
        // 回 false ⇒ 整块附属库被当成「旧目录里没有」跳过，而这一轮报的还是"导入完成"——
        // 用户随后清掉旧目录，那份记账/日程/浏览历史就没了。只有 `NotFound` 才算确认没有。
        match crate::data_location::probe_open(&src) {
            Presence::No => continue,
            Presence::Unreadable(reason) => {
                summary.errors.push(format!(
                    "{aux} 问不出旧目录里有没有（{reason}）—— 本次跳过这一份"
                ));
                continue;
            }
            Presence::Yes => {}
        }
        let dst = paths::data_dir().join(aux);
        // 自己导自己必须先看住：用户在目录选择器里挑到自己当前的 data/ 上是很常见的
        // 误操作。下面那步留档用的是 rename —— 它会把"源文件"一起搬走，紧接着的
        // copy 就找不到源了，结果是附属库从正名上消失、应用下次打开建一个空库，
        // 表现就是"我的账记/日程数据没了"（文件其实还在，只是躺在 .import-backup-* 里）。
        if same_file(&src, &dst) {
            summary
                .skipped
                .push(format!("{aux}（源与目标是同一个文件，无需导入）"));
            continue;
        }
        // 目标主库不在时，它旁边可能留着上一份库的无主 WAL/SHM。先留档再在线导入：
        // 留在正名上会被配给新主库，导入失败回滚时又会被当成“本次产生的边车”删掉。
        match crate::data_location::probe_open(&dst) {
            Presence::No => match archive_orphan_sidecars(&dst) {
                Ok(archived) => summary
                    .archived_orphans
                    .extend(archived.iter().map(|p| p.display().to_string())),
                Err(e) => {
                    summary
                        .errors
                        .push(format!("{aux} 覆盖前处理目标残留边车失败，已跳过: {e}"));
                    continue;
                }
            },
            Presence::Yes | Presence::Unreadable(_) => {}
        }
        // 现有库先留档再覆盖：导入目录是用户手选的，选错目录（或新版本里
        // 已记了几个月账）时当前数据不能就这么没了。
        let kept = match backup_before_overwrite(&dst) {
            Ok(k) => {
                if let Some(p) = &k {
                    summary.backed_up_aux.push(p.display().to_string());
                }
                k
            }
            Err(e) => {
                // 留档失败就不覆盖：宁可这次不导入，也不能拿用户数据冒险
                summary
                    .errors
                    .push(format!("{aux} 覆盖前留档失败，已跳过: {e}"));
                continue;
            }
        };
        match backup_sqlite_file(&src, &dst) {
            Ok(()) => {}
            Err(e) => {
                summary.errors.push(format!("{aux} 在线覆盖失败: {e}"));
                restore_after_failed_copy(&mut summary, &dst, &kept);
                continue;
            }
        }
        summary.copied_aux.push(aux.to_string());
    }

    summary
}

/// 两个路径是否指向同一个已存在的文件（用于看住"自己导自己"）。
///
/// 认不出来时返回 false：宁可照常走导入流程，也不要在读不了元数据的时候
/// 悄悄跳过一份真正该导入的数据。
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn backup_sqlite_file(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let src_conn = Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    src_conn.backup(
        rusqlite::MAIN_DB,
        dst,
        None::<fn(rusqlite::backup::Progress)>,
    )?;
    Ok(())
}

/// 覆盖前用 SQLite 在线备份留档；目标正名保持不动，后台池句柄不会挡住导入。
fn backup_before_overwrite(dst: &Path) -> anyhow::Result<Option<std::path::PathBuf>> {
    use crate::db::connection::Presence;
    match crate::data_location::probe_open(dst) {
        Presence::No => return Ok(None),
        Presence::Unreadable(reason) => {
            return Err(anyhow::anyhow!(
                "说不出这份现有库在不在（{reason}）—— 先让那个名字读得出来，本次不覆盖"
            ))
        }
        Presence::Yes => {}
    }
    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
    let mut name = dst
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("路径没有文件名: {}", dst.display()))?
        .to_os_string();
    name.push(format!(".import-backup-{timestamp}"));
    let kept = dst.with_file_name(name);
    if let Err(e) = backup_sqlite_file(dst, &kept) {
        let _ = std::fs::remove_file(&kept);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(crate::data_location::with_suffix(&kept, suffix));
        }
        return Err(anyhow::anyhow!("{} 在线留档失败: {e}", dst.display()));
    }
    tracing::info!(
        "导入前已在线留档现有库: {} -> {}",
        dst.display(),
        kept.display()
    );
    Ok(Some(kept))
}

/// 列出数据目录下的年度库（focusflow_YYYY.db），并把**这一问办不办得到**交回调用方。
///
/// ⚠ 旧写法是 `if let Ok(entries) = read_dir(dir)` 里套 `entries.flatten()`：目录读不动
/// （OneDrive/杀软正握着、ACL 不给列举、移动盘刚休眠、单个条目_stat 失败）与"这个旧目录里
/// 就是没有年度库"交回同一个空 Vec，于是回执照样念「导入完成：0 个年度库」、CLI 退 0，
/// 而用户接下来就把旧目录清掉 —— 与本文件上面附属库那一支（`probe_open` 三态）当初修的
/// 是同一个形状，这一半当时漏下了。
fn list_year_dbs(dir: &Path) -> (Vec<i32>, Option<String>) {
    let mut years = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) => {
            return (years, Some(format!("{} 列不出来（{e}）", dir.display())));
        }
    };
    let (entries, unreadable, first_err) = crate::db::maintenance::collect_dir_entries(entries);
    for entry in entries {
        if let Some(y) = paths::is_year_db_file(&entry.path()) {
            years.push(y);
        }
    }
    years.sort_unstable();
    // 少列出的那几年按"这次没敢说是全的"处理：年份列表交回去，同时把缺口点名，
    // 让调用方在回执里带上 —— 一条都没多看见的一年，等于整年历史安静消失。
    let why = if unreadable > 0 {
        Some(format!(
            "{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        ))
    } else {
        None
    };
    (years, why)
}

/// 回滚刚整体复制过来的半套年度库，返回删不掉的残留（路径 + 原因）。
fn rollback_fresh_copy(dst: &Path) -> Vec<String> {
    let mut leftover = Vec::new();
    let mut remove = |path: &Path| {
        if let Err(e) = std::fs::remove_file(path) {
            // 删完再回头 `exists()` 问一遍是第二个能失败的调用：那一刻"问不出"会被读成
            // "没有"，于是这份残缺副本从此没人点名，而下一次导入照样把它当目标库。
            // `NotFound`＝确实没有（别人删掉了），其余＝必须出声。
            if !crate::data_location::is_confirmed_absent(&e) {
                leftover.push(format!("{}（{e}）", path.display()));
            }
        }
    };
    remove(dst);
    for suffix in ["-wal", "-shm"] {
        remove(&crate::data_location::with_suffix(dst, suffix));
    }
    leftover
}

/// 目标主库不存在时，旁边残留的无主 WAL/SHM 先改名留档。
///
/// 不处理的话有两个后果：源副本有新主库、旧 WAL 还留在正名上配给它，SQLite 打开时
/// 会拿错配的边车恢复；导入中途失败时 `rollback_fresh_copy` 又会把 `dst-wal/-shm`
/// 一律删掉，连目标原本就有的这一份也消失。这里只搬**普通文件**；同名目录等异常占据
/// 留给后面的复制/打开那一步去报“打不开”，不搬走用户放着的目录。
///
/// 失败时尽量把已经搬走的边车恢复原名；恢复不了的路径会写进错误里，不能只说“失败”。
fn archive_orphan_sidecars(dst: &Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    use crate::data_location::probe_open;
    use crate::db::connection::Presence;
    let mut files = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let side = crate::data_location::with_suffix(dst, suffix);
        match probe_open(&side) {
            Presence::No => {}
            Presence::Unreadable(reason) => {
                return Err(anyhow::anyhow!(
                    "说不出目标残留边车 {} 在不在（{reason}）—— 先别覆盖目标库",
                    side.display()
                ));
            }
            Presence::Yes => {
                let meta = std::fs::metadata(&side).map_err(|e| {
                    anyhow::anyhow!("读不出目标残留边车 {} 的属性（{e}）", side.display())
                })?;
                if meta.is_file() {
                    files.push(side);
                }
            }
        }
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
    let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    for side in files {
        let mut name = side
            .file_name()
            .map(|s| s.to_os_string())
            .unwrap_or_default();
        name.push(format!(".import-orphan-{stamp}"));
        let archived = side.with_file_name(name);
        if let Err(e) = std::fs::rename(&side, &archived) {
            let mut leftovers = Vec::new();
            for (from, to) in moved.iter().rev() {
                if let Err(back) = std::fs::rename(to, from) {
                    leftovers.push(format!(
                        "{} 想恢复为 {} 也失败（{back}）",
                        to.display(),
                        from.display()
                    ));
                }
            }
            return Err(anyhow::anyhow!(
                "目标残留边车 {} 改名留档失败（{e}）{}",
                side.display(),
                if leftovers.is_empty() {
                    String::new()
                } else {
                    format!("；且：{}", leftovers.join("；"))
                }
            ));
        }
        moved.push((side, archived));
    }
    Ok(moved.into_iter().map(|(_, archived)| archived).collect())
}

/// 回滚结局对应的"接下来怎么办"：清理干净才允许说"直接重试"。
fn retry_hint(leftover: &[String]) -> String {
    if leftover.is_empty() {
        "这次复制的半份副本已清掉，处理后可以直接重试".to_string()
    } else {
        format!(
            "但自动清理没成功（{}）。这些残留不清掉，下次导入可能仍走不成、或被当成\
             「目标库已存在」改走合并分支（读的正是缺这段尾巴的副本）—— 请先手动删掉再重试",
            leftover.join("；")
        )
    }
}

/// 整库复制分支在 `ensure_schema` 之前读到的三份指纹。
type FreshCopyFingerprints = (Option<(i64, i64)>, Option<String>, String);

/// 导入单个年度库：先写暂存表（按 timestamp 去重），再聚合落库。
/// 返回导入的记录数。
/// 导入某一份年度库，返回本次落进暂存表的明细行数。
///
/// **每一条 `Ok(0)` 都必须自己往 `summary.skipped` 里写一条**：调用方照样把这一年
/// 记进 `year_dbs`，只按数字说话时「2025 年度键鼠: 0 条」与"这一年本来没数据"逐字节
/// 同形，而重跑导入正是用户查"刚才到底导进去没有"的动作。现存三处 `Ok(0)`
/// （只剩聚合表 / 源文件未变 / 明细内容指纹未变）都守这条。
fn import_year_db(src_dir: &Path, year: i32, summary: &mut ImportSummary) -> anyhow::Result<i64> {
    use crate::db::connection::Presence;
    let src_path = src_dir.join(format!("focusflow_{year}.db"));
    let dst_path = paths::year_db_path(year);
    // 自己导自己必须整年跳过：合并分支会把同一库里的 key_log 再聚合进
    // daily_counts（累加式），若这份库的聚合行已经包含过这批明细，当年计数就翻倍，
    // 而报告还写着"导入 0 条"。附属库那一路早有同样的 same_file 守卫。
    if same_file(&src_path, &dst_path) {
        let note = format!("{year} 年年度库（源与目标是同一个文件，无需导入）");
        tracing::info!("{note}");
        summary.skipped.push(note);
        return Ok(0);
    }

    // 目标库不存在 → 整体复制（最快）。这一问原先用 `!dst_path.exists()`：那一刻问不出
    // （目标库正被别的程序握着、移动盘刚休眠）会被读成「目标库还没有」⇒ 紧跟着的
    // `fs::copy` 把那一整年的**现有库整份覆盖**，而这一支不像附属库那一路会先留档 ——
    // 覆盖掉的那一年再也找不回来。说不出就两条路都不走：既不整库覆盖，也不当成空库去合并。
    let dst_there = match crate::data_location::probe_open(&dst_path) {
        Presence::Yes => true,
        Presence::No => false,
        Presence::Unreadable(reason) => {
            return Err(anyhow::anyhow!(
                "说不出 {year} 年目标库在不在（{reason}）：既不能整库覆盖，也不能当成空库走合并 —— 本年度跳过"
            ));
        }
    };
    if !dst_there {
        // 新主库还没有，目标旁若留着上一份库的无主边车，先改名留档：否则它们会被
        // 配给刚复制的新库，失败回滚还会把它们当成本次产生的文件删掉。
        let archived = archive_orphan_sidecars(&dst_path).map_err(|e| {
            anyhow::anyhow!(
                "{year} 年目标库还没建，但旧的无主边车处理不了（{e}）：本次没有复制，目标原文件保持不动"
            )
        })?;
        summary
            .archived_orphans
            .extend(archived.iter().map(|p| p.display().to_string()));
        if let Err(e) = std::fs::copy(&src_path, &dst_path) {
            // 复制可能已经写出了半份主库。留在原位的话，下一次导入会当"目标库已存在"
            // 改走合并分支（读的正是缺尾巴的副本），而当前年度库还会被程序直接打开。
            // 与下面 WAL 搬不动那一支同一处置：先清掉半份，再按清理结果说能不能直接重试。
            let leftover = rollback_fresh_copy(&dst_path);
            return Err(anyhow::anyhow!(
                "{year} 年库整库复制失败（{e}）：本次导入未完成。{}",
                retry_hint(&leftover)
            ));
        }
        // 复制 WAL/SHM（若有未 checkpoint 数据）。这一问原先用的是 `from.exists()`：源 `-wal`
        // 正被别的程序握着（同步盘在传、杀软首扫、移动盘休眠）时它也回 false ⇒ 那段尾巴被静默
        // 跳过，然后照常写 `imported_src_*` 标记、把整年报成"已导入" ⇒ 之后重导被大小+mtime 与
        // 内容指纹一路跳过，那一年最新的一段**永久拿不回来**。问不出与搬不动是同一种结局，
        // 所以两条都汇成同一个 abort：回滚刚复制的主库、报错、不写标记。
        let mut wal_missing: Option<String> = None;
        for suffix in ["-wal", "-shm"] {
            // 不能用 `format!("{}{}", path.display(), suffix)`：display() 对非 UTF-8 的
            // 目录名是 lossy 转换，拼出来的路径根本不存在 ⇒ WAL 被静默跳过（它正是还没
            // 进主库的那一段），整年照报"已导入"并写标记。
            let from = crate::data_location::with_suffix(&src_path, suffix);
            let to = crate::data_location::with_suffix(&dst_path, suffix);
            match crate::data_location::probe_open(&from) {
                Presence::No => continue,
                // `-shm` 是共享内存索引，SQLite 会照着 WAL 自己重建：拿不到、问不出都算了
                Presence::Unreadable(reason) if suffix == "-shm" => {
                    tracing::debug!(
                        "说不出 {year} 年库的 -shm 在不在（{reason}）：它会照着 WAL 重建，跳过"
                    );
                    continue;
                }
                Presence::Unreadable(reason) => {
                    wal_missing = Some(format!("问不出 {} 在不在（{reason}）", from.display()));
                    break;
                }
                Presence::Yes => {
                    if let Err(e) = std::fs::copy(&from, &to) {
                        if suffix == "-shm" {
                            tracing::debug!("跳过 {year} 年库的 -shm 副本: {e}");
                            continue;
                        }
                        // `-wal` 不一样：那里面是**还没 checkpoint 进主库的记录**。吞掉它
                        // （原来是 `let _ =`）会继续往下走、把整年总量报成"已导入"，
                        // 并写下 `imported_src_*` 标记 —— 之后重导会被大小+mtime 与内容
                        // 指纹比对直接跳过（见下面的 same_size / key_log 指纹），
                        // 那一年最新的一段就永久拿不回来了。
                        // 回滚本身失败时不能还说"请重试"：半份库留在原地，重试就换了分支。
                        wal_missing = Some(format!("{} → {}: {e}", from.display(), to.display()));
                        break;
                    }
                }
            }
        }
        if let Some(detail) = wal_missing {
            // 回滚是为了让重试仍走这条整体复制分支；留着半份库会让下次导入改走合并分支，
            // 而它读的是已复制过来的主库（正缺那段尾巴）。
            let leftover = rollback_fresh_copy(&dst_path);
            return Err(anyhow::anyhow!(
                "{year} 年库的 WAL 没搬过来（{detail}）—— \
                 那里面可能还有未落盘记录，本次导入未完成。{}",
                retry_hint(&leftover)
            ));
        }
        // 开库 / 读指纹 / 建表：任一失败都说明这份副本**不可用**（旧盘带来的只读属性、
        // 源库本身损坏）。留在目标位置的话，下一次导入会因为它"已存在"改走合并分支
        // （读的正是这份），那一年就再也导不进来 —— 清掉，重试才仍走整体复制的快路。
        let prepared = (|| -> anyhow::Result<FreshCopyFingerprints> {
            let conn = connection::open_rw(&dst_path)?;
            // 先从刚复制的原形状读指纹；ensure_schema 会补出空 daily_counts，
            // 那会让“源库没有时长表”与“源库有一张空时长表”算出不同哈希。
            let kl = key_log_fingerprint(&conn)?;
            let kl_hash = logical_key_log_hash(&conn)?;
            let content_hash = logical_content_hash(&conn)?;
            connection::ensure_schema(&conn, year)?;
            Ok((kl, kl_hash, content_hash))
        })();
        let (kl, kl_hash, content_hash) = match prepared {
            Ok(v) => v,
            Err(e) => {
                let leftover = rollback_fresh_copy(&dst_path);
                return Err(anyhow::anyhow!(
                    "{year} 年库已整库复制，但开库/读指纹/建表失败（{e}）：\
                     本次导入未完成。{}",
                    retry_hint(&leftover)
                ));
            }
        };
        // **标记写在聚合之前**：`migrate_v2` 是累加式且没有去重键，"这份导过了"只记在
        // `meta` 的 `imported_src_*` 里。若标记没写成却把副本留在原位，用户重启后
        // `Database::init` 会把这些**无标记**明细聚合掉，再点导入时两道去重闸都失效 ⇒
        // 那一年整体翻倍。副本是源库的一份重复，删掉不丢任何数据，重试会重新整库复制。
        if let Err(e) =
            record_import_marker(&dst_path, &src_path, kl, kl_hash.as_deref(), &content_hash)
        {
            let leftover = rollback_fresh_copy(&dst_path);
            return Err(anyhow::anyhow!(
                "{year} 年库已整库复制，但导入标记写不进去（{e}）：本次导入未完成，\
                 副本已回滚。{}",
                retry_hint(&leftover)
            ));
        }
        // 这一年的旧明细必须先真的聚合落库；失败就把刚复制的库回滚掉，
        // 让重试仍走“整库复制”而不是改走已被标记挡住的合并分支。
        if let Err(e) = crate::db::maintenance::migrate_v2_file_result(&dst_path, year) {
            let leftover = rollback_fresh_copy(&dst_path);
            return Err(anyhow::anyhow!(
                "{year} 年库已整库复制，但旧明细聚合失败（{e}）：本次导入未完成。{}",
                retry_hint(&leftover)
            ));
        }
        // 其它已有年度库里排队的旧明细照旧顺手聚合一遍（目标库此时已无暂存表）。
        crate::db::maintenance::migrate_v2();
        // 统计导入条数（聚合表总量）
        let conn = connection::open_ro(&dst_path)?;
        let count: i64 = conn.query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
            [],
            |r| r.get(0),
        )?;
        return Ok(count);
    }

    // 目标库已存在：先把导入标记读一次，而且**只读一次**（下面两处都用这份）。
    //
    // 读不动 ≠ 没有标记。两道去重闸（源文件大小+mtime、key_log 内容指纹）认的都是
    // "标记里写着的值"，把 Err 折成 `None` 等于当场把两道闸卸掉 —— 而 `migrate_v2`
    // 是累加式且没有去重键 ⇒ 同一份旧明细被再聚一遍，那一年整体翻倍，界面上一个字
    // 都没有。上面整库复制那一支的注释（"标记写在聚合之前"）修的是同一个形状的写侧，
    // `record_import_marker` 的注释修的是它自己的读侧，这是剩下的这一半。
    let marker = match read_import_marker(&dst_path) {
        Ok(m) => m,
        Err(e) => {
            return Err(anyhow::anyhow!(
                "{year} 年目标库的导入标记读不出来（{e}）：既不能证明「源文件没变过」，\
                 也不能证明「明细已经导过」，而累加式导入会把这一年翻倍 —— 本年度跳过。\
                 先让那个库能正常打开（被同步盘换成占位文件、被另一个进程独占都是这个形态）"
            ));
        }
    };
    let src_conn = Connection::open(&src_path)?;
    let content_hash = logical_content_hash(&src_conn)?;
    let kl_hash = logical_key_log_hash(&src_conn)?;
    let dst_conn = connection::open_rw(&dst_path)?;
    connection::ensure_schema(&dst_conn, year)?;
    // 活跃时长必须在所有「源没变就跳过」的早退**之前**并：这一步与明细无关，
    // 且 MAX 合并幂等。旧版本写下的标记没有 imported_src_content_hash（只有大小+mtime），
    // 而那个版本在「已有同年库」分支可能还没搬活跃时长；若先早退再合并，升级后重导
    // 同一份源也永远补不回那段时间。源库只剩聚合表时也要走到这一步（故放在下面
    // key_log 检查之前）。
    merge_active_seconds_from_src(&src_conn, &dst_conn)?;
    if let Some(previous) = marker.as_ref().and_then(|m| m.content_hash.as_deref()) {
        if previous == content_hash {
            let note = format!("{year} 年源库的逻辑内容与上次导入完全相同：跳过，本次没有新数据");
            tracing::info!("{note}");
            summary.skipped.push(note);
            return Ok(0);
        }
    } else if let Ok(meta) = std::fs::metadata(&src_path) {
        let same_size = marker.as_ref().map(|m| m.size) == Some(meta.len());
        let same_mtime = match (marker.as_ref().and_then(|m| m.mtime), meta.modified().ok()) {
            (Some(a), Some(b)) => {
                let a_s = a
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let b_s = b
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                a_s == b_s
            }
            _ => false,
        };
        if same_size && same_mtime {
            let note = format!(
                "{year} 年源文件与旧标记的大小、修改时间一致：按兼容口径跳过，本次没有新数据"
            );
            tracing::info!("{note}");
            summary.skipped.push(note);
            return Ok(0);
        }
    }

    // 源库 key_log 的内容指纹：没有这张表、或旧版 `ensure_schema` 留下的空表，都是
    // "只剩聚合表"、没有明细可导。空表必须与无表一视同仁（count==0 过滤掉 ⇒ None）：
    // 指纹对空表返回 Some((0,0))，不滤的话会绕过下面这段 skipped，静默报导入 0 条
    // 并写下一个「已导入过 0 条明细」的标记，用户不知道旧聚合计数根本没并。
    let Some(kl_now) = key_log_fingerprint(&src_conn)?.filter(|(count, _)| *count > 0) else {
        // **这条分支是本仓年度库的常态**：明细聚完就丢表，所以"上一个版本记的那一年"
        // 天生就是只剩聚合表。此时按键数/按日/按小时/按键明细整段不并（口径早已定成
        // "不累加"，见 migration_test 里那条"聚合计数不做累加（无法幂等去重）"），
        // 只有上面那段活跃时长并进来了。旧写法回一个裸的 `Ok(0)`，调用方照样把这一年
        // 记进 `year_dbs` ⇒ 报告上是一行「2025 年度键鼠: 0 条」，与"这一年本来没数据"
        // 完全同形，而那一份按键数其实被丢下了（同族：`backup_database` 的 Done 曾经
        // 不带 failed）。口径不改，改的是**不许谎报**。
        let note = format!(
            "{year} 年源库只剩聚合表：活跃时长已并，按键数与按键明细未并（目标库已有同一年，累加会翻倍）"
        );
        tracing::warn!("{note}");
        summary.skipped.push(note);
        return Ok(0);
    };

    // 大小/mtime 变了、key_log 内容却逐行没变 —— 同一份旧库被资源管理器复制、
    // 云盘同步或备份还原摸过 mtime 都是这个形状 —— 一行新增明细都没有。
    // 暂存表在上轮聚合后已清空，对它没有任何记忆：照旧往下走，整套旧明细会
    // 被**再聚合一遍**，而 migrate_v2 是累加式（`count = count + excluded`），
    // 那一年就整体翻倍，界面上没有任何提示。
    // 用开头读过的那一份标记（不再第三次开库：读不动的结局上面已经处理过了）
    // 明细与上次逐行相同（含“只有活跃时长变了”的情况）：时长已在上面按 MAX 并完，
    // 明细绝不能再暂存一遍 —— migrate_v2 是累加式，会把这年的按键数翻倍。
    // 新标记用明细自己的逐行哈希；旧标记没有这一键时，只能退回 (count, max_ts) 指纹。
    let key_log_already_imported = match (
        kl_hash.as_deref(),
        marker.as_ref().and_then(|m| m.key_log_hash.as_deref()),
    ) {
        (Some(cur), Some(prev)) => cur == prev,
        (Some(_), None) => marker.as_ref().and_then(|m| m.key_log) == Some(kl_now),
        (None, _) => false,
    };
    if key_log_already_imported {
        let note = format!(
            "{year} 年源库的明细与上次导入逐行相同（活跃时长等聚合外内容已另行合并）：跳过明细，不重复聚合"
        );
        tracing::info!("{note}");
        summary.skipped.push(note);
        return Ok(0);
    }
    // 已知局限（判定不修，留档）：源库**真的追加过**新明细时，这里仍会整份重聚合，
    // 与上次导入的重叠段翻倍。要修就得按 `timestamp > 上次最大值` 过滤或保留暂存表
    // 当去重记忆 —— 前者会把"另一份更早的旧目录里独有的历史"挡在外面（多源回填
    // 是导入对话框明说的用法），后者要放弃"聚合后连表丢掉"的压缩设计。两个代价
    // 都比它想救的场景（旧版在两次导入之间还在写数据）大，交给指纹守卫 + 本条留档。
    // 注意 `imported` 计数与 `records_by_year` 报的是**本次暂存命中数**，重聚合
    // 不区分新旧 —— 界面上"导入 N 条"偏大是这条局限的可见症状。

    // 暂存表按需创建：确认源库确实有明细才建，避免在目标库留下空表 + 唯一索引
    // （运行期不写它，无条件建表会让每个年度库白占 2~4 页）
    connection::ensure_staging_table(&dst_conn)?;

    // 源库全部明细一次读出（旧库是逐条按键，量级几十万行，读完即关连接）
    let rows: Vec<(String, i64)> = {
        let mut stmt = src_conn.prepare("SELECT key_name, timestamp FROM key_log")?;
        let list = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        list
    };

    // 幂等：唯一索引 (key_name, timestamp) 去重，重复行直接忽略。
    // 旧写法是逐行 `INSERT ... WHERE NOT EXISTS(...)`：一次索引查找变两次，
    // 且两个单列索引无法一次性定位。
    // 标记要读的源文件信息先取好：它是源侧 I/O，不该占着目标库的写锁。
    let marker_values = import_marker_values(&src_path)?;
    dst_conn.execute("BEGIN IMMEDIATE;", [])?;
    let staged = (|| -> anyhow::Result<i64> {
        let mut imported: i64 = 0;
        {
            let mut insert = dst_conn
                .prepare("INSERT OR IGNORE INTO key_log (key_name, timestamp) VALUES (?1, ?2)")?;
            for (key, ts) in &rows {
                if insert.execute(rusqlite::params![key, ts])? > 0 {
                    imported += 1;
                }
            }
        }
        // 标记与暂存明细放进**同一个事务**：任何一边失败都一起回滚，不留下
        // 「已暂存、未标记」这个重启后会被启动聚合吃掉、重试又翻倍的空档。
        write_import_marker(
            &dst_conn,
            &marker_values,
            Some(kl_now),
            kl_hash.as_deref(),
            &content_hash,
        )?;
        Ok(imported)
    })();
    let imported = match staged {
        Ok(n) => {
            dst_conn.execute("COMMIT;", [])?;
            n
        }
        Err(e) => {
            if let Err(rollback) = dst_conn.execute_batch("ROLLBACK;") {
                tracing::error!(
                    "{year} 年导入回滚失败（{rollback}）：暂存明细可能留在库里，下次导入前请先核对"
                );
            }
            return Err(e);
        }
    };
    drop(dst_conn);

    // 标记已随暂存明细一起提交；这里只做聚合（幂等：key_log 迁移后清空）。
    // 聚合失败必须报错并撤掉标记：留着标记会让下一次重导按“内容完全相同”跳过，
    // 用户看到成功却永远拿不到这批明细。
    let dst_path = paths::year_db_path(year);
    if let Err(e) = crate::db::maintenance::migrate_v2_file_result(&dst_path, year) {
        let clear = (|| -> anyhow::Result<()> {
            let conn = connection::open_rw(&dst_path)?;
            conn.execute("DELETE FROM meta WHERE key LIKE 'imported_src_%'", [])?;
            Ok(())
        })();
        let clear_note = match clear {
            Ok(_) => "导入标记已撤掉，明细仍在暂存表，修正后可直接重试".to_string(),
            Err(ce) => format!("撤掉导入标记也失败了（{ce}），重试前请先核对目标库"),
        };
        return Err(anyhow::anyhow!(
            "{year} 年明细已暂存，但聚合失败（{e}）：{clear_note}"
        ));
    }
    crate::db::maintenance::migrate_v2();

    Ok(imported)
}

/// 读一份「date_key → 活跃秒数」（`sql` 只接受本模块内的字面量）。
fn read_day_seconds(conn: &Connection, sql: &str) -> anyhow::Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(sql)?;
    let list = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(list)
}

/// 「旧库那段每天活跃时长存在哪儿」的四种结局。
#[derive(Debug, PartialEq)]
enum SecondsSource {
    /// 旧版的独立表
    ActiveTable,
    /// 2026-09-21 之后并进的 `daily_counts.seconds`
    DailyColumn,
    /// 两问都答得上来，两处都确实没有 ⇒ 真的没东西可搬
    Neither,
    /// 有一问没答上来（坏页、schema 读不出、被别的连接挡着）⇒ 不许当"没有"
    CannotTell(String),
}

/// 把上面那两问汇成一件**不经系统调用就能钉死**的判断。
///
/// 顺序照旧：有 `active_seconds` 就用它，否则看 `daily_counts` 有没有 `seconds` 那一列。
/// 新增的只有第四格：任何一问读不出都不许折成「没有」—— 折成没有就等于把这一年说成
/// "旧版本来没记时长"，而调用方随后还要写导入标记，下次重导被大小+mtime 与内容指纹一路跳过。
fn pick_active_seconds_source(
    active: connection::Presence,
    daily_column: connection::Presence,
) -> SecondsSource {
    use crate::db::connection::Presence;
    if let Presence::Unreadable(reason) = &active {
        return SecondsSource::CannotTell(format!(
            "读不出旧库里有没有 active_seconds 这张表: {reason}"
        ));
    }
    if active == Presence::Yes {
        return SecondsSource::ActiveTable;
    }
    match daily_column {
        Presence::Yes => SecondsSource::DailyColumn,
        Presence::No => SecondsSource::Neither,
        Presence::Unreadable(reason) => SecondsSource::CannotTell(format!(
            "读不出旧库 daily_counts 里有没有 seconds 那一列: {reason}"
        )),
    }
}

/// 把源库的「每天活跃秒数」并进目标库，返回目标库净增的秒数。
///
/// 合并分支（目标年库已存在）原先只搬 `key_log` 明细，而**明细里没有时长信息**：
/// 活跃时长按天存在独立表 `active_seconds`（旧版）或 `daily_counts.seconds`
/// （2026-09-21 并入后），那条路上没有任何一步读它们。于是"换电脑/换目录"把
/// 旧库并进已有同年库时，按键数上去了、活跃时长却整段留在旧文件里。
///
/// 取 `MAX()` 而不是相加：重复导入不能把一天算成两天；而目标库某天是新版本
/// 自己采集的，它的时长就是真值，不能被旧库那天的 0 覆盖（旧版早期没记时长）。
fn merge_active_seconds_from_src(src: &Connection, dst: &Connection) -> anyhow::Result<i64> {
    // 两问原先走 `table_exists` / `column_exists` —— 那两者就是把"这次读不出来"折成 `false`
    // 的判据（`table_exists` 字面是 `matches!(table_presence(..), Yes)`）。坏页、被截断的
    // schema、别的连接正挡着查询的那一轮，全走到"没东西可搬 ⇒ `Ok(0)`"那句。
    let chosen = pick_active_seconds_source(
        connection::table_presence(src, "active_seconds"),
        connection::column_presence(src, "daily_counts", "seconds"),
    );
    let sql = match &chosen {
        SecondsSource::ActiveTable => "SELECT date_key, seconds FROM active_seconds",
        SecondsSource::DailyColumn => "SELECT date_key, seconds FROM daily_counts",
        SecondsSource::Neither => return Ok(0),
        SecondsSource::CannotTell(reason) => {
            return Err(anyhow::anyhow!(
                "{reason}：这一年先跳过，不写导入标记，旧库里那段时长下次重导还能补"
            ));
        }
    };
    let rows: Vec<(i64, i64)> = read_day_seconds(src, sql)?;
    if rows.iter().all(|(_, s)| *s <= 0) {
        return Ok(0);
    }

    let before: i64 = dst.query_row(
        "SELECT COALESCE(SUM(seconds), 0) FROM daily_counts",
        [],
        |r| r.get(0),
    )?;
    for (date_key, seconds) in rows.iter().filter(|(_, s)| *s > 0) {
        // 补进来的那天可能一个按键记录都没有（时长口径与按键口径分别上线过）：
        // count 给 0，与 `merge_active_seconds_into_daily` 的既有口径一致。
        dst.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 0, ?2)
             ON CONFLICT(date_key)
             DO UPDATE SET seconds = MAX(daily_counts.seconds, excluded.seconds)",
            rusqlite::params![date_key, seconds],
        )?;
    }
    let after: i64 = dst.query_row(
        "SELECT COALESCE(SUM(seconds), 0) FROM daily_counts",
        [],
        |r| r.get(0),
    )?;
    let gained = after - before;
    if gained > 0 {
        tracing::info!("从旧库并入活跃时长 {gained} 秒");
    }
    Ok(gained)
}

/// 旧版 key_log 指纹：(行数, 最大时间戳)。**确认**没有这张表才返回 None。
///
/// 它只用于没有逻辑内容哈希的旧标记；不同明细可能撞上同一对数，不能作为新判据。
///
/// 「查不动」不能折成「没有这张表」：那条路上调用方说的是"源库只剩聚合表、按键明细本来就没有"，
/// 而真实情况是这一问没答上（坏页、schema 被截断、别的连接正挡着查询）—— 那一年整段按键数
/// 会被安静地丢下。交回 Err 让本年度跳过、不写标记，下次重导还能补。
fn key_log_fingerprint(conn: &Connection) -> anyhow::Result<Option<(i64, i64)>> {
    let has = conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='key_log'",
        [],
        |_| Ok(()),
    );
    match has {
        Ok(()) => {}
        // 查询跑通了却没有那一行 = 确认没有这张表（明细聚完就丢表，是本仓年度库的常态）
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => {
            return Err(anyhow::anyhow!(
                "读不出旧库里有没有 key_log 这张表: {e} —— 这不是「没有明细」"
            ))
        }
    }
    let row = conn.query_row(
        "SELECT COUNT(*), COALESCE(MAX(timestamp), 0) FROM key_log",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    Ok(Some(row))
}

fn logical_content_hash(conn: &Connection) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let mut hash = Sha256::new();
    hash.update(b"focusflow-import-content-v1\0");
    match connection::table_presence(conn, "key_log") {
        connection::Presence::No => hash.update(b"key-log:none\0"),
        connection::Presence::Unreadable(reason) => {
            anyhow::bail!("读不出源库有没有 key_log（{reason}）：本次不写导入标记");
        }
        connection::Presence::Yes => {
            let mut stmt = conn
                .prepare("SELECT key_name, timestamp FROM key_log ORDER BY key_name, timestamp")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            let mut count = 0u64;
            for row in rows {
                let (name, timestamp) = row?;
                count += 1;
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                hash.update(timestamp.to_le_bytes());
            }
            hash.update(b"key-log:rows\0");
            hash.update(count.to_le_bytes());
        }
    }

    let seconds_sql = match pick_active_seconds_source(
        connection::table_presence(conn, "active_seconds"),
        connection::column_presence(conn, "daily_counts", "seconds"),
    ) {
        SecondsSource::ActiveTable => {
            "SELECT date_key, seconds FROM active_seconds ORDER BY date_key, seconds"
        }
        SecondsSource::DailyColumn => {
            "SELECT date_key, seconds FROM daily_counts ORDER BY date_key, seconds"
        }
        SecondsSource::Neither => "",
        SecondsSource::CannotTell(reason) => {
            anyhow::bail!("{reason}：本次不写导入标记");
        }
    };
    if seconds_sql.is_empty() {
        hash.update(b"seconds:none\0");
    } else {
        let rows = read_day_seconds(conn, seconds_sql)?;
        hash.update(b"seconds:rows\0");
        hash.update((rows.len() as u64).to_le_bytes());
        for (date_key, seconds) in rows {
            hash.update(date_key.to_le_bytes());
            hash.update(seconds.to_le_bytes());
        }
    }

    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut hex, "{byte:02x}").expect("写字符串不会失败");
    }
    Ok(format!("sha256:{hex}"))
}

/// 只hash `key_log` 明细（不含活跃时长）：重复导入是否该再聚合明细，
/// 只取决于明细本身有没有变；时长按 MAX 合并，幂等，不能拿它当重复聚合的理由。
fn logical_key_log_hash(conn: &Connection) -> anyhow::Result<Option<String>> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    match connection::table_presence(conn, "key_log") {
        connection::Presence::No => return Ok(None),
        connection::Presence::Unreadable(reason) => {
            anyhow::bail!("读不出源库有没有 key_log（{reason}）：本次不写导入标记");
        }
        connection::Presence::Yes => {}
    }
    let mut hash = Sha256::new();
    hash.update(b"focusflow-import-keylog-v1\0");
    let mut stmt =
        conn.prepare("SELECT key_name, timestamp FROM key_log ORDER BY key_name, timestamp")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut count = 0u64;
    for row in rows {
        let (name, timestamp) = row?;
        count += 1;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(timestamp.to_le_bytes());
    }
    hash.update(b"key-log:rows\0");
    hash.update(count.to_le_bytes());
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut hex, "{byte:02x}").expect("写字符串不会失败");
    }
    Ok(Some(format!("sha256:{hex}")))
}

/// 记录逻辑内容哈希与旧版文件指纹到目标库 meta，用于重复导入检测。
///
/// `kl` 由调用方给：合并分支手上已经有 `kl_now`，整库复制那一支的目标库就是源文件的
/// 逐字节副本、连接也已经开着 —— 两处都不该再去开第三次。旧写法在这里
/// `Connection::open(src_path).ok().and_then(...)` 另起一次读，失败与"源库没有明细表"
/// 折成同一种结局（两个键都不写），而读取侧"缺任一个键都按没有指纹处理" ⇒
/// 一次占用/同步盘抖动就把 `reimporting_unchanged_key_log_after_mtime_touch_
/// does_not_double_count` 那道守卫整个卸掉，那一年会被再聚一遍而界面无提示。
/// 现在读不动会真报错，不会静默降级成"没有指纹"。
/// 源库这一轮的大小与 mtime。读在事务**之前**：它只是源文件的 I/O，不该占着目标库的写锁。
struct ImportMarkerValues {
    size: u64,
    mtime_secs: String,
}

fn import_marker_values(src_path: &Path) -> anyhow::Result<ImportMarkerValues> {
    let meta = std::fs::metadata(src_path)?;
    Ok(ImportMarkerValues {
        size: meta.len(),
        mtime_secs: meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default(),
    })
}

/// 在给定连接上写标记 —— 合并分支要把它和暂存明细放进同一个事务，才没有
/// 「明细已提交、标记没写成」这个重启后会被启动聚合吃掉、重试又翻倍的空档。
fn write_import_marker(
    conn: &Connection,
    values: &ImportMarkerValues,
    kl: Option<(i64, i64)>,
    kl_hash: Option<&str>,
    content_hash: &str,
) -> anyhow::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_size', ?1)",
        [values.size.to_string()],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_mtime', ?1)",
        [values.mtime_secs.as_str()],
    )?;
    // key_log 内容指纹：内容没变、只有 mtime 变的再导入要靠它跳过（见
    // import_year_db 的内容比对）。源库没有 key_log 时不写 —— 读取侧两个键
    // 缺任一个都按"没有指纹"处理，与旧版本留下的标记兼容。
    if let Some(kl) = kl {
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_kl_count', ?1)",
            [kl.0.to_string()],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_kl_maxts', ?1)",
            [kl.1.to_string()],
        )?;
    }
    if let Some(h) = kl_hash {
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_kl_hash', ?1)",
            [h],
        )?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_content_hash', ?1)",
        [content_hash],
    )?;
    Ok(())
}

fn record_import_marker(
    dst_path: &Path,
    src_path: &Path,
    kl: Option<(i64, i64)>,
    kl_hash: Option<&str>,
    content_hash: &str,
) -> anyhow::Result<()> {
    let values = import_marker_values(src_path)?;
    let conn = connection::open_rw(dst_path)?;
    write_import_marker(&conn, &values, kl, kl_hash, content_hash)
}

/// 在线覆盖失败后的回滚：用留档快照原位恢复目标；目标原本不存在时删掉半份新库。
fn restore_after_failed_copy(
    summary: &mut ImportSummary,
    dst: &Path,
    kept: &Option<std::path::PathBuf>,
) {
    let Some(kept_path) = kept else {
        summary.errors.extend(rollback_fresh_copy(dst));
        return;
    };
    match backup_sqlite_file(kept_path, dst) {
        Ok(()) => {
            let kept_text = kept_path.display().to_string();
            if let Some(i) = summary.backed_up_aux.iter().position(|p| *p == kept_text) {
                summary.backed_up_aux.remove(i);
            }
            let mut leftover = Vec::new();
            for path in [
                kept_path.clone(),
                crate::data_location::with_suffix(kept_path, "-wal"),
                crate::data_location::with_suffix(kept_path, "-shm"),
            ] {
                if let Err(e) = std::fs::remove_file(&path) {
                    if !crate::data_location::is_confirmed_absent(&e) {
                        leftover.push(format!("{} 回滚后没删掉: {e}", path.display()));
                    }
                }
            }
            summary.errors.push(format!(
                "已回滚到导入前的那份 {}，本次未导入",
                dst.display()
            ));
            summary.errors.extend(leftover);
        }
        Err(e) => summary.errors.push(format!(
            "回滚失败（{e}）：导入前那一份仍留在 {}，本次未导入",
            kept_path.display()
        )),
    }
}

/// 导入标记：逻辑内容哈希 + 旧版文件/明细指纹回退。
struct ImportMarker {
    size: u64,
    mtime: Option<std::time::SystemTime>,
    /// (行数, 最大时间戳)；旧版本留下的标记没有这两个键 → None。
    key_log: Option<(i64, i64)>,
    /// 新版本保存的逻辑内容哈希；旧标记没有这一键。
    content_hash: Option<String>,
    /// 新版本保存的“只含 key_log 明细”的逐行哈希；旧标记没有这一键。
    key_log_hash: Option<String>,
}

/// 读取导入标记。
///
/// 只有「这一键不存在」或「值解析不了」算缺键；**查询本身失败**要向上抛 ——
/// 读不动 ≠ 没导过：把 Err 折成 `None` 等于卸掉两道去重闸，累加式导入会把那一年翻倍。
fn read_import_marker(dst_path: &Path) -> anyhow::Result<Option<ImportMarker>> {
    use rusqlite::OptionalExtension;
    let conn = connection::open_ro(dst_path)?;
    let read = |key: &str| -> anyhow::Result<Option<String>> {
        conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|e| {
            anyhow::anyhow!(
                "读导入标记 {key} 失败（{e}）：不能把它当成「没导过」——同一份明细再聚合一遍会让那一年翻倍"
            )
        })
    };
    let size = read("imported_src_size")?;
    let mtime = read("imported_src_mtime")?;
    let kl_count = read("imported_src_kl_count")?.and_then(|v| v.parse().ok());
    let kl_maxts = read("imported_src_kl_maxts")?.and_then(|v| v.parse().ok());
    let content_hash = read("imported_src_content_hash")?;
    let key_log_hash = read("imported_src_kl_hash")?;
    let Some(sz) = size else {
        return Ok(None);
    };
    Ok(Some(ImportMarker {
        size: sz.parse::<u64>().unwrap_or(0),
        mtime: mtime
            .and_then(|mt| mt.parse::<u64>().ok())
            .map(|secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
        key_log: kl_count.zip(kl_maxts),
        content_hash,
        key_log_hash,
    }))
}

#[cfg(test)]
mod tests;
