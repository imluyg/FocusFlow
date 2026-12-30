//! 清理旧数据 / VACUUM / 维护报告（O1.2 从 `maintenance/mod.rs` 纯搬家拆出）。
use super::*;

/// 清理「保留 keep_days 天（含今天）」之外的数据，返回删除的聚合行数。
///
/// 口径与 `get_daily_counts` 对齐：保留 N 天 = 含今天在内的 N 个自然日。
/// 不可逆操作：只在**确实有行要删**时才做一次全量备份（没删成东西就不该占备份名额）。
///
/// `keep_days < 1` 一律拒绝而不是钳制成 1：0 或负数会让 cutoff 落到今天甚至
/// 未来，一条 DELETE 就把全部历史（含今天）清空；而钳制同样会把误输入的 -1
/// 变成「只留今天」，两者都是不可逆的灾难，只能拒绝对方才有机会发现打错了字。
/// 一次按日期/清空型维护的结果。
///
/// 为什么要带 `failed_years`：以前这些路径上的失败是**从不说话**的 ——
/// `open_rw` 或 `BEGIN IMMEDIATE` 拿不到就 `continue`，于是 GUI 开着（写锁被占）时
/// 跑 `--cleanup 30` 会打印「已删除 0 条」并退出码 0，看起来像"确实没什么可删"，
/// 而实际上一条都没删成。计划任务尤其需要能区分这两种 0。
#[derive(Debug, Default, Clone)]
pub struct MaintenanceReport {
    /// 真正删掉的行数（提交成功的年份才计入）
    pub deleted: i64,
    /// 这一轮**真的删掉了东西**的年份（提交成功且删了 >0 行）。
    ///
    /// 读数要说"涉及哪几个年度库"：`deleted` 的单位是"每天每键一行"，只报一个数
    /// 让人判断不了后果（实测 2026-10-26：删掉 1,166,643 次活动只说"5,782 条"）。
    pub deleted_years: Vec<i32>,
    /// 这一轮 DELETE 实际用的日期边界（`day_key` 序号；0 = 这轮没算过）。
    ///
    /// 为什么要由删的那一处交出来、而不是读数自己按"今天减 N 天"再算一次：那是第二把尺子，
    /// 跨月/跨年时两句会说的是不同的那一天（`--cleanup` 天天挂在计划任务上，"删到哪天"
    /// 正是它每天要回答的问题）。
    pub cutoff_key: i64,
    /// 没能处理完的年份：空 = 全程顺利
    pub failed_years: Vec<i32>,
    /// 连"有哪些年份"都没问出来（数据目录读不出来）。
    ///
    /// 这一条与 `failed_years` 分开是有必要的：前者意味着**一套库都没碰过**，
    /// 后者意味着碰过且失败了若干个具体年份。混在一起的话，`--reset` 在目录
    /// 读不出来时会打印"所有统计记录已清空 (0 行)"并退 0 —— 用户以为数据抹了。
    pub dir_error: Option<String>,
    /// 这一轮**真的去压缩成**的年度库套数。
    ///
    /// 为什么要有这一格：`--vacuum` 与设置页的「立即压缩」原先只看 `incomplete()`，
    /// 而一套库都没扫到时 `failed_years` 与 `dir_error` 都是空的 ⇒ 终端与界面都说
    /// 「压缩完成」，实际什么都没碰。与 `--backup` 的 `NothingToDo`、`--reset` 的
    /// `NothingToClear` 同一个口径：无事可做**退 0 / 不算失败**（计划任务不该天天报红），
    /// 但那句话必须说实话。
    pub touched_years: usize,
    /// 这一轮从汉字统计辅助库删掉的行数。与年度库的 `deleted` 分开：单位不同，
    /// 一句「已删除 N 行」把两种行混在一起，读者没法判断历史到底少了哪一块。
    pub aux_deleted: i64,
    /// 辅助库（目前是 `focusflow_hanzi.db`）没能清理的原因；非空 ⇒ 这一轮不算完整。
    /// 与 `failed_years` 分开：它装的不是年份，`why_incomplete` 要把它原样说给人听。
    pub failed_aux: Vec<String>,
    /// 执行前快照没有完全兜住时的那句话（`None` = 兜住了，或本来就没东西要兜）。
    ///
    /// 为什么单独一格、而且刻意**不进 `incomplete()`**：这一轮破坏性操作本身是做完了的，
    /// 退出码不该因为"退路没准备好"而变。但它绝不能只进日志 —— 用户批准「清空全部」
    /// 之前看到的那句话，必须同时说明这一次没有回滚用的快照。
    pub snapshot_warning: Option<String>,
}

impl MaintenanceReport {
    /// 是否有年份被跳过、或干脆没枚举到年份（CLI 据此决定退出码）。
    pub fn incomplete(&self) -> bool {
        !self.failed_years.is_empty() || !self.failed_aux.is_empty() || self.dir_error.is_some()
    }

    /// 一句能直接给人看的话：哪儿没成、为什么。
    pub fn why_incomplete(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(e) = &self.dir_error {
            parts.push(format!("没能列出数据目录里的年度库（{e}）—— 一套库都没碰"));
        }
        if !self.failed_years.is_empty() {
            parts.push(format!("这些年份没做成: {:?}", self.failed_years));
        }
        for why in &self.failed_aux {
            parts.push(why.clone());
        }
        parts.join("；")
    }
}

/// 破坏性命令开头的年度枚举：读不到目录就必须带着原因退回去。
///
/// 三个改写型命令（清理 / 压缩 / 重置）原先都直接 `for year in available_years()`，
/// 而那个函数把"read_dir 失败"折叠成空列表 —— 于是"什么都没做"和"确实没东西可做"
/// 在回报里长得一模一样。
pub(crate) fn years_or_record(report: &mut MaintenanceReport) -> Option<Vec<i32>> {
    match queries::try_available_years() {
        Ok(years) => Some(years),
        Err(e) => {
            tracing::error!("枚举年度库失败，本次什么都没做: {e}");
            report.dir_error = Some(e.to_string());
            None
        }
    }
}

/// 列出数据目录里的**全部**年度库文件（含已经一行聚合数据都没有的空壳库）。
/// `years_or_record` 用的 `try_available_years()` 会按聚合行过滤，适合“有东西才处理”
/// 的 cleanup/backup；而 reset 要连空壳库里的导入指纹/设备登记一起清，不能被过滤。
pub(crate) fn all_year_db_files_or_record(report: &mut MaintenanceReport) -> Option<Vec<i32>> {
    let dir = paths::data_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => {
            let why = format!("读取数据目录 {} 失败: {e}", dir.display());
            tracing::error!("枚举年度库失败，本次什么都没做: {why}");
            report.dir_error = Some(why);
            return None;
        }
    };
    let mut years: Vec<i32> = Vec::new();
    let mut unreadable = 0usize;
    let mut first_err: Option<String> = None;
    for entry in entries {
        match entry {
            Ok(entry) => {
                if let Some(y) = paths::is_year_db_file(&entry.path()) {
                    years.push(y);
                }
            }
            Err(e) => {
                unreadable += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    if unreadable > 0 {
        let why = format!(
            "数据目录 {} 里有 {unreadable} 个条目列不出来（第一个原因：{}），年度库名单不完整",
            dir.display(),
            first_err.unwrap_or_default()
        );
        tracing::error!("枚举年度库失败，本次什么都没做: {why}");
        report.dir_error = Some(why);
        return None;
    }
    years.sort_unstable();
    years.dedup();
    Some(years)
}

/// 数据目录里现有的全部年度库年份（含没有聚合行的空壳库），供 `--reset` 在讨确认与
/// 判断「有没有东西可清」时使用 —— 必须与 [`reset_all_data`] 的清理名单同一口径。
///
/// 只看聚合行的年份列表会漏掉空壳库（例如只有 `meta.imported_src_*` 导入指纹或
/// `devices` 登记）：那些库 reset 会处理，CLI 若说「没有需要清空的」则既不清也不提示，
/// 指纹还会让下次导入同一份旧源库被静默跳过。
pub fn year_db_files_for_reset() -> std::result::Result<Vec<i32>, String> {
    let mut report = MaintenanceReport::default();
    match all_year_db_files_or_record(&mut report) {
        Some(years) => Ok(years),
        None => Err(report
            .dir_error
            .unwrap_or_else(|| "年度库文件清单读不出来".to_string())),
    }
}

/// 暂存表 key_log 里早于 `cutoff_dk` 的明细数（没有这张表记 0；问不出/查失败要报错）。
///
/// `timestamp` 是 Unix 秒，用与迁移同一式（[`KEY_LOG_LOCAL_DAY_KEY`]）折成本地日；
/// 换不出本地日期的脏行不计入（`< ?1` 对 NULL 不成立），留给 migrate_v2 的完整性闸拒绝、
/// 不会被误删。
fn stale_key_log_count(conn: &Connection, cutoff_dk: i64) -> anyhow::Result<i64> {
    match connection::table_presence(conn, "key_log") {
        connection::Presence::No => Ok(0),
        connection::Presence::Unreadable(why) => {
            Err(anyhow::anyhow!("问不出暂存表 key_log 是否存在: {why}"))
        }
        connection::Presence::Yes => conn
            .query_row(
                &format!("SELECT COUNT(*) FROM key_log WHERE {KEY_LOG_LOCAL_DAY_KEY} < ?1"),
                [cutoff_dk],
                |r| r.get(0),
            )
            .map_err(|e| anyhow::anyhow!("查 key_log 里的过期明细失败: {e}")),
    }
}

/// 过期行的指纹：各表过期行数与数值列之和，外加暂存明细的条数/时间戳和。
///
/// 清理的快照现在是**拿写锁之前**拍的（拿着写锁拍会让写线程的 flush 进不来，3 秒后
/// 误报「快照少最近一批」，快照本身也不含那批）。拿锁后必须重新问一遍：若与快照前的
/// 指纹不同，说明快照之后又写进了新的过期行/增量，那些数据不在快照里，本年度就
/// 不能删 —— 宁可报未完成留给下一轮，也不能删掉没有退路的数据。
fn stale_fingerprint(conn: &Connection, cutoff_dk: i64) -> anyhow::Result<Vec<i64>> {
    let mut fp: Vec<i64> = Vec::new();
    for table in DATA_TABLES {
        let cols = value_cols(table);
        let sums = cols
            .iter()
            .map(|c| format!("COALESCE(SUM({c}),0)"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT COUNT(*), {sums} FROM {table} WHERE date_key < ?1");
        let mut stmt = conn.prepare(&sql)?;
        let row = stmt.query_row([cutoff_dk], |r| {
            let mut vals = Vec::with_capacity(cols.len() + 1);
            for i in 0..=cols.len() {
                vals.push(r.get::<_, i64>(i)?);
            }
            Ok(vals)
        })?;
        fp.extend(row);
    }
    match connection::table_presence(conn, "key_log") {
        connection::Presence::No => {
            fp.push(0);
            fp.push(0);
        }
        connection::Presence::Unreadable(why) => {
            anyhow::bail!("问不出暂存表 key_log 是否存在: {why}");
        }
        connection::Presence::Yes => {
            let (n, ts): (i64, i64) = conn.query_row(
                &format!(
                    "SELECT COUNT(*), COALESCE(SUM(timestamp),0) FROM key_log WHERE {KEY_LOG_LOCAL_DAY_KEY} < ?1"
                ),
                [cutoff_dk],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            fp.push(n);
            fp.push(ts);
        }
    }
    Ok(fp)
}

/// 这个年度库里是不是已经没有任何数据行了：六张聚合表 + 待聚合的暂存明细 key_log。
///
/// key_log 里还有明细时不能当作空库去清导入指纹：那些明细下一次启动会聚合成数据，
/// 指纹先被清掉就可能被同一份源再导一遍。
fn year_has_no_aggregate_rows(conn: &Connection) -> anyhow::Result<bool> {
    for table in DATA_TABLES {
        let exists: i64 =
            conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table})"), [], |r| {
                r.get(0)
            })?;
        if exists != 0 {
            return Ok(false);
        }
    }
    match connection::table_presence(conn, "key_log") {
        connection::Presence::No => Ok(true),
        connection::Presence::Unreadable(why) => {
            Err(anyhow::anyhow!("问不出暂存表 key_log 是否存在: {why}"))
        }
        connection::Presence::Yes => {
            let mut stmt = conn.prepare("SELECT 1 FROM key_log LIMIT 1")?;
            Ok(!stmt.exists([])?)
        }
    }
}

/// 清理结果别名（保留旧名字，读代码时更直观）。
pub type CleanupReport = MaintenanceReport;

/// 按日期清理过期聚合数据；见 [`MaintenanceReport`] 关于失败如何被上报的说明。
pub fn cleanup_old_data(keep_days: i64) -> CleanupReport {
    let mut report = CleanupReport::default();
    if keep_days < 1 {
        tracing::error!("清理天数必须 >= 1（收到 {keep_days}），已拒绝");
        return report;
    }
    let cutoff_dk = queries::day_key_of_date(Local::now().date_naive()) - (keep_days - 1);
    let cutoff_day = queries::day_key_to_date(cutoff_dk).map(|d| d.format("%Y-%m-%d").to_string());
    // 读数要说"删到哪天"，那一天就是这里算出来的这一枚序号：把它交给报告，别让读的那处再算一遍
    report.cutoff_key = cutoff_dk;
    // 快照只在「确实有过期行要删」时、且在本轮任何 DELETE 之前做一次：
    // backup_database 本来就覆盖全部年度库与附属库，所以这一次快照足以兜住
    // 之后所有年份的删除。反过来，先无条件备份会让「其实没什么可删」的清理
    // 白写一套快照，挤掉 max_backups 的近期名额。
    //
    // **快照必须在拿任何写锁之前拍**：`backup_database` 会先等写线程把内存里的
    // 增量 flush 进库；若此时清理已经 BEGIN IMMEDIATE，写线程永远写不进来，
    // flush 只能等满 3 秒报 Missed，快照也少掉那一批。因此先只读探测一遍记下
    // 过期行指纹，再拍快照；下面拿到写锁后重新核对，指纹变了就放弃该年度。
    struct YearPlan {
        year: i32,
        pre_fingerprint: Option<Vec<i64>>,
    }
    let Some(years) = years_or_record(&mut report) else {
        return report;
    };
    let mut plans: Vec<YearPlan> = Vec::new();
    let mut need_snapshot = false;
    for year in years {
        let path = paths::year_db_path(year);
        // 探测之前先补齐表结构：`min_stale_date_key` 要遍历 DATA_TABLES 全部六张表，
        // 而 2026-09-21 之前的年度库只有四张（`device_counts` / `device_key_counts`
        // 还没出生）。那条查询的 `?` 会把"没有这两张表"报成探测失败 ⇒ 这一年被记进
        // failed_years，CLI 退非 0，而**没有任何路径会去补建它们**（GUI 只在写入时才
        // ensure_schema）⇒ 一次清理命令变成永久失败。清理本来就是要写这个库的维护
        // 命令，顺手把结构补齐是它该做的事。
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库打不开，本年度未清理: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        if let Err(e) = connection::ensure_schema(&conn, year) {
            tracing::error!("{year} 年库补表结构失败，本年度未清理: {e}");
            report.failed_years.push(year);
            continue;
        }
        let stale = match min_stale_date_key(&conn, cutoff_dk) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("{year} 年库探测失败，本年度未清理: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        let stale_keylog = match stale_key_log_count(&conn, cutoff_dk) {
            Ok(n) => n,
            Err(e) => {
                tracing::error!("{year} 年暂存明细探测失败，本年度未清理: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        let pre_fingerprint = if stale.is_some() || stale_keylog > 0 {
            match stale_fingerprint(&conn, cutoff_dk) {
                Ok(fp) => {
                    need_snapshot = true;
                    Some(fp)
                }
                Err(e) => {
                    tracing::error!("{year} 年库算不出过期数据指纹，本年度未清理: {e}");
                    report.failed_years.push(year);
                    continue;
                }
            }
        } else {
            None
        };
        plans.push(YearPlan {
            year,
            pre_fingerprint,
        });
    }
    if need_snapshot {
        if let Some(w) = snapshot_before_destructive("cleanup_old_data") {
            // 只记第一次：后面的年份共用这一轮快照，重复贴同一句只会淹没结论
            if report.snapshot_warning.is_none() {
                report.snapshot_warning = Some(w);
            }
        }
    }
    let snapshotted = need_snapshot;
    for plan in plans {
        let year = plan.year;
        let path = paths::year_db_path(year);
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库打不开，本年度未清理: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        if let Err(e) = connection::ensure_schema(&conn, year) {
            tracing::error!("{year} 年库补表结构失败，本年度未清理: {e}");
            report.failed_years.push(year);
            continue;
        }
        // 探测必须发生在 BEGIN IMMEDIATE 之后：快照与拿锁之间写入线程仍可能
        // 落进过期增量。拿到写锁后再探测并与快照前的指纹核对，变了就不删。
        if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
            tracing::error!("{year} 年库拿不到写锁，本年度未清理: {e}");
            report.failed_years.push(year);
            continue;
        }
        let mut year_deleted = 0i64;
        let mut year_failed = false;
        let stale = match min_stale_date_key(&conn, cutoff_dk) {
            Ok(v) => v,
            Err(e) => {
                // 探不出来时两个选择都错：当成"有过期行"去删是盲删，当成"没有"
                // 是静默漏删。这里退到"本年度什么也没做"并计进 failed_years。
                tracing::error!("{year} 年库探测失败，本年度未清理: {e}");
                let _ = conn.execute_batch("ROLLBACK");
                report.failed_years.push(year);
                continue;
            }
        };
        let stale_keylog = match stale_key_log_count(&conn, cutoff_dk) {
            Ok(n) => n,
            Err(e) => {
                // 与上面探测同一纪律：问不出暂存明细有没有过期行，就当本年度什么也没做。
                tracing::error!("{year} 年暂存明细探测失败，本年度未清理: {e}");
                let _ = conn.execute_batch("ROLLBACK");
                report.failed_years.push(year);
                continue;
            }
        };
        if stale.is_some() || stale_keylog > 0 {
            let fp_now = match stale_fingerprint(&conn, cutoff_dk) {
                Ok(fp) => fp,
                Err(e) => {
                    tracing::error!("{year} 年库算不出过期数据指纹，本年度未清理: {e}");
                    let _ = conn.execute_batch("ROLLBACK");
                    report.failed_years.push(year);
                    continue;
                }
            };
            if plan.pre_fingerprint.as_deref() != Some(fp_now.as_slice()) {
                tracing::error!(
                    "{year} 年库的过期数据在快照之后又有写入或变化，本年度不清理（不能删掉快照里没有的数据），留待下一轮"
                );
                let _ = conn.execute_batch("ROLLBACK");
                report.failed_years.push(year);
                continue;
            }
            if stale.is_some() {
                for table in DATA_TABLES {
                    match conn.execute(
                        &format!("DELETE FROM {table} WHERE date_key < ?1"),
                        [cutoff_dk],
                    ) {
                        Ok(n) => year_deleted += n as i64,
                        Err(e) => {
                            // 原先是 `.unwrap_or(0)`：某张表删失败（盘满、库被占）就当它
                            // 本来没有过期行，最后报一个偏小的"已清理 N 条"，谁也看不出漏了。
                            tracing::error!("{year} 年 {table} 删除失败: {e}");
                            year_failed = true;
                            break;
                        }
                    }
                }
            }
            // 暂存明细也按同一个本地日边界删：只清聚合表不清 key_log，下一次启动
            // migrate_v2 会把已过期的明细重新聚回刚删掉的日期（清理等于没清）。
            // 注意即便这一年没有聚合行、只有过期的 key_log，也走上面快照 + 这里删除。
            if !year_failed && stale_keylog > 0 {
                match conn.execute(
                    &format!("DELETE FROM key_log WHERE {KEY_LOG_LOCAL_DAY_KEY} < ?1"),
                    [cutoff_dk],
                ) {
                    Ok(n) => year_deleted += n as i64,
                    Err(e) => {
                        tracing::error!("{year} 年暂存明细 key_log 删除失败: {e}");
                        year_failed = true;
                    }
                }
            }
        }
        // 设备字典按「还有没有引用」清理（它没有 date_key，不能按日期删）。
        // 与日期删除解耦：它删的是已经不被任何统计行引用的登记，且设备再出现时
        // 会按同一路径自动重新登记，因此不需要为它单独付一次全量快照。
        if !year_failed {
            if let Err(e) = prune_orphan_devices(&conn) {
                tracing::error!(
                    "{year} 年设备登记的孤儿清理没跑成（本轮日期删除照常提交，\
                     那些没人引用的登记会留到下次）: {e}"
                );
            }
        }
        // 这一年被清成空壳时，导入指纹也失去意义：留着它，用户之后“清空后重导”
        // 会被同一份源的内容指纹直接跳过；同时导入指纹也不该在空壳上永远阴魂不散。
        // 与日期删除同一事务：失败回滚整年，不能让删除生效而指纹清不掉。
        if !year_failed {
            match year_has_no_aggregate_rows(&conn) {
                Ok(true) => match conn
                    .execute("DELETE FROM meta WHERE key GLOB 'imported_src_*'", [])
                {
                    Ok(n) if n > 0 => {
                        tracing::info!(
                            "{year} 年库已清空，同时清掉 {n} 条导入指纹（清空后可重导）"
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!("{year} 年库已清空但导入指纹清不掉，本年度改动回滚: {e}");
                        year_failed = true;
                    }
                },
                Ok(false) => {}
                Err(e) => {
                    tracing::error!("{year} 年库查不清是否已空，本年度改动回滚: {e}");
                    year_failed = true;
                }
            }
        }
        // 提交失败 = 这一年的删除被回滚，不能把它算进「已清理」的回报里
        let committed = !year_failed && conn.execute_batch("COMMIT").is_ok();
        if !committed {
            let _ = conn.execute_batch("ROLLBACK");
            tracing::error!("{year} 年数据清理未完成，本年度改动已回滚");
            report.failed_years.push(year);
        } else if year_deleted > 0 {
            if year == chrono::Local::now().year() {
                // 当前年度库被主动删掉一截：下一次备份不能拿清理前的快照当基线，
                // 否则必然报「数据骤降」（见 `expected_shrink_marker`）。
                mark_expected_year_shrink();
            }
            tracing::info!("已清理 {year} 年 {cutoff_dk} 前的数据");
            report.deleted += year_deleted;
            report.deleted_years.push(year);
        }
    }
    // 汉字统计库与年度库同一保留边界：只删严格早于边界日的行，边界日及之后保留。
    // 它也是备份快照的一部分，所以「有东西要删但本轮还没拍快照」时必须先补拍再删。
    match &cutoff_day {
        None => report
            .failed_aux
            .push("汉字统计库未清理：换算不出保留边界日".to_string()),
        Some(cutoff_day) => {
            let path = crate::hanzi::store::db_path();
            match crate::hanzi::store::has_rows_before(&path, cutoff_day) {
                Ok(false) => {}
                Ok(true) => {
                    if !snapshotted {
                        if let Some(w) = snapshot_before_destructive("cleanup_old_data") {
                            if report.snapshot_warning.is_none() {
                                report.snapshot_warning = Some(w);
                            }
                        }
                    }
                    match crate::hanzi::store::clear_before(&path, cutoff_day) {
                        Ok(n) => {
                            report.aux_deleted += n as i64;
                            if n > 0 {
                                tracing::info!("已清理汉字统计库 {cutoff_day} 前的 {n} 行");
                            }
                        }
                        Err(e) => {
                            let why = format!("汉字统计库（{}）清理失败：{e}", path.display());
                            tracing::error!("{why}");
                            report.failed_aux.push(why);
                        }
                    }
                }
                Err(e) => {
                    let why = format!("汉字统计库（{}）探测失败，本轮未清理：{e}", path.display());
                    tracing::error!("{why}");
                    report.failed_aux.push(why);
                }
            }
        }
    }
    if report.deleted > 0 {
        // 删空的年份文件还在磁盘上：让年份列表立刻重算（现在会把空壳过滤掉），
        // 而不是等 30 秒 TTL —— 否则清理之后仍然要替那些空壳各扫一遍。
        queries::invalidate_years_cache();
        tracing::info!("共清理 {} 行聚合数据", report.deleted);
    }
    report
}

/// 清掉已经没有任何统计行引用的设备登记（`devices` 没有 date_key，不能按日期删）。
///
/// 别名存在 `device_aliases.json`，不受影响；设备再出现时会按同一路径重新登记。
///
/// 删除失败必须与「确实没有孤儿可删」分开：原先写的是 `.unwrap_or(0)`，于是"表解不开、
/// 库读不动"也报成一个安静的 0，而这一轮的日期删除照常 COMMIT、照常打「已清理 N 年数据」
/// —— 那些没人引用的设备登记就永久留在库里，一次日志都没有。口径与
/// [`backup_alias_snapshot`] 一致：**出声，但不把已经做成的清理改判成失败**
/// （统计行是真删掉了，回滚它反而会把清理做丢）。
pub(crate) fn prune_orphan_devices(conn: &Connection) -> Result<usize, String> {
    conn.execute(
        "DELETE FROM devices WHERE id NOT IN (SELECT device_id FROM device_counts) \
                                   AND id NOT IN (SELECT device_id FROM device_key_counts)",
        [],
    )
    .map_err(|e| e.to_string())
}

/// VACUUM 指定数据库，返回是否成功（失败已记日志）。
pub fn vacuum_path(path: &Path) -> bool {
    let result = (|| -> anyhow::Result<()> {
        let conn = connection::open_rw(path)?;
        // 旧库或表被手工删过的库可能没有 meta 表：缺少它时压缩后的时间戳写不进去，
        // last_vacuum_stamp 每次报错→vacuum_due 永远按到期处理→每次启动重复全库 VACUUM。
        // 维护路径顺手补建这张小表（与 connection::ensure_schema 的定义一致）。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;",
        )?;
        conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        conn.execute("VACUUM;", [])?;
        conn.execute("PRAGMA optimize;", [])?;
        // 顺手盖上"这套库上次压缩于何时"。原先只有 `maybe_auto_vacuum` 写这一格，
        // 于是设置页点"立即压缩"拿到绿色"压缩完成"，刷新维护区却仍写"尚未压缩" ——
        // 一句成功提示配一格过期事实。写点放在这里，自动与手动两条路共用。
        //
        // 时间戳没盖上**不算压缩失败**（库是真 VACUUM 过了）：所以只 warn，不 `?`。
        // 缺 meta 表的旧库也不该因此被报成"没压成"，进而被 `failed_years` 按住下一轮自动压缩。
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_vacuum', ?1)",
            [chrono::DateTime::to_rfc3339(&chrono::Utc::now())],
        ) {
            tracing::warn!("last_vacuum 时间戳没写进 {}: {e}", path.display());
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            tracing::info!("已压缩 {}", path.display());
            true
        }
        Err(e) => {
            tracing::error!("VACUUM {} 失败: {e}", path.display());
            false
        }
    }
}

/// 读「这套库上次压缩于何时」，并把**查不到**与**从没压缩过**分开返回：
/// `Ok(Some)` = 有时间；`Ok(None)` = 库打不开以外的原因里没有这一行（真的没压过）；
/// `Err` = 库打不开 / meta 表查不出来。
///
/// 分开的理由与维护页的备份目录同族：原先调用点用 `.ok()` 一路折成 `null`，
/// "当年库换成占位文件了"和"一次都没压缩"在界面上是同一句话。
pub fn last_vacuum_stamp(path: &Path) -> Result<Option<String>, String> {
    let conn = connection::open_ro(path)
        .map_err(|e| format!("当年库打不开（{}）: {e}", path.display()))?;
    match conn.query_row("SELECT value FROM meta WHERE key='last_vacuum'", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("meta 表查不出来（{}）: {e}", path.display())),
    }
}

/// 压缩所有年度数据库，返回 [`MaintenanceReport`]（`failed_years` = 没压成的年份，
/// `dir_error` = 连年度库都没列出来，一套都没碰）。
///
/// 返回值是给 CLI 与 GUI 用的：`focusflow-cli --vacuum` 此前无论发生什么都退 0，
/// 挂到计划任务上就是"每天准时什么都不做"，而日志在另一个地方。
pub fn vacuum_all() -> MaintenanceReport {
    let mut report = MaintenanceReport::default();
    let Some(years) = years_or_record(&mut report) else {
        return report;
    };
    for year in years {
        if vacuum_path(&paths::year_db_path(year)) {
            report.touched_years += 1;
        } else {
            report.failed_years.push(year);
        }
    }
    report
}

/// 「这轮压缩到底做成了什么」那句话说**一遍**：CLI 的 `--vacuum` 与设置页的「立即压缩」
/// 共用它。两侧原先各写了一句「压缩完成」，而 0 套库时两边都在说假话 ——
/// 这正是本文件里 `NothingToDo` / `NothingToClear` 已经避过的形状，漏下的第三个出口。
///
/// 调用方自己决定语气与去向：CLI 拿 `incomplete()` 决定退出码与 stdout/stderr，
/// 界面拿 `Err` 显示红字；这里只负责"事实是什么"。
pub fn vacuum_line(report: &MaintenanceReport) -> String {
    if report.incomplete() {
        format!("压缩未完成：{}", report.why_incomplete())
    } else if report.touched_years == 0 {
        "没有可压缩的年度库（新建/刚重置过，或年度库里没有统计行）".to_string()
    } else {
        format!("压缩完成（{} 套年度库）", report.touched_years)
    }
}

/// 「按日期清理」的保留天数：把一句手打的数字变成要么是一个可信的天数、要么是一句原因。
///
/// 原先这把尺子私有在 CLI 里，而 core 对非法天数只会返回 0 —— 直接打「已删除 0 条」
/// 看起来就像成功，用户不会发现自己把天数打成了 0 或负数（那会连今天一起删）。
/// 现在界面也要调清理，所以它必须在 core：**同一 destructive 参数有两把尺子**，
/// 就是"从命令行删是一种结果、从按钮删是另一种结果"的成因。
///
/// 上限是给打错字兜底的：旧代码接受任意 `>= 1`，于是 `--cleanup 3000` 与
/// `--cleanup 999999` 都合法，而它们的真实含义是"把历史全删了"；十年以上的保留期
/// 没有合理用途，超出就当笔误处理。
pub fn parse_keep_days(raw: &str) -> Result<i64, String> {
    let days = raw
        .parse::<i64>()
        .map_err(|_| format!("保留天数必须是整数（收到 {raw:?}）"))?;
    if days < 1 {
        return Err(format!(
            "保留天数必须 >= 1（收到 {days}）：0 或负数会连今天一起删掉"
        ));
    }
    if days > 3660 {
        return Err(format!(
            "保留天数 {days} 超出可理解的范围（上限 3660 天）：这个值等价于清空全部历史，\
             真要清空请用 --reset"
        ));
    }
    Ok(days)
}

/// 一次清理的结论那一句（**只说一次**，CLI 的退出码与设置页的红/绿都读同一个 `incomplete()`）。
///
/// 与 `vacuum_line` 同一族做法：话在 core 说一遍，两个入口各自只决定"怎么说、什么颜色"。
pub fn cleanup_line(days: i64, report: &MaintenanceReport) -> String {
    // 边界那一天由删的那一处交出来（report.cutoff_key），这里只负责说出来；
    // 没有（比如压根没枚举到年份）就退回"按保留天数描述"，不编一个日期。
    let cutoff = if report.cutoff_key == 0 {
        format!("{days} 天前")
    } else {
        queries::day_key_to_date(report.cutoff_key)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| format!("day_key {}", report.cutoff_key))
    };
    if report.incomplete() {
        // 「未完成」不是一个整体结论：清理是**逐年各自 COMMIT** 的，所以"有些年份已经删掉、
        // 只有失败那些年被回滚"是一个真存在的结局。只说"未完成"会被读成"什么都没动"，
        // 而用户接下来做的两件事正好依赖这件事：要不要去核对图表上的历史、要不要再点一次。
        // 两头都要说，且已删的那一半要说清是"已提交"，不许与回滚那些年混成一句。
        let aux_done = if report.aux_deleted > 0 {
            format!(
                "；汉字统计库另删 {} 行",
                crate::format::fmt_thousands(report.aux_deleted)
            )
        } else {
            String::new()
        };
        let done = if report.deleted > 0 {
            format!(
                "已经删掉 {} 行（那几年已提交，不会再来第二次）{aux_done}；",
                crate::format::fmt_thousands(report.deleted),
            )
        } else if report.aux_deleted > 0 {
            format!(
                "年度库一行未删，汉字统计库已删除 {} 行；",
                crate::format::fmt_thousands(report.aux_deleted)
            )
        } else {
            "一个字节都没删；".to_string()
        };
        // 只有汉字库失败时没有「已回滚的年份」；括号里的话跟着失败项走，不借年度库那一句。
        let left_note = if report.failed_years.is_empty() {
            "没删成的行还在"
        } else {
            "已回滚的年份未删的行还在"
        };
        format!(
            "清理未完成（边界 {cutoff}）：{done}{}（{left_note}；原因见日志）",
            report.why_incomplete()
        )
    } else if report.deleted == 0 && report.aux_deleted == 0 {
        // 这条命令天天挂在计划任务上：每天都看到「已删除 30 天前的记录 0 条」的人会以为
        // 清理坏了，而真实情况是"没有到期的东西可删"。两句得分开说。
        //
        // 边界那一天是**保留的起点**，不是"删到这一天"：DELETE 写的是 `date_key < cutoff`
        //（2026-10-30 在他真实数据的副本上量过：`--cleanup 30` 之后 10-01 那 23,157 次还在，
        // 而旧句子说「2026-10-01（含）之前」已删）。所以这里只说"之前"，并把起点写在保留天数里。
        format!("没有 {cutoff} 之前的记录可删（保留 {days} 天，从 {cutoff} 起）")
    } else {
        // 单位必须点破：`deleted` 数的是「每天每键/每应用/每设备」那一行的合计，
        // 不是活动次数。2026-10-26 实测删掉 1,166,643 次活动，旧句子只说"5,782 条"，
        // 用户没法据此判断后果（到底少了多少历史，看得见的数字差两个数量级）。
        let mut years = report.deleted_years.clone();
        years.sort_unstable();
        let years: Vec<String> = years.iter().map(|y| format!("{y}")).collect();
        // 没有具体年份时这一句干脆不提它（凑一个"未记到"只会让人以为丢了数据）
        let where_clause = if years.is_empty() {
            String::new()
        } else {
            format!("，涉及年度库 {}", years.join("、"))
        };
        if report.deleted == 0 {
            format!(
                "已删除 {cutoff} 之前的汉字统计 {} 行；年度库没有过期记录可删（保留 {days} 天，从 {cutoff} 起）",
                crate::format::fmt_thousands(report.aux_deleted)
            )
        } else {
            let aux = if report.aux_deleted > 0 {
                format!(
                    "；汉字统计库另删 {} 行",
                    crate::format::fmt_thousands(report.aux_deleted)
                )
            } else {
                String::new()
            };
            format!(
                "已删除 {cutoff} 之前的记录 {} 行{where_clause}；一行是「某天某键」的合计，不等于活动次数（保留 {days} 天，从 {cutoff} 起）{aux}",
                crate::format::fmt_thousands(report.deleted)
            )
        }
    }
}

/// 这套库到该压缩的时候了吗 —— **每库各算各的**。
///
/// 三种"拿不准"（没有这一格 / 戳解不开 / 库打不开）都按**到期**处理：
/// 判成"没到期"就是静默什么都不做，而判成到期会走到 `vacuum_path`，那里
/// 失败会响亮地 `error!` 并记进 `failed_years`。
pub(crate) fn vacuum_due(path: &Path, auto_vacuum_days: i64) -> bool {
    let stamp = match last_vacuum_stamp(path) {
        Ok(Some(stamp)) => stamp,
        Ok(None) => return true,
        Err(e) => {
            tracing::warn!(
                "读 {} 的压缩时间戳失败，本轮按到期处理: {e}",
                path.display()
            );
            return true;
        }
    };
    let Ok(last_dt) = chrono::DateTime::parse_from_rfc3339(&stamp) else {
        return true;
    };
    let diff = Local::now().signed_duration_since(last_dt.with_timezone(&Local));
    // 负数 = 戳在未来（改过系统时间、NTP 往回校正）：旧写法
    // `diff.num_days() < auto_vacuum_days` 在这种情况下永远成立，
    // 于是自动压缩**到此为止**、再也没有下一次 —— 而且不留一行日志。
    // 未来 1 小时这种不足 24 小时的偏移，num_days() 向零截断成 0，
    // 只看 num_days()<0 会把「未来」误判成未到期、自动压缩无限搁置；
    // 直接比较带符号的 Duration 才是所有 future 戳都到期。
    diff < chrono::Duration::zero() || diff.num_days() >= auto_vacuum_days
}

/// 按配置自动 VACUUM：逐个年度库问**它自己**的 `last_vacuum`，只压到期那些。
///
/// 闸门原先只看当年库那一格，而当年库没有聚合行时会被 `try_available_years`
/// 整个排除（`--reset` 之后、或 1 月 1 日还没输入之前）—— 排除就压不到、
/// 压不到就盖不上戳、盖不上戳下一次判定又是"到期"，于是每次启动把全部历史库
/// 重 VACUUM 一遍，还会打一句「自动 VACUUM 完成」。改成每库各算各的之后，
/// 那个空壳当年库不在名单里也不影响历史库的节奏。
pub fn maybe_auto_vacuum(auto_vacuum_days: i64) {
    if auto_vacuum_days <= 0 {
        return;
    }
    let mut report = MaintenanceReport::default();
    let Some(years) = years_or_record(&mut report) else {
        tracing::warn!("自动 VACUUM 未做任何改动：连年度库都没列出来");
        return;
    };
    let due: Vec<i32> = years
        .into_iter()
        .filter(|year| vacuum_due(&paths::year_db_path(*year), auto_vacuum_days))
        .collect();
    if due.is_empty() {
        // 一套都不到期：正常节奏，不出声（与改造前"没到期就 return"一致）。
        return;
    }
    for year in due {
        if !vacuum_path(&paths::year_db_path(year)) {
            report.failed_years.push(year);
        }
    }
    if report.incomplete() {
        // 没做成的年份不盖 `last_vacuum`（`vacuum_path` 只在 VACUUM 成功后写）：
        // 盖了等于把这次失败又按住 auto_vacuum_days 天，而且维护页会显示一个没发生过的时间。
        tracing::warn!(
            "自动 VACUUM 未完成，没做成的年份不记录时间戳：{}",
            report.why_incomplete()
        );
        return;
    }
    // 时间戳由 `vacuum_path` 逐库盖好，这里不再单独写一次：原先自动与手动两条路
    // 只有一条会盖，而设置页的"上次压缩"读的就是这一格。
    tracing::info!("自动 VACUUM 完成");
}
