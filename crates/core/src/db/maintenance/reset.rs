//! 清空数据 / 删今日按键 / 每日一致性自愈（O1.2 从 `maintenance/mod.rs` 纯搬家拆出）。
use super::*;

/// 清空所有年度库的统计表（键鼠计数/小时分布/按键明细/活跃时长/前台应用）。
/// 不可逆操作：执行前先做一次全量备份。备份没兜住**不阻断**操作（口径不变：这是用户
/// 主动发起的），但结局会放进 `report.snapshot_warning` —— 只在日志里高亮过一次不算说过。
///
/// 每一年单独一个事务：原先是裸着一串 `DELETE ... .unwrap_or(0)`，中途一次
/// SQLITE_BUSY 就会留下一半删掉、一半没删的库，而调用方拿到的行数照报"已清空"
/// （`cleanup_old_data` 早就包了 BEGIN IMMEDIATE/COMMIT，这里是漏下的那一个）。
pub fn reset_all_data() -> MaintenanceReport {
    // 快照先做（这次调用本身就要写盘），结局跟着报告走：这一轮清空之后，
    // 没被兜住的那些库就再没有回滚的地方了。
    let warning = snapshot_before_destructive("reset_all_data");
    let mut report = MaintenanceReport {
        snapshot_warning: warning,
        ..MaintenanceReport::default()
    };
    // 年度库枚举失败（dir_error）只意味着年度库没处理；汉字统计库仍然要尽力清掉并如实回报，
    // 不能因为「没有年度库」就提前 return 把它整块留在原位。
    // 重置连“已经清空但文件还在”的空壳年度库也要处理：它们不在
    // `try_available_years()` 的名单里，但可能还留着导入指纹/设备登记。
    let years = all_year_db_files_or_record(&mut report);
    for year in years.unwrap_or_default() {
        let path = paths::year_db_path(year);
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库打不开，本年度未清空: {e}");
                report.failed_years.push(year);
                continue;
            }
        };
        // 旧结构的年度库（缺 device_counts/device_key_counts/meta）在这里补表；
        // 否则 DELETE 到缺的那张表会报 no such table，整年回滚，CLI 的 --reset
        // 永远清不掉它（GUI 启动路径会补，不跑 GUI 就没有别的入口）。
        if let Err(e) = connection::ensure_schema(&conn, year) {
            tracing::error!("{year} 年库补表结构失败，本年度未清空: {e}");
            report.failed_years.push(year);
            continue;
        }
        if let Err(e) = finish_pending_archive_batches(year) {
            tracing::error!("{year} 年库有未完成的归档批次，本年度未清空: {e}");
            report.failed_years.push(year);
            continue;
        }
        if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
            tracing::error!("{year} 年库拿不到写锁，本年度未清空: {e}");
            report.failed_years.push(year);
            continue;
        }
        let mut year_deleted = 0i64;
        let mut failed = false;
        for table in DATA_TABLES {
            match conn.execute(&format!("DELETE FROM {table}"), []) {
                Ok(n) => year_deleted += n as i64,
                Err(e) => {
                    tracing::error!("{year} 年 {table} 清空失败: {e}");
                    failed = true;
                    break;
                }
            }
        }
        // 设备字典也在「统计数据」范围内：统计行清空后留着旧登记名会让
        // 「已清空全部统计数据」名不副实（别名在 json 里，不受影响）
        if !failed {
            match conn.execute("DELETE FROM devices", []) {
                Ok(n) => year_deleted += n as i64,
                Err(e) => {
                    tracing::error!("{year} 年设备登记清空失败: {e}");
                    failed = true;
                }
            }
        }
        // 暂存明细 key_log 也是「统计数据」：只清六张聚合表不清它，下一次启动
        // migrate_v2 会把刚被清空的旧明细重新聚合回 daily/hourly/key_counts ，
        // 用户刚被告知「已清空」的数据又出现了。三态分开：确认没有就跳过；
        // 问不出来或删失败都让本年度回滚并报 failed_years，不能当成功。
        if !failed {
            match connection::table_presence(&conn, "key_log") {
                connection::Presence::No => {}
                connection::Presence::Unreadable(why) => {
                    tracing::error!(
                        "{year} 年库问不出暂存明细 key_log 是否存在，本年度未清空: {why}"
                    );
                    failed = true;
                }
                connection::Presence::Yes => match conn.execute("DELETE FROM key_log", []) {
                    Ok(n) => year_deleted += n as i64,
                    Err(e) => {
                        tracing::error!("{year} 年暂存明细 key_log 清空失败: {e}");
                        failed = true;
                    }
                },
            }
        }
        // 导入指纹也一起清：它记的是「这份旧源库已经导过」，而它描述的那批统计数据
        // 刚刚被删掉了。留着的话，用户清空之后想用导入把旧目录找回来，会被
        // 大小+mtime 指纹直接跳过（报 0 条）—— 「清空重导」正是这个命令最自然的
        // 恢复路径。`year` / `last_vacuum` 不动：它们描述的是库文件本身，不是统计内容。
        // GLOB 而不是 LIKE：`_` 在 LIKE 里是通配符，会把前缀匹配放宽。
        if !failed {
            match conn.execute("DELETE FROM meta WHERE key GLOB 'imported_src_*'", []) {
                Ok(_) => {}
                Err(e) => {
                    tracing::error!("{year} 年库的导入指纹清空失败: {e}");
                    failed = true;
                }
            }
        }
        if failed || conn.execute_batch("COMMIT").is_err() {
            let _ = conn.execute_batch("ROLLBACK");
            tracing::error!("{year} 年清空未完成，本年度改动已回滚");
            report.failed_years.push(year);
        } else {
            if year == chrono::Local::now().year() && year_deleted > 0 {
                // 清空当前年度库是用户明确要求的主动缩减：不写这个标记，下一次
                // 备份会拿清空前的快照当基线，把清空后正常变小的数据报成「疑似丢数据」
                // 并冻结轮转（与 cleanup / archive 同一口径）。
                mark_expected_year_shrink();
            }
            report.deleted += year_deleted;
        }
    }
    // 汉字统计库与年度库同属「全部统计」：清行不删文件，采集线程的现有连接继续可用。
    // 文件不存在时 clear_all 返回 0，也不会凭空建出一个空库。
    {
        let path = crate::hanzi::store::db_path();
        match crate::hanzi::store::clear_all(&path) {
            Ok(n) => {
                report.aux_deleted += n as i64;
                if n > 0 {
                    tracing::info!("已清空汉字统计库 {n} 行");
                }
            }
            Err(e) => {
                let why = format!("汉字统计库（{}）清空失败：{e}", path.display());
                tracing::error!("{why}");
                report.failed_aux.push(why);
            }
        }
    }
    queries::invalidate_years_cache();
    if report.dir_error.is_none() && report.failed_years.is_empty() && report.failed_aux.is_empty()
    {
        tracing::info!(
            "已清空全部统计数据（键鼠/活跃时长/前台应用 {} 行 + 汉字统计 {} 行）",
            report.deleted,
            report.aux_deleted
        );
    }
    report
}

/// 删除今日指定按键的聚合记录（含内存中未落库增量由调用方先 flush），返回删除的计数值。
///
/// key_counts 为每键每天一行；删除后同步修正 daily_counts 与 hourly_counts：
/// hourly_counts 只有全天各小时总量、不含按 key 拆分，故按 removed/daily_before
/// 比例整数分摊扣减（余数从最大小时补扣），保证 Σhourly == daily == Σkey_counts。
pub fn delete_key_today(key_name: &str) -> i64 {
    let key_name = key_name.trim();
    if key_name.is_empty() {
        return 0;
    }
    let today_dk = queries::day_key_of_date(Local::now().date_naive());
    let path = paths::current_year_db_path();
    // 快照必须在拿任何写锁之前拍（与 `cleanup_old_data` 同一条纪律）：
    // `backup_database` 会先等写线程把内存里的增量 flush 进库；若此时已经
    // BEGIN IMMEDIATE，写线程永远写不进来，flush 等满 3 秒报 Missed，快照就少这批；
    // 随后删除提交、写线程再把那批落库，该键今天的记录又「复活」了。
    if crate::db::writer::flush_for_backup() == crate::db::writer::BatchFlush::Missed {
        tracing::warn!(
            "delete_key_today：删除前没能把写线程内存里的增量落库（超时或落库失败），本次不删「{key_name}」，请稍后重试"
        );
        return 0;
    }
    // 锁外只读探测：没有这条记录就不必拍快照（快照只在该值回轮转名额时拍）。
    let pre_removed: i64 = match connection::open_ro(&path) {
        Ok(c) => match c.query_row(
            "SELECT count FROM key_counts WHERE key_name=?1 AND date_key=?2",
            rusqlite::params![key_name, today_dk],
            |r| r.get(0),
        ) {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => {
                tracing::error!("delete_key_today 探测今日按键失败，本次什么都没删: {e}");
                return 0;
            }
        },
        // 本函数其余每一步都有 error 日志，唯独这一句原先把"库根本动不了"折成
        // "今天没这个键"。返回值形状还表达不了失败，先至少让它出声。
        Err(e) => {
            tracing::error!(
                "删除按键「{key_name}」今日记录时库打不开，本次什么都没删（返回值 0 不代表没这个键）: {e}"
            );
            return 0;
        }
    };
    if pre_removed <= 0 {
        return 0;
    }
    if let Some(w) = snapshot_before_destructive("delete_key_today") {
        // 返回值表达不了「快照不全」，至少进日志：用户要知道这次删除没有完整退路。
        tracing::warn!("delete_key_today 的执行前快照不完整：{w}");
    }
    let conn = match connection::open_rw(&path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("删除按键「{key_name}」今日记录时写连接打不开，本次什么都没删: {e}");
            return 0;
        }
    };
    // 整个「探测有没有得删 → 删 + 联动修正」放进一个写事务：顺带让
    // key_counts / daily_counts / hourly_counts 的三方修正变成原子的 ——
    // 中途失败不会留下 Σhourly ≠ daily。
    if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
        return 0;
    }

    let removed: i64 = match conn.query_row(
        "SELECT count FROM key_counts WHERE key_name=?1 AND date_key=?2",
        rusqlite::params![key_name, today_dk],
        |r| r.get(0),
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => 0,
        Err(e) => {
            tracing::error!("delete_key_today 拿锁后读 key_counts 失败，本次没删: {e}");
            conn.execute_batch("ROLLBACK").ok();
            return 0;
        }
    };
    if removed <= 0 {
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }
    // 快照拍完后到拿锁之间数据又变了（写线程落进新的一批）：这次删的会比快照里的多，
    // 不能删快照没包住的数据；整笔放弃，留待下一次重试。
    if removed != pre_removed {
        tracing::warn!(
            "今日按键「{key_name}」的计数在快照前后有变化（{pre_removed} → {removed}），本次不删（快照可能没包住新值），稍后重试"
        );
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }
    // “没有这一行”与“读不出来”必须分开：前者可以按 0 处理（下面会跳过分摊），
    // 后者当成 0 会把当天的 hourly 全部按 0 重算 —— 一次坏页就抹掉分布。
    let daily_before: i64 = match conn.query_row(
        "SELECT count FROM daily_counts WHERE date_key=?1",
        [today_dk],
        |r| r.get(0),
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => 0,
        Err(e) => {
            tracing::error!("delete_key_today 读今日 daily_counts 失败，本次没删: {e}");
            conn.execute_batch("ROLLBACK").ok();
            return 0;
        }
    };
    let daily_after = (daily_before - removed).max(0);

    if let Err(e) = conn.execute(
        "DELETE FROM key_counts WHERE key_name=?1 AND date_key=?2",
        rusqlite::params![key_name, today_dk],
    ) {
        tracing::error!("delete_key_today 删除 key_counts 失败: {e}");
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }
    if let Err(e) = conn.execute(
        "UPDATE daily_counts SET count=?1 WHERE date_key=?2",
        rusqlite::params![daily_after, today_dk],
    ) {
        // 与下面 hourly 那条同一口径：改不动就整笔回滚，不许 key_counts 删了、
        // daily 还停在旧数上（那正是自愈要在下次启动再修一轮的形状）。
        tracing::error!("delete_key_today 更新 daily_counts 失败，本次删除已回滚: {e}");
        conn.execute_batch("ROLLBACK").ok();
        return 0;
    }

    // 各小时按占比扣减：与启动自愈共用同一把尺子。旧实现在这里抄了第二份
    // “取整 + 余数补最大小时”，余数同样能扣穿 0；分摊失败就整笔回滚，不落一半。
    if daily_before > 0 {
        if let Err(e) = scale_hourly_to_total(&conn, today_dk, daily_after) {
            tracing::error!("delete_key_today 重算 hourly_counts 失败，本次删除已回滚: {e}");
            conn.execute_batch("ROLLBACK").ok();
            return 0;
        }
    }
    // count 归零但当天还有活跃时长时，这一行必须留着：seconds 是时长的唯一来源。
    // 旧写法只按 count<=0 删整行，删掉今天最后一个键就把当天的活跃时长一起删了。
    let _ = conn.execute(
        "DELETE FROM daily_counts WHERE count <= 0 AND seconds <= 0 AND date_key = ?1",
        [today_dk],
    );

    // 提交失败就等于什么都没删（连接析构会回滚），不能照报成功值
    if let Err(e) = conn.execute_batch("COMMIT") {
        tracing::error!("delete_key_today 提交失败，本次删除已回滚: {e}");
        return 0;
    }
    tracing::info!("已删除今日按键 [{key_name}] 的聚合记录（计数 {removed}）");
    removed
}

/// 启动时一次性聚合表一致性自愈：
/// 1. daily_counts.count 与 Σkey_counts 不符、且当天确有按键明细的天，以 key_counts 为准重算；
///    没有明细的天可能是只剩聚合表的旧库，不能据此当成残留清零；
/// 2. Σhourly_counts 与 daily_counts 不符的天，按比例把小时分布缩放到当日总数
///    （hourly 无按 key 拆分，只能整体缩放；余数补到最大小时）。
///
/// 幂等：启动时每次执行都安全，写入线程尚未开始，库为落盘后的权威状态。
pub fn heal_daily_consistency() {
    // 清单读不出来 ≠ "没有库需要修"。原先这一行用的是 `available_years()`（它把
    // `read_dir` 的失败折成 `[]`），于是数据目录出问题的那一轮自愈**静默停摆**、
    // 一行日志都没有 —— 而同一个函数里每一把库级失败都会 error!（"体检没做成不能
    // 当成健康"），口径自相矛盾：坏在枚举上时反而最安静。
    let years = match queries::try_available_years() {
        Ok(years) => years,
        Err(e) => {
            tracing::error!(
                "年度库列不出来，本轮一致性自愈什么都没做（不是都健康，是没读到）: {e}"
            );
            return;
        }
    };
    for year in years {
        let path = paths::year_db_path(year);
        // 先用只读连接体检：健康的库（绝大多数）连写连接都不开，不产生 WAL 副作用、
        // 不拿写锁。此前无条件 open_rw + 两条相关子查询 UPDATE，每次启动都在每个
        // 年度库上跑一遍全表扫描，纯属白干。
        let dirty = match connection::open_ro(&path) {
            Ok(conn) => daily_inconsistency(&conn),
            Err(e) => {
                tracing::error!("{year} 年库连只读连接都开不出来，一致性自愈本轮跳过它: {e}");
                continue;
            }
        };
        // 体检没做成 ≠ 健康。旧写法两条探测都是 `.is_ok()` / `.unwrap_or_default()`，
        // 坏库每轮都报"健康"，自愈从此不再经过它，而且一句错都不报。
        if !dirty.probe_errors.is_empty() {
            tracing::error!(
                "{year} 年库一致性体检没做成（不能当成健康），本轮跳过: {}",
                dirty.probe_errors.join("；")
            );
            continue;
        }
        if !dirty.has_daily_mismatch && dirty.hourly_mismatch_days.is_empty() {
            continue;
        }
        // 已经探到"确有偏差"却拿不到写连接：这一年的自愈没跑成，必须说出来
        //（旧写法是 `Err(_) => continue`，与"这个库本来就健康"同一个结局）
        let conn = match connection::open_rw(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("{year} 年库检出偏差但写连接开不出来，本轮没修成: {e}");
                continue;
            }
        };
        let mut fixed_daily = 0usize;
        if dirty.has_daily_mismatch {
            // UPDATE 失败以前是 `.unwrap_or(0)` ⇒ 与"本来就没有偏差"同一个数，
            // 连下面那条 info 都不会印出来，看起来像"这个库不需要修"。
            // 只重算当天确有 key_counts 明细的日子：纯聚合旧库与混合库里的无明细日
            // 都可能是真实历史，不能因为没有明细就把它清零。
            // 负计数行与读取面一样按 0 计：裸 SUM 会把 A=15、B=-10 读成 5，
            // 把 daily 写小，随后 hourly 也跟着缩成 5；钳零后应为 15。
            let positive = queries::POSITIVE_COUNT;
            fixed_daily = match conn
                .execute(
                    &format!("UPDATE daily_counts SET count = COALESCE(
                         (SELECT SUM({positive}) FROM key_counts WHERE key_counts.date_key = daily_counts.date_key), 0)
                     WHERE count != COALESCE(
                         (SELECT SUM({positive}) FROM key_counts WHERE key_counts.date_key = daily_counts.date_key), 0)
                     AND EXISTS (
                         SELECT 1 FROM key_counts WHERE key_counts.date_key = daily_counts.date_key)"),
                    [],
                ) {
                Ok(n) => n,
                Err(e) => {
                    tracing::error!("一致性自愈：{year} 年库 daily_counts 对齐失败，本轮没修成: {e}");
                    0
                }
            };
            if fixed_daily > 0 {
                tracing::info!("一致性自愈：{year} 年库修正 {fixed_daily} 天 daily_counts");
            }
        }

        // daily 对齐之后，hourly 的偏差名单必须按**更新后的 daily** 重新算：
        // 原先只在写之前探过一次；某天若 Σhourly 恰好等于旧 daily、却与 Σkey_counts
        // 不符，它不在旧名单里，daily 改完后就留下 Σhourly != daily，要等下次启动才自愈。
        let mut hourly_days = dirty.hourly_mismatch_days.clone();
        if fixed_daily > 0 {
            let after = daily_inconsistency(&conn);
            if after.probe_errors.is_empty() {
                for dk in after.hourly_mismatch_days {
                    if !hourly_days.contains(&dk) {
                        hourly_days.push(dk);
                    }
                }
                hourly_days.sort_unstable();
            } else {
                tracing::error!(
                    "一致性自愈：{year} 年库 daily 对齐后复查 hourly 偏差没做成，只按对齐前已知的 {} 天处理: {}",
                    hourly_days.len(),
                    after.probe_errors.join("；")
                );
            }
        }

        // Σhourly → daily 对齐（只处理确有偏差的天）
        if !hourly_days.is_empty() {
            // 「重算了几天」要数**真的写完的那些天**：探测之后还会跳过两类天
            // （daily 读不出来、缩放写不进去），旧写法直接报名单长度，
            // 于是同一条日志既写"跳过这一天"又写"重算 N 天"，N 里就含那些没做成的天。
            let mut rescaled = 0usize;
            let mut not_rescaled = 0usize;
            for dk in &hourly_days {
                let daily: i64 = match conn.query_row(
                    "SELECT count FROM daily_counts WHERE date_key=?1",
                    [dk],
                    |r| r.get(0),
                ) {
                    Ok(v) => v,
                    // 读不到 daily 就当 0 缩放 ⇒ 会把那一天的 hourly 全压成 0。
                    Err(e) => {
                        tracing::error!(
                            "一致性自愈：{year} 年库 date_key {dk} 的 daily 读不出来，跳过这一天（不缩放）: {e}"
                        );
                        not_rescaled += 1;
                        continue;
                    }
                };
                if let Err(e) = scale_hourly_to_total(&conn, *dk, daily) {
                    tracing::error!(
                        "一致性自愈：{year} 年库 date_key {dk} 的 hourly 没重算成: {e}"
                    );
                    not_rescaled += 1;
                    continue;
                }
                rescaled += 1;
            }
            if rescaled > 0 {
                tracing::info!("一致性自愈：{year} 年库重算 {rescaled} 天的 hourly_counts");
            }
            if not_rescaled > 0 {
                tracing::warn!(
                    "一致性自愈：{year} 年库另有 {not_rescaled} 天没能重算（原因见上面逐天的报错），\
                     下一轮启动会再来一次"
                );
            }
            queries::invalidate_years_cache();
        }
    }
}

/// 一致性体检结果（全部只在只读连接上得出）。
#[derive(Default)]
pub(crate) struct Inconsistency {
    /// daily_counts 与 Σkey_counts 存在偏差，且该天确有按键明细
    pub(crate) has_daily_mismatch: bool,
    /// Σhourly 与 daily 不一致的天
    pub(crate) hourly_mismatch_days: Vec<i64>,
    /// 体检**没做成**的原因（表读不出、页坏了、语句报错）
    ///
    /// 这一项原来不存在：两条探测都写成 `query_row(..).is_ok()` 与
    /// `.unwrap_or_default()`，于是"查询失败"与"没有偏差"是同一个答案 ——
    /// 坏库每轮体检都报"健康"，自愈从此不再经过它，而且一句错都不报。
    pub(crate) probe_errors: Vec<String>,
}

/// 只读体检：找出 daily/hourly 与明细表不一致的天。
pub(crate) fn daily_inconsistency(conn: &Connection) -> Inconsistency {
    let mut probe_errors: Vec<String> = Vec::new();
    // 与查询层同一把钳零尺子：daily/hourly 的负计数行不参与汇总，否则体检会
    // 报出读取面根本不存在的偏差；hourly 甚至会因 cur_total==target 原地返回而
    // 每次启动都重复报「重算 N 天」永不收敛。
    let positive = queries::POSITIVE_COUNT;
    // 1. 有没有哪天的 daily != Σkey_counts，且该天确有明细。
    //    没有 key_counts 行不等于当天真实计数为 0：只剩聚合表的旧库没有明细，
    //    把它当残留清零会直接删掉整年历史。
    //    只有 `QueryReturnedNoRows` 才是"没有偏差"；其余 Err 是"没探测成"。
    let has_daily_mismatch = match conn.query_row(
        &format!(
            "SELECT 1 FROM daily_counts d
          WHERE d.count != COALESCE((SELECT SUM({positive}) FROM key_counts k
                                      WHERE k.date_key = d.date_key), 0)
            AND EXISTS (SELECT 1 FROM key_counts k WHERE k.date_key = d.date_key)
          LIMIT 1"
        ),
        [],
        |_| Ok(()),
    ) {
        Ok(()) => true,
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(e) => {
            probe_errors.push(format!("daily vs Σkey_counts 探测失败: {e}"));
            false
        }
    };
    // 2. 有没有哪天的 Σhourly != daily
    let hourly_mismatch_days = match conn.prepare(&format!(
        "SELECT d.date_key FROM daily_counts d
          JOIN (SELECT date_key, SUM({positive}) s FROM hourly_counts GROUP BY date_key) h
            ON h.date_key = d.date_key
          WHERE h.s != d.count"
    )) {
        Ok(mut s) => match s.query_map([], |r| r.get::<_, i64>(0)) {
            // 逐行解码失败不许 `flatten()` 丢掉：那几天不进清单、probe_errors 仍是空，
            // 体检就把"读坏了几天"报成健康 —— 与上面 `probe_errors` 那段说的同一族。
            Ok(rows) => match rows.collect::<Result<Vec<_>, _>>() {
                Ok(days) => days,
                Err(e) => {
                    probe_errors.push(format!("Σhourly vs daily 逐行读失败: {e}"));
                    Vec::new()
                }
            },
            Err(e) => {
                probe_errors.push(format!("Σhourly vs daily 逐行读失败: {e}"));
                Vec::new()
            }
        },
        Err(e) => {
            probe_errors.push(format!("Σhourly vs daily 探测失败: {e}"));
            Vec::new()
        }
    };
    Inconsistency {
        has_daily_mismatch,
        hourly_mismatch_days,
        probe_errors,
    }
}

/// 把某天 hourly_counts 各小时按比例缩放，使 Σhourly == target_total。
/// 整数分摊用最大余数法：先给每小时 floor(cnt * target / cur_total)，剩下的（少于
/// 小时数）按余数从大到小逐格 +1 —— 每一格都落在合法区间内，不会像旧写法那样把
/// 余数一次性从最大小时扣穿 0（那一行随后被清掉，Σhourly 反而离开 target）。
///
/// 交回 `Err` 说的是"这一天没缩放成"。原先每条 UPDATE 都是 `let _ = conn.execute(..)`，
/// 而调用方无论写成没写都打一句「重算 N 天的 hourly_counts」⇒
/// 库被别的连接握着、页坏了、磁盘满的时候，这句话是假的；更糟的是**部分落地**：
/// 那些小时已经被改成一半新一半旧，Σhourly 与 daily 的偏差换了个形状，
/// 而自愈报告说它做完了。读分布那一支以前是 `.unwrap_or_default()` ——
/// "读不出来"与"这一天没有小时行"也是同一个答案。
pub(crate) fn scale_hourly_to_total(
    conn: &Connection,
    day_key: i64,
    target_total: i64,
) -> Result<(), String> {
    let hours: Vec<(i64, i64)> = conn
        .prepare("SELECT hour, count FROM hourly_counts WHERE date_key=?1")
        .and_then(|mut s| {
            s.query_map([day_key], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            // 逐行解码失败必须让这一步失败；`flatten()` 会把它丢掉，剩下的行照样算出一个
            // 比例、写回一半新一半旧的数，而上层报「重算成功」。
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        })
        .map_err(|e| format!("读出这一天的 hourly 分布失败: {e}"))?;
    // 负数是坏行：按 0 参与分摊，随后会被零值清理删掉，不能让它把 cur_total 或
    // 别的格子的配额带歪。
    let cur_total: i128 = hours.iter().map(|(_, c)| (*c).max(0) as i128).sum();
    let target = target_total.max(0);
    if cur_total <= 0 || cur_total == target as i128 {
        // 本来就没有要重分的量（这一天没有小时行，或已经对齐）：算"没做成事"而不是失败
        return Ok(());
    }
    // (hour, 新计数, 余数, 原计数)：先落 floor(cnt*target/cur_total)，再把
    // target 与已落配额之差按余数从大到小逐格 +1。差值恒小于小时数。
    let mut plan: Vec<(i64, i64, i128, i64)> = Vec::with_capacity(hours.len());
    let mut planned: i128 = 0;
    for (h, cnt) in &hours {
        let count = (*cnt).max(0);
        let numerator = count as i128 * target as i128;
        let quota = numerator / cur_total;
        plan.push((*h, quota as i64, numerator % cur_total, count));
        planned += quota;
    }
    let mut leftover = target as i128 - planned;
    let mut order: Vec<usize> = (0..plan.len()).collect();
    order.sort_by(|&a, &b| {
        plan[b]
            .2
            .cmp(&plan[a].2)
            .then_with(|| plan[b].3.cmp(&plan[a].3))
            .then_with(|| plan[a].0.cmp(&plan[b].0))
    });
    for &i in &order {
        if leftover <= 0 {
            break;
        }
        plan[i].1 += 1;
        leftover -= 1;
    }
    let mut stuck: Vec<String> = Vec::new();
    // 整步缩放必须原子：中途某小时写不进时，若前面几条 UPDATE 已自动提交，
    // 分布会留下「一半新一半旧」的混合态（Σhourly 与 daily 仍不符，还凭空改了一批数）。
    // SAVEPOINT 在独立调用与 delete_key_today 的写事务里都可用。
    if let Err(e) = conn.execute_batch("SAVEPOINT scale_hourly") {
        return Err(format!("开启小时分布缩放保存点失败: {e}"));
    }
    for (h, new_count, _, _) in plan {
        if let Err(e) = conn.execute(
            "UPDATE hourly_counts SET count=?1 WHERE date_key=?2 AND hour=?3",
            rusqlite::params![new_count, day_key, h],
        ) {
            stuck.push(format!("第 {h} 时写不进: {e}"));
        }
    }
    if let Err(e) = conn.execute(
        "DELETE FROM hourly_counts WHERE count <= 0 AND date_key = ?1",
        [day_key],
    ) {
        stuck.push(format!("清理零值小时失败: {e}"));
    }
    if stuck.is_empty() {
        if let Err(e) = conn.execute_batch("RELEASE scale_hourly") {
            let _ = conn.execute_batch("ROLLBACK TO scale_hourly; RELEASE scale_hourly");
            return Err(format!("提交小时分布缩放失败: {e}"));
        }
        Ok(())
    } else {
        let _ = conn.execute_batch("ROLLBACK TO scale_hourly; RELEASE scale_hourly");
        Err(stuck.join("；"))
    }
}
