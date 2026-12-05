//! 统计查询 API（聚合版）。
//!
//! 数据以按天聚合表存储（`daily_counts` / `hourly_counts` / `key_counts`），
//! 不再保留逐条按键明细。所有查询只读聚合表，不阻塞写入线程。
//! - 今日计数 / 指定周期 / 指定年度 / 指定日期
//! - 每日计数（趋势图）/ 小时分布 / 星期分布
//! - 年度列表（带缓存）

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, Local, TimeZone};
use rusqlite::Connection;

use crate::db::connection;
use crate::paths;

/// 年度列表缓存 TTL（秒）
const YEARS_CACHE_TTL: Duration = Duration::from_secs(30);

/// 年度缓存：app_dir -> (上次构建时间, 年份列表)
///
/// `None` 表示「已被显式失效」：失效不需要伪造一个过去的 `Instant`
/// （`Instant::now() - Duration` 在系统开机时间短于该 Duration 时会 panic，
/// 而应用有开机自启，release 下 `panic = "abort"` 会直接崩进程）。
type YearsCache = std::sync::Mutex<HashMap<String, (Option<Instant>, Vec<i32>)>>;
static YEARS_CACHE: std::sync::OnceLock<YearsCache> = std::sync::OnceLock::new();

/// 查询天数上限（约 100 年）。
///
/// 所有进入日期运算的天数都必须先经过 [`clamp_query_days`]：周期值是外部输入，今天从界面
/// 自己那几档与 Lua 插件（`focusflow.stats`）两处交进来（旧前端的 `set_period` 与
/// `gui.default_period` 现在都没有读点了），不设上界时 `NaiveDate - Days` 越界会 panic。
pub const MAX_QUERY_DAYS: i64 = 36_500;

/// 把外部传入的天数收敛到可安全参与日期运算的区间 `1..=MAX_QUERY_DAYS`。
pub fn clamp_query_days(days: i64) -> i64 {
    days.clamp(1, MAX_QUERY_DAYS)
}

/// 「这一轮没读全」用来点名的**域名清单，唯一出处**。
///
/// 一句 gap 长这样：`{哪一年} 年库{域名}读不出来: {原因}`。四个读数出口各自填自己的域名
/// （三个榜走 `gather_rank_totals`、设备走 `gather_device_totals`、时间窗口走
/// `read_window_years`、单日小时走 `hourly_stats_totals`）。消费侧今天这么用它：主窗口
/// 按域名分栏（`desktop-native/src/main.rs` 的 `gap_note`，一屏几栏各说各的），页脚再报一次
/// 总数；周报把攒到的 gap 逐条列进正文（`generate_weekly_report`）。
///
/// ⚠ 面板那一侧只念到**哪一年**：那句形状是它按 `{年} 年库` 切出来的，改了前缀它就不认得
/// 年份、只能照念整截。冒号后面那截原因上不了屏（那里只有一行、不换行也不裁切），它走日志
/// 与周报那两条路。
///
/// 面板那一侧有两条腿守着（`the_panel_claims_only_registered_domains`）：界面点的域名必须
/// 在这份清单上，清单上"该由面板接"的每一栏也必须真有人点。当年那条判据要防的症状就在这儿：
/// 加一栏时只改一处，界面那一栏就对着空榜说"暂无数据"。
pub const DOMAIN_KEYS: &str = "按键统计";
/// 前台应用时长榜。
pub const DOMAIN_APPS: &str = "应用时长";
/// 设备维度榜（Raw Input 那条侧信道）。
pub const DOMAIN_DEVICES: &str = "设备统计";
/// 按日序列（趋势图与星期分布都从它聚合出来，所以星期那一栏继承它的那句）。
pub const DOMAIN_DAILY: &str = "每日趋势";
/// 窗口内的每小时分布（跟着顶部周期那一问）。
pub const DOMAIN_HOURLY: &str = "每小时分布";
/// 某一天的 24 格（周报的时段直方图那一问，与上面那把窗口尺子是两件事）。
pub const DOMAIN_DAY_HOURS: &str = "当日小时分布";

/// 上面六条的一份清单，跨文件判据本该按它逐条走。
///
/// 新增域名时要让它被认出来，就得同时登记到这里 —— 这条**目前没有判据守着**（那条比对随
/// 旧前端一起删了）：漏登记不会红，只会让这个域名永远没人念。
pub const READ_DOMAINS: &[&str] = &[
    DOMAIN_KEYS,
    DOMAIN_APPS,
    DOMAIN_DEVICES,
    DOMAIN_DAILY,
    DOMAIN_HOURLY,
    DOMAIN_DAY_HOURS,
];

/// 面板"真有一栏来接"的那几条（每条在屏上都有自己那句提示）。
///
/// 桌面端按域名分栏说"这一轮没读全"，`desktop-native` 那条 `the_panel_claims_only_registered
/// _domains` 两头都查：面板点的名字必须在这份清单上，这份清单上该由面板接的每一栏也必须
/// 真有人点。不在这一份里的域名（当日小时分布）只有周报会念：面板上本来就没有"某一天几点"
/// 那一栏，硬要求它也有个牌子就是造一个永远为真的空位。
pub const PANEL_READ_DOMAINS: &[&str] = &[
    DOMAIN_KEYS,
    DOMAIN_APPS,
    DOMAIN_DEVICES,
    DOMAIN_DAILY,
    DOMAIN_HOURLY,
];

/// 统计周期取值是否合法：-1=今日 / 0=总计 / 1..=MAX_QUERY_DAYS 天。
///
/// 周期值必须在入口拦截，今天真走这条校验的是 CLI 的周期参数（`crates/cli/src/main.rs`）：
/// 此前任意负值（如 -2）会在 `NaiveDate - Days` 处 panic，release 下
/// `panic = "abort"`，且默认周期每次启动都会重聚合 —— 应用会永久无法启动。
pub fn is_valid_period(period: i64) -> bool {
    period == -1 || (0..=MAX_QUERY_DAYS).contains(&period)
}

/// `date - days`，越界时返回 `None`（不使用会 panic 的 `Sub<Days>` 实现）。
///
/// 入参的口径是"**往回减几天**"，`0` 是合法值（就是那一天本身）。刻意不复用
/// [`clamp_query_days`]：那是"窗口含几天"的口径、下界是 1，拿它钳增量会把
/// "减 0 天"抬成"减 1 天" ⇒ `get_daily_counts(1)`（起点 = 今天 - 0）返回的是**昨天**，
/// 而它自己的文档写着"含当天共 N 天"。
pub(crate) fn date_minus_days(date: chrono::NaiveDate, days: i64) -> Option<chrono::NaiveDate> {
    date.checked_sub_days(Days::new(days.clamp(0, MAX_QUERY_DAYS) as u64))
}

fn years_cache() -> &'static YearsCache {
    YEARS_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn cache_key() -> String {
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
fn collect_year_db_names(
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
fn classify_stat(stat: Result<std::fs::Metadata, std::io::Error>) -> Result<bool, std::io::Error> {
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
fn unopenable_years(years: &[i32]) -> Vec<i32> {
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

/// `get_daily_counts` 那一段窗口的**起点与它会去读的年份**，一份算法两处用。
///
/// 口径：含当天共 N 天 ⇒ 起点 `今天 - (days-1)`；`days` 先收敛，越界会让日期运算 panic。
/// 为什么不直接复用 `query_years`：这里要吃调用方取定的 `today`（同一帧里闸与读数各取一次
/// "今天"，跨午夜那一瞬会差一年），起点算式与 `query_years` 现在是同一把尺子。
fn window_start_and_years(
    today: chrono::NaiveDate,
    days: i64,
    year: Option<i32>,
) -> (chrono::NaiveDate, Vec<i32>) {
    let days = clamp_query_days(days);
    let start = date_minus_days(today, days - 1)
        .unwrap_or_else(|| today - Days::new((MAX_QUERY_DAYS - 1) as u64));
    let mut years: Vec<i32> = match year {
        Some(y) => vec![y],
        None => {
            let span: Vec<i32> = (start.year()..=today.year()).collect();
            let available: std::collections::HashSet<i32> = available_years().into_iter().collect();
            let f: Vec<i32> = span.into_iter().filter(|y| available.contains(y)).collect();
            // 一年都没有（首启、还没建库）：交回今年，读出来就是全零 —— 这是正确答案，
            // 不是"读不出来"，所以上面那道闸也不把"文件不存在"算成坏年份。
            if f.is_empty() {
                vec![today.year()]
            } else {
                f
            }
        }
    };
    years.sort_unstable();
    (start, years)
}

/// 只问「这次读数会碰到的那几个库」读不读得动 —— 打卡条看的是近 370 天，
/// 更早那一年坏了不该让这条自动刷新的横条整块变红，反之也不能放过窗口里坏掉的那一年
/// （它原先是**唯一没上这道闸的读数入口**：导出、周报与 CLI 那几条都问，界面这一头不问）。
///
/// 闸与读数各取一次"今天"：跨过午夜那一瞬两边的年份清单可能差一年，后果是这一次刷新被
/// 多拦或漏拦一次，下一次自动重试就一致了 —— 比"为了对齐把两次取时刻做成共享状态"便宜。
pub fn check_daily_counts_readable(days: i64, year: Option<i32>) -> anyhow::Result<Vec<i32>> {
    let years = window_start_and_years(Local::now().date_naive(), days, year).1;
    let bad = unopenable_years(&years);
    if !bad.is_empty() {
        anyhow::bail!("这些年度库打不开，那几年的计数不会出现在结果里: {bad:?}");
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
fn year_has_aggregates(path: &std::path::Path) -> bool {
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
    false
}

/// 本地时区相对 UTC 的偏移秒数（如 UTC+8 = 28800 秒）。
pub(crate) fn local_utc_offset_seconds() -> i64 {
    Local::now().offset().local_minus_utc() as i64
}

/// 历元日期（1970-01-01）。取不到只可能是 chrono 自己出错，所以宁可退回 MIN
/// 也不在这儿 panic：release 是 `panic = "abort"`。
fn unix_epoch_date() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or(chrono::NaiveDate::MIN)
}

/// Unix 秒 → 本地时区天数序号（1970-01-01 起）。
///
/// 只在**写入侧**用（`writer.rs` 给刚发生的按键算桶），那里 `now` 的偏移就是
/// 那个时刻的偏移，结果与"该瞬时的本地日期序号"一致。
pub(crate) fn day_key_of_ts(ts: i64) -> i64 {
    (ts + local_utc_offset_seconds()).div_euclid(86_400)
}

/// 本地日期 → 天数序号：序号的定义就是"该日期距 1970-01-01 多少天"。
///
/// 原先写成 `day_key_of_ts(local_day_start_ts(date))`，绕一圈把该日零点的 Unix 秒
/// 再**加上此刻的**偏移：查一个偏移与今天不同的日期（有夏令时的时区里，冬天查夏天
/// 的日子）就少一天 —— 而查询条件是日期，少一天等于取回隔壁那天的数据，还不报错。
/// UTC+8 这种固定偏移看不出任何问题，所以这条一直没被撞到。
/// 与写入侧的等价性：同一天的 `ts + 当天偏移` 整除 86400 恰得该日期的历元天数。
pub(crate) fn day_key_of_date(date: chrono::NaiveDate) -> i64 {
    date.signed_duration_since(unix_epoch_date()).num_days()
}

/// 天数序号 → 本地日期：纯日历换算（见 `day_key_of_date` 里序号的定义）。
///
/// 原先是 `from_timestamp(day_key * 86_400).with_timezone(&Local)`，等于把时区偏移
/// **第二次**加上去：正偏移（含 UTC+8）恰好还在同一天所以看不出来，负偏移（美洲）
/// 会把每一行日数据标到前一天。
///
/// **负序号必须能解**：`day_key_of_ts` 用的是 `div_euclid`，1970 年之前的时间戳
/// 本来就算得出负序号，而旧实现 `u64::try_from(day_key).ok()?` 把它们一律折成 `None`，
/// 后果是三处对不上（`maintenance.rs` 的归档算不出目标年份、每日序列丢掉那一行、
/// "最高单日"整格变成没有），而总计那一侧照算。现在两头都走 `checked_*_days`，
/// 只有真的超出 `NaiveDate` 可表示范围（约公元前 26 万年）才回 `None`。
pub(crate) fn day_key_to_date(day_key: i64) -> Option<chrono::NaiveDate> {
    let epoch = unix_epoch_date();
    // `unsigned_abs` 而不是 `-day_key`：后者在 `i64::MIN` 上会溢出，而 release 配置是
    // `panic = "abort"` —— 一次坏数据就让整个应用消失。
    let days = chrono::Days::new(day_key.unsigned_abs());
    if day_key >= 0 {
        epoch.checked_add_days(days)
    } else {
        epoch.checked_sub_days(days)
    }
}

/// Unix 秒 → 当日小时（0-23，本地时区）。
///
/// 与 `day_key_of_ts` 同一个理由：`div_euclid(3600)` 对 1970 年前的瞬时给出**负**商，
/// 而 Rust 的 `%` 跟着被除数的符号走 ⇒ 旧实现会算出 -1..-23 这种"小时"，
/// 它进得了 `(date_key, hour)` 主键、却落在任何 0..=23 的读侧窗口之外（又是总数算它、
/// 小时图看不见那一族）。`rem_euclid` 两头都收进 0..=23。
pub(crate) fn hour_of_ts(ts: i64) -> i64 {
    ((ts + local_utc_offset_seconds()).div_euclid(3600)).rem_euclid(24)
}

/// 今日按键数，并把**这一问没答上来的原因**一起交回（`None` = 读全了）。
///
/// 原先是 `query_day_total(..).unwrap_or(0)`：打不开、坏页、表问不出来、查询失败
/// 与"今天真的没有输入"共用同一个 0。这是面板与悬浮窗的头号数字，读失败必须说出口
/// —— 与同文件其它读数同一口径（三态），不许把"读不出来"印成"今天没打字"。
pub fn get_today_count(writer: Option<&crate::db::DbWriter>) -> (i64, Option<String>) {
    if let Some(w) = writer {
        // 写线程缓存含未落库增量，且读失败在它那一侧已经由落库路径负责说话
        return (w.today_count_for_display() as i64, None);
    }
    query_today_count_checked()
}

/// 查当前年度库的今日总数；三态：读到了 / 没有这张表 / 读不出来。
fn query_today_count_checked() -> (i64, Option<String>) {
    let year = paths::current_year();
    let dk = day_key_of_date(Local::now().date_naive());
    let path = paths::year_db_path(year);
    let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<i64> {
        match connection::table_presence_cached(conn, "daily_counts") {
            // 没有这张表＝这个库还没有任何统计（首启 / 刚建库）：0 是答案，不是失败
            connection::Presence::No => YearRead::NoTable,
            connection::Presence::Unreadable(why) => YearRead::Unreadable(why),
            connection::Presence::Yes => match conn.query_row(
                "SELECT COALESCE(SUM(count), 0) FROM daily_counts WHERE date_key = ?1",
                [dk],
                |r| r.get::<_, i64>(0),
            ) {
                Ok(v) => YearRead::Read(v),
                Err(e) => YearRead::Unreadable(format!("查询失败: {e}")),
            },
        }
    });
    let shape = |why: String| format!("{year} 年库今日计数读不出来: {why}");
    match got {
        Ok(YearRead::Read(v)) => (v, None),
        Ok(YearRead::NoTable) => (0, None),
        Ok(YearRead::Unreadable(why)) => (0, Some(shape(why))),
        Err(why) => (0, Some(shape(why))),
    }
}

/// 「含今天共 `days` 天」这个窗口会碰到哪些年份（起点 = 今天 - (days-1)）。
///
/// 抽出来是为了能用一个**指定的今天**把跨年头那天钉住（生产那条 `query_years` 读的是
/// `Local::now()`，用例造不出 1 月 1 日）。旧写法起点减 `days`，每年 1 月 1 日（N=1）
/// 都会把上一年拉进清单。
fn years_span(today: chrono::NaiveDate, days: i64) -> Vec<i32> {
    let sanitized = clamp_query_days(days);
    let start = date_minus_days(today, sanitized - 1)
        .unwrap_or_else(|| today - Days::new((MAX_QUERY_DAYS - 1) as u64));
    (start.year()..=today.year()).collect()
}

/// 根据查询范围确定年份列表，并把**清单本身没问出来**的原因一起交回。
///
/// 第二个值只在"总计"那一档出现：有限窗口不需要年度清单（按日期跨度逐年过三态闸），
/// 而"总计"离开清单就不知道该读哪几年，此时只读当年并把缺口说出来 —— 旧写法走
/// [`available_years`]（read_dir 失败折成空表），于是整段历史被念成 0 且 `unreadable`
/// 是空的，与"真的没有任何数据"一模一样。
fn query_years(
    days: Option<i64>,
    target_date: Option<chrono::NaiveDate>,
    label: &str,
) -> (Vec<i32>, Option<String>) {
    if let Some(d) = target_date {
        return (vec![d.year()], None);
    }
    let now = Local::now();
    let listed = try_available_years();
    match days {
        None => match listed {
            Ok(years) => (years, None),
            Err(e) => (
                vec![now.year()],
                Some(format!(
                    "{} 年库{label}读不出来: 数据目录里的年度库列不出来（{e}）—— 这一趟只读了当年",
                    now.year()
                )),
            ),
        },
        Some(d) => {
            let span = years_span(now.date_naive(), d);
            match listed {
                Ok(available) => {
                    let set: std::collections::HashSet<i32> = available.into_iter().collect();
                    let filtered: Vec<i32> = span.into_iter().filter(|y| set.contains(y)).collect();
                    if filtered.is_empty() {
                        (vec![now.year()], None)
                    } else {
                        (filtered, None)
                    }
                }
                // 清单问不出来不影响有限窗口：照日期跨度逐年过三态闸，每一年各自给答案。
                Err(_) => (span, None),
            }
        }
    }
}

/// 周期天数 → `[起始, 结束]` date_key（含当天、不含未来）。None 表示不限。
fn period_day_keys(days: Option<i64>) -> Option<[i64; 2]> {
    days.map(|d| {
        let today = day_key_of_date(Local::now().date_naive());
        [today - clamp_query_days(d) + 1, today]
    })
}

/// 查询统计：返回 (总数, {键名: 次数})。
///
/// ⚠ 这条二元组口子**分不出**"读不出来"与"没有数据"（它把 `unreadable` 丢掉了）：
/// 面板与导出请走 [`stats_totals`] / [`app_stats_totals`] / [`device_totals`]。
/// 留着它是因为 Lua 宿主那一格统计按 `(总数, 榜)` 用：现量（2026-10-29）生产端只有
/// `plugins/host.rs` 的"0 与非 0"两臂，CLI 早改走 [`stats_totals`]。
pub fn get_stats(days: Option<i64>, year: Option<i32>) -> (i64, HashMap<String, i64>) {
    let totals = stats_totals(days, year);
    (totals.total, totals.rows)
}

/// 查询指定日期统计。⚠ 同 [`get_stats`]：交回的是下界，说不出"没读全"。
pub fn get_stats_by_date(target_date: chrono::NaiveDate) -> (i64, HashMap<String, i64>) {
    let totals = stats_totals_on(target_date);
    (totals.total, totals.rows)
}

/// 一个年度库在这一趟读数里的结局。口径同 `YearMaxDay`（本文件上面那个每库读手）：
/// "打不开/查询失败"、"库里没这张表"、"读到了"是三件事，折成两件就会说谎。
enum YearRead<T> {
    /// 读到了（`T` 由各域决定形状）
    Read(T),
    /// 库里没有这张表：真没有可汇总的数据，按 0 计是对的
    NoTable,
    /// 这一问没有答案（表在而读不出来、或 SUM/查询失败）：不能按 0 计
    Unreadable(String),
}

/// 一个窗口内的排行读数（总次数/总秒数 + 榜单）连同**这次有没有读全**。
///
/// 立它的形状照 [`AlltimeMaxDay`]：`unreadable` 非空就是"结果不完整"的信号，
/// 面板与导出必须把它说出来，而不是把一份下界念成"今日 0 次、排行榜为空"。
#[derive(Debug, Clone, Default)]
pub struct RankTotals {
    /// 读到的那些年度库之和。`unreadable` 非空时它只是**下界**。
    pub total: i64,
    /// 读到的那些榜行（跨年已按名字合并；降序与截断由调用方负责）。
    pub rows: HashMap<String, i64>,
    /// 这一轮没答上来的年度库，每项形如「N 年库<域>读不出来: 原因」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// 逐年度库取排行读数并合并；`label` 只用于把 gap 说到"是哪个域的哪一年"。
fn gather_rank_totals(
    years: &[i32],
    label: &str,
    cond: &str,
    params: &[i64],
    query: impl Fn(&Connection, &str, &[i64]) -> YearRead<(i64, HashMap<String, i64>)>,
) -> RankTotals {
    let mut out = RankTotals::default();
    for year in years.iter().copied() {
        let path = paths::year_db_path(year);
        // 先过那道"在不在"的三态闸：没有库是答案，说不出才要出声
        match gate_year(year, &path, label) {
            YearGate::SkipAbsent => continue,
            YearGate::CannotTell(why) => {
                out.unreadable
                    .push(format!("{year} 年库{label}读不出来: {why}"));
                continue;
            }
            YearGate::Read => {}
        }
        let got = connection::with_ro_conn_why(&path, |conn| query(conn, cond, params));
        match got {
            Err(why) => out
                .unreadable
                .push(format!("{year} 年库{label}读不出来: {why}")),
            Ok(YearRead::Unreadable(why)) => out
                .unreadable
                .push(format!("{year} 年库{label}读不出来: {why}")),
            // 没有这张表 = 这一年确实没有可汇总的数据；安静按 0 计
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read((total, rows))) => {
                out.total += total;
                for (k, v) in rows {
                    *out.rows.entry(k).or_insert(0) += v;
                }
            }
        }
    }
    out
}

/// 逐年开库之前的那一道"在不在"之问（三处读数共用：榜、设备、时间窗口）。
///
/// 为什么单独成一个判据而不是各写一份：**那一年根本没有库**（首启那年、整年没记录、
/// 历史那年已归档清掉）是一个正确答案，不是"读不出来"；把它说成读不出来，周报逐日问
/// 2020 年时会拒绝生成一份本来正常的文件（本轮现量过一次，另一头则由面板念 0 过一次）。
/// 而"说不出在不在"又不许折回"没有"。三个结局必须是三条不同的路，`bool` 只能给两条。
/// 这一臂现量走得到的一种形状：这个名字是个解析不出目标的重解析点（自指／成环的目录
/// junction），stat 报 os error 1921 ⇒ 有用例端到端守着；按错误码钉的还有 5（拒绝访问）
/// 与 267。反过来，"父那一格是普通文件"、"UNC 上的共享不存在"、"盘符根本不存在"本机
/// 都报 `NotFound` ⇒ 走的是「确认没有」，别以为这道闸把它们也拦住了（那两条边界写在
/// `year_db_presence` 的文档上）。
enum YearGate {
    /// 确认在：照常开库去读
    Read,
    /// 确认没有这个文件：安静跳过，这一年按 0 计
    SkipAbsent,
    /// 说不出在不在：把原因交出去（调用方按自己的域名拼成 gap）
    CannotTell(String),
}

fn gate_year(year: i32, path: &std::path::Path, label: &str) -> YearGate {
    match year_db_presence(path) {
        Ok(false) => YearGate::SkipAbsent,
        Ok(true) => YearGate::Read,
        Err(e) => {
            tracing::error!(
                "说不出 {year} 年的库在不在（{}）：{e} —— 这一年不进{label}的读数，\
                 但那不是「那一年没有数据」",
                path.display()
            );
            YearGate::CannotTell(format!("说不出这一年的库在不在: {e}"))
        }
    }
}

/// 按键统计的读数（含"这一轮有没有读全"）。
pub fn stats_totals(days: Option<i64>, year: Option<i32>) -> RankTotals {
    let (years, list_gap) = match year {
        Some(y) => (vec![y], None),
        None => query_years(days, None, DOMAIN_KEYS),
    };
    let bounds = period_day_keys(days);
    let params = bounds.as_ref().map_or(&[][..], |range| range.as_slice());
    let cond = if bounds.is_some() {
        "date_key >= ?1 AND date_key <= ?2"
    } else {
        ""
    };
    let mut out = gather_rank_totals(&years, DOMAIN_KEYS, cond, params, |conn, cond, params| {
        query_stats_in_conn(conn, cond, params, true)
    });
    if let Some(g) = list_gap {
        out.unreadable.push(g);
    }
    out
}

/// 某一天的按键统计读数。
pub fn stats_totals_on(target_date: chrono::NaiveDate) -> RankTotals {
    let dk = day_key_of_date(target_date);
    gather_rank_totals(
        &[target_date.year()],
        DOMAIN_KEYS,
        "date_key = ?1",
        &[dk],
        |conn, cond, params| query_stats_in_conn(conn, cond, params, false),
    )
}

/// 单库统计公共实现：`daily_counts` 求总数 + `key_counts` 按键聚合。
///
/// `cond` 为日期条件片段（如 "date_key >= ?1"），空串表示全表；`param` 与 `cond`
/// 配套（None = 无参数）。`group=true` 时键聚合用 SUM+GROUP BY（多日窗口需合并），
/// false 时单日内键唯一、直接取 count。
/// 三种结局分开：旧写法先 `table_exists` 折一次、`SUM` 再 `unwrap_or(0)` 折一次，
/// 于是"库损坏那一刻读不出来"与"这一年没数据"交回同一个 `None` ⇒ 上层念成 0。
///
/// ⚠ 取行要用 `collect::<Result<Vec<_>, _>>()`，不许回到旧写法 `rows.flatten()`：
/// `Result` 自身是 `IntoIterator`，flatten 会丢掉那一次错误、只交出坏点之前的行 ⇒
/// "读到第 N 页库坏了"被念成"榜就 N−1 行，读全了"。这条用例是
/// `a_rank_reading_separates_cannot_read_from_no_data` 的第四条腿（库头合法、页坏）。
fn query_stats_in_conn(
    conn: &rusqlite::Connection,
    cond: &str,
    params: &[i64],
    group: bool,
) -> YearRead<(i64, HashMap<String, i64>)> {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let where_clause = if cond.is_empty() {
        String::new()
    } else {
        format!(" WHERE {cond}")
    };
    let summed = conn.query_row(
        &format!("SELECT COALESCE(SUM(count), 0) FROM daily_counts{where_clause}"),
        rusqlite::params_from_iter(params.iter()),
        |r| r.get::<_, i64>(0),
    );
    let total: i64 = match summed {
        Ok(v) => v,
        Err(e) => {
            return YearRead::Unreadable(format!("汇总这一窗口的次数时读不出来: {e}"));
        }
    };
    let (agg, group_clause, order) = if group {
        (
            "SUM(count) as cnt",
            " GROUP BY key_name",
            "ORDER BY cnt DESC",
        )
    } else {
        ("count", "", "ORDER BY count DESC")
    };
    let sql = format!("SELECT key_name, {agg} FROM key_counts{where_clause}{group_clause} {order}");
    let map: HashMap<String, i64> = {
        let mapper = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?));
        let rows = match conn.prepare(&sql) {
            // 迭代器每一项都是 Result：库读到一半坏了、还是某行取值失败，都出在这里。
            // collect 让它们都变成 Err；旧写法 flatten() 会把第一项错误之后的一切当"读完了"。
            Ok(mut stmt) => stmt
                .query_map(rusqlite::params_from_iter(params.iter()), mapper)
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
            Err(e) => Err(e),
        };
        match rows {
            Ok(list) => list.into_iter().collect(),
            Err(e) => {
                tracing::error!("key_counts 查询失败 ({sql}): {e}");
                return YearRead::Unreadable(format!("键名榜读不出来: {e}"));
            }
        }
    };
    YearRead::Read((total, map))
}

/// 全历史「最高单日」（跨年度库）连同**这次有没有读全**。
///
/// 这里刻意**不**算全历史总次数：屏上那一格「总计」念的是当前周期的
/// `stats_totals(...).total + pending`（`desktop-native/src/data.rs:528`），
/// 与这一趟无关。旧形状每拍多带一条 `SELECT SUM(count) FROM daily_counts` 走全部年度库，
/// 而它交回的 `total` 生产侧一个读者都没有（只有三条用例读它）——
/// 现量见 `crates/core/tests/perf_probe.rs` 的「每一臂自己几条语句」：那一趟每拍占
/// 「每库 1 条」，今日档 2 条、总计档 2 条，都是白算的。
/// 全历史次数这条口径仍由 [`get_stats`]／[`stats_totals`]（`days = None`）守着，
/// `aggregation_test.rs` 与 `real_data.rs` 都还在比它。
#[derive(Debug, Clone)]
pub struct AlltimeMaxDay {
    /// 读到的那些年度库里的最高单日（`YYYY-MM-DD`, 次数）。
    ///
    /// `unreadable` 非空时它只是**已读那几年的最大值**：某一年没答上来，它可能正握着
    /// 真正的那一天 —— 调用方据此不能把"少了一年"念成"纪录就是这个"。
    pub max_day: Option<(String, i64)>,
    /// 读到的那些年度库里 `daily_counts` **记到过次数**（count > 0）的天数，
    /// 也就是「总计」那一档「日均」的分母。
    ///
    /// 与 `max_day` 同一趟、同一个每库读手交回来，所以分子（全历史次数）与这个分母点到的
    /// 库是同一批；`unreadable` 非空时它同样是下界（少一年就少那一年那些天）。
    pub active_days: i64,
    /// 这一次没能读出来的年度库，每项形如「年份: 原因」。
    ///
    /// 非空就是"结果不完整"的信号：调用方（快照线程）要么把它念到屏上，
    /// 要么就别拿这份残缺值去覆盖上一份。
    pub unreadable: Vec<String>,
}

/// 单个年度库在这一趟「最高单日」遍历里的结局。
///
/// 旧写法把三件事折成同一个 `None`／`0`：打不开、没有 `daily_counts` 这张表、表在但
/// 查询失败 —— 于是「有一年完全读不出来」与「那一年本来就没数据」在结果里长得一模一样，
/// 而「最高单日」`unwrap_or` 之后还能与别的卡片拼出自相矛盾的一屏。
#[derive(Debug)]
enum YearMaxDay {
    /// 这一年读到了：`top` 是本年最高单日（表里没行时是 `None`），`days` 是本年有行的天数。
    Read { top: Option<(i64, i64)>, days: i64 },
    /// 这个库里没有 `daily_counts` 表：真的没有可汇总的数据，算"没有纪录"是对的。
    NoTable,
    /// 这一年**没有答案**（表在，但查询失败）：不能当成"这一年没纪录"。
    Unreadable(String),
}

/// 在一个年度库连接上取回这一年的最高单日，读不出来就说读不出来。
fn year_max_day_in_conn(conn: &Connection) -> YearMaxDay {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearMaxDay::NoTable,
        connection::Presence::Unreadable(why) => return YearMaxDay::Unreadable(why),
        connection::Presence::Yes => {}
    }
    // 只这一条：排 (count DESC, date_key ASC) 两个键，`daily_counts` 一年 365 行，
    // 全表扫比给 count 单列建索引划算（那条索引已实测无收益并移除，见
    // `connection::ensure_schema` 里的论证）。
    // 第三列那个标量子查询顺手把"这一年有几天记过事"带回来（「总计」那一档「日均」的
    // 分母）：它跟着同一趟、同一个库，所以每库仍然只有**一条**语句，不为多要一个数
    // 再排一次队。表里没行时 `query_row` 先拿到 `QueryReturnedNoRows`，`days` 留在 0 ——
    // 那一年确实一天都没有，按 0 计是对的。
    let mut days = 0i64;
    let top = match conn.query_row(
        "SELECT date_key, count, (SELECT COUNT(*) FROM daily_counts WHERE count > 0) \
         FROM daily_counts ORDER BY count DESC, date_key ASC LIMIT 1",
        [],
        |r| {
            days = r.get::<_, i64>(2)?;
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        },
    ) {
        Ok(v) => Some(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => {
            return YearMaxDay::Unreadable(format!("找这一年的最高单日时读不出来: {e}"));
        }
    };
    YearMaxDay::Read { top, days }
}

/// 全历史「最高单日」（跨年度库）。
///
/// ⚠ 这里**没有**缓存，也**没有**注释曾经承诺的那份失效条件：本函数每次调用都无条件
/// 重扫一遍全部年度库（`available_years()` 那份 30 秒缓存只缓存"有哪几年"，不缓存结果）。
/// 旧注释写的「与「总计」卡片共用同一份失效条件（强制刷新 / 跨天 / 今日新增达阈值）」
/// 「这一趟的产出会被统计线程当作全历史基线缓存」在本仓都不成立 ——
/// 快照线程每拍调它（`desktop-native/src/data.rs` 的 `load()`），一句也没有兑现过。
/// 要不要真上一份缓存是另一件事：那要先把"今日恰好破纪录的那一拍必须跟上"钉成判据，
/// 已登记待用户点，不在本轮。
///
/// 返回里带 `unreadable`：某一年打不开或读不出来时，那个"最大值"只是**已读那几年的**
/// 最大值，必须让调用方看得见 —— 静默按"这一年没纪录"计入，屏上念的就不可能是真纪录。
pub fn get_alltime_max_day() -> AlltimeMaxDay {
    let mut best: Option<(i64, i64)> = None; // (date_key, count)
    let mut active_days: i64 = 0;
    let mut unreadable: Vec<String> = Vec::new();
    // 名单**本身**问不出来的时候不能折成"库里没历史"：`available_years()` 在 `read_dir`
    // 失败时交回空列表 ⇒ 下面这个循环一次都不跑 ⇒ `unreadable` 是空的，而本函数的文档写的
    // 正是「`unreadable` 非空才是结果不完整的信号」。于是屏上「最高单日」念「—」、「日均」
    // 的分母念 0，与"这台机器从没记过东西"长得一模一样 —— 同一个形状在自愈
    // (`heal_daily_consistency`) 与三个破坏性命令里都已经改成走 `try_available_years()`。
    let years = match try_available_years() {
        Ok(years) => years,
        Err(e) => {
            let why = format!("年度库列不出来: {e}");
            tracing::error!("全历史最高单日这一趟没能开始：{why}");
            return AlltimeMaxDay {
                max_day: None,
                active_days: 0,
                unreadable: vec![why],
            };
        }
    };
    for year in years {
        let path = paths::year_db_path(year);
        // `with_ro_conn` 返回 `None` 只可能是「连接没拿到」（打开失败已在连接层记过 error），
        // 拿到连接之后的结局由下面那个每库读手自己分臂 —— 两者原先被同一个
        // `.flatten()` 折成"这一年没数据"。
        let arm = connection::with_ro_conn(&path, year_max_day_in_conn);
        match arm {
            Some(YearMaxDay::Read { top, days }) => {
                active_days += days.max(0);
                if let Some((dk, c)) = top {
                    if best.is_none_or(|(_, bc)| c > bc) {
                        best = Some((dk, c));
                    }
                }
            }
            Some(YearMaxDay::NoTable) => {}
            Some(YearMaxDay::Unreadable(why)) => unreadable.push(format!("{year}: {why}")),
            None => unreadable.push(format!("{year}: 只读连接打不开（原因见上一行 error 日志）")),
        }
    }
    if !unreadable.is_empty() {
        tracing::warn!(
            "全历史「最高单日」不完整：{} 个年度库这次没读出来（{}），已读部分里的最大值: {:?}",
            unreadable.len(),
            unreadable.join("；"),
            best
        );
    }
    let max_day =
        best.and_then(|(dk, c)| day_key_to_date(dk).map(|d| (d.format("%Y-%m-%d").to_string(), c)));
    AlltimeMaxDay {
        max_day,
        active_days,
        unreadable,
    }
}

/// 每日趋势读数（含"这一轮没读全"）。`series` 在读不全时只是**下界**：
/// 没读出来的那一年，它那些天挂在 0 上。
#[derive(Debug, Clone, Default)]
pub struct DailyTotals {
    pub series: Vec<(String, i64)>,
    /// 每项形如「N 年库每日趋势读不出来: 原因」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// `daily_counts` 里那一趟窗口要读的那一列。
///
/// 只有两个取值，且刻意不做成"任意列名"的字符串参数：让调用方能传列名等于把 SQL 拼接
/// 开口留给外部数据，而这两列是产品自己要读的全部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DailyField {
    /// 按键次数（图与打卡条今天读的就是这一列）
    Count,
    /// 活跃秒数（看板的「活跃时长」读这一列；它**包含**没采到前台应用的那段，
    /// 与按应用秒数算出来的那一格不是同一个数，见方案里指标口径的第 3 条边界规则）
    Seconds,
}

/// 所选窗口内每小时合计的读数（长度 24）。同样：读不全时只是下界。
#[derive(Debug, Clone, Default)]
pub struct HourlyTotals {
    pub hours: Vec<i64>,
    pub unreadable: Vec<String>,
}

/// 窗口内 `(第一列, 第二列)` 两段查询只差 SQL 一句，取行的错误处理完全一样：
/// 收成一个函数，免得一处补了另一处漏（这一轮之前两处都在 `rows.flatten()` 上把坏页折掉）。
fn read_pairs(
    conn: &Connection,
    sql: &str,
    start_dk: i64,
    end_dk: i64,
    why: &str,
) -> YearRead<Vec<(i64, i64)>> {
    let mapper = |r: &rusqlite::Row<'_>| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?));
    // `query_map` 借的是 `stmt`，所以这一步不能写成 `prepare(..).and_then(..)`（那要
    // 把借用带出闭包）；prepare 的错误与取行的错误在下面汇成同一个出口。
    let rows = match conn.prepare(sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params![start_dk, end_dk], mapper)
            .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
        Err(e) => Err(e),
    };
    match rows {
        Ok(list) => YearRead::Read(list),
        Err(e) => {
            tracing::error!("{why}（{sql}）: {e}");
            YearRead::Unreadable(format!("{why}: {e}"))
        }
    }
}

/// 单库读窗口内的每日计数 `(date_key, count)`；三种结局分开（理由同 [`query_stats_in_conn`]）。
fn query_daily_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    read_pairs(
        conn,
        "SELECT date_key, count FROM daily_counts WHERE date_key >= ?1 AND date_key <= ?2",
        start_dk,
        end_dk,
        "每日计数读不出来",
    )
}

/// 单库读窗口内的每小时合计 `(hour, SUM(count))`。
fn query_hourly_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "hourly_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    read_pairs(
        conn,
        "SELECT hour, SUM(count) FROM hourly_counts \
         WHERE date_key >= ?1 AND date_key <= ?2 GROUP BY hour",
        start_dk,
        end_dk,
        "每小时计数读不出来",
    )
}

/// 单库读窗口内的每日活跃秒数 `(date_key, seconds)`。
///
/// 与 [`query_daily_window_in_conn`] 同一张表、同一个窗口、同一套三态，只是取另一列。
/// 这一列此前**没有任何窗口读者**：`daily_counts.seconds` 只在迁移与写侧的单日聚合里出现过，
/// 所以看板的「活跃时长」要么按应用秒数念（那是另一个口径：不含"没采到前台应用的时间"），
/// 要么新加这一条 —— 文档定的口径是 `daily_counts` 的 `seconds` 合计，就按它读。
fn query_daily_seconds_window_in_conn(
    conn: &Connection,
    start_dk: i64,
    end_dk: i64,
) -> YearRead<Vec<(i64, i64)>> {
    match connection::table_presence_cached(conn, "daily_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    read_pairs(
        conn,
        "SELECT date_key, seconds FROM daily_counts WHERE date_key >= ?1 AND date_key <= ?2",
        start_dk,
        end_dk,
        "每日活跃秒数读不出来",
    )
}

/// 一趟窗口读回来的行：`(date_key, 次数)` 序列。
type WindowRows = Vec<(i64, i64)>;
/// 一趟窗口读回来的缺读：`(哪一年, 那句点名的话)`。
///
/// 年份这一格不是装饰：[`read_daily_pair`] 要把一趟宽窗口的读数分给两段窗口，
/// 分头的依据就是"这一年属不属于那一段"。若交回来的只是一串句子，它就得回头去切
/// `{年} 年库…` 那个前缀 —— 同一件事第二把尺子（面板那边已经切过一次了）。
type WindowGaps = Vec<(i32, String)>;

/// 逐年度库把窗口内的行读回来。`label` 只用于把 gap 说到"是哪个域的哪一年"。
///
/// 这一支以前有四道各自为政的折：`year_db_presence` 说不出在不在只留一行日志、
/// `with_ro_conn` 把"打不开"折成 `None`（连那句日志都不给调用方）、`table_exists` 把
/// "问不出有没有这张表"折成"没有"、`rows.flatten()` 把"读到一半坏页"折成"到这儿为止"。
/// 四道现在都落到 `unreadable`，交回的行只是**已读部分**。
///
/// ⚠ 交回的缺读带**年份整数**，不只带那句拼好的话：调用方里有一位要把一段宽窗口的
/// 缺读分给两个窄窗口（[`read_daily_pair`]），那必须按"哪一年"筛。若让它回头去切
/// `{年} 年库…` 那句字符串，同一件事就又有第二把尺子（面板那边已经切过一次了）。
fn read_window_years(
    label: &str,
    years: &[i32],
    start_dk: i64,
    end_dk: i64,
    query: impl Fn(&Connection, i64, i64) -> YearRead<Vec<(i64, i64)>>,
) -> (WindowRows, WindowGaps) {
    let mut pairs: WindowRows = Vec::new();
    let mut gaps: WindowGaps = Vec::new();
    for y in years.iter().copied() {
        let path = paths::year_db_path(y);
        match gate_year(y, &path, label) {
            // 没有这一年的库文件是**正常答案**（那年没数据、或全新安装）：安静跳过，
            // 那些天留在初始化好的 0 上。
            YearGate::SkipAbsent => continue,
            YearGate::CannotTell(why) => {
                gaps.push((y, format!("{y} 年库{label}读不出来: {why}")));
                continue;
            }
            YearGate::Read => {}
        }
        match connection::with_ro_conn_why(&path, |conn| query(conn, start_dk, end_dk)) {
            Err(why) => gaps.push((y, format!("{y} 年库{label}读不出来: {why}"))),
            Ok(YearRead::Unreadable(why)) => {
                gaps.push((y, format!("{y} 年库{label}读不出来: {why}")))
            }
            // 没有这张表 = 这一年确实没有可汇总的数据；安静按 0 计
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(v)) => pairs.extend(v),
        }
    }
    (pairs, gaps)
}

/// 一次库上的读，交出**两段**每日序列：窄的那段与宽的那段（宽 ⊇ 窄）。
///
/// 为什么是一段读两段用：快照线程那一拍原来为每日趋势与"打卡条"各扫一遍
/// `daily_counts` —— 一道 `chart_window_days`（最多 30 天）、一道 `GOAL_LOOKBACK_DAYS`
/// （370 天）。宽的那段把窄的整个盖住，同一天在两段里必然同值，问两遍就是白问。
///
/// ⚠ 缺读按**各自窗口的年份清单**分头交回，不许把宽窗口点到的坏年份原样塞给窄的那段：
/// 图上只画了 2026 年那些天，面板却说"2025 年库每日趋势读不出来"，那是把不相干的一年
/// 算在这张图头上 —— 数字没错，指控错了人。两份年份清单都出自
/// [`window_start_and_years`] 同一把尺子，所以"窄窗口的年份 ⊆ 宽窗口的年份"是构造保证的，
/// 不是从切出来的日期反推的。
fn read_daily_pair(
    small_days: i64,
    wide_days: i64,
    year: Option<i32>,
) -> (DailyTotals, DailyTotals) {
    read_daily_pair_of(small_days, wide_days, year, DailyField::Count)
}

/// [`read_daily_pair`] 的全部机制，唯一区别是取 `daily_counts` 的哪一列。
///
/// 窗口算术、补零、缺读点名只有一份实现：第二列（活跃秒数）走的是同一段日期的同一批
/// 年度库，各写一遍就是"同一天在两个读数里可能是两个答案"的起点。
fn read_daily_pair_of(
    small_days: i64,
    wide_days: i64,
    year: Option<i32>,
    field: DailyField,
) -> (DailyTotals, DailyTotals) {
    let today = Local::now().date_naive();
    let small_days = clamp_query_days(small_days);
    // 宽的一段至少要把窄的盖住，否则"从一趟里切两段"这个前提就不成立了
    let wide_days = clamp_query_days(wide_days).max(small_days);
    let (start, years_to_query) = window_start_and_years(today, wide_days, year);
    let start_dk = day_key_of_date(start);
    let end_dk = day_key_of_date(today);

    // 初始化宽窗口里所有日期为 0（`day_key` 是连续的"历元第几天"，所以 +i 就是 +i 天）
    let mut daily_map: HashMap<i64, i64> = HashMap::new();
    for i in 0..wide_days {
        daily_map.insert(start_dk + i, 0);
    }

    let (pairs, gaps) = match field {
        DailyField::Count => read_window_years(
            DOMAIN_DAILY,
            &years_to_query,
            start_dk,
            end_dk,
            query_daily_window_in_conn,
        ),
        DailyField::Seconds => read_window_years(
            DOMAIN_DAILY,
            &years_to_query,
            start_dk,
            end_dk,
            query_daily_seconds_window_in_conn,
        ),
    };
    for (dk, c) in pairs {
        if let Some(e) = daily_map.get_mut(&dk) {
            *e += c;
        }
    }

    let small_start_dk = end_dk - small_days + 1;
    let small_years: std::collections::HashSet<i32> =
        window_start_and_years(today, small_days, year)
            .1
            .into_iter()
            .collect();
    let mut small_series: Vec<(String, i64)> = Vec::with_capacity(small_days as usize);
    let mut wide_series: Vec<(String, i64)> = Vec::with_capacity(daily_map.len());
    for (dk, c) in daily_map {
        if let Some(d) = day_key_to_date(dk) {
            let row = (d.format("%Y-%m-%d").to_string(), c);
            if dk >= small_start_dk {
                small_series.push(row.clone());
            }
            wide_series.push(row);
        }
    }
    small_series.sort();
    wide_series.sort();
    (
        DailyTotals {
            series: small_series,
            unreadable: gaps
                .iter()
                .filter(|(y, _)| small_years.contains(y))
                .map(|(_, s)| s.clone())
                .collect(),
        },
        DailyTotals {
            series: wide_series,
            unreadable: gaps.into_iter().map(|(_, s)| s).collect(),
        },
    )
}

/// 查询最近 N 天每日按键数：[(YYYY-MM-DD, 次数)]，含"这一轮没读全"。
pub fn daily_counts_totals(days: i64, year: Option<i32>) -> DailyTotals {
    // 单窗口出口 = 两段同宽。窗口算术、补零、缺读点名都住在 `read_daily_pair`，
    // 这里不再自己走一遍（那正是"同一件事两份答案"当年长出来的地方）。
    read_daily_pair(days, days, year).0
}

/// 一趟查回快照线程那一拍要的两段每日序列：给图的 `chart_days`，与给打卡条的
/// `lookback_days`（打卡那条要用宽的那段；它的缺读**不进**图的那句点名，理由见
/// 本文件上面的 `read_daily_pair`）。
pub fn daily_counts_windows(chart_days: i64, lookback_days: i64) -> (DailyTotals, DailyTotals) {
    read_daily_pair(chart_days, lookback_days, None)
}

/// 查询最近 N 天每日按键数：返回 [(YYYY-MM-DD, 次数)]。
///
/// ⚠ 数组交不回"这一轮有没有读全"；面板与导出请走 [`daily_counts_totals`]。
/// 留给 Lua 宿主、打卡条那条（它上面另有 `check_daily_counts_readable` 那道闸）与 CLI。
pub fn get_daily_counts(days: i64, year: Option<i32>) -> Vec<(String, i64)> {
    daily_counts_totals(days, year).series
}

/// 顶部周期 → 该数几天。`-1` 今日 / `0` 总计 / 正整数 = 近 N 天 / 其余退回 7 天。
///
/// 尺子放在 core 是因为同一件事有三处在问：界面的趋势/小时/星期三张图、导出报告里那
/// 三段"时间切面"、以及 `focusflow-cli --hours`。各写一份就会出现"同一份库、
/// 屏幕上说是近 30 天、命令行里说是全部历史"。
///
/// `0`（「总计」）刻意是 30 而不是 `MAX_QUERY_DAYS`：图横跨全部历史就画不成（一天一根柱，
/// 几年下来几百根挤在一张卡上），而这三张切面各自数的是哪一段由调用方在屏上自己念出来
/// （`desktop-native/src/data.rs` 的 `window_text`，「总计」那一档念「近 30 天」）。
/// ⚠ 这一把尺子**不再**是卡片那句「日均」的分母：那一格在「总计」档吃的是全历史里记到过
/// 次数的天数（[`get_alltime_max_day`] 的 `active_days`）。旧注释写的"与卡片同一个分母"
/// 在 2026-10-29 那一笔之后就不成立了 —— 分子是整个周期，分母却按图上这一段数，
/// 「总计」那一档的日均因此被抬了十几倍，那才是先要修的地方。
pub fn chart_window_days(period: i64) -> i64 {
    match period {
        -1 => 1,
        0 => 30,
        n if n > 0 => n,
        _ => 7,
    }
}

/// 最近 N 天每日活跃秒数：[(YYYY-MM-DD, 秒)]，含"这一轮没读全"。
///
/// 与 [`daily_counts_totals`] 是同一趟窗口机制的另一列（都走 `read_daily_pair_of`），
/// 所以同一天在两列里的日期串、补零、缺读点名的口径完全一致。
/// 这一列是看板「活跃时长」的出处；它**含**没采到前台应用的那段时间，
/// 因此一定 ≥ 按应用秒数加总的排行那一格，两条读数不该互相校对。
pub fn daily_seconds_totals(days: i64, year: Option<i32>) -> DailyTotals {
    read_daily_pair_of(days, days, year, DailyField::Seconds).0
}

/// 看板那一页的时间范围（方案 3.2：固定这三档，只允许切范围，不做自定义看板）。
///
/// 缺省 `Week`（14 节第 3 项按默认执行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashRange {
    Today,
    Week,
    Month,
}

/// 默认「本周」（方案 14 节第 3 项按默认执行）。`ViewState` 那一类"一屏交互状态"
/// 要能 `Default`，它带的就是这一档 —— 缺省写在类型上，页面那边就不用各写一个初值。
impl Default for DashRange {
    fn default() -> Self {
        Self::Week
    }
}

impl DashRange {
    /// 页签上那两个字。
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Week => "本周",
            Self::Month => "本月",
        }
    }

    /// 这一档**含今天**一共几天，也就是既有窗口读数要的 `days` 参数。
    ///
    /// 为什么不新开一条 `(start, end)` 区间查询：整个查询层只认"从今天往前 N 天"或"某一天"
    /// （窗口那一段见 `read_window_years`），而日历范围的上界永远是今天 —— 本周/本月
    /// 恰好就等价于"含今天的 N 天"。另开一条区间 API 等于给同一件事第二把尺子，
    /// 而后头的补零、跨年合并、缺读点名都要再走一遍。
    ///
    /// `today` 是**参数**而不是内部取时钟：跨月那一拍（1 号）、跨年那一周、周一与周日
    /// 这两端都得能在用例里造出来，否则这条规则只能等日历自己走到那天才验得到。
    /// 周起点是周一（与 `aggregate_weekday` 那一把尺子同源：它的 0 就是周一），
    /// 周六周日不跳过（14 节第 2 项已确认）。
    pub fn days_including_today(self, today: chrono::NaiveDate) -> i64 {
        use chrono::Datelike;
        match self {
            Self::Today => 1,
            Self::Week => today.weekday().num_days_from_monday() as i64 + 1,
            Self::Month => today.day() as i64,
        }
    }
}

/// 指定日期每小时按键数（长度 24），含"这一轮没读全"。
///
/// 与 [`hourly_window_totals`] 是两件事：那一问跟着顶部周期把窗口内每天加总，这一问只看
/// 某一天几点多几点少。
///
/// ⚠ 现量（2026-10-29）：这一问在**生产端一个读者都没有**——唯一的引用是下面那个交数组的
/// 薄包装 [`get_hourly_stats`]，而那个包装也只剩测试与再导出在点名；周报正文里根本没有
/// 时段那一节（只有每日活跃／键鼠榜／应用／设备榜四节），Lua 宿主也没有 hourly 入口。
///
/// 这一支以前四道各自折：`with_ro_conn` 把打不开折成 `None`、`table_exists` 把问不出
/// 折成"没这张表"、`prepare`/`query_map` 的错误只写日志、取行用 `rows.flatten()`
/// 把"读到坏页"折成"就这几个小时有记录"。四道的结局都是 24 个 0 —— 于是周报把一份
/// 读不动的历史印成"这一周夜里什么都没发生"。
pub fn hourly_stats_totals(target_date: Option<chrono::NaiveDate>) -> HourlyTotals {
    let d = target_date.unwrap_or_else(|| Local::now().date_naive());
    let dk = day_key_of_date(d);
    let year = d.year();
    let path = paths::year_db_path(year);
    let gap_of = |why: String| format!("{year} 年库{DOMAIN_DAY_HOURS}读不出来: {why}");
    // 先过那道"在不在"的三态闸：没有这一年的库是答案（安静 24 个 0），
    // 说不出才要出声 —— 少了这一步，周报会把"没有 2020 年的库"讲成一份拒绝。
    let mut unreadable: Vec<String> = Vec::new();
    match gate_year(year, &path, DOMAIN_DAY_HOURS) {
        YearGate::SkipAbsent => {
            return HourlyTotals {
                hours: vec![0i64; 24],
                unreadable,
            }
        }
        YearGate::CannotTell(why) => {
            unreadable.push(gap_of(why));
            return HourlyTotals {
                hours: vec![0i64; 24],
                unreadable,
            };
        }
        YearGate::Read => {}
    }
    let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(i64, i64)>> {
        match connection::table_presence_cached(conn, "hourly_counts") {
            connection::Presence::No => return YearRead::NoTable,
            connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
            connection::Presence::Yes => {}
        }
        let rows = match conn.prepare("SELECT hour, count FROM hourly_counts WHERE date_key = ?1") {
            Ok(mut stmt) => stmt
                .query_map([dk], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
            Err(e) => Err(e),
        };
        match rows {
            Ok(list) => YearRead::Read(list),
            Err(e) => {
                tracing::error!("小时分布查询失败（{year} 年库）: {e}");
                YearRead::Unreadable(format!("{DOMAIN_DAY_HOURS}读不出来: {e}"))
            }
        }
    });
    let mut hours = vec![0i64; 24];
    match got {
        Err(why) => unreadable.push(gap_of(why)),
        Ok(YearRead::Unreadable(why)) => unreadable.push(gap_of(why)),
        // 没有这张表 = 那一天确实没有按小时的记录；安静交回 24 个 0
        Ok(YearRead::NoTable) => {}
        Ok(YearRead::Read(list)) => {
            for (h, c) in list {
                // 越界的小时值历史上真存过，这一问是承重的（与窗口那一问同一道闸）
                if (0..24).contains(&h) {
                    hours[h as usize] += c;
                }
            }
        }
    }
    HourlyTotals { hours, unreadable }
}

/// 查询指定日期每小时按键数（返回长度 24 的列表）。
///
/// ⚠ 同 [`get_daily_counts`]：24 个 0 说不出"那一天没记录"还是"这一年读不动"。
///
/// ⚠ 现量（2026-10-29）：生产端**没有调用方**——"只用数组的旧调用方"随旧前端一起删了，
/// 剩下的命中只有测试与 `db` 的再导出。要问每小时请走 [`hourly_window_totals`]（它交得回
/// "这一轮有没有读全"）。
pub fn get_hourly_stats(target_date: Option<chrono::NaiveDate>) -> Vec<i64> {
    hourly_stats_totals(target_date).hours
}

/// 所选窗口内每小时的合计键数（长度 24），含"这一轮没读全"。
///
/// 与 [`get_hourly_stats`]（只看某一天）不是一件事，两个都留着：周报的时段直方图问的就是
/// "那一天几点"，而分析页的每小时分布要跟顶部周期走 —— 把一头硬套成另一头，就会有一头
/// 说错话（旧写法是整页写死今日，顶部选了「近 1 年」图上的标题却还写着"今日"）。
/// ⚠ 那一天那一问（`get_hourly_stats`）现在只是它的薄包装：二元组交不回"这一轮有没有读全"。
/// 现量（2026-10-29）问这一条的只有两处——面板（`desktop-native/src/data.rs`）与 CLI
/// （`--hours`）；周报没有时段那一节，Lua 宿主也没有 hourly 入口，所以那一天那一问连同
/// 它的数组包装在生产端一个读者都没有。
///
/// 跨年份那套口径照 [`daily_counts_totals`]：某一年的库**问不出在不在**时跳过它并点名是哪一年、
/// 为什么，绝不折成"那一年每小时都是 0"。
pub fn hourly_window_totals(days: i64, year: Option<i32>) -> HourlyTotals {
    let today = Local::now().date_naive();
    let days = clamp_query_days(days);
    let (start, years_to_query) = window_start_and_years(today, days, year);
    let start_dk = day_key_of_date(start);
    let end_dk = day_key_of_date(today);
    let mut hours = vec![0i64; 24];
    let (pairs, gaps) = read_window_years(
        DOMAIN_HOURLY,
        &years_to_query,
        start_dk,
        end_dk,
        query_hourly_window_in_conn,
    );
    for (h, c) in pairs {
        // 越界的小时值历史上真存过，这一问是承重的（与 `get_hourly_stats` 同一道闸）
        if (0..24).contains(&h) {
            hours[h as usize] += c;
        }
    }
    // 每小时图只有一段窗口，用不着按年份分头交回 ⇒ 把年份这一格就地抹掉
    HourlyTotals {
        hours,
        unreadable: gaps.into_iter().map(|(_, s)| s).collect(),
    }
}

/// 查询所选窗口内每小时的合计键数（返回长度 24 的列表）。
///
/// ⚠ 同 [`get_daily_counts`]：长度 24 的数组说不出"这一轮没读全"。面板与导出走
/// [`hourly_window_totals`]。
pub fn get_hourly_totals(days: i64, year: Option<i32>) -> Vec<i64> {
    hourly_window_totals(days, year).hours
}

/// 查询前台应用使用时长公共实现：app_usage 求总秒数 + 按应用聚合。
/// `cond` 为日期条件片段，空串表示全表；三种结局分开（理由同 [`query_stats_in_conn`]）。
fn query_apps_in_conn(
    conn: &rusqlite::Connection,
    cond: &str,
    params: &[i64],
) -> YearRead<(i64, HashMap<String, i64>)> {
    match connection::table_presence_cached(conn, "app_usage") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let where_clause = if cond.is_empty() {
        String::new()
    } else {
        format!(" WHERE {cond}")
    };
    let summed = conn.query_row(
        &format!("SELECT COALESCE(SUM(seconds), 0) FROM app_usage{where_clause}"),
        rusqlite::params_from_iter(params.iter()),
        |r| r.get::<_, i64>(0),
    );
    let total: i64 = match summed {
        Ok(v) => v,
        Err(e) => {
            return YearRead::Unreadable(format!("汇总这一窗口的{DOMAIN_APPS}时读不出来: {e}"));
        }
    };
    // 必须按应用聚合后再进 HashMap：app_usage 主键是 (date_key, app_name)，
    // 同一应用跨多天有多行，裸选行 collect 会同名覆盖（只剩最后一天），总时长被吃掉一大截。
    let sql =
        format!("SELECT app_name, SUM(seconds) FROM app_usage{where_clause} GROUP BY app_name");
    let map: HashMap<String, i64> = {
        let mapper = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?));
        let rows = match conn.prepare(&sql) {
            Ok(mut stmt) => stmt
                .query_map(rusqlite::params_from_iter(params.iter()), mapper)
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
            Err(e) => Err(e),
        };
        match rows {
            Ok(list) => list.into_iter().collect(),
            Err(e) => {
                tracing::error!("app_usage 查询失败 ({sql}): {e}");
                return YearRead::Unreadable(format!("应用榜读不出来: {e}"));
            }
        }
    };
    YearRead::Read((total, map))
}

/// 查询前台应用使用时长：返回 (总秒数, {应用名: 秒数})，周期选择与按键统计一致。
///
/// ⚠ 二元组丢掉了"这一轮有没有读全"；面板与导出请走 [`app_stats_totals`]。
pub fn get_app_stats(days: Option<i64>, year: Option<i32>) -> (i64, HashMap<String, i64>) {
    let totals = app_stats_totals(days, year);
    (totals.total, totals.rows)
}

/// 前台应用时长读数（含"这一轮有没有读全"），周期选择与按键统计一致。
pub fn app_stats_totals(days: Option<i64>, year: Option<i32>) -> RankTotals {
    let (years, list_gap) = match year {
        Some(y) => (vec![y], None),
        None => query_years(days, None, DOMAIN_APPS),
    };
    let bounds = period_day_keys(days);
    let params = bounds.as_ref().map_or(&[][..], |range| range.as_slice());
    let cond = if bounds.is_some() {
        "date_key >= ?1 AND date_key <= ?2"
    } else {
        ""
    };
    let mut out = gather_rank_totals(&years, DOMAIN_APPS, cond, params, query_apps_in_conn);
    if let Some(g) = list_gap {
        out.unreadable.push(g);
    }
    out
}

/// 某一天的前台应用时长读数。
pub fn app_stats_totals_on(target_date: chrono::NaiveDate) -> RankTotals {
    let dk = day_key_of_date(target_date);
    gather_rank_totals(
        &[target_date.year()],
        DOMAIN_APPS,
        "date_key = ?1",
        &[dk],
        query_apps_in_conn,
    )
}

/// 查询指定日期前台应用使用时长。
pub fn get_app_stats_by_date(target_date: chrono::NaiveDate) -> (i64, HashMap<String, i64>) {
    let totals = app_stats_totals_on(target_date);
    (totals.total, totals.rows)
}

// ===== 设备维度统计（Raw Input 侧信道，独立口径）=====

/// 设备统计行（查询结果：显示名已按设备去重）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DeviceStat {
    /// 设备实例路径（Raw Input device_key）：改名/别名回写用，界面不直接展示
    pub key: String,
    /// 展示名：优先用户别名，其次自动解析名（如 "HID-compliant mouse · 046D/C52B"）
    pub name: String,
    /// 自动解析出的名字（未套别名）。有别名时界面用它做副标题，方便认设备
    pub auto_name: String,
    /// 是否已设用户别名（界面据此显示「还原」入口）
    pub has_alias: bool,
    /// 设备类型：mouse / keyboard / hybrid
    pub kind: String,
    /// 输入次数（键盘按下 + 鼠标按键按下 + 滚轮，独立口径）
    pub count: i64,
}

/// 跨年归档给「有统计行、没登记行」的历史设备补的 device_key 前缀（见 `sync_device_dict`）。
///
/// 这类设备的真实实例路径当时没登记，已经不可考。常数放在这里是为了让
/// 写入侧（生成占位）与展示侧（`fallback_device_name` 识别占位）共用同一份定义。
///
/// 完整形态是 `device-id:<年份>:<库内 id>`。**年份是必须的**：`devices.id` 每个
/// 年度库各自自增、互不相干，裸 id 当身份键的话，2025 库的 3 号设备与 2026 库的
/// 3 号设备（两台无关的设备）会在跨年视图里被并成一台 —— 次数相加、别名互串；
/// 跨年归档的 `INSERT OR IGNORE` + 按 device_key 建 id 映射还会把源库的计数
/// 映到目标库那台不相干的设备上（张冠李戴）。
/// 年份取"这条占位键诞生在哪个库"，随行搬到目标库后不再改写，所以同一台设备
/// 不管停在哪个库里，键都只有一个。
pub(crate) const ARCHIVED_DEVICE_KEY_PREFIX: &str = "device-id:";

/// 占位键的生成处：写入侧（补登记、迁移）用它，SQL 兜底用
/// [`archived_device_key_sql_prefix`]，两者由用例逐字对一次。
pub(crate) fn archived_device_key(year: i32, device_id: i64) -> String {
    format!("{ARCHIVED_DEVICE_KEY_PREFIX}{year}:{device_id}")
}

/// SQL 内联用的占位键前缀片段：`'device-id:2025:' || dc.device_id`。
///
/// `year` 来自我们自己数出来的年度库清单（i32），拼进 SQL 没有注入面。
pub(crate) fn archived_device_key_sql_prefix(year: i32) -> String {
    format!("'{}{year}:'", ARCHIVED_DEVICE_KEY_PREFIX)
}

/// 设备无登记名时的回退显示名：优先截取 VID/PID 段，其次处理归档占位，最后截断原路径。
///
/// 写入侧也用（`writer::device_id_in_db`）：恢复文件回放后的首次落库拿不到设备名，
/// 兜底登记用同一套命名，界面才不会因为「回放先于重新登记」而闪出原始路径。
pub(crate) fn fallback_device_name(device_key: &str) -> String {
    if let Some((vid, pid)) = parse_vid_pid(device_key) {
        format!("HID 设备 · {vid}/{pid}")
    } else if let Some(id) = device_key.strip_prefix(ARCHIVED_DEVICE_KEY_PREFIX) {
        // 跨年归档给「有统计行、没登记行」的历史设备补的占位键（`sync_device_dict`）：
        // 那批设备的真实路径当时没登记，已经不可考，只能说明它的来历，
        // 不能把 `device-id:3` 这种纯机器串端给用户。
        match id.split_once(':') {
            // 现形 `<年份>:<库内 id>`：年份就是它的来历，裸 id 不是
            Some((year, n)) => format!("未知设备 · {year} 年归档 #{n}"),
            // 旧形：库还没跑过 `ensure_schema` 时文件里仍是裸 id
            None => format!("未知设备 · 归档 #{id}"),
        }
    } else {
        let n = device_key.chars().count();
        if n > 40 {
            let prefix: String = device_key.chars().take(40).collect();
            format!("{prefix}…")
        } else {
            device_key.to_string()
        }
    }
}

/// 展示侧把库里存着的英文通用名换成中文词条（`device_stats::localize_generic_name` 那张表）。
///
/// 那张表过去**只在写侧用**（`display_name` 登记时套一次），于是它有个可预见的失效形态：
/// 词条是后来新增或改写的，旧年度库里的行永远停在写入那一刻的英文串 —— 同一台设备在
/// `2025.focusflow.db` 里是 `HID-compliant mouse · 24AE/1464`、在 `2026` 里是
/// `HID 鼠标 · 24AE/1464`，界面上取哪一条取决于哪个库先被读到（见 [`merge_device_rows`]）。
/// 在读侧过一次词条表就能对所有历史库成立，而且不用迁移任何行。
///
/// 按 ` · ` 分段逐段过表（写侧正是"名字 · VID/PID"这个形状），所以它对已经中文化的名字
/// 是幂等的：表里没有的串一律原样返回。
pub(crate) fn localize_display_name(stored: &str) -> String {
    stored
        .split(" · ")
        .map(crate::device_stats::localize_generic_name)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 从设备实例路径解析 VID/PID，返回 (VID, PID) 十六进制串（大写）。
///
/// 支持两种真机形态（2026-09-20 实测）：
/// - USB/2.4G 接收器：`HID#VID_24AE&PID_1464&MI_00#...` → ("24AE", "1464")
/// - 蓝牙 HID：`HID#{GUID}_Dev_VID&0107d7_PID&efff_REV&0120_...` → ("07D7", "EFFF")
///   （`VID&` 后 8 位里高 2 位是 vendor id source，真 VID 是后 4 位）
///
/// 格式不符返回 None（如 `HID#MSFT0001&Col01#...`、`ACPI#MSFT0001#...`，无 VID 段）。
pub(crate) fn parse_vid_pid(path: &str) -> Option<(String, String)> {
    let upper = path.to_ascii_uppercase();
    if let Some(pair) = parse_usb_style(&upper) {
        return Some(pair);
    }
    parse_bluetooth_style(&upper)
}

/// USB 形态：`VID_XXXX&PID_YYYY`。
///
/// 切片一律用 `.get(..)?` 而不是 `&s[..4]`：`len()` 数的是**字节**，而设备实例路径
/// 不保证是 ASCII —— 驱动会把产品名写进路径（`HID#VID_罗技&PID_1464` 这类真实形状），
/// 按字节切落在多字节字符中间就直接 panic。函数名里带 `parse` 却能让进程消失，是因为
/// 它在读侧：`fallback_device_name` 每次设备查询都调它，`device_alias::model_key`
/// 对 `device_aliases.json`（文档写明"可直接手改"）的每个键也调它，而 release 是
/// `panic = "abort"` 且没有控制台。蓝牙分支用的本来就是安全写法，这里补齐。
fn parse_usb_style(upper: &str) -> Option<(String, String)> {
    let rest = upper.split("VID_").nth(1)?;
    let vid = rest.get(..4)?;
    if !vid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let pid_rest = rest.get(4..)?.strip_prefix("&PID_")?;
    let pid = pid_rest.get(..4)?;
    if !pid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((vid.to_string(), pid.to_string()))
}

/// 蓝牙形态：`VID&<vendorSource><VID>` + PID 段。
///
/// Windows 里分隔符不统一——HID 子设备是 `..._Dev_VID&0107d7_PID&efff_...`，
/// 枚举器路径是 `BTHENUM\VID&046d_PID_c52b`（`&` 与 `_` 混用），两种都要接受。
fn parse_bluetooth_style(upper: &str) -> Option<(String, String)> {
    let rest = upper.split("VID&").nth(1)?;
    let vid_end = rest.find(['&', '_']).unwrap_or(rest.len());
    let vid_field = &rest[..vid_end];
    let after = &rest[vid_end..];
    let pid_rest = ["&PID&", "_PID&", "&PID_", "_PID_"]
        .iter()
        .find_map(|p| after.strip_prefix(p))?;
    let pid_field = pid_rest.split(['&', '_']).next()?;
    // VID 字段长度可变：4 位（无 source 前缀）或 6 位（前 2 位为 vendor id source）
    // 同样用 `get(..)`：`len()` 是字节数，路径里混进非 ASCII 时 `n - 4` 不是字符边界。
    let vid = match vid_field.len() {
        4 => vid_field,
        n if n >= 6 => vid_field.get(n - 4..)?,
        _ => return None,
    };
    let pid = pid_field.get(..4)?;
    if !vid.chars().all(|c| c.is_ascii_hexdigit()) || !pid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((vid.to_string(), pid.to_string()))
}

/// 单库设备查询的原始行：(device_key, 登记名, 类型, 次数, 这个库的年份)。
#[derive(Clone)]
struct DeviceRow {
    device_key: String,
    name: Option<String>,
    kind: Option<String>,
    count: i64,
    /// 这一行来自哪一年的库。同一台设备在两个年度库里各有一行时，展示名按
    /// **最新登记年**那条走（见 [`merge_device_rows`]），不能让读序决定界面。
    year: i32,
}

/// 设备查询公共实现：device_counts 聚合 + LEFT JOIN devices 取登记名。
/// `cond` 为 date_key 条件片段，空串表示全表；表不存在（旧库）时返回 None。
///
/// `year` 是**这个库文件的年份**，只用来给「统计行有、登记行没有」那批兜底键起名
/// （见 [`archived_device_key_sql_prefix`]）：`devices.id` 各库各自自增，
/// 不带年份的话两个库里的同号设备会被当成同一台。
fn query_devices_in_conn(
    conn: &Connection,
    cond: &str,
    params: &[i64],
    year: i32,
) -> YearRead<Vec<DeviceRow>> {
    match connection::table_presence_cached(conn, "device_counts") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let where_clause = if cond.is_empty() {
        String::new()
    } else {
        format!(" WHERE dc.{cond}")
    };
    // 字典化：统计表只存 device_id，设备实例路径从 devices 取回。
    // 对外（UI 改名、别名表）仍以 device_key 字符串为准；GROUP BY 用整数 id
    // 顺带避免了按长文本分组的临时 B 树。
    // COALESCE 兜底：登记行缺失（历史库）时也不能丢计数。
    let sql = format!(
        "SELECT COALESCE(d.device_key, {} || dc.device_id) AS dkey,
                d.name, d.kind, SUM(dc.count) AS cnt
         FROM device_counts dc LEFT JOIN devices d ON d.id = dc.device_id
         {where_clause} GROUP BY dc.device_id",
        archived_device_key_sql_prefix(year)
    );
    let mapper = |r: &rusqlite::Row<'_>| {
        Ok(DeviceRow {
            device_key: r.get(0)?,
            name: r.get::<_, Option<String>>(1)?,
            kind: r.get::<_, Option<String>>(2)?,
            count: r.get(3)?,
            year,
        })
    };
    let rows = match conn.prepare(&sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params_from_iter(params.iter()), mapper)
            .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
        Err(e) => Err(e),
    };
    match rows {
        Ok(list) => YearRead::Read(list),
        Err(e) => {
            tracing::error!("device_counts 查询失败 ({sql}): {e}");
            YearRead::Unreadable(format!("设备榜读不出来: {e}"))
        }
    }
}

/// 原始行合并成展示行：别名优先、登记名缺失回退、显示名去重（同型号两只加序号）、按次数降序。
fn merge_device_rows(rows: Vec<DeviceRow>) -> (i64, Vec<DeviceStat>) {
    let aliases = crate::device_alias::table();
    // 同一台设备在两个年度库里各查出一行时必须先并起来：`devices.id` 各库自增、
    // 互不相干，只有 `device_key` 认得出是同一台。跨年查询（1 月看「最近 30 天」、
    // 或任何 period=0/跨年窗口）走的是逐年 append，不并的话设备页每个设备两行、
    // 各占一半次数，第二行还要被下面的同名去重冠上 "(2)"。
    // 认同改按**硬件身份段**（B14-2）：迁移按库做，个别历史库可能因占用没迁成、
    // 行里还是完整实例路径 —— 按原始 key 认会把同一台设备拆成两行；身份段对
    // 两种形态给同一个值，已迁移的键原样返回。
    let mut first_at: HashMap<String, usize> = HashMap::new();
    let mut merged: Vec<DeviceRow> = Vec::with_capacity(rows.len());
    // 与 merged 同序：每台展示行交出去的**规范键**（身份段）。
    // 行键必须是这个，不能是"这个组里第一条库行的原始 device_key"—— 那个形态
    // 取决于哪一年先被读到（`query_years` 在 period=0 走降序、跨年窗口走升序），
    // 于是同一台设备在不同统计周期交出去两种键：别名只认其中一种（换个周期名字
    // 就没了），而改名又按当前周期那种落盘（名字写在哪条键上跟着界面变）。
    let mut identities: Vec<String> = Vec::with_capacity(rows.len());
    for row in rows {
        let identity = crate::device_alias::hardware_identity_key(&row.device_key);
        match first_at.get(&identity).copied() {
            Some(i) => {
                let keep = &mut merged[i];
                keep.count += row.count;
                let newer = row.year >= keep.year;
                if newer {
                    keep.year = row.year;
                }
                // 名字/类型："空的那条永远让位"（归档与迁移会留空名占位行），两边都有值时
                // 按**最新登记年**那条走。后半个判据是新加的：读序随统计周期变
                // （`query_years` 在 period=0 降序、跨年窗口升序），旧实现是"第一条非空即定"，
                // 于是同一台设备换个周期就换个名字 —— 而详情弹窗复用排行的那条行，
                // 两处就会给出不同的名字与副标题。
                let incoming = row.name.as_deref().unwrap_or("").trim();
                let have = keep.name.as_deref().unwrap_or("").trim();
                if !incoming.is_empty() && (have.is_empty() || newer) {
                    keep.name = row.name.clone();
                }
                let incoming_kind = row.kind.as_deref().unwrap_or("").trim();
                let have_kind = keep.kind.as_deref().unwrap_or("").trim();
                if !incoming_kind.is_empty() && (have_kind.is_empty() || newer) {
                    keep.kind = row.kind.clone();
                }
            }
            None => {
                first_at.insert(identity.clone(), merged.len());
                identities.push(identity);
                merged.push(row);
            }
        }
    }
    let total: i64 = merged.iter().map(|r| r.count).sum();
    let mut stats: Vec<DeviceStat> = merged
        .into_iter()
        .zip(identities)
        .map(|(r, identity)| {
            // 两种「没有可用名字」都要回退：
            //   1. 登记名缺失/空白          —— 登记表压根没这一行；
            //   2. 登记名 == device_key     —— 写入侧拿不到设备信息时的占位登记
            //      （恢复文件回放会把 device_meta 置空、`migrate_device_tables` 与跨年归档
            //      也都用 device_key 占位），存的是 `\\?\HID#VID_...` 或 `device-id:3` 这种
            //      机器串。它非空却不能给人看，必须一并视为「没名字」。
            // 放在查询侧而不是逐个堵写入点：写入/迁移/归档三条路径会随版本变化，
            // 只有这里的兜底对所有历史库和新数据都成立。
            let auto_name = r
                .name
                .as_ref()
                .map(|n| n.trim())
                .filter(|n| {
                    !n.is_empty()
                        // 占位登记用的名字有两种写法：本行的原始键，和归一之后的
                        // 身份键（`migrate_device_identity_keys` 用后者补占位行）。
                        // 只比原始键的话，历史库里那条"名字=完整实例路径"的占位行
                        // 会因为键已归一而被当成真名端给用户。
                        && *n != r.device_key.as_str()
                        && *n != identity.as_str()
                        // 还有第三种：合并行的名字来自**另一条库行**（同一台设备跨年
                        // 换过口，取的是最新登记年那条的 name），于是它既不等于本行原始键、
                        // 也不等于身份段本身 —— 整串 `\\?\HID#VID_…#{GUID}` 就被当真名端出去。
                        // 所以把名字也按身份键归一一次再比：与认设备同一个尺子，
                        // 三种占位写法一起折成「没名字」，而人起的名字归一后仍是它自己。
                        && crate::device_alias::hardware_identity_key(n) != identity
                })
                // 库里存的英文名在读侧过一次词条表（见 `localize_display_name`）：
                // 词条是后来加的，旧年度库的行停在登记那一刻的写法上。
                .map(localize_display_name)
                .unwrap_or_else(|| fallback_device_name(&identity));
            // 别名优先（用户改过的名字），别名缺失或为空时用自动名。
            // 去重只对自动名生效：两个不同设备可以起同一个别名，用户说了算。
            let alias = aliases.resolve(&identity).map(|s| s.to_string());
            let has_alias = alias.is_some();
            let aliased = alias.unwrap_or_else(|| auto_name.clone());
            DeviceStat {
                key: identity,
                name: aliased,
                auto_name,
                has_alias,
                kind: r.kind.unwrap_or_else(|| "unknown".to_string()),
                count: r.count,
            }
        })
        .collect();
    stats.sort_by(|a, b| crate::format::cmp_rank_desc(&a.name, &a.count, &b.name, &b.count));
    // 显示名去重：两只同型号设备（VID/PID 相同、实例不同）加序号区分。
    //
    // **只对自动名计数**，别名不改写、但要占位 —— 这才是上面那句注释
    // （"去重只对自动名生效：两个不同设备可以起同一个别名，用户说了算"）的本意。
    // 原先键的是 `s.name`，而有别名时 `s.name` 就是别名，于是两条都反着来：
    // ① 两只设备起同一个别名，第二只被强行改成「别名 (2)」—— 恰恰违背"用户说了算"；
    // ② 别人的别名反过来改掉第三台的展示名：用户给 A 起名「罗技M590」，而 B 的**自动名**
    //    本来也叫「罗技M590」，按次数排序谁在前谁占走干净名字 —— 排在后面的那个
    //    往往是 A，也就是**用户亲手起的名字被加了序号**，而它本来是唯一确定的。
    // 别名先占位、自动名从占位之后开始编号：用户的名字永不改写，自动名之间、
    // 自动名与别名之间都不再撞车。
    let mut seen: HashMap<String, usize> = HashMap::new();
    for st in &stats {
        if st.has_alias {
            *seen.entry(st.name.clone()).or_insert(0) += 1;
        }
    }
    for st in &mut stats {
        if st.has_alias {
            continue;
        }
        let n = seen.entry(st.auto_name.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            st.name = format!("{} ({})", st.name, *n);
        }
    }
    (total, stats)
}

/// 设备维度的一次读数（总次数 + 展示行）连同**这次有没有读全**。
///
/// 形状照 [`AlltimeMaxDay`]：`unreadable` 非空时 `total`/`devices` 都只是**下界**，
/// 面板不能把一次"有一年库没打开"念成"这一年没插设备"。
#[derive(Debug, Clone, Default)]
pub struct DeviceTotals {
    /// 读到的那些年度库的输入总次数（占比分母，未截断）。
    pub total: i64,
    /// 展示行：跨年已合并、别名优先、按次数降序（未截断）。
    pub devices: Vec<DeviceStat>,
    /// 这一轮没答上来的年度库，每项形如「N 年库设备统计读不出来: 原因」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// 逐年度库取设备行并合并；读不出来的那一年进 `unreadable`，不按"没设备"计。
fn gather_device_totals(years: &[i32], cond: &str, params: &[i64]) -> DeviceTotals {
    let mut rows: Vec<DeviceRow> = Vec::new();
    let mut out = DeviceTotals::default();
    for year in years.iter().copied() {
        let gap_of = |why: String| format!("{year} 年库{DOMAIN_DEVICES}读不出来: {why}");
        let path = paths::year_db_path(year);
        match gate_year(year, &path, DOMAIN_DEVICES) {
            YearGate::SkipAbsent => continue,
            YearGate::CannotTell(why) => {
                out.unreadable.push(gap_of(why));
                continue;
            }
            YearGate::Read => {}
        }
        let got = connection::with_ro_conn_why(&path, |conn| {
            query_devices_in_conn(conn, cond, params, year)
        });
        match got {
            Err(why) => out.unreadable.push(gap_of(why)),
            Ok(YearRead::Unreadable(why)) => out.unreadable.push(gap_of(why)),
            // 没有 `device_counts` = 这一年确实还没积累设备数据
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(list)) => rows.extend(list),
        }
    }
    let (total, devices) = merge_device_rows(rows);
    out.total = total;
    out.devices = devices;
    out
}

/// 查询设备维度统计：返回 (总输入次数, 设备行列表)，周期选择与按键统计一致。
///
/// ⚠ 二元组丢掉了"这一轮有没有读全"；面板与导出请走 [`device_totals`]。
pub fn get_device_stats(days: Option<i64>, year: Option<i32>) -> (i64, Vec<DeviceStat>) {
    let totals = device_totals(days, year);
    (totals.total, totals.devices)
}

/// 设备维度读数（含"这一轮有没有读全"）。
pub fn device_totals(days: Option<i64>, year: Option<i32>) -> DeviceTotals {
    let (years, list_gap) = match year {
        Some(y) => (vec![y], None),
        None => query_years(days, None, DOMAIN_DEVICES),
    };
    let bounds = period_day_keys(days);
    let params = bounds.as_ref().map_or(&[][..], |range| range.as_slice());
    let cond = if bounds.is_some() {
        "date_key >= ?1 AND date_key <= ?2"
    } else {
        ""
    };
    let mut out = gather_device_totals(&years, cond, params);
    if let Some(g) = list_gap {
        out.unreadable.push(g);
    }
    out
}

/// 设备登记表的行数口径：认得的设备**总数**（跨年按身份键去重）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceRegistry {
    pub devices: i64,
    /// 这一轮没答上来的年度库，每项形如「N 年库设备登记读不出来: 原因」。空 = 读全了。
    pub unreadable: Vec<String>,
}

/// 单库取登记键。三态分开：没有这张表 = 这一年确实没登记过设备；读不动 ≠ 没有。
fn query_device_keys_in_conn(conn: &Connection) -> YearRead<Vec<String>> {
    match connection::table_presence_cached(conn, "devices") {
        connection::Presence::No => return YearRead::NoTable,
        connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
        connection::Presence::Yes => {}
    }
    let got = (|| -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT device_key FROM devices")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect()
    })();
    match got {
        Ok(list) => YearRead::Read(list),
        Err(e) => {
            tracing::error!("设备登记表读不出来（SELECT device_key FROM devices）: {e}");
            YearRead::Unreadable(format!("设备登记表读不出来: {e}"))
        }
    }
}

/// 认得的设备总数：`devices` 表里出现过的身份键，跨年去重，**含没起过别名的**。
///
/// 与 [`device_totals`] 不是一把尺子，也不是同一道问：那一把读 `device_counts`，问的是
/// "这个窗口里有活动的设备有哪些"，窗口里没活动的设备根本不出现；KPI 那一格要的是
/// "我一共认得几台"，与范围无关（方案 3.2.1 标的就是"否（快照）"）。
/// 去重按 [`crate::device_alias::hardware_identity_key`]：同一台设备换过接口会在两个年度库里
/// 各留一行，按行数相加就把它算成两台。
/// 读不出来的那一年进 `unreadable`，**不许**折成"那一年没有设备"。
pub fn device_registry_totals() -> DeviceRegistry {
    let mut out = DeviceRegistry::default();
    let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 走 `try_` 那一条：数据目录列不出来的时候 `available_years()` 给的是空清单，
    // 那一格就会念「0 台」—— 而 0 台设备与"这一次没问出来"在 KPI 上长得一模一样。
    let years = match try_available_years() {
        Ok(years) => years,
        Err(e) => {
            out.unreadable.push(format!("设备登记这一年没问出来: {e}"));
            return out;
        }
    };
    for year in years {
        let gap_of = |why: String| format!("{year} 年库设备登记读不出来: {why}");
        let path = paths::year_db_path(year);
        match gate_year(year, &path, "设备登记") {
            YearGate::SkipAbsent => continue,
            YearGate::CannotTell(why) => {
                out.unreadable.push(gap_of(why));
                continue;
            }
            YearGate::Read => {}
        }
        match connection::with_ro_conn_why(&path, query_device_keys_in_conn) {
            Err(why) => out.unreadable.push(gap_of(why)),
            Ok(YearRead::Unreadable(why)) => out.unreadable.push(gap_of(why)),
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(list)) => {
                for key in list {
                    keys.insert(crate::device_alias::hardware_identity_key(&key));
                }
            }
        }
    }
    out.devices = keys.len() as i64;
    out
}

/// 查询指定日期设备维度统计。⚠ 同 [`get_device_stats`]：说不出"没读全"。
pub fn get_device_stats_by_date(target_date: chrono::NaiveDate) -> (i64, Vec<DeviceStat>) {
    let totals = device_totals_on(target_date);
    (totals.total, totals.devices)
}

/// 某一天的设备维度读数。
pub fn device_totals_on(target_date: chrono::NaiveDate) -> DeviceTotals {
    let dk = day_key_of_date(target_date);
    gather_device_totals(&[target_date.year()], "date_key = ?1", &[dk])
}

/// 单台设备的详情（点击「设备排行」某一行时按需查询）。
///
/// 口径说明：设备维度只记录「次数」，**不含键名与时段明细**（采集侧未记录），
/// 所以这里给的是各周期次数、排名、占比、活跃天数与近 30 天分布。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceDetail {
    /// 设备实例路径（Raw Input device_key）
    pub key: String,
    /// 展示名（别名优先）
    pub name: String,
    /// 自动解析名
    pub auto_name: String,
    pub has_alias: bool,
    /// mouse / keyboard / hybrid / unknown
    pub kind: String,
    /// 今日 / 近 7 天 / 近 30 天 / 全部 次数
    pub today: i64,
    pub week: i64,
    pub month: i64,
    pub all: i64,
    /// 所选周期：-1 今日 / 0 全部 / n 近 n 天
    pub period: i64,
    pub period_count: i64,
    /// 周期内全部设备次数（占比分母）
    pub period_total: i64,
    /// 周期内排名（1 起；周期内无数据为 0）
    pub rank: i64,
    /// 周期内设备总数
    pub device_count: i64,
    /// 同类型设备内的排名与数量
    pub kind_rank: i64,
    pub kind_count: i64,
    /// 有输入的天数
    pub active_days: i64,
    /// 活跃日均次数（活跃天数为 0 时为 0）
    pub avg_per_active_day: f64,
    /// 首次 / 最近使用日期（YYYY-MM-DD）
    pub first_date: String,
    pub last_date: String,
    /// 近 30 天每日次数（含无输入的 0，日期升序）
    pub trend: Vec<(String, i64)>,
    /// 这一轮没答上来的那些问（详情按年份库要问三趟：按天序列、排行、类型）。
    /// **非空时上面这一页所有数字都只是下界**，界面必须说出来，
    /// 否则"这一年读不动"会穿成"这台设备最近没怎么用"。空 = 读全了。
    ///
    /// ⚠ 从前这里还交回「该设备在本周期的键名明细」（`keys` / `key_total` /
    /// `has_key_detail`），为此每次打开详情都要跨所有年度库多问两趟。原生弹窗不画那张表、
    /// 命令行也没有出口 —— 现量（2026-11-02）全仓零读者，故把查询撤掉。
    /// **写入侧照旧**：`device_key_counts` 仍按设备 × 键名积累（`db::writer` 那条批处理），
    /// 哪天要在界面上补那张表，历史数据不会缺。
    pub unreadable: Vec<String>,
}

/// 这台设备在**本库**里的所有 `devices.id`（按硬件身份段认，见
/// [`crate::device_alias::hardware_identity_key`]）。
///
/// `Err` = 这一问没答案，不是「没有登记行」—— 调用方得把这两件事分开说。
///
/// 为什么不写 `WHERE d.device_key = ?1`：`devices.device_key` 的形态不止一种 ——
/// 归组键迁移（`connection::migrate_device_identity_keys`）按库做，历史库被占用时
/// 只跳过（`maintenance::migrate_all_year_device_keys`），于是同一台设备在旧库里
/// 还是完整实例路径、在新库里是身份段。展示侧早就按身份段把它们并成一行
/// （`merge_device_rows`），而单设备查询按文本等值比 —— 两边口径一岔，就是
/// 「排行那一行 1000 次、点进详情只有 600 次」和「别名切个周期就不显示」。
///
/// 在 Rust 里归一而不是注册 SQL 函数：登记表一个库就几行，读全表的成本可以忽略，
/// 而口径与展示侧用的是同一份实现；rusqlite 的自定义函数还要另开 `functions` feature。
///
/// `db_year` 是本库文件的年份，用来接住**占位键**那台设备：它压根没有登记行
/// （排行靠 `query_devices_in_conn` 的 COALESCE 兜底才出现在界面上），光扫 `devices`
/// 永远扫不到 —— 不接住的话界面就是"排行有次数、点开详情全是 0"。键里就写着它的
/// 库内 id，直接解出来；只认与本库年份相符的那一个，别的库的同编号设备不算它
/// （那正是归档占位键要避免的形态）。
///
/// ⚠ 这一条原先配着一个吞错误的 `Vec` 版包装（把读失败折成空表），唯一的调用方
/// （`registered_kind`）改走三态之后它就没人用了，已删。别再造回那种形状：
/// 折成空表等于把「登记表读不动」念成「这台设备这一年没记录」，界面念的是"用得少了"。
fn device_ids_of_identity_checked(
    conn: &Connection,
    device_key: &str,
    db_year: i32,
) -> Result<Vec<i64>, String> {
    // 传进来的可以是任意形态（`get_device_detail` 已经归一，直接调这些 helper 的
    // 用例与日后别的调用方未必）：归一是幂等的，这里再归一次不改变答案，
    // 却省掉了"helper 只收身份键"这种看不见的约定。
    let identity = crate::device_alias::hardware_identity_key(device_key);
    let mut ids: Vec<i64> = match conn.prepare("SELECT id, device_key FROM devices") {
        Ok(mut stmt) => {
            // 取行不许用 `rows.flatten()`：`Result` 自身是 `IntoIterator`，坏页那一项的
            // `Err` 会被丢掉 ⇒ 这台设备在这个库里的**一部分 id** 悄悄消失，
            // 后面按 id 查明细就少查几行，界面交出的是"这台设备用得少了"。
            match stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>())
            {
                Ok(list) => list
                    .into_iter()
                    .filter(|(_, key)| crate::device_alias::hardware_identity_key(key) == identity)
                    .map(|(id, _)| id)
                    .collect(),
                Err(e) => return Err(format!("读登记表失败: {e}")),
            }
        }
        Err(e) => return Err(format!("准备登记表的查询失败: {e}")),
    };
    if let Some(rest) = identity.strip_prefix(ARCHIVED_DEVICE_KEY_PREFIX) {
        // 现形 `<年份>:<库内 id>`；旧形是裸 id（那个库连占位登记都没写过），
        // 说的就是"本库的 n 号"。
        let (y, n) = match rest.split_once(':') {
            Some((y, n)) => (y.parse::<i32>().ok(), n.parse::<i64>().ok()),
            None => (None, rest.parse::<i64>().ok()),
        };
        let from_this_db = match y {
            Some(y) => y == db_year,
            None => true,
        };
        // 只有**登记表里一行都没扫到**时，键里的库内 id 才是它当年的 id。
        // 扫到了占位行时，那个数字是迁移前的旧编号：`migrate_device_identity_keys`
        // 会给整表重新下发 id，旧号 3 很可能已经属于另一台设备 —— 再并进去就是
        // 「排行那一行 40 次、点进详情 70 次」。
        if ids.is_empty() {
            if let (true, Some(n)) = (from_this_db, n) {
                ids.push(n);
            }
        }
    }
    Ok(ids)
}

/// `IN (?,?,…)` 的占位符串：只有 `?n`，值一律走绑定参数。
fn in_placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 把 id 列表铺成绑定参数（`&[&dyn ToSql]`）。
fn id_params(ids: &[i64]) -> Vec<&dyn rusqlite::ToSql> {
    ids.iter().map(|i| i as &dyn rusqlite::ToSql).collect()
}

/// 单设备按天次数序列（跨年度库合并，date_key 升序），连同"这一轮没答上来的那些问"。
///
/// 设备维度按年份分库存储，查询必须跨库合并 —— 与 `get_device_stats` 同理。
/// 四道折都收进 `gaps`（原先 `with_ro_conn` 把打不开折成 `None`、`table_exists` 把问不出
/// 折成"没这张表"、`prepare(..).ok()` 与 `rows.flatten()` 把坏页折成"就这些"）：这一栏读不
/// 全时界面念的是"活跃 N 天 / 首次与最近使用日期"，那都是关于**用户历史**的断言。
fn device_date_series(identity: &str) -> (Vec<(i64, i64)>, Vec<String>) {
    let mut merged: HashMap<i64, i64> = HashMap::new();
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_DEVICES);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let gap_of = |why: String| format!("{year} 年库按天序列读不出来: {why}");
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<Vec<(i64, i64)>> {
            match connection::table_presence_cached(conn, "device_counts") {
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let ids = match device_ids_of_identity_checked(conn, identity, year) {
                Ok(ids) => ids,
                Err(why) => return YearRead::Unreadable(why),
            };
            if ids.is_empty() {
                return YearRead::Read(Vec::new());
            }
            let sql = format!(
                "SELECT c.date_key, c.count FROM device_counts c \
                 WHERE c.device_id IN ({})",
                in_placeholders(ids.len())
            );
            let pv = id_params(&ids);
            let rows = match conn.prepare(&sql) {
                Ok(mut stmt) => stmt
                    .query_map(pv.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))
                    .and_then(|rows| rows.collect::<Result<Vec<_>, rusqlite::Error>>()),
                Err(e) => Err(e),
            };
            match rows {
                Ok(list) => YearRead::Read(list),
                Err(e) => {
                    tracing::error!("device_counts 查询失败（{year} 年库，{sql}）: {e}");
                    YearRead::Unreadable(format!("按天序列读不出来: {e}"))
                }
            }
        });
        match got {
            Err(why) => gaps.push(gap_of(why)),
            Ok(YearRead::Unreadable(why)) => gaps.push(gap_of(why)),
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(list)) => {
                for (dk, c) in list {
                    *merged.entry(dk).or_insert(0) += c;
                }
            }
        }
    }
    let mut series: Vec<(i64, i64)> = merged.into_iter().collect();
    series.sort_by_key(|(dk, _)| *dk);
    (series, gaps)
}

/// 查询单台设备详情。`period` 与统计视图一致：-1 今日 / 0 全部 / n 近 n 天。
///
/// 周期起点单独成一个函数：`period` 是外部输入（前端、CLI 都传），而
/// `today_key - (n - 1)` 在 `n = i64::MAX` 时下溢 —— debug 直接 panic、
/// release（`panic = "abort"`）连进程一起没，夹不住就别让它参与运算。
fn period_start_key(today_key: i64, period: i64) -> i64 {
    match period {
        -1 => today_key,
        0 => i64::MIN,
        n => today_key - (n.clamp(1, MAX_QUERY_DAYS) - 1),
    }
}

pub fn get_device_detail(device_key: &str, period: i64) -> DeviceDetail {
    // 交进来的键先归一成身份段。排行行的 key 已经是身份形态，但这是个外部入口
    // （界面快照、CLI、手改的别名文件都可能递来历史形态的完整实例路径），
    // 不归一的话单设备查询与下面那句 `s.key == device_key` 都认不出同一台设备 ——
    // 表现就是「点进去数字比排行那一行小」和「弹窗里没名字」。
    let device_key = crate::device_alias::hardware_identity_key(device_key);
    let today_date = Local::now().date_naive();
    let today_key = day_key_of_date(today_date);
    let (mut series, mut gaps) = device_date_series(&device_key);
    // 未来日期的行不进详情：系统时钟被拨快后回拨、恢复旧备份都会留下这种行，而同一页的
    // 分母（`device_totals` 的 `[today-n+1, today]` 窗口）不含它 —— 分子带上会让占比
    // 超过 100%，「最后记录日期」还会显示明天。趋势/"活跃天数/日均"都是从这份序列推的，
    // 在这里一次剔干净。
    series.retain(|(dk, _)| *dk <= today_key);

    let from_key = period_start_key(today_key, period);
    let in_period = |dk: i64| dk >= from_key;
    let sum_where = |f: &dyn Fn(i64) -> bool| -> i64 {
        series
            .iter()
            .filter(|(dk, _)| f(*dk))
            .map(|(_, c)| *c)
            .sum()
    };
    let period_count = sum_where(&in_period);
    let today = sum_where(&|dk| dk == today_key);
    let week = sum_where(&|dk| dk >= today_key - 6);
    let month = sum_where(&|dk| dk >= today_key - 29);
    let all: i64 = series.iter().map(|(_, c)| *c).sum();
    let active_days = series.len() as i64;

    // 周期内的排名/占比/类型：复用「设备排行」同一套口径（含别名与同名去重）。
    // 走带缺口的读数：二元组包装会把"这一年 device_counts 没读出来"丢掉，于是排行、
    // 占比分母与台数一起变成静默的下界，而详情页那句「这一轮没读全」并不响。
    let (period_total, stats) = if period == -1 {
        let totals = device_totals_on(today_date);
        gaps.extend(totals.unreadable);
        (totals.total, totals.devices)
    } else {
        let totals = device_totals((period > 0).then_some(period), None);
        gaps.extend(totals.unreadable);
        (totals.total, totals.devices)
    };
    let idx = stats.iter().position(|s| s.key == device_key);

    // 名称与类型：优先取排行里的行（已套别名、已去重），否则按登记表/VID-PID 回退
    let (name, auto_name, has_alias, kind) = match idx {
        Some(i) => (
            stats[i].name.clone(),
            stats[i].auto_name.clone(),
            stats[i].has_alias,
            stats[i].kind.clone(),
        ),
        None => {
            let auto = fallback_device_name(&device_key);
            let alias = crate::device_alias::table()
                .resolve(&device_key)
                .map(|s| s.to_string());
            let (registered, kind_gaps) = registered_kind(&device_key);
            // 登记表那一问问不出的一句也进这一轮那份账：类型那格回退成 unknown 是显示层的
            // 事，但"哪几问没答上来"这一栏要如实带上它，不然这一格看着与"这台设备没登记"同形
            gaps.extend(kind_gaps);
            (
                alias.clone().unwrap_or_else(|| auto.clone()),
                auto,
                alias.is_some(),
                registered.unwrap_or_else(|| "unknown".to_string()),
            )
        }
    };
    let kind_count = stats.iter().filter(|s| s.kind == kind).count() as i64;
    let kind_rank = stats
        .iter()
        .filter(|s| s.kind == kind)
        .position(|s| s.key == device_key)
        .map(|i| i as i64 + 1)
        .unwrap_or(0);

    // 近 30 天分布（缺数据补 0，便于前端直接画柱）
    let date_str = |dk: i64| {
        day_key_to_date(dk)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let trend: Vec<(String, i64)> = (0..30)
        .map(|back| today_key - back)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|dk| {
            let c = series
                .iter()
                .find(|(k, _)| *k == dk)
                .map(|(_, c)| *c)
                .unwrap_or(0);
            (date_str(dk), c)
        })
        .collect();

    DeviceDetail {
        key: device_key.clone(),
        name,
        auto_name,
        has_alias,
        kind,
        today,
        week,
        month,
        all,
        period,
        period_count,
        period_total,
        rank: idx.map(|i| i as i64 + 1).unwrap_or(0),
        device_count: stats.len() as i64,
        kind_rank,
        kind_count,
        active_days,
        avg_per_active_day: if active_days > 0 {
            all as f64 / active_days as f64
        } else {
            0.0
        },
        first_date: series
            .first()
            .map(|(dk, _)| date_str(*dk))
            .unwrap_or_default(),
        last_date: series
            .last()
            .map(|(dk, _)| date_str(*dk))
            .unwrap_or_default(),
        trend,
        unreadable: gaps,
    }
}

/// 读取设备登记表里的类型（用于周期内无数据、无法从排行取到类型的情况）。
///
/// 交回 `(类型, 这一轮没问出来的那几问)`。按身份段找（[`device_ids_of_identity_checked`]）：
/// 同一台设备在一个库里可能占着两种键形态的历史登记，随便取一条的类型即可。
///
/// 「那一格写 unknown」是显示层的决定，但**某一年问不出**不许再被折成「那一年没登记这台
/// 设备」而一个字都不留。这一支原先有四道各自为政的折：`with_ro_conn` 把打不开折成 `None`、
/// bool 的 `table_exists` 把问不出折成「没这张表」、`device_ids_of_identity` 把登记表读不动
/// 折成「这台设备在这个库没有 id」、`query_row(..).ok()` 把那一行读不动折成「没有类型」。
/// 后果只到"类型那格写着未知"（名称、次数、别名都不受影响，也不写任何东西），
/// 所以它排在同族最后一名 —— 但**判低不等于可以继续静默**：原因并进调用方
/// `get_device_detail` 已有的那份 `unreadable`，详情页那句"这一轮没读全"跟着念出来。
fn registered_kind(identity: &str) -> (Option<String>, Vec<String>) {
    let mut gaps: Vec<String> = Vec::new();
    let (years, list_gap) = query_years(None, None, DOMAIN_DEVICES);
    if let Some(g) = list_gap {
        gaps.push(g);
    }
    for year in years {
        let path = paths::year_db_path(year);
        let got = connection::with_ro_conn_why(&path, |conn| -> YearRead<String> {
            match connection::table_presence_cached(conn, "devices") {
                // 没有这张表＝这个库压根没登记过设备：安静（那是答案，不是问不出）
                connection::Presence::No => return YearRead::NoTable,
                connection::Presence::Unreadable(why) => return YearRead::Unreadable(why),
                connection::Presence::Yes => {}
            }
            let ids = match device_ids_of_identity_checked(conn, identity, year) {
                Err(why) => return YearRead::Unreadable(why),
                Ok(list) => list,
            };
            let Some(first) = ids.first().copied() else {
                // 这台设备在这一年没登记过：同样是答案，安静
                return YearRead::NoTable;
            };
            match conn.query_row("SELECT kind FROM devices WHERE id = ?1", [first], |r| {
                r.get::<_, String>(0)
            }) {
                Ok(kind) => YearRead::Read(kind),
                Err(rusqlite::Error::QueryReturnedNoRows) => YearRead::NoTable,
                Err(e) => YearRead::Unreadable(format!("读那一行登记的类型时读不出来: {e}")),
            }
        });
        match got {
            Err(why) => {
                gaps.push(format!("{year} 年库设备登记表连打开都办不到: {why}"));
            }
            Ok(YearRead::Unreadable(why)) => {
                gaps.push(format!("{year} 年库设备登记表读不出来: {why}"));
            }
            Ok(YearRead::NoTable) => {}
            Ok(YearRead::Read(kind)) => {
                // 拿到一条就够（同一台设备在多个库里各有一条登记，类型取先问到的那一条）；
                // 前面那些年没问出来的那几句照样要说出去
                return (Some(kind), gaps);
            }
        }
    }
    (None, gaps)
}

/// 查询最近 N 天按星期统计（0=周一 ... 6=周日）。
pub fn get_weekday_stats(days: i64) -> HashMap<i64, i64> {
    let daily = get_daily_counts(days, None);
    aggregate_weekday(&daily)
}

/// 从每日计数列表聚合星期分布（0=周一 ... 6=周日）。
///
/// 供 UI 复用已查得的每日计数，避免重复扫描数据库。
pub fn aggregate_weekday(daily: &[(String, i64)]) -> HashMap<i64, i64> {
    let mut result: HashMap<i64, i64> = HashMap::new();
    for (date_str, count) in daily {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
            let weekday = d.weekday().num_days_from_monday() as i64;
            *result.entry(weekday).or_insert(0) += count;
        }
    }
    result
}

/// 今日 Unix 秒起始。
pub fn today_start_ts() -> i64 {
    local_day_start_ts(Local::now().date_naive())
}

/// 当前 Unix 秒。
pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 本地日期转当日起始 Unix 秒（本地时区）。
///
/// DST 空档（如春令时 0:00-1:00 不存在）时 `.single()` 返回 None，
/// 回退取最早可用映射，绝不让统计路径 panic。
fn local_day_start_ts(date: chrono::NaiveDate) -> i64 {
    let naive = match date.and_hms_opt(0, 0, 0) {
        Some(t) => t,
        None => return 0,
    };
    match Local.from_local_datetime(&naive).single() {
        Some(dt) => dt.timestamp(),
        // DST 空档取最早映射；仍失败则按 UTC 零点近似并记日志
        None => match Local.from_local_datetime(&naive).earliest() {
            Some(dt) => dt.timestamp(),
            None => {
                tracing::warn!("本地时区转换失败，跳过该日起始时间: {date}");
                naive.and_utc().timestamp()
            }
        },
    }
}

// ===== 区间内的一问：插件侧 `focusflow.query` 的那一块（方案 3.4 / 9.1）=====

/// 分行维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    /// 按本地日期一行（含首含尾，缺的那天补 0）
    Day,
    /// 按小时一行（0..23，跨天的同一小时合并）
    Hour,
    /// 按前台应用一行
    App,
    /// 按设备一行（别名优先，与设备页同一把尺子）
    Device,
    /// 按键名一行
    Key,
}

/// 要哪个量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    /// 次数
    Count,
    /// 秒数
    Seconds,
}

impl GroupBy {
    /// 脚本里写的那个词。
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Hour => "hour",
            Self::App => "app",
            Self::Device => "device",
            Self::Key => "key",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "day" => Some(Self::Day),
            "hour" => Some(Self::Hour),
            "app" => Some(Self::App),
            "device" => Some(Self::Device),
            "key" => Some(Self::Key),
            _ => None,
        }
    }
}

impl Metric {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Seconds => "seconds",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "count" => Some(Self::Count),
            "seconds" => Some(Self::Seconds),
            _ => None,
        }
    }
}

/// 这一维 + 这一量在 schema 里到底有没有对应的那一列。
///
/// 写死在这里而不是"试一次看报不报错"：`key_counts` 只有 `count`、`app_usage` 只有 `seconds`、
/// `hourly_counts` 与 `device_counts` 只有 `count`，两列都有的只有 `daily_counts`。
/// 问一列表里没有的量，最坏的写法是让 SQL 报错后被折成一片 0 —— 那正是本仓反复在治的
/// 「读不出来被念成没有」。所以不支持的组合必须**在查库之前**就说出来。
pub fn supports(group: GroupBy, metric: Metric) -> bool {
    matches!(
        (group, metric),
        (GroupBy::Day, Metric::Count)
            | (GroupBy::Day, Metric::Seconds)
            | (GroupBy::Hour, Metric::Count)
            | (GroupBy::Key, Metric::Count)
            | (GroupBy::Device, Metric::Count)
            | (GroupBy::App, Metric::Seconds)
    )
}

/// 不支持的那一句：点名是哪一张表、哪一列没有，而不是只说"参数错"。
pub fn unsupported_reason(group: GroupBy, metric: Metric) -> String {
    let (table, cols) = match group {
        GroupBy::Day => ("daily_counts", "count 与 seconds 两列都有"),
        GroupBy::Hour => ("hourly_counts", "只有 count"),
        GroupBy::App => ("app_usage", "只有 seconds"),
        GroupBy::Device => ("device_counts", "只有 count"),
        GroupBy::Key => ("key_counts", "只有 count"),
    };
    format!(
        "group_by={} 这一维落在 {table}（{cols}），而 metric={} 问的是表里没有的那一列：这次没有查库",
        group.keyword(),
        metric.keyword()
    )
}

/// 区间读数：分行 + 窗口总数 + 这一轮没读全的地方。
#[derive(Debug, Clone, Default)]
pub struct RangeRows {
    /// `(标签, 数值)`。榜那一侧已按次数/时长降序并截到 limit；按日与按小时那一侧按标签升序
    pub rows: Vec<(String, i64)>,
    /// 整个窗口的合计（**不受 limit 影响**：截掉的是榜的尾巴，不是漏掉的数）
    pub total: i64,
    /// 每项形如「N 年库X读不出来: 原因」；非空 ⇒ 上面的数只是下界
    pub unreadable: Vec<String>,
}

/// 本地日期区间内的一问，**含首含尾**。
///
/// 三条与既有读数同源的纪律，不是新立的：
/// · 年份清单按 `from.year()..=to.year()` 现算，跨年由这里合并（口径第 2 条），调用方不感知分库；
/// · 榜那一侧的排序走 [`crate::format::cmp_rank_desc`] 那一把唯一的尺子（同分按名字），
///   不然"谁进前 N"每进程一变；
/// · 缺读原样交回，不折成 0。
///
/// `limit = 0` 是"别截"。日期越界与跨度上限由调用方（宿主 API 那一层）先判。
pub fn query_range(
    group: GroupBy,
    metric: Metric,
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
    limit: usize,
) -> RangeRows {
    let mut out = RangeRows::default();
    if !supports(group, metric) {
        out.unreadable.push(unsupported_reason(group, metric));
        return out;
    }
    // 两端反着传就翻正：走到这里的两端来自 `focusflow.query` 的已校验入口（那头会拒绝
    // `from > to`），这一句是给其它直接调用方的兜底 —— 反着传不该读成一张空榜。
    let (from, to) = if from <= to { (from, to) } else { (to, from) };
    let years: Vec<i32> = (from.year()..=to.year()).collect();
    let from_dk = day_key_of_date(from);
    let to_dk = day_key_of_date(to);
    let span = to_dk - from_dk + 1;
    // 一维一句条件，两界都在里面 —— 与"最近 N 天"那条走的是同一批 per-conn 读手
    let cond = "date_key >= ?1 AND date_key <= ?2";
    let params = [from_dk, to_dk];
    let take = |rows: Vec<(String, i64)>| -> Vec<(String, i64)> {
        if limit == 0 {
            rows
        } else {
            rows.into_iter().take(limit).collect()
        }
    };
    match group {
        GroupBy::Day | GroupBy::Hour => {
            let hourly = group == GroupBy::Hour;
            let (label, pairs, gaps) = if hourly {
                let (p, g) = read_window_years(
                    DOMAIN_HOURLY,
                    &years,
                    from_dk,
                    to_dk,
                    query_hourly_window_in_conn,
                );
                (DOMAIN_HOURLY, p, g)
            } else if metric == Metric::Seconds {
                let (p, g) = read_window_years(
                    DOMAIN_DAILY,
                    &years,
                    from_dk,
                    to_dk,
                    query_daily_seconds_window_in_conn,
                );
                (DOMAIN_DAILY, p, g)
            } else {
                let (p, g) = read_window_years(
                    DOMAIN_DAILY,
                    &years,
                    from_dk,
                    to_dk,
                    query_daily_window_in_conn,
                );
                (DOMAIN_DAILY, p, g)
            };
            // 先把窗口里每一格初始化成 0，再把读回来的行加上去。两维的"一格"不是一种东西：
            // 按日是**区间里的每一天**（缺的那一天 = 那天没数据），按小时是 **0..23 这一圈**
            // （跨天的同一小时已经由 SQL 的 GROUP BY hour 合并）。
            let mut map: HashMap<i64, i64> = HashMap::new();
            if hourly {
                for hour in 0..24 {
                    map.insert(hour, 0);
                }
            } else {
                for i in 0..span {
                    map.insert(from_dk + i, 0);
                }
            }
            for (key, value) in pairs {
                if let Some(slot) = map.get_mut(&key) {
                    *slot += value;
                }
            }
            let mut rows: Vec<(String, i64)> = map
                .iter()
                .filter_map(|(slot, value)| {
                    if hourly {
                        Some((format!("{slot:02}"), *value))
                    } else {
                        day_key_to_date(*slot).map(|d| (d.format("%Y-%m-%d").to_string(), *value))
                    }
                })
                .collect();
            rows.sort();
            out.total = rows.iter().map(|(_, v)| *v).sum();
            out.rows = take(rows);
            out.unreadable = gaps.into_iter().map(|(_, s)| s).collect();
            // `label` 只用来保证三行读手各自的域名串没写岔（缺读那句话里带着它）
            debug_assert!(!label.is_empty());
        }
        GroupBy::Key | GroupBy::App => {
            let rt = if group == GroupBy::Key {
                gather_rank_totals(&years, DOMAIN_KEYS, cond, &params, |conn, cond, params| {
                    query_stats_in_conn(conn, cond, params, true)
                })
            } else {
                gather_rank_totals(&years, DOMAIN_APPS, cond, &params, query_apps_in_conn)
            };
            let mut rows: Vec<(String, i64)> = rt.rows.into_iter().collect();
            rows.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
            out.total = rt.total;
            out.rows = take(rows);
            out.unreadable = rt.unreadable;
        }
        GroupBy::Device => {
            let dt = gather_device_totals(&years, cond, &params);
            let rows: Vec<(String, i64)> =
                dt.devices.into_iter().map(|d| (d.name, d.count)).collect();
            // `merge_device_rows` 已经按次数降序（同一把尺子），这里只截不断
            out.total = dt.total;
            out.rows = take(rows);
            out.unreadable = dt.unreadable;
        }
    }
    out
}

#[cfg(test)]
mod tests;
