//! 备份校验与隔离：三态判定（健康/确认损坏/这次验不了）、quarantine 与回滚。
//!
//! O1.2 第二轮从 backup.rs 再拆一层（纯搬家、不改逻辑）：备份本体与轮转留在 backup.rs，
//! 这里只放"这份备份还能不能用"的判断与隔离动作 —— 判错一次就会把刚写好的备份自己删掉。
use super::*;

/// 备份校验的三种结局。
///
/// 原先只有"过/不过"两态：`BUSY`、被占用、打不开都和不存在的 SQLite 文件一样
/// 落进"坏备份"，调用方随即把它删掉。可"这次验不了"不等于"文件坏了" ——
/// 杀软/同步盘握一下文件就能让一份刚写好的备份被自己人清掉。
#[derive(Debug, PartialEq)]
pub(crate) enum BackupVerify {
    Healthy,
    /// 确认这份文件不能用：quick_check 报错或根本不是数据库。
    Corrupt(String),
    /// 这次验不了（占用、打不开、IO）：内容可能是好的，不能据此删。
    Unreadable(String),
}

/// 打开/查询备份时的错误 → 三态。只有 SQLite 明确报告损坏或不是数据库才算 Corrupt。
pub(crate) fn classify_verify_error(e: &rusqlite::Error) -> BackupVerify {
    let corrupt = matches!(
        e,
        rusqlite::Error::SqliteFailure(err, _)
            if matches!(
                err.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            )
    );
    if corrupt {
        BackupVerify::Corrupt(e.to_string())
    } else {
        BackupVerify::Unreadable(e.to_string())
    }
}

pub(crate) fn verify_backup(dst: &Path) -> BackupVerify {
    // SQLite 把 0 字节文件当成合法的空库：打开与 quick_check 都会说 ok，但这份东西
    // 做不了任何备份（年度库被它覆盖就是全年数据全空）。在打开前就按确认损坏拒掉。
    match std::fs::metadata(dst) {
        Ok(meta) if meta.len() == 0 => {
            return BackupVerify::Corrupt("文件是 0 字节（空文件不是可用备份）".to_string());
        }
        Ok(_) => {}
        Err(e) => {
            return BackupVerify::Unreadable(format!("{} 读不到文件信息（{e}）", dst.display()));
        }
    }
    let result = Connection::open_with_flags(
        dst,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .and_then(|conn| {
        // 校验不该等锁：BUSY 立刻交回三态，由调用方决定留档/重试。默认 busy 等待
        // 会让一次被占用的校验拖住整轮备份（实测单测能慢十几秒）。
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
    });
    match result {
        Ok(status) if status == "ok" => BackupVerify::Healthy,
        // quick_check 跑通了却回了别的：这是它真的看到了坏页。
        Ok(status) => BackupVerify::Corrupt(format!("quick_check 报错: {status}")),
        Err(e) => classify_verify_error(&e),
    }
}

pub(crate) fn rollback_quarantined_backup(
    dst: &Path,
    target: &Path,
    moved: &[&str],
) -> Vec<String> {
    let mut leftover = Vec::new();
    for suffix in moved.iter().rev() {
        let from = crate::data_location::with_suffix(target, suffix);
        let to = crate::data_location::with_suffix(dst, suffix);
        if let Err(e) = std::fs::rename(&from, &to) {
            leftover.push(format!("{} 搬不回 {}（{e}）", from.display(), to.display()));
        }
    }
    if let Err(e) = std::fs::rename(target, dst) {
        leftover.push(format!(
            "{} 搬不回 {}（{e}）",
            target.display(),
            dst.display()
        ));
    }
    leftover
}

/// 把"这次验不了"的备份改名留档，返回新路径。
///
/// 名字以 `.db.unverified` 结尾：轮转与 `newest_backup_of_group` 只认 `.db`，
/// 不会把它当成最新那份；`remove_backup` 对 NotFound 返回 Ok，所以调用方随后
/// 的清理不会把它删掉。改名失败（文件被独占）就交回原因 —— 那种情况下删除
/// 通常也会失败，文件仍在。
pub(crate) fn quarantine_backup(dst: &Path) -> Result<std::path::PathBuf, String> {
    let mut target = dst.with_extension("db.unverified");
    let mut n = 0u32;
    while target.exists() {
        n += 1;
        if n > 100 {
            return Err(format!("找不到可用的留档名（{}）", dst.display()));
        }
        target = dst.with_extension(format!("db.unverified-{n}"));
    }
    std::fs::rename(dst, &target)
        .map_err(|e| format!("改名 {} → {} 失败: {e}", dst.display(), target.display()))?;
    let mut moved: Vec<&str> = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let from = crate::data_location::with_suffix(dst, suffix);
        let present = match std::fs::metadata(&from) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                let leftover = rollback_quarantined_backup(dst, &target, &moved);
                return Err(format!(
                    "{} 在不在问不出（{e}）；留档已回滚{}",
                    from.display(),
                    if leftover.is_empty() {
                        String::new()
                    } else {
                        format!("，但仍有残留：{}", leftover.join("；"))
                    }
                ));
            }
        };
        if present {
            let to = crate::data_location::with_suffix(&target, suffix);
            if let Err(e) = std::fs::rename(&from, &to) {
                let leftover = rollback_quarantined_backup(dst, &target, &moved);
                return Err(format!(
                    "{} 没能一起留档（{e}）；留档已回滚{}",
                    from.display(),
                    if leftover.is_empty() {
                        String::new()
                    } else {
                        format!("，但仍有残留：{}", leftover.join("；"))
                    }
                ));
            }
            moved.push(suffix);
        }
    }
    Ok(target)
}

/// 校验过的那份文件现在在哪儿 —— 三件事原先都折成同一个 `false`：
///
/// - 确认损坏 ⇒ 已删掉
/// - 这次验不了、改名留档成功 ⇒ 还在 `backup/`，只是换了名字（`.db.unverified`）
/// - 这次验不了、连改名也没做成 ⇒ 还原样躺在 `dst`
///
/// 调用方拿 `false` 只会说一句"已清理半成品"，而后两种那份文件明明还在（轮转永远不碰
/// 留档名，一轮攒一个），话与现场相反；更要紧的是它随后又 `remove_backup(dst)` ——
/// 对"这一刻验不了但可能完好"的那份，那正是本文件反复说过的那条口径的反面：**确认损坏
/// 才删，验不了先留档**。
#[derive(Debug)]
pub(crate) enum BackupCheck {
    /// 打得开且 quick_check 通过
    Passed,
    /// 确认损坏：已删（删不动时原文件仍在，日志已点名）
    Removed,
    /// 这次验不了：那份文件还在，路径交出（留档名，改名没做成时是原路径）
    StillThere(std::path::PathBuf),
}

/// 校验备份数据库可打开且通过 quick_check，并交出上面那个结论。
pub(crate) fn verify_backup_file(dst: &Path) -> BackupCheck {
    match verify_backup(dst) {
        BackupVerify::Healthy => BackupCheck::Passed,
        BackupVerify::Corrupt(why) => {
            tracing::error!("备份完整性校验失败（确认损坏） {}: {why}", dst.display());
            if let Err(e) = remove_backup(dst) {
                tracing::error!(
                    "坏备份没能删掉（{e}）：先尝试改名隔离，别让它继续冒充最新有效备份"
                );
                // 删不掉的文件若继续叫 `focusflow_<年>_<时间戳>.db`，下一轮的
                // `newest_backup_of_group` 仍会把它当成最新那一份；即使 `year_db_needs_backup`
                // 已经补了健康校验，把它挪出可识别名字也能让轮转立刻摆脱它。改名同样
                // 可能因独占句柄失败（那通常也是删除失败的原因），所以无论如何不能谎报已删。
                match quarantine_backup(dst) {
                    Ok(path) => {
                        tracing::error!(
                            "坏备份已改名隔离：{}（确认无用后可手动删除）",
                            path.display()
                        );
                        return BackupCheck::StillThere(path);
                    }
                    Err(qe) => {
                        tracing::error!(
                            "坏备份改名隔离也失败（{qe}）：原文件仍在 {}，请手动清理它",
                            dst.display()
                        );
                        return BackupCheck::StillThere(dst.to_path_buf());
                    }
                }
            }
            BackupCheck::Removed
        }
        BackupVerify::Unreadable(why) => {
            tracing::warn!(
                "备份完整性校验这次做不了（{}）: {why} —— 不按坏备份删除，先改名留档",
                dst.display()
            );
            match quarantine_backup(dst) {
                Ok(path) => {
                    tracing::warn!(
                        "验不了的备份已留档：{}（确认内容后可手动删除；轮转不会把它当成最新备份）",
                        path.display()
                    );
                    BackupCheck::StillThere(path)
                }
                Err(e) => {
                    tracing::error!(
                        "验不了的备份也移不开（{e}）：那份仍原样留着，调用方不会再动它，请手动确认内容后再删"
                    );
                    BackupCheck::StillThere(dst.to_path_buf())
                }
            }
        }
    }
}

/// 这一轮这个库没产出通过校验的备份时，那句话该怎么说 —— 取决于那份文件现在在哪儿。
pub(crate) fn failed_backup_note(kept: Option<&Path>) -> String {
    match kept {
        Some(p) => format!(
            "这轮没产出通过校验的备份；这次验不了的那份仍留在 {}（确认内容后可手动删除）",
            p.display()
        ),
        None => "备份失败，半成品已清理（不占轮转名额）".to_string(),
    }
}
