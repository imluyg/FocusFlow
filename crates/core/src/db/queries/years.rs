//! 年度库的发现、缓存与可读性判断（从 `db/queries/mod.rs` 抽出，逻辑未改）。
//!
//! 四件事：`app_dir` 下的年度库名单 + 30 秒缓存、"这个文件里还有聚合行吗"的空壳过滤、
//! 破坏性命令要用的 `try_` 那条（读不出来 ≠ 没有）、以及按窗口算涉及哪些年份。
//! 判据一句话：读不出来不等于没有 —— 只有 `NotFound` 才算确认不存在。
use super::*;

/// 年度列表缓存 TTL（秒）
const YEARS_CACHE_TTL: Duration = Duration::from_secs(30);

/// 年度缓存：app_dir -> (上次构建时间, 年份列表)
///
/// `None` 表示「已被显式失效」：失效不需要伪造一个过去的 `Instant`
/// （`Instant::now() - Duration` 在系统开机时间短于该 Duration 时会 panic，
/// 而应用有开机自启，release 下 `panic = "abort"` 会直接崩进程）。
type YearsCache = std::sync::Mutex<HashMap<String, (Option<Instant>, Vec<i32>)>>;
static YEARS_CACHE: std::sync::OnceLock<YearsCache> = std::sync::OnceLock::new();

pub(crate) fn years_cache() -> &'static YearsCache {
    YEARS_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(crate) fn cache_key() -> String {
    paths::data_dir().to_string_lossy().to_string()
}

/// 使年度列表缓存失效（归档/初始化后调用）。
pub fn invalidate_years_cache() {
    let mut c = years_cache().lock().unwrap_or_else(|e| e.into_inner());
    c.insert(cache_key(), (None, vec![]));
    // 数据文件可能被替换/移动，同时失效只读连接缓存
    crate::db::connection::clear_ro_cache();
    // 附属库（记账/番茄/调度/Edge）也在同一棵数据目录里，句柄跟着一起作废：
    //  Windows 上握着句柄改不了名、删不掉，而换回来的新文件也不该被旧句柄继续回答
    crate::db::connection::clear_aux_cache();
}

/// 获取所有有数据的年份列表（降序，带 30 秒缓存，按 app_dir 隔离）。
///
/// 「有数据」是按聚合表里是否还有行判定的，不是按文件是否存在：删空的年度库、
/// 归档/清理留下的空壳都会在这里被滤掉，否则调用方（统计聚合、备份、VACUUM）
/// 每年都要为它们白跑一轮。打不开的文件保守地当作有数据。
pub fn available_years() -> Vec<i32> {
    try_available_years().unwrap_or_else(|e| {
        // 这份名单的失败在屏上长得像"这台机器没有历史"，日志是唯一还能出声的地方
        // （同族：`read_dir` 失败曾被折成空表，破坏性命令因此一行没删却说清空了）。
        // 只喊第一次：界面按秒调它，而条目错误可能持续整场；刷屏会让真正的线索更难找。
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!("年度库名单读不出来（本轮按空处理，同类失败不再逐拍重复）: {e}");
        });
        Vec::new()
    })
}

/// 目录条目 → 年度库文件名里的年份；**任何一条列不出来都让整份名单失败**。
///
/// 旧写法是 `for entry in entries.flatten()`：枚举到一半出错的条目被静默跳过。
/// 后果不是"少提示一句"——`try_available_years()` 是备份、清理、压缩、重置这些
/// 破坏性/兜底路径的唯一名单来源，少一年就等于那一年的库既不备份也不被清理，
/// 而回执照样念「完成」。同族在 `migration::list_*` 与备份发现里已经收口，
/// 这一处是当时漏下的名单本身。
///
/// 传 `dir` 只为把那句话点名到目录；条目按路径收（不是 `DirEntry`），
/// 这样"枚举出错"能被脚本化的迭代器直接钉住。
pub(crate) fn collect_year_db_names(
    dir: &std::path::Path,
    entries: impl Iterator<Item = std::io::Result<std::path::PathBuf>>,
) -> anyhow::Result<Vec<i32>> {
    let mut years: Vec<i32> = Vec::new();
    let mut unreadable = 0usize;
    let mut first_err: Option<String> = None;
    for entry in entries {
        match entry {
            Ok(path) => {
                if let Some(year) = paths::is_year_db_file(&path) {
                    years.push(year);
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
        anyhow::bail!(
            "数据目录 {} 里有 {unreadable} 个条目列不出来（第一个原因：{}），\
             年度库名单不完整 —— 这一轮不据此下任何结论",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        );
    }
    Ok(years)
}

/// 同 [`available_years`]（同一份缓存与口径），但把"数据目录读不出来"与
/// "真的一个年份都没有"分开返回。
///
/// 破坏性命令必须走这一条：`available_years()` 在 `read_dir` 失败时给的是空列表，
/// 于是 `--reset` 一行没删却照样打印"所有统计记录已清空 (0 行)"并退 0 ——
/// 用户以为追踪数据已经抹掉了，其实还在盘上。
pub fn try_available_years() -> anyhow::Result<Vec<i32>> {
    let key = cache_key();
    {
        let c = years_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = c.get(&key) {
            if let Some(built) = entry.0 {
                if built.elapsed() < YEARS_CACHE_TTL {
                    return Ok(entry.1.clone());
                }
            }
        }
    }
    let dir = paths::data_dir();
    let entries = std::fs::read_dir(&dir)
        .map_err(|e| anyhow::anyhow!("读取数据目录 {} 失败: {e}", dir.display()))?;
    let mut years = collect_year_db_names(&dir, entries.map(|entry| entry.map(|e| e.path())))?;
    // 只保留真的有聚合行的年份。空壳年度库会永久出现在这个列表里，于是每轮刷新
    // 都要为它各开一次连接、把 6-8 趟聚合查询各跑一遍，备份与 VACUUM 也各挨一次
    // —— 而它一行数据都没有。`cleanup_old_data` 正是这种空壳的来源（按日期删空
    // 整库，但文件留着）。这里不删任何文件：判「有没有数据」就够了，删库是
    // 归档/重置那条路径的职责（它们也遵循「宁可不做，也不留没有数据来源的空库」）。
    years.retain(|y| year_has_aggregates(&paths::year_db_path(*y)));
    years.sort_unstable_by(|a, b| b.cmp(a));
    let mut c = years_cache().lock().unwrap_or_else(|e| e.into_inner());
    c.insert(key, (Some(Instant::now()), years.clone()));
    Ok(years)
}

/// 年度库文件**在不在**，只许回答三态：在、确认不在、说不出（把错误交回调用方）。
///
/// 立这一条是因为 `Path::exists()` 对任何一次 stat 失败都回 `false`，于是"父目录所在的
/// 移动盘刚休眠"、"杀软首扫握着句柄"这类情况全被读成「那一年没有库」。在 `get_daily_counts`
/// 里，那一年每天都是 0，而日志一个字没有 —— 同一页上「今日」卡片还是真数。
/// 判据与 `data_location::is_confirmed_absent`、`unopenable_years` 一致：只有 `NotFound`
/// 算确认没有。
///
/// `pub(crate)`：问"这个年度库在不在"的地方都共用这一句（`db::writer::preload_device_meta`
/// 原先用 `Path::exists()`，把"这一次 stat 失败了"读成"今年还没建库"，于是那次启动
/// 所有设备名退成占位而日志一个字没有）。
/// 原先只在本模块用；写侧那处 `Path::exists()` 的漏读法（见下）把它提成共用的尺子。
/// 本机实测（都写在用例里）：路径的**父那一格是普通文件**时报的是 `ERROR_PATH_NOT_FOUND`
/// （⇒ NotFound ⇒ 按"没有"处理），所以那种形状不落在「说不出」这一支；`data` 位置被换成
/// 文件另有 `paths::ensure_dir` 的日志负责。
/// ⚠ 同一批现量还钉下这一支的两条边界。**走得到**：这个名字被换成自指 junction 时 stat 报
/// os error 1921（`FilesystemLoop`），用例是 `an_unanswerable_presence_question_is_not_read_as_no_database`。
/// **够不着它**：UNC 上那个共享不存在（os error 67/53）与盘符根本不存在（os error 3）都被
/// 标准库折成 `NotFound` ⇒ 落在「确认没有」那一支。所以"网络位置整个连不上"现在念起来
/// 与"那一年没建库"同形 —— 那是这把尺子已知的边界，要动它得先改 `is_confirmed_absent`
/// 的口径（只认 `NotFound`），已记台账等裁决，别在这里顺手改。
pub(crate) fn year_db_presence(path: &std::path::Path) -> Result<bool, std::io::Error> {
    classify_stat(std::fs::metadata(path))
}

/// `year_db_presence` 的判据部分（不经系统调用就能钉）。
pub(crate) fn classify_stat(
    stat: Result<std::fs::Metadata, std::io::Error>,
) -> Result<bool, std::io::Error> {
    match stat {
        Ok(_) => Ok(true),
        Err(e) if crate::data_location::is_confirmed_absent(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// 这批年度库里有哪些**读不动**。
///
/// 「文件本来不存在」不算读不动：首启那一年还没建库，`get_daily_counts` 对它交回全零是正确答案。
/// 除此之外（确认在、以及 stat 说不出在不在）都去真开一次，**以开不开得起来定论** ——
/// 而不是把"stat 失败"直接当成读不动：那会让一道每 60 秒问一次的闸在数据其实读得出来的
/// 那一轮也拦下来。要说清的是这一句，不是"stat 失败也算读不动"。
pub(crate) fn unopenable_years(years: &[i32]) -> Vec<i32> {
    years
        .iter()
        .copied()
        .filter(|y| {
            let path = paths::year_db_path(*y);
            match year_db_presence(&path) {
                Ok(false) => false,
                // 确认在、以及"说不出在不在"，都去问一次真能不能打开（后者不预设结论）：
                // 这一支与 `Ok(true)` 同路是**刻意保持原口径**，别在这里顺手改成"当打不开"。
                Ok(true) | Err(_) => connection::open_ro(&path).is_err(),
            }
        })
        .collect()
}

/// 列出口径与读法口径都问一遍：数据目录读得动吗、每个列出来的年度库真打得开吗。
///
/// 这把尺子原先只有 CLI 有（`crates/cli/src/main.rs`），而 `available_years()` 把
/// `read_dir` 失败折成空列表、`stats_multi_year` 把打不开的那一年**静默跳过**，
/// 所以"读不到"在两个读侧函数里都不会留下任何痕迹。旧桌面端的导出是第三个读点，
/// 它原先直接 `get_stats(None, None)` 就写文件 —— 移动盘没插、或某年的库被同步盘
/// 换成占位文件时，用户拿到一份"总活跃次数 0"或明显偏小的报告，界面还报绿色成功
/// （那份导出的模块头当时写着"逻辑与 CLI 版一致"，那正是没对上的地方）。
///
/// 返回值里的 `Vec<i32>` 就是 `try_available_years()` 那份列表，调用方可以省一次枚举。
pub fn check_years_readable() -> anyhow::Result<Vec<i32>> {
    let years = try_available_years().map_err(|e| anyhow::anyhow!("年度库列不出来: {e}"))?;
    let bad = unopenable_years(&years);
    if !bad.is_empty() {
        // 只报年份不够：`[2026, 2020]` 这种形状告诉不了用户去动哪个文件，而这一句会一路
        // 走到 CLI 的退出与导出的拒绝那儿 —— 那一轮他什么数字都没拿到，手里只该有一件
        // 能做的事。文件路径这里给全（导出/命令行都是整段文字，容得下）；
        // 打卡条那一头走 `check_daily_counts_readable`，那是一行横条，不塞长路径。
        let files: Vec<String> = bad
            .iter()
            .map(|y| paths::year_db_path(*y).display().to_string())
            .collect();
        anyhow::bail!(
            "这些年度库打不开，它们的计数不会出现在结果里: {bad:?}（{}）—— \
             先确认这些文件还在原位、没有被同步盘换成占位文件、也没有被别的程序开着；\
             处理完再跑一次就有数",
            files.join("、")
        );
    }
    Ok(years)
}

/// 窗口的起止日期：`year=None` 是“今天往前 N 天”；`year=Some(y)` 是
/// “**那一年的**最后 N 天”——今年到今天就停，过去年份到 12-31，再往前钳到该年 1-1。
///
/// 旧写法起点永远按今天算，却只读 `y` 年的库：过去年份窗口里的日期键一个都对不上，
/// 读出来静默全 0（`unreadable` 还是空的）。`days` 仍先按上限收敛。
pub(crate) fn window_bounds(
    today: chrono::NaiveDate,
    days: i64,
    year: Option<i32>,
) -> (chrono::NaiveDate, chrono::NaiveDate) {
    use chrono::Datelike;
    let days = clamp_query_days(days);
    let end = match year {
        // 显式给了年份，窗口就落在**那一年**：过去年份到 12-31，未来年份（时钟被拨快后
        // 回拨、恢复旧备份留下的未来年库）同样到那一年的 12-31。旧写法只对 `y < 今年`
        // 取年末，未来年份落到今天、起点也随之落进今年，却只读 `y` 年库 —— 每一格的
        // date_key 都对不上，静默全 0 而 `unreadable` 仍是空的。
        Some(y) if y != today.year() => chrono::NaiveDate::from_ymd_opt(y, 12, 31).unwrap_or(today),
        _ => today,
    };
    let mut start = date_minus_days(end, days - 1)
        .unwrap_or_else(|| end - Days::new((MAX_QUERY_DAYS - 1) as u64));
    if let Some(y) = year {
        // 窗口不能从该年之前开始：那些日期键属于上一年的库，却只读 `y` 年库，
        // 同样是静默 0（今年、过去年份与未来年份同一道夹子）。
        if let Some(jan1) = chrono::NaiveDate::from_ymd_opt(y, 1, 1) {
            if start < jan1 {
                start = jan1;
            }
        }
    }
    (start, end)
}

/// `get_daily_counts` 那一段窗口的**起点与它会去读的年份**，一份算法两处用。
///
/// 口径：含当天共 N 天 ⇒ 起点 `今天 - (days-1)`；`days` 先收敛，越界会让日期运算 panic。
/// 为什么不直接复用 `query_years`：这里要吃调用方取定的 `today`（同一帧里闸与读数各取一次
/// "今天"，跨午夜那一瞬会差一年），起点算式与 `query_years` 现在是同一把尺子。
pub(crate) fn window_start_and_years(
    today: chrono::NaiveDate,
    days: i64,
    year: Option<i32>,
) -> (chrono::NaiveDate, Vec<i32>, Option<String>) {
    let (start, _end) = window_bounds(today, days, year);
    let (mut years, list_gap): (Vec<i32>, Option<String>) = match year {
        Some(y) => (vec![y], None),
        None => match try_available_years() {
            Ok(available) => {
                let span: Vec<i32> = (start.year()..=today.year()).collect();
                let set: std::collections::HashSet<i32> = available.into_iter().collect();
                let f: Vec<i32> = span.into_iter().filter(|y| set.contains(y)).collect();
                // 一年都没有（首启、还没建库）：交回今年，读出来就是全零 —— 这是正确答案，
                // 不是"读不出来"，所以上面那道闸也不把"文件不存在"算成坏年份。
                if f.is_empty() {
                    (vec![today.year()], None)
                } else {
                    (f, None)
                }
            }
            // 目录读不出来 ≠ 没有历史：不能折成空名单/只读今年还声称读全了。
            // 按日期跨度覆盖的年份去问（各自仍过三态闸），同时把名单缺口交回调用方。
            Err(e) => {
                let span: Vec<i32> = (start.year()..=today.year()).collect();
                (
                    span,
                    Some(format!(
                        "年度库名单读不出来（{e}）—— 这一趟按日期跨度读取，窗口里没列出的年份不会计入"
                    )),
                )
            }
        },
    };
    years.sort_unstable();
    (start, years, list_gap)
}

/// 只问「这次读数会碰到的那几个库」读不读得动 —— 打卡条看的是近 370 天，
/// 更早那一年坏了不该让这条自动刷新的横条整块变红，反之也不能放过窗口里坏掉的那一年
/// （它原先是**唯一没上这道闸的读数入口**：导出、周报与 CLI 那几条都问，界面这一头不问）。
///
/// 闸与读数各取一次"今天"：跨过午夜那一瞬两边的年份清单可能差一年，后果是这一次刷新被
/// 多拦或漏拦一次，下一次自动重试就一致了 —— 比"为了对齐把两次取时刻做成共享状态"便宜。
pub fn check_daily_counts_readable(days: i64, year: Option<i32>) -> anyhow::Result<Vec<i32>> {
    let (_, years, list_gap) = window_start_and_years(Local::now().date_naive(), days, year);
    let bad = unopenable_years(&years);
    let mut issues: Vec<String> = Vec::new();
    if let Some(gap) = list_gap {
        issues.push(gap);
    }
    if !bad.is_empty() {
        issues.push(format!(
            "这些年度库打不开，那几年的计数不会出现在结果里: {bad:?}"
        ));
    }
    if !issues.is_empty() {
        anyhow::bail!("{}", issues.join("；"));
    }
    Ok(years)
}

/// 这个年度库里还有没有聚合数据行（空壳判定用）。
///
/// 读不了就按「有数据」处理：宁可多扫一趟，也不能因为一次 I/O 失败或库损坏，
/// 就把整整一年的数据从统计里抹掉——那会表现成"某一年的记录凭空消失"。
///
/// 用 `open_ro` 而不是池化的 `with_ro_conn`：本函数由 `available_years()` 调用，
/// 而它可能处在别的查询链路中间；连接池是 `RefCell`，在池内闭包里再取池会
/// panic（already mutably borrowed），release 的 panic=abort 等于进程消失。
pub(crate) fn year_has_aggregates(path: &std::path::Path) -> bool {
    let Ok(conn) = connection::open_ro(path) else {
        return true;
    };
    for table in crate::db::maintenance::DATA_TABLES.iter() {
        // 先问 `sqlite_master` 这张表在不在：缺表是一个**正常答案**（辅助库、旧格式
        // 文件、刚建出来的空壳），不该算成"有数据"。
        let present = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [*table],
            |r| r.get::<_, i64>(0),
        );
        let has_rows = match present {
            Ok(0) => Ok(false),
            Ok(_) => conn
                .prepare(&format!("SELECT 1 FROM {table} LIMIT 1"))
                .and_then(|mut s| s.exists([])),
            Err(e) => Err(e),
        };
        match has_rows {
            Ok(true) => return true,
            Ok(false) => {}
            // 查都查不出来（库头合法但页损坏 / "disk image is malformed" / 半截文件）
            // **不是**"没有行"。原来只有 `open_ro` 失败走上面那条保守分支，逐表探测的
            // Err 被 `unwrap_or(false)` 折成"没行" —— 于是这种文件里的一整年会从
            // `available_years()` 凭空消失：总计、排行、趋势、启动自愈、备份、VACUUM
            // 都不再经过它，`--list-years` 也不列它，而一条日志都没有。
            // 这与本函数自己的文档、以及 `maintenance.rs` 里"读不出来 ≠ 没有行"那条
            // 规矩正好相反，所以按"有数据"办并留一条错误。
            Err(e) => {
                tracing::error!(
                    "年度库 {} 的 {table} 读不出来，本年度按「有数据」处理: {e}",
                    path.display()
                );
                return true;
            }
        }
    }
    // 待聚合的暂存明细 key_log 也是数据：只有它、还没跑 migrate_v2 的年度库不能当空壳。
    // 否则 available_years 剔掉这一年 ⇒ cleanup 不去清它 ⇒ 下次启动 migrate_v2 又把
    // 已过期的明细聚合回来（备份也会漏掉这份尚未落成聚合的数据）。
    let staging = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='key_log'",
        [],
        |r| r.get::<_, i64>(0),
    );
    match staging {
        Ok(0) => {}
        Ok(_) => match conn
            .prepare("SELECT 1 FROM key_log LIMIT 1")
            .and_then(|mut s| s.exists([]))
        {
            Ok(true) => return true,
            Ok(false) => {}
            Err(e) => {
                tracing::error!(
                    "年度库 {} 的 key_log 读不出来，本年度按「有数据」处理: {e}",
                    path.display()
                );
                return true;
            }
        },
        Err(e) => {
            tracing::error!(
                "年度库 {} 的 sqlite_master 读不出来，本年度按「有数据」处理: {e}",
                path.display()
            );
            return true;
        }
    }
    false
}
