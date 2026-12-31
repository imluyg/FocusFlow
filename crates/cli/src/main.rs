//! FocusFlow 命令行接口。
//!
//! 镜像 Python 版 `cli.py`：
//!   focusflow-cli --stats 7          # 最近 7 天统计
//!   focusflow-cli --stats today      # 今日统计
//!   focusflow-cli --stats all        # 总计
//!   focusflow-cli --stats-year 2025  # 指定年度
//!   focusflow-cli --export csv|html  # 导出（当前目录 focusflow_export.csv/html）
//!   focusflow-cli --reset            # 清空所有记录
//!   focusflow-cli --vacuum           # 压缩数据库
//!   focusflow-cli --cleanup 30       # 清理 30 天前数据
//!   focusflow-cli --list-years       # 列出有数据的年份

use std::process::ExitCode;

use chrono::Local;
use focusflow_core::db;
use focusflow_core::logger;

use focusflow_core::format::{cmp_rank_desc, csv_field, fmt_duration, fmt_thousands, html_escape};

fn main() -> ExitCode {
    logger::init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    // 返回前把非阻塞日志缓冲里的内容写完：main 一返回进程就终止，static 里的
    // WorkerGuard 不会自动析构，最后那几条日志（往往正是出错时最想要的）会丢
    logger::shutdown();
    ExitCode::from(code as u8)
}

/// 命令用法（`--help` / `-h` / 无参数时输出）。
const USAGE: &str = "\
用法: focusflow-cli <命令> [参数]

  --stats <天数|today|all>   统计最近 N 天 / 今日 / 总计
  --stats-year <年份>        指定年度的统计
  --devices <天数|today|all> 设备维度统计（各键鼠输入次数与占比）
  --apps <天数|today|all>   前台应用使用时长排行（与界面「应用排行」同一口径）
  --hours <天数|today|all>  每小时活跃分布（24 行；「总计」按近 30 天计，与界面同尺）
  --backup                   立即备份全部数据库到 backup/（含轮转与残留清理）
  --list-backups             列出 backup/ 里可整组恢复的备份（时间戳 / 库 / 大小）
  --restore <时间戳|文件>    用那一组备份覆盖当前库（需输入 yes；恢复前自动快照）
                             只恢复数据库：设备别名（.json）不恢复
  --device-keys [周期]       列出设备标识（device_key）与当前展示名，便于手改别名
                             周期同 --devices（天数 | today | all，省略 = 全量）
  --rename-device <匹配> <别名>
                             给设备取别名（匹配 device_key 或展示名子串；别名留空则还原）
  --list-years               列出有数据的年份
  --export <csv|html> [周期] 导出报表到当前目录（周期同 --stats：天数 | today | all，省略 = 总计）
  --vacuum                   压缩数据库
  --cleanup <天数>           保留 N 天（含今天），删除更早的数据（含汉字统计库）
  --import-legacy <旧目录>   从旧版（Python 原版或旧数据目录）导入全部数据
                             到当前数据目录（同名年度库会被改写，先 --backup）
  --reset                    清空所有统计记录，含汉字统计库（需输入 yes 确认）
  -h, --help                 显示本帮助
";

/// 每条命令最多接受几个位置参数（不含命令本身）。
///
/// `--help` 不在表里：它在前面的早退分支里，带不带多余参数都只显示帮助。
/// 表里没有的命令交给分派臂的"未知参数"报错，不在这一步拦。
fn max_args(cmd: &str) -> Option<usize> {
    match cmd {
        "--stats" | "--stats-year" | "--devices" | "--apps" | "--hours" | "--cleanup"
        | "--import-legacy" | "--device-keys" => Some(1),
        // `--export` 现在收两个：格式 + 可选周期。少了那个"可选"就导不出近 30 天的账，
        // 而界面上正在看的那一页就是近 30 天。
        "--export" => Some(2),
        "--rename-device" => Some(2),
        "--list-years" | "--list-backups" | "--reset" | "--vacuum" | "--backup" => Some(0),
        "--restore" => Some(1),
        _ => None,
    }
}

/// 这次调用是否是一个**会真正使用数据且参数有效**的命令。
///
/// 待搬迁标记只能在它们真正要读库之前处理：`--help`、空参数、拼错的命令、缺参数、
/// 参数过多，以及一眼就能看出的非法参数值都不会使用数据，却曾和无害的只读帮助一样
/// 先触发 `run_pending_migration` —— 复制、核对后把旧数据目录删掉。参数判据与分派臂
/// 共用同一批解析函数，避免这里放行的"合法值"在实际命令那里又被拒绝。
fn command_will_use_data(args: &[String]) -> bool {
    let Some(cmd) = args.first().map(String::as_str) else {
        return false;
    };
    let Some(max) = max_args(cmd) else {
        return false;
    };
    let supplied = args.len().saturating_sub(1);
    if supplied > max {
        return false;
    }
    // 刻意不用「命令字面量 =>」的分派臂：仓里有几条源码守卫按这个锚点切出真正的分派臂，
    // 若这里也写成同样的形状，它们会切到这段预检而不是分派本体。
    if matches!(cmd, "--stats" | "--devices" | "--apps" | "--hours") {
        return supplied == 1 && parse_period(&args[1]).is_ok();
    }
    if cmd == "--stats-year" {
        return supplied == 1 && parse_stats_year(&args[1]).is_ok();
    }
    if cmd == "--cleanup" {
        return supplied == 1 && db::maintenance::parse_keep_days(&args[1]).is_ok();
    }
    if cmd == "--export" {
        return (1..=2).contains(&supplied)
            && export_target(&args[1]).is_ok()
            && args.get(2).is_none_or(|p| parse_period(p).is_ok());
    }
    if cmd == "--device-keys" {
        return args.get(1).is_none_or(|p| parse_period(p).is_ok());
    }
    if cmd == "--import-legacy" {
        return supplied == 1 && std::path::Path::new(&args[1]).is_dir();
    }
    if cmd == "--rename-device" {
        return supplied == 2 && valid_rename_pattern(&args[1]);
    }
    if cmd == "--restore" {
        return supplied == 1 && restore_argument_shape_ok(&args[1]);
    }
    matches!(
        cmd,
        "--list-years" | "--list-backups" | "--reset" | "--vacuum" | "--backup"
    )
}

/// `--rename-device` 的匹配文本必须非空、非纯空白：空串是所有字符串的子串，
/// 会被当成「匹配全部设备」；设备恰好一台时还会静默写进别名。
fn valid_rename_pattern(pattern: &str) -> bool {
    !pattern.trim().is_empty()
}

/// 备份时间戳的形状：`YYYYMMDD_HHMMSS`，毫秒可多几位数字。
///
/// 只做纯文本判定，不碰磁盘；因此既能拦住明显写错的参数、避免它们先触发待办数据搬迁，
/// 也不会因为搬迁前备份目录还没就位而把合法参数误判成非法。
fn backup_stamp_shape_ok(s: &str) -> bool {
    let Some((date, time)) = s.split_once('_') else {
        return false;
    };
    date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit())
        && time.len() >= 6
        && time.bytes().all(|b| b.is_ascii_digit())
}

/// `--restore` 的参数是不是一个可能成功的形状。
///
/// 与 [`restore_stamp_from_arg`] 共用「什么算路径」的判据：路径形态要求文件名能解析出
/// 备份时间戳；时间戳形态要求符合备份命名数字格式。真正「是不是 backup/ 里的文件」
/// 仍由 `restore_stamp_from_arg` 在磁盘上核对，这里不抢先读盘。
fn restore_argument_shape_ok(arg: &str) -> bool {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return false;
    }
    let looks_like_path =
        trimmed.contains('\\') || trimmed.contains('/') || trimmed.ends_with(".db");
    if looks_like_path {
        focusflow_core::db::maintenance::stamp_of_backup_file(std::path::Path::new(trimmed))
            .is_some()
    } else {
        backup_stamp_shape_ok(trimmed)
    }
}

fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        eprint!("{USAGE}");
        return 1;
    }

    match args[0].as_str() {
        "-h" | "--help" => {
            print!("{USAGE}");
            return 0;
        }
        _ => {}
    }

    // 多出来的位置参数必须拒绝：本程序一次只执行一条命令，而
    // `--cleanup 30 --vacuum` 只会清理、`--reset --backup` 不会先备份 ——
    // 两件都退 0，用户以为都做了。放在读配置之前：被拒的命令不产生任何副作用。
    if let Some(max) = max_args(args[0].as_str()) {
        if args.len() - 1 > max {
            eprintln!(
                "{} 只接受 {max} 个参数，多出来的不会执行：{}",
                args[0],
                args[1 + max..].join(" ")
            );
            eprintln!("  本程序一次只执行一条命令；要连做几件事请分几次调用");
            return 1;
        }
    }

    // 有待搬运的数据目录就先把家搬了；并且只在有效的数据命令真正执行前读配置。
    // CLI 与 GUI 读同一套库：只写配置不搬的话，命令行会对着一个空的新目录统计出 0
    // （就是"列出了这一年、查它却是 0"那一族），所以这个入口也得自愈。
    // ⚠ 配置也放在这道闸里面：`config::instance()` 的 load 结尾会把补全的默认键写回
    // config.ini（原文件读不出来时还会把它改名成 .corrupt-*），放在这里会让
    // `--stats bogus`、`--export pdf`、未知命令这类被拒参数先改写用户配置 ——
    // 与只读帮助/被拒参数"不产生任何副作用"的承诺相反。
    if command_will_use_data(args) {
        focusflow_core::data_location::run_pending_migration();
        // 读取配置（读当前目录 config.ini，不存在则生成默认）
        let _ = focusflow_core::config::instance();
    }

    match args[0].as_str() {
        "--stats" => {
            if args.len() < 2 {
                eprintln!("用法: --stats <天数|today|all>");
                return 1;
            }
            if let Err(e) = parse_period(&args[1]) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            print_stats(&db, &args[1])
        }
        "--stats-year" => {
            if args.len() < 2 {
                eprintln!("用法: --stats-year <年份>");
                return 1;
            }
            match parse_stats_year(&args[1]) {
                Err(msg) => {
                    eprintln!("{msg}");
                    1
                }
                Ok(year) => {
                    let db = db::Database::init_readonly();
                    print_year_stats(&db, year)
                }
            }
        }
        "--list-years" => {
            let db = db::Database::init_readonly();
            print_list_years(&db)
        }
        "--devices" => {
            if args.len() < 2 {
                eprintln!("用法: --devices <天数|today|all>");
                return 1;
            }
            if let Err(e) = parse_period(&args[1]) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            print_devices(&db, &args[1])
        }
        "--device-keys" => {
            let period = args.get(1).map(String::as_str).unwrap_or("all");
            if let Err(e) = parse_period(period) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            // `[周期]` 写在帮助里就必须真的起作用：旧代码根本不读 args[1]，
            // `--device-keys 7` 与 `--device-keys 乱写` 都安静地给出**全量**口径，
            // 而这条命令的用途是"照着数字去手改别名"—— 数错的就是改错设备。
            print_device_keys(&db, period)
        }
        "--rename-device" => {
            if args.len() < 3 {
                eprintln!("用法: --rename-device <匹配文本> <别名>");
                eprintln!(
                    "  匹配文本为 device_key 或展示名的子串；别名留空字符串 \"\" 表示还原为自动名"
                );
                return 1;
            }
            rename_device(&args[1], &args[2])
        }
        "--export" => {
            if args.len() < 2 {
                eprintln!("用法: --export <csv|html> [天数|today|all]");
                eprintln!("  周期省略时 = 总计（与旧版行为一致）");
                return 1;
            }
            if let Err(e) = export_target(&args[1]) {
                eprintln!("{e}");
                return 1;
            }
            let period = args.get(2).map(String::as_str).unwrap_or("all");
            if let Err(e) = parse_period(period) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            export(&db, &args[1], period)
        }
        "--reset" => {
            let db = db::Database::init_readonly();
            reset(&db)
        }
        "--vacuum" => {
            // 破坏性/改写型命令一律要把**目标目录**说出来：`FOCUSFLOW_APP_DIR` 是
            // app_dir 的第一优先级，测试里临时设过之后再忘，就会把真实数据目录当成
            // 草稿目录处理掉（旧代码从头到尾不提它在动哪套库）。
            // 但"说出来"不等于"没做成也说出来"：这句以前无条件进 stdout，而这条命令是
            // 挂在计划任务上的 —— 目录读不出来的那一轮一行库都没压缩，只收 stdout 的
            // 任务里看到的仍是"像开工了"的一行。它跟结论句走同一个按退出码分流的出口。
            let header = format!(
                "压缩全部年度库（数据目录 {}）",
                focusflow_core::paths::data_dir().display()
            );
            let report = db::maintenance::vacuum_all();
            let (line, code) = vacuum_outcome(&report);
            emit_line(&header, code);
            emit_line(&line, code);
            code
        }
        "--backup" => {
            let _ = db::Database::init_readonly();
            let max_backups = focusflow_core::config::instance()
                .get_int("database", "max_backups", 5)
                .max(1);
            let outcome = db::maintenance::backup_database(max_backups);
            // 三种结局（全都兜住 / 只兜住一部分 / 无事可做 / 真失败）由同一个函数挑话：
            // 成功那句只属于成功，走 stdout，其余走 stderr（这条命令是挂在计划任务上的）。
            let (line, code) = backup_outcome(&outcome);
            if matches!(outcome, db::maintenance::BackupOutcome::Done { .. }) {
                // 「目录」那句跟着结论走同一个流。它以前无条件进 stdout，于是部分失败的
                // 一轮里，只收 stdout 的计划任务看到的仍然是一行像成功的话。
                emit_line(
                    &format!(
                        "  目录: {}（停用插件的附属库会跳过；插件自己存的那份不跳过）",
                        focusflow_core::paths::backup_dir().display()
                    ),
                    code,
                );
            }
            emit_line(&line, code);
            code
        }
        "--cleanup" => {
            if args.len() < 2 {
                eprintln!("用法: --cleanup <保留天数>");
                return 1;
            }
            match db::maintenance::parse_keep_days(&args[1]) {
                Err(msg) => {
                    eprintln!("{msg}，已取消");
                    1
                }
                Ok(days) => {
                    // 同 `--vacuum`：这句要说，但只在做成的那一轮走 stdout。
                    let header = format!(
                        "清理 {days} 天前的记录（数据目录 {}）",
                        focusflow_core::paths::data_dir().display()
                    );
                    let report = db::maintenance::cleanup_old_data(days);
                    // 快照的洞先说出来（走 stderr），再给结论那一句：退出码不变，
                    // 因为删除本身确实做完了 —— 但"这一次没有退路"不能只留在日志里。
                    if let Some(w) = report.snapshot_warning.as_deref() {
                        eprintln!("{w}");
                    }
                    let (line, code) = cleanup_outcome(days, &report);
                    // 成功那句话只属于成功：走 stdout；未完成走 stderr（这条是给计划任务用的）
                    // 出口只有 `emit_line` 一个：这里原来自己写了一遍 `code == 0` 的分支。
                    emit_line(&header, code);
                    emit_line(&line, code);
                    code
                }
            }
        }
        "--import-legacy" => {
            if args.len() < 2 {
                eprintln!("用法: --import-legacy <旧数据目录>");
                eprintln!("  从旧版（Python 原版或旧目录）导入全部数据到当前数据目录");
                return 1;
            }
            import_legacy(&args[1])
        }
        "--apps" => {
            if args.len() < 2 {
                eprintln!("用法: --apps <天数|today|all>");
                return 1;
            }
            if let Err(e) = parse_period(&args[1]) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            print_apps(&db, &args[1])
        }
        "--hours" => {
            if args.len() < 2 {
                eprintln!("用法: --hours <天数|today|all>");
                return 1;
            }
            if let Err(e) = parse_period(&args[1]) {
                eprintln!("{e}");
                return 1;
            }
            let db = db::Database::init_readonly();
            print_hours(&db, &args[1])
        }
        "--list-backups" => list_backups(),
        "--restore" => {
            let Some(arg) = args.get(1) else {
                eprintln!("用法: --restore <时间戳|备份文件>");
                eprintln!("  时间戳见 --list-backups（形如 20261212_121655）");
                return 1;
            };
            restore(arg)
        }
        other => {
            eprintln!("未知参数: {other}");
            1
        }
    }
}

/// 执行旧数据导入并打印汇总。
fn import_legacy(src_dir: &str) -> i32 {
    let src = std::path::Path::new(src_dir);
    if !src.is_dir() {
        eprintln!("旧数据目录不存在或不是目录: {src_dir}");
        return 1;
    }
    let summary = focusflow_core::migration::import_legacy_data(src);
    let (lines, code) = import_report(&summary);
    for (to_stderr, line) in lines {
        if to_stderr {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
    code
}

/// `--import-legacy` 的结论：**成功才说「完成」**，错误行走 stderr、退出码非 0。
///
/// 旧写法先把「旧数据导入完成」打到 stdout，再把错误逐条打到 stdout —— 挂在计划任务上的
/// 那份日志读起来永远是成功。桌面设置页那条路早已按「有错误就是失败」修过
/// （`commands::import_outcome`），CLI 这半边当时漏了。
///
/// 有错误时也不打「未发现可导入的数据」：那句话会把「一个库都没读成」读成
/// 「旧目录本来就没数据」，正是这条命令最需要说清楚的分岔。
///
/// 返回（按顺序要打印的行, 每行是否走 stderr, 退出码）。命令本体要读真实目录、
/// 还会写当前数据目录，用例起不来，所以判据收在这个纯函数里。
fn import_report(summary: &focusflow_core::migration::ImportSummary) -> (Vec<(bool, String)>, i32) {
    let failed = !summary.errors.is_empty();
    let mut out: Vec<(bool, String)> = Vec::new();
    out.push((false, String::new()));
    out.push((
        failed,
        if failed {
            "=== 旧数据导入未完成 ===".to_string()
        } else {
            "=== 旧数据导入完成 ===".to_string()
        },
    ));
    if summary.year_dbs.is_empty() && summary.copied_aux.is_empty() && !failed {
        out.push((false, "未发现可导入的数据".to_string()));
    }
    for (year, count) in &summary.records_by_year {
        out.push((false, format!("  {year} 年度键鼠: {count} 条记录")));
    }
    if !summary.copied_aux.is_empty() {
        out.push((
            false,
            format!("  附属数据: {}", summary.copied_aux.join(", ")),
        ));
    }
    // 覆盖前的留档路径：选错导入目录时用户靠它找回原数据
    if !summary.backed_up_aux.is_empty() {
        out.push((false, "  原数据已留档（覆盖前）：".to_string()));
        for kept in &summary.backed_up_aux {
            out.push((false, format!("    {kept}")));
        }
    }
    if !summary.archived_orphans.is_empty() {
        out.push((false, "  目标里无主的数据库边车已改名留档：".to_string()));
        for kept in &summary.archived_orphans {
            out.push((false, format!("    {kept}")));
        }
    }
    if !summary.skipped.is_empty() {
        out.push((false, format!("  跳过: {}", summary.skipped.join(", "))));
    }
    if failed {
        out.push((true, "  错误:".to_string()));
        for e in &summary.errors {
            out.push((true, format!("    {e}")));
        }
    }
    out.push((false, String::new()));
    (out, if failed { 1 } else { 0 })
}

/// `--stats` / `--devices` 的周期。
enum Period {
    Today,
    All,
    Days(i64),
}

/// 解析周期参数，语义与 UI 的 `set_period` 完全一致：`-1` = 今日、`0` = 总计、
/// `1..=MAX_QUERY_DAYS` = 最近 N 天，`today` / `all` 是字面量别名。
///
/// 之前这里只 `parse::<i64>()` 成功就用，于是 `-5`、`99999999999` 都能通过，而查询层
/// 会把天数静默钳进 `1..=MAX_QUERY_DAYS` —— 标题写着"最近 -5 天"、拿到的却是 1 天的
/// 数据。诊断工具给出一套对不上的口径，比直接报错更糟。
fn parse_period(arg: &str) -> Result<Period, String> {
    let lower = arg.to_lowercase();
    let n = match lower.as_str() {
        "today" => return Ok(Period::Today),
        "all" => return Ok(Period::All),
        other => other
            .parse::<i64>()
            .map_err(|_| format!("无效的参数: {arg}（应为数字、today 或 all）"))?,
    };
    if !db::queries::is_valid_period(n) {
        return Err(format!(
            "无效的天数: {n}（-1 = 今日，0 = 总计，1..={} = 最近 N 天）",
            db::queries::MAX_QUERY_DAYS
        ));
    }
    Ok(match n {
        -1 => Period::Today,
        0 => Period::All,
        d => Period::Days(d),
    })
}

/// 年度库列不出来、或其中某一年打不开时**必须说话**。
///
/// `available_years()` 与 `get_stats(None, None)` 都把"读不出来"折成空列表 / 偏小的
/// 总数，于是这些诊断命令会打印一个自信而错误的数字、还退回退出码 0。
/// 破坏性命令（`--reset` / `--vacuum` / `--cleanup`）上一批已经改成会报原因的版本，
/// 这里补的是留下来的那半边 —— 一个分不清"没有数据"与"读不到数据"的诊断工具，
/// 是这仓库目前产出最高的一类 bug。
///
/// 判据本体在 `focusflow_core::db::queries::check_years_readable`：这句注释以前还写着
/// "桌面端的导出也要问同一句话"，那个读者随 WebView 删了 —— 原生端的导出与周报读的是各
/// 读数自己交回的 `unreadable`，所以现在问这一句的只剩 CLI。当年那个分叉真发生过（旧那份
/// 导出的模块头写着"逻辑与 CLI 版一致"，照着它写的实现偏偏不一致）。
/// 这里只把错误换成 CLI 用的 String。
fn check_years_readable() -> Result<Vec<i32>, String> {
    db::queries::check_years_readable().map_err(|e| e.to_string())
}

/// 读数自己交回的"这一轮没答上来的问"要说成一段话（纯函数：判据要能断言它说了哪一栏、
/// 哪一年，而不是只在终端上闪一下）。
///
/// 为什么还需要这一层，`check_years_readable` 那道闸不够：它问的是"这个库开得住吗"，
/// 而**库头合法、后半段页坏**的那一份 SQLite 是开得住的 —— 真读到某一栏的行才失败。
/// 那种失败只有真读一遍才知道，所以它住在各条读数的 `unreadable` 里，不在闸里。
/// 少了这一段，`--stats` 会对着一份残缺的读数印出"总活跃次数: N"并退 0，
/// 那正是本文件上面那条注释说的"分不清没有数据与读不到数据"。
fn partial_read_note(cmd: &str, gaps: &[String]) -> Option<String> {
    if gaps.is_empty() {
        return None;
    }
    let mut note = format!(
        "{cmd} 这一轮没读全（{} 问），交出的数字只是下界，不当结论印出：",
        gaps.len()
    );
    for g in gaps {
        note.push_str(&format!("\n  - {g}"));
    }
    Some(note)
}

/// 读命令共同的收尾：读不全就与"打不开"那一支同样拒绝出报告并退 1。
fn reject_partial_read(cmd: &str, gaps: &[String]) -> Option<i32> {
    partial_read_note(cmd, gaps).map(|note| {
        eprintln!("{note}");
        1
    })
}

fn print_stats(_db: &db::Database, period: &str) -> i32 {
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let (total, stats, label, gaps) = match parse_period(period) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(Period::Today) => {
            let d = Local::now().date_naive();
            let r = db::stats_totals_on(d);
            (r.total, r.rows, "今日".to_string(), r.unreadable)
        }
        Ok(Period::All) => {
            let r = db::stats_totals(None, None);
            (r.total, r.rows, "总计".to_string(), r.unreadable)
        }
        Ok(Period::Days(days)) => {
            let r = db::stats_totals(Some(days), None);
            (r.total, r.rows, format!("最近 {days} 天"), r.unreadable)
        }
    };
    if let Some(code) = reject_partial_read("--stats", &gaps) {
        return code;
    }

    println!("\n{}", "=".repeat(50));
    println!("  FocusFlow 活跃统计 - {label}");
    println!("{}", "=".repeat(50));
    println!("  总活跃次数: {}", fmt_thousands(total));
    println!("{}", "-".repeat(50));
    println!("  {:<6}{:<12}{:<12}{:<10}", "排名", "键鼠", "次数", "占比");
    println!("  {}", "-".repeat(40));
    let mut rank = 0;
    let mut sorted: Vec<(&String, &i64)> = stats.iter().collect();
    sorted.sort_by(|a, b| cmp_rank_desc(a.0, a.1, b.0, b.1));
    for (key, count) in sorted {
        rank += 1;
        let percent = if total > 0 {
            format!("{:.1}%", (*count as f64 / total as f64) * 100.0)
        } else {
            "0%".to_string()
        };
        println!(
            "  {rank:<6}{key:<12}{:<12}{percent:<10}",
            fmt_thousands(*count)
        );
        if rank >= RANK_LIMIT {
            break;
        }
    }
    if let Some(note) = rank_tail_note(rank, stats.len()) {
        println!("{note}");
    }
    println!("{}\n", "=".repeat(50));
    0
}

/// 两个统计面板并列时截到第几名。
const RANK_LIMIT: usize = 20;

/// 榜单被截断时补的那半句话 —— `--stats` 与 `--stats-year` 共用一把尺子。
///
/// 以前只有 `--stats` 会说「… 共 N 种键鼠」，而 `--stats-year` 到第 20 名直接 break、
/// 什么都不说：上面印的总计是全量、榜上只有 20 行，两处口径不一致却看不出来。
/// 同一族已经栽过好几次（导出转义、同分破平、鼠标/键盘分组名）——**显示规则抄两遍，
/// 改一漏一**是本仓产出最高的缺陷形状，所以这里收成一处，两个面板各自只调用一次。
fn rank_tail_note(shown: usize, kinds: usize) -> Option<String> {
    (kinds > shown).then(|| format!("  ... 只列前 {shown}，共 {kinds} 种键鼠"))
}

/// 一个周期参数落到查询层的那两个数（days / date）与要印在标题上的那句说法。
///
/// 为什么抽出来共用：`--devices` 与 `--device-keys` 是同一个口径的两扇门，而
/// `--device-keys` 那一扇以前自己写死了"全量"（帮助里明明写着 `[周期]`）——
/// 抄第二份尺子漏掉的就是这一条。抽成一处之后，两条命令对同一个参数给同一个数字。
fn period_window(
    period: &str,
    today: chrono::NaiveDate,
) -> Result<(Option<i64>, Option<chrono::NaiveDate>, String), String> {
    Ok(match parse_period(period)? {
        Period::Today => (None, Some(today), "今日".to_string()),
        Period::All => (None, None, "总计".to_string()),
        Period::Days(days) => (Some(days), None, format!("最近 {days} 天")),
    })
}

/// 设备维度统计：各键鼠设备的输入次数与占比（独立口径，见 device_stats.rs）。
fn print_devices(_db: &db::Database, period: &str) -> i32 {
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let (days, date, label) = match period_window(period, Local::now().date_naive()) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(w) => w,
    };
    let read = match date {
        Some(d) => db::device_totals_on(d),
        None => db::device_totals(days, None),
    };
    let (total, devices, gaps) = (read.total, read.devices, read.unreadable);
    if let Some(code) = reject_partial_read("--devices", &gaps) {
        return code;
    }

    println!("\n{}", "=".repeat(60));
    println!("  FocusFlow 设备统计 - {label}");
    println!("{}", "=".repeat(60));
    println!(
        "  输入总次数: {}（口径：键盘按下 + 鼠标按键 + 滚轮）",
        fmt_thousands(total)
    );
    println!("{}", "-".repeat(60));
    if devices.is_empty() {
        println!("  暂无设备数据（功能上线后开始积累）");
        println!("{}\n", "=".repeat(60));
        return 0;
    }
    println!("  {:<6}{:<44}{:<8}{:<8}", "排名", "设备", "类型", "占比");
    println!("  {}", "-".repeat(56));
    for (rank, dev) in devices.iter().enumerate() {
        let percent = if total > 0 {
            format!("{:.1}%", (dev.count as f64 / total as f64) * 100.0)
        } else {
            "0%".to_string()
        };
        let kind = match dev.kind.as_str() {
            "mouse" => "鼠标",
            "keyboard" => "键盘",
            "hybrid" => "键鼠",
            _ => "未知",
        };
        println!("  {:<6}{:<44}{:<8}{:<8}", rank + 1, dev.name, kind, percent);
    }
    println!("{}\n", "=".repeat(60));
    0
}

/// 前台应用使用时长排行 —— 与界面「应用排行」同一口径（`app_usage` 按天×程序存秒数）。
///
/// 占比的分母用查询交回的**未截断**总时长，不拿榜单求和代替：只列前 N 个却让百分比
/// 加到 100%，是"占前 20 名"被说成"占全部"的同一个毛病。
fn print_apps(_db: &db::Database, period: &str) -> i32 {
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let (days, date, label) = match period_window(period, Local::now().date_naive()) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(w) => w,
    };
    let read = match date {
        Some(d) => db::app_stats_totals_on(d),
        None => db::app_stats_totals(days, None),
    };
    let (total, map, gaps) = (read.total, read.rows, read.unreadable);
    if let Some(code) = reject_partial_read("--apps", &gaps) {
        return code;
    }
    let mut items: Vec<(String, i64)> = map.into_iter().collect();
    items.sort_by(|a, b| cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));

    println!("\n{}", "=".repeat(60));
    println!("  FocusFlow 应用使用时长 - {label}");
    println!("{}", "=".repeat(60));
    println!("  前台总时长: {}", fmt_duration(total));
    println!("{}", "-".repeat(60));
    if items.is_empty() {
        // 「没有应用数据」有两种：确实一直没前台，与 `[app_stats] enabled = false`
        // 关掉了采集。混成一句"暂无数据"就让人去查一个本来就没开功能
        println!("  暂无应用数据（`[app_stats] enabled` 被关掉，或这段时间没识别到前台程序）");
        println!("{}\n", "=".repeat(60));
        return 0;
    }
    println!("  {:<6}{:<40}{:<14}{:<8}", "排名", "应用", "时长", "占比");
    println!("  {}", "-".repeat(56));
    for (rank, (name, secs)) in items.iter().enumerate().take(RANK_LIMIT) {
        let percent = if total > 0 {
            format!("{:.1}%", (*secs as f64 / total as f64) * 100.0)
        } else {
            "0%".to_string()
        };
        println!(
            "  {:<6}{:<40}{:<14}{:<8}",
            rank + 1,
            name,
            fmt_duration(*secs),
            percent
        );
    }
    if items.len() > RANK_LIMIT {
        println!("  ... 只列前 {RANK_LIMIT}，共 {} 个应用", items.len());
    }
    println!("{}\n", "=".repeat(60));
    0
}

/// 每小时活跃分布（固定 24 行）。
///
/// 窗口天数交给 `db::queries::chart_window_days` —— 与界面那三张图、与导出报告的
/// "时间切面"三段同一个答案：`all` 在这里是**近 30 天**而不是全部历史。按小时铺开
/// 几百个"日 × 24"格既没有可读性，也会让命令行与屏幕上各说一套。
fn print_hours(_db: &db::Database, period: &str) -> i32 {
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let parsed = match parse_period(period) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(p) => p,
    };
    let period_val = match parsed {
        Period::Today => -1,
        Period::All => 0,
        Period::Days(n) => n,
    };
    let days = db::queries::chart_window_days(period_val);
    let label = match parsed {
        Period::Today => "今日".to_string(),
        Period::Days(n) => format!("最近 {n} 天"),
        Period::All => format!("总计（按小时这一问只数近 {days} 天，与界面同尺）"),
    };
    let hourly_read = db::hourly_window_totals(days, None);
    if let Some(code) = reject_partial_read("--hours", &hourly_read.unreadable) {
        return code;
    }
    let hourly = hourly_read.hours;
    let total: i64 = hourly.iter().sum();

    println!("\n{}", "=".repeat(60));
    println!("  FocusFlow 每小时活跃 - {label}");
    println!("{}", "=".repeat(60));
    println!("  窗口内总次数: {}", fmt_thousands(total));
    println!("{}", "-".repeat(60));
    if total == 0 {
        println!("  这个窗口里没有任何按小时的记录");
        println!("{}\n", "=".repeat(60));
        return 0;
    }
    for (hour, count) in hourly.iter().enumerate() {
        let percent = if total > 0 {
            format!("{:.1}%", (*count as f64 / total as f64) * 100.0)
        } else {
            "0%".to_string()
        };
        println!(
            "  {hour:>2}时  {:>10}  {:>7}",
            fmt_thousands(*count),
            percent
        );
    }
    println!("{}\n", "=".repeat(60));
    0
}

/// 列出设备标识与展示名：便于手改 device_aliases.json 或配合 --rename-device。
///
/// 周期与 `--devices` 走同一把尺子（`period_window`），默认全量。
fn print_device_keys(_db: &db::Database, period: &str) -> i32 {
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let (days, date, label) = match period_window(period, Local::now().date_naive()) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(w) => w,
    };
    let read = match date {
        Some(d) => db::device_totals_on(d),
        None => db::device_totals(days, None),
    };
    let (total, devices, gaps) = (read.total, read.devices, read.unreadable);
    // 这份列表是"有哪些设备可改"的名册：读不全时它会把读不到的那台**整个漏掉**，
    // 用户接着就会以为那台不存在。
    if let Some(code) = reject_partial_read("--device-keys", &gaps) {
        return code;
    }
    if devices.is_empty() {
        println!("暂无设备数据（{label}口径；设备统计从功能上线后开始积累）");
        return 0;
    }
    println!(
        "\n共 {} 个设备（{label}），输入总次数 {}\n",
        devices.len(),
        fmt_thousands(total)
    );
    for d in &devices {
        println!("  展示名: {}", d.name);
        println!("  自动名: {}", d.auto_name);
        println!("  device_key: {}\n", d.key);
    }
    0
}

/// 给设备取别名：匹配 device_key、展示名或自动名的子串（区分大小写不敏感）。
/// 别名给空字符串表示还原为自动名。
fn rename_device(pattern: &str, alias: &str) -> i32 {
    // 与 `command_will_use_data` 同一口径：预检判为非法（不触发待办搬迁）的参数，
    // 分派后也必须在这里拒绝，不能真去读设备、匹配全部并写别名。
    if !valid_rename_pattern(pattern) {
        eprintln!("匹配文本不能为空或纯空白：空串会匹配所有设备");
        eprintln!("用法: --rename-device <匹配文本> <别名>");
        return 1;
    }
    // 这条是"读一遍统计再写别名"：读不全时给出的匹配结果本身就是残缺的，
    // 而用户会以为设备名改错了（不是没读到）。所以同样要先过这道闸。
    if let Err(e) = check_years_readable() {
        eprintln!("{e}");
        return 1;
    }
    let devices_read = db::device_totals(None, None);
    // 匹配用的名册读不全 ⇒ 要么"未找到匹配的设备"（其实找到了、只是那一年没读到），
    // 要么把改动落到另一台上。这比拒绝出报告更值得拦。
    if let Some(code) = reject_partial_read("--rename-device", &devices_read.unreadable) {
        return code;
    }
    let devices = devices_read.devices;
    let needle = pattern.to_lowercase();
    let matched: Vec<&db::DeviceStat> = devices
        .iter()
        .filter(|d| {
            d.key.to_lowercase().contains(&needle)
                || d.name.to_lowercase().contains(&needle)
                || d.auto_name.to_lowercase().contains(&needle)
        })
        .collect();

    let target = match matched.len() {
        0 => {
            eprintln!("未找到匹配的设备: {pattern}");
            eprintln!("  用 --device-keys 查看全部设备标识");
            return 1;
        }
        1 => matched[0],
        n => {
            eprintln!("匹配到 {n} 个设备，请换更精确的匹配文本（或直接用 device_key）:");
            for d in matched {
                eprintln!("  {:<40} <- {}", d.name, d.key);
            }
            return 1;
        }
    };

    let saved = focusflow_core::device_alias::clamp_alias(alias);
    match focusflow_core::device_alias::set(&target.key, &saved) {
        Ok(_) => {
            if saved.is_empty() {
                println!("已还原为自动名: {}", target.auto_name);
            } else {
                println!("已设别名: {} -> {}", target.auto_name, saved);
            }
            0
        }
        Err(e) => {
            eprintln!("写入别名失败: {e}");
            1
        }
    }
}

/// `--stats-year` 先要回答"这一年能不能查"。
///
/// 三种"读不到"以前印成同一句「总活跃次数: 0」并退 0：清单列不出来、那一年的库
/// 打不开、那一年真的没有库。前两种是**故障**（挂在计划任务上退 0 就是"每天准时
/// 什么都不做却报告成功"），只有第三种才配得上一个 0。
#[derive(Debug)]
enum YearLookup {
    /// 能查（不代表有数据 —— 那一年本身可能就是空的）
    Queryable,
    /// 这一年没有可查的年度库；带着现有年份清单
    NoLibrary(Vec<i32>),
    /// 读不出可靠清单
    Unreadable(String),
}

/// 纯函数版判定，好让三种结局能被单测钉住（`check_years_readable` 要碰真库）。
fn year_lookup(year: i32, readable: Result<Vec<i32>, String>) -> YearLookup {
    match readable {
        Err(e) => YearLookup::Unreadable(e),
        Ok(known) if known.contains(&year) => YearLookup::Queryable,
        Ok(known) => YearLookup::NoLibrary(known),
    }
}

fn print_year_stats(_db: &db::Database, year: i32) -> i32 {
    match year_lookup(year, check_years_readable()) {
        YearLookup::Unreadable(e) => {
            eprintln!("{e}");
            return 1;
        }
        YearLookup::NoLibrary(known) => {
            println!("  {year} 年没有可查的年度库（现有年份: {known:?}）");
            return 0;
        }
        YearLookup::Queryable => {}
    }
    let read = db::stats_totals(None, Some(year));
    if let Some(code) = reject_partial_read(&format!("--stats-year {year}"), &read.unreadable) {
        return code;
    }
    let (total, stats) = (read.total, read.rows);
    println!("\n{}", "=".repeat(50));
    println!("  FocusFlow 活跃统计 - {year} 年度");
    println!("{}", "=".repeat(50));
    println!("  总活跃次数: {}", fmt_thousands(total));
    println!("{}", "-".repeat(50));
    let mut rank = 0;
    let mut sorted: Vec<(&String, &i64)> = stats.iter().collect();
    sorted.sort_by(|a, b| cmp_rank_desc(a.0, a.1, b.0, b.1));
    for (key, count) in sorted {
        rank += 1;
        println!("  {rank:<6}{key:<12}{}", fmt_thousands(*count));
        if rank >= RANK_LIMIT {
            break;
        }
    }
    if let Some(note) = rank_tail_note(rank, stats.len()) {
        println!("{note}");
    }
    println!("{}\n", "=".repeat(50));
    0
}

fn print_list_years(_db: &db::Database) -> i32 {
    let years = match check_years_readable() {
        Ok(y) => y,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if years.is_empty() {
        println!("暂无数据");
        return 0;
    }
    println!("\n有数据的年份：");
    for y in years {
        println!("  {y}");
    }
    println!();
    0
}

/// `--export <格式>` 的目标文件名：**唯一**一处把参数翻成文件名，认不出来就在入口拒掉。
///
/// 旧写法先按 `if fmt == "csv" { "csv" } else { "html" }` 拼出 `focusflow_export.html`，
/// 再往下才在 match 里拒绝未知格式 ⇒ `--export pdf` 这一路先把"要写哪个文件"算了出来，
/// 而且可读性闸门排在格式校验**之前**：一个拼错的格式名会先讨到一句不相干的
/// 「导出的会是一份偏小的数据」。参数对不对得先看参数自己。
fn export_target(fmt: &str) -> Result<std::path::PathBuf, String> {
    let ext = match fmt {
        "csv" => "csv",
        "html" => "html",
        other => return Err(format!("不支持的格式: {other}（可选 csv 或 html）")),
    };
    Ok(std::path::PathBuf::from(format!("focusflow_export.{ext}")))
}

fn export(_db: &db::Database, fmt: &str, period: &str) -> i32 {
    let filepath = match export_target(fmt) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    // 周期先解析：非法值要在这里就停住，不能带着一个猜出来的窗口往下走
    let (days, date, label) = match period_window(period, Local::now().date_naive()) {
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
        Ok(w) => w,
    };
    if let Err(e) = check_years_readable() {
        eprintln!("导出的会是一份偏小的数据：{e}");
        return 1;
    }
    let read = match date {
        Some(d) => db::stats_totals_on(d),
        None => db::stats_totals(days, None),
    };
    // 这份是要留档的文件：读不全时它看起来仍然完整，比屏幕上的一次读数更值得拦
    if let Some(code) = reject_partial_read("--export", &read.unreadable) {
        return code;
    }
    let (total, stats) = (read.total, read.rows);
    // 导出文件名是相对路径 ⇒ 成败都要把**绝对位置**说出来：写到当前目录这件事，
    // 对挂着计划任务的人来说从来不是显然的（当前目录可能是 System32）。
    let target = match std::env::current_dir() {
        Ok(dir) => dir.join(&filepath),
        Err(_) => filepath.clone(),
    };
    // 写哪一格式由那个已经通过校验的文件名决定，不再第二次判 `fmt`
    let outcome = if filepath.extension().is_some_and(|e| e == "csv") {
        export_csv(&filepath, total, &stats, &label)
    } else {
        export_html(&filepath, total, &stats, &label)
    };
    match outcome {
        Ok(()) => {
            println!("已导出到: {}", target.display());
            0
        }
        // 失败的话要说在 stderr，并带上 OS 给的原因和写不出去的那个位置：
        // 旧写法 `.is_ok()` 把错误丢了，`println!("导出失败")` 连目录都不给，
        // 而"当前目录没权限"与"盘满了"用户完全无从区分。
        Err(e) => {
            eprintln!("导出失败（目标 {}）: {e}", target.display());
            1
        }
    }
}

fn export_csv(
    path: &std::path::Path,
    total: i64,
    stats: &std::collections::HashMap<String, i64>,
    period_label: &str,
) -> Result<(), String> {
    let mut sorted: Vec<(&String, &i64)> = stats.iter().collect();
    sorted.sort_by(|a, b| cmp_rank_desc(a.0, a.1, b.0, b.1));
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut out = String::new();
    out.push_str("# FocusFlow 键鼠活跃统计导出\n");
    // 周期名由调用方交进来：以前这里写死「总计」，于是 `--export csv 30` 产出的文件
    // 自称总计、内容却只有 30 天 —— 名字与内容各说一套
    out.push_str(&format!("# 统计周期 {period_label}\n"));
    out.push_str(&format!("# 总活跃次数 {total}\n"));
    out.push_str(&format!("# 导出时间 {now_str}\n\n"));
    out.push_str("排名,键鼠,次数,占比(%)\n");
    let mut rank = 0;
    for (key, count) in sorted {
        rank += 1;
        let percent = if total > 0 {
            format!("{:.2}", (*count as f64 / total as f64) * 100.0)
        } else {
            "0.00".to_string()
        };
        // 键名可能来自导入的旧库（含逗号/引号/公式前缀），必须转义，否则 CSV 串列
        out.push_str(&format!("{rank},{},{count},{percent}\n", csv_field(key)));
    }
    // 带 BOM（Excel 打开中文不乱码），整份内容一次原子替换：直接建文件会先
    // 截断上一份可用报告，写盘中途失败（盘满/配额）时旧报告就找不回来了。
    let mut body = String::from("\u{feff}");
    body.push_str(&out);
    focusflow_core::config::atomic_write(path, &body)
        .map_err(|e| format!("写 {} 失败: {e:#}", path.display()))
}

fn export_html(
    path: &std::path::Path,
    total: i64,
    stats: &std::collections::HashMap<String, i64>,
    period_label: &str,
) -> Result<(), String> {
    let mut sorted: Vec<(&String, &i64)> = stats.iter().collect();
    sorted.sort_by(|a, b| cmp_rank_desc(a.0, a.1, b.0, b.1));
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut rows = String::new();
    let mut rank = 0;
    for (key, count) in sorted {
        rank += 1;
        let percent = if total > 0 {
            format!("{:.2}%", (*count as f64 / total as f64) * 100.0)
        } else {
            "0.00%".to_string()
        };
        let bar_width = if total > 0 {
            (*count as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        // 键名未转义会污染报告 HTML（`<`/`&` 被当标记解析）
        rows.push_str(&format!(
            r#"<tr><td class="rank">{rank}</td><td class="key">{}</td><td class="count">{}</td><td class="percent"><div class="bar-container"><div class="bar" style="width:{bar_width:.1}%"></div><span>{percent}</span></div></td></tr>"#,
            html_escape(key),
            fmt_thousands(*count)
        ));
    }
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8">
<title>FocusFlow 活跃统计报告</title>
<style>
    body {{ font-family: "Segoe UI", "Microsoft YaHei", sans-serif; margin: 40px; background: #f5f5f5; }}
    .container {{ max-width: 800px; margin: 0 auto; background: white; padding: 30px; border-radius: 8px; }}
    h1 {{ color: #0078d4; }}
    .meta {{ color: #666; margin-bottom: 20px; }}
    .total {{ font-size: 28px; font-weight: bold; color: #0078d4; }}
    table {{ width: 100%; border-collapse: collapse; margin-top: 20px; }}
    th {{ background: #0078d4; color: white; padding: 12px; }}
    td {{ padding: 10px; border-bottom: 1px solid #eee; }}
    .bar-container {{ position: relative; min-width: 200px; }}
    .bar {{ background: #0078d4; height: 20px; border-radius: 3px; opacity: 0.3; }}
    .bar-container span {{ position: absolute; left: 8px; top: 2px; }}
</style>
</head>
<body>
<div class="container">
    <h1>FocusFlow 活跃统计报告</h1>
    <div class="meta"><div>统计周期：{period_label}</div><div>导出时间：{now_str}</div></div>
    <div class="total">总活跃次数：{}</div>
    <table>
        <thead><tr><th>排名</th><th>键鼠</th><th>次数</th><th>占比</th></tr></thead>
        <tbody>{rows}</tbody>
    </table>
</div>
</body>
</html>"#,
        fmt_thousands(total)
    );
    // 与 CSV / 桌面端同一份原子写：已有报告只能在整份新内容落成后才会被替换。
    focusflow_core::config::atomic_write(path, &html)
        .map_err(|e| format!("写 {} 失败: {e:#}", path.display()))
}

/// `--reset` 在向人要确认**之前**必须先看清要清哪些库（三种结局；纯函数好钉住）。
#[derive(Debug)]
enum ResetPlan {
    /// 列不出来，或列出来的年度库里有打不开的：不能让人对着一份看不见的清单按 yes。
    ///
    /// 这里刻意是"整套操作都不做"而不是"清能清的那几个"：确认这一步的意义就在于
    /// 用户知道自己批准的是什么，一份缺了年份的清单已经不是他批准的那件事了。
    Blocked(String),
    /// 一套可清的年度库都没有 ⇒ 没有破坏性可做，连"输入 yes"都不该讨
    /// （`reset_all_data` 清的就是这批库：逐年 DELETE 聚合表与 `devices`）。
    NothingToClear,
    /// 确认提示里逐条列出的年份，与 `reset_all_data` 将要处理的清单同一来源。
    Confirm(Vec<i32>),
}

fn reset_plan(
    readable: Result<Vec<i32>, String>,
    year_files: Result<Vec<i32>, String>,
) -> ResetPlan {
    let readable = match readable {
        Ok(years) => years,
        Err(e) => return ResetPlan::Blocked(e),
    };
    // reset_all_data 清的是磁盘上**全部** focusflow_YYYY.db（含没有聚合行的空壳库，
    // 它们可能还留着导入指纹/设备登记），不能只按 try_available_years 的"有聚合行"
    // 名单判断有没有东西可清：否则空壳库连确认都不进、原样留着指纹，下次导入被跳过。
    let mut years = match year_files {
        Ok(years) => years,
        Err(e) => return ResetPlan::Blocked(e),
    };
    for y in readable {
        if !years.contains(&y) {
            years.push(y);
        }
    }
    years.sort_unstable();
    years.dedup();
    if years.is_empty() {
        ResetPlan::NothingToClear
    } else {
        ResetPlan::Confirm(years)
    }
}

#[cfg(windows)]
struct ResetMutexGuard(Vec<windows::Win32::Foundation::HANDLE>);

#[cfg(windows)]
impl Drop for ResetMutexGuard {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
        }
    }
}

/// 尝试创建一个命名互斥体：
/// Ok(Some(handle)) = 本次新建成功（由调用方持有）；
/// Ok(None) = 已存在（别的实例正握着它）；
/// Err = CreateMutexW 本身失败（无权创建等）。
#[cfg(windows)]
fn try_acquire_mutex(name: &[u16]) -> Result<Option<windows::Win32::Foundation::HANDLE>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }
        .map_err(|e| format!("原生端单实例互斥锁创建失败：{e}"))?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let _ = unsafe { CloseHandle(handle) };
        return Ok(None);
    }
    Ok(Some(handle))
}

#[cfg(all(windows, test))]
fn lock_native_instance(name: &[u16]) -> Result<ResetMutexGuard, String> {
    match try_acquire_mutex(name)? {
        Some(handle) => Ok(ResetMutexGuard(vec![handle])),
        None => Err("FocusFlow 仍在运行，请先从托盘退出后再清空统计".to_string()),
    }
}

/// 原生端当前会抢的互斥体名（Global 与 Local 两个作用域，按当前用户 SID 与
/// FOCUSFLOW_INSTANCE_SUFFIX 生成）。命名与 desktop-native 的 already_running
/// 共用 core::instance_lock —— 旧代码在这里硬编码无 SID 的 Global 旧名，而原生端
/// 实际持有的是带 SID 的名字（受限会话还可能是 Local），于是永远抢得到、永远拦不住。
#[cfg(windows)]
fn native_instance_names() -> Vec<String> {
    let sid = focusflow_core::instance_lock::current_user_sid_string();
    let tag = focusflow_core::instance_lock::instance_suffix_from_env();
    ["Global", "Local"]
        .into_iter()
        .map(|scope| {
            let base = focusflow_core::instance_lock::instance_mutex_name(scope, sid.as_deref());
            focusflow_core::instance_lock::instance_name_with_suffix(base, tag.as_deref())
        })
        .collect()
}

/// 依次检查原生端可能持有的每一把同名互斥体：任何一把已存在 ⇒ 原生端在运行，拒绝；
/// 全都不存在 ⇒ 把能创建的都拿在手里当守卫，阻止原生端在破坏性操作期间启动。
#[cfg(windows)]
fn lock_native_instance_for_names(
    names: &[String],
    purpose: &str,
) -> Result<ResetMutexGuard, String> {
    let mut held: Vec<windows::Win32::Foundation::HANDLE> = Vec::new();
    let mut api_errors: Vec<String> = Vec::new();
    for name in names {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        match try_acquire_mutex(&wide) {
            Ok(Some(handle)) => held.push(handle),
            Ok(None) => {
                for h in held {
                    let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
                }
                return Err(format!("FocusFlow 仍在运行，请先从托盘退出后再{purpose}"));
            }
            Err(e) => api_errors.push(format!("{name}: {e}")),
        }
    }
    if held.is_empty() {
        return Err(format!(
            "原生端单实例互斥锁创建失败：{}",
            api_errors.join("；")
        ));
    }
    Ok(ResetMutexGuard(held))
}

#[cfg(windows)]
fn lock_native_for_reset() -> Result<ResetMutexGuard, String> {
    lock_native_instance_for_names(&native_instance_names(), "清空统计")
}

#[cfg(not(windows))]
fn lock_native_for_reset() -> Result<(), String> {
    Ok(())
}

/// 恢复走与 `--reset` 同一把单实例锁：正在跑的实例握着写线程与连接，
/// 这时候替换年度库就是「半份库」。
#[cfg(windows)]
fn lock_native_for_restore() -> Result<ResetMutexGuard, String> {
    lock_native_instance_for_names(&native_instance_names(), "恢复备份")
}

#[cfg(not(windows))]
fn lock_native_for_restore() -> Result<(), String> {
    Ok(())
}

fn reset(_db: &db::Database) -> i32 {
    // 先做一次快速占锁：原生端可能只有未落库增量，年度库看起来还是空壳，
    // 但不能因此报“没什么可清”并把内存里那批留给它随后写回。
    if let Err(e) = lock_native_for_reset() {
        eprintln!("{e}；本次没有改动任何数据");
        return 1;
    }
    // 确认提示必须说清楚要清的是哪一套库、哪些年份：这是唯一一个有确认的破坏性命令，
    // 而它原先只写"清空所有记录"—— 用户无从发现 `FOCUSFLOW_APP_DIR` 还指着真实数据目录。
    //
    // 清单走 `check_years_readable`，与 `reset_all_data` 里 `years_or_record` 同一把尺子。
    // 原先这里用 `available_years()`：它把"目录读不出来"和"每个年度库都打不开"都折成
    // `[]` ⇒ 提示里印一个空的 `[]` 还照旧讨一次 yes，用户在看不见要清什么的情况下
    // 确认了破坏性操作，而真正的失败要到下一步才听得见（那时执行前快照都已经做过了）。
    let years = match reset_plan(
        check_years_readable(),
        focusflow_core::db::maintenance::year_db_files_for_reset(),
    ) {
        ResetPlan::Blocked(e) => {
            eprintln!("无法确认要清空哪些库，已取消（没有改动任何数据）: {e}");
            return 1;
        }
        ResetPlan::NothingToClear => {
            // 没有年度库不等于没有统计可清：汉字统计库独立成库，可能只有它在。
            if !hanzi_db_exists() {
                println!(
                    "没有需要清空的统计库（数据目录 {} 里既没有 focusflow_年份.db，也没有 {}）",
                    focusflow_core::paths::data_dir().display(),
                    focusflow_core::hanzi::store::DB_FILE_NAME
                );
                return 0;
            }
            Vec::new()
        }
        ResetPlan::Confirm(years) => years,
    };
    if years.is_empty() {
        println!(
            "警告：将清空数据目录 {} 下汉字统计库（{}）的全部记录（当前没有年度库文件）\n输入 yes 确认: ",
            focusflow_core::paths::data_dir().display(),
            focusflow_core::hanzi::store::DB_FILE_NAME
        );
    } else {
        println!(
            "警告：将清空数据目录 {} 下这些年份的全部统计记录（含空壳库的导入指纹/设备登记）：{years:?}，以及汉字统计库 {} 的全部记录\n输入 yes 确认: ",
            focusflow_core::paths::data_dir().display(),
            focusflow_core::hanzi::store::DB_FILE_NAME
        );
    }
    use std::io::BufRead;
    let mut line = String::new();
    let stdin = std::io::stdin();
    // 三种结局分开：读到 yes / 读到了别的回答（用户自己不改口）/ 根本没读到（管道断了、
    // 计划任务把 stdin 关掉 ⇒ `read_line` 回 `Ok(0)`，一个字节也没有）。
    // 第三种从前落在第二种里：屏上是一句「已取消」、退出码 0 —— 对只认退出码的调度器
    // 这就是"这一轮跑完了"，而它连问都没问到；注释原本承诺过要分清这两件事。
    match classify_confirmation(stdin.lock().read_line(&mut line), &line) {
        ConfirmRead::Unreadable(why) => {
            eprintln!("读不到确认输入，已取消（没有改动任何数据）: {why}");
            return 1;
        }
        ConfirmRead::Declined => {
            println!("已取消");
            return 0;
        }
        ConfirmRead::Approved => {}
    }
    let _native_guard = match lock_native_for_reset() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("{e}；本次没有改动任何数据");
            return 1;
        }
    };
    let report = db::maintenance::reset_all_data();
    // 快照没兜住 ⇒ 在说"已清空"之前先把这句说出口（stderr，退出码不变：
    // 删除确实做完了）。以前这句话只在 `logs/` 里，终端上看到的是一句干净的"已清空"。
    if let Some(w) = report.snapshot_warning.as_deref() {
        eprintln!("{w}");
    }
    if report.incomplete() {
        eprintln!(
            "只清掉了一部分：{}（这些年份已回滚，行还在）。\
             先关掉正在运行的 FocusFlow 再重试。",
            report.why_incomplete()
        );
        return 1;
    }
    println!(
        "所有统计记录已清空 (年度库 {} 行，汉字统计 {} 行)",
        fmt_thousands(report.deleted),
        fmt_thousands(report.aux_deleted)
    );
    0
}

/// 汉字统计辅助库是否已在数据目录里（`--reset` 判断「有没有东西可清」用）。
fn hanzi_db_exists() -> bool {
    let path = focusflow_core::paths::data_dir().join(focusflow_core::hanzi::store::DB_FILE_NAME);
    match std::fs::metadata(&path) {
        Ok(m) => m.is_file(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        // 问不出来不等于确认没有：按「可能有」处理，别把 --reset 直接说成无事可做退 0；
        // 真去清时 reset_all_data 会如实报告它打得开/清得掉与否。
        Err(e) => {
            eprintln!(
                "汉字统计库 {} 此刻查不出来（{e}）；按可能有数据处理，不当作没有东西可清",
                path.display()
            );
            true
        }
    }
}

/// 一份备份文件/时间戳 → 要恢复的那一组的时间戳。
///
/// 只认两种输入：`--list-backups` 印出来的时间戳，或 **`backup/` 目录里**的一份备份文件。
/// 后者必须做目录校验：从别处拷来的同名文件不能拿来盖掉当前库（那也是"顺手做了个
/// 不在卡片上的功能"）。
fn restore_stamp_from_arg(arg: &str) -> Result<String, String> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Err("恢复的时间戳不能是空的".to_string());
    }
    let looks_like_path =
        trimmed.contains('\\') || trimmed.contains('/') || trimmed.ends_with(".db");
    if !looks_like_path {
        if !backup_stamp_shape_ok(trimmed) {
            return Err(format!(
                "认不出时间戳「{trimmed}」：请用 --list-backups 印出的时间戳，或 backup/ 目录里的一份备份文件名"
            ));
        }
        return Ok(trimmed.to_string());
    }
    let backup = focusflow_core::paths::backup_dir();
    let raw = std::path::Path::new(trimmed);
    let path = match raw.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => raw.to_path_buf(),
        // 只给了一个文件名：按 `backup/` 里的那份算。
        _ => backup.join(trimmed),
    };
    let parent = path.parent().unwrap_or(&backup);
    let backup_c = backup.canonicalize().unwrap_or_else(|_| backup.clone());
    let parent_c = parent
        .canonicalize()
        .map_err(|e| format!("读不回来路径 {}（{e}）", parent.display()))?;
    if parent_c != backup_c {
        return Err(format!(
            "{} 不在备份目录 {} 里；只认 backup/ 下自己的备份",
            path.display(),
            backup.display()
        ));
    }
    focusflow_core::db::maintenance::stamp_of_backup_file(&path)
        .ok_or_else(|| format!("认不出这个备份文件名的时间戳：{}", path.display()))
}

/// `--list-backups`：把可整组恢复的备份列出来（时间戳 / 组 / 大小）。
fn list_backups() -> i32 {
    let sets = match db::maintenance::list_backup_sets() {
        Ok(sets) => sets,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if sets.is_empty() {
        println!(
            "备份目录里还没有可恢复的备份组（{}）",
            focusflow_core::paths::backup_dir().display()
        );
        return 0;
    }
    println!(
        "备份目录：{}",
        focusflow_core::paths::backup_dir().display()
    );
    for set in sets {
        let side = if set.skipped > 0 {
            format!("（另有 {} 份状态文件，恢复时不包含）", set.skipped)
        } else {
            String::new()
        };
        println!("  {}  {} 份库{side}", set.stamp, set.dbs.len());
        for db_file in set.dbs {
            println!(
                "      {:<14} {:>9} 字节  {}",
                db_file.unit, db_file.len, db_file.name
            );
        }
    }
    0
}

/// `--restore`：确认后按时间点整组恢复（恢复前自动快照）。
///
/// 与 `--reset` 同一套口径：先占一次单实例锁（正在跑的实例还在写库时不许动）、
/// 把要覆盖的库逐一点名、要一个 yes；没问到（stdin 关了）不算同意。
fn restore(arg: &str) -> i32 {
    let stamp = match restore_stamp_from_arg(arg) {
        Ok(stamp) => stamp,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    // 先做一次快速占锁：原生端可能只有未落库增量，等问完 yes 再发现就太晚了。
    if let Err(e) = lock_native_for_restore() {
        eprintln!("{e}；本次没有改动任何数据");
        return 1;
    }
    let sets = match db::maintenance::list_backup_sets() {
        Ok(sets) => sets,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let Some(set) = sets.iter().find(|s| s.stamp == stamp) else {
        eprintln!("备份目录里没有时间戳为 {stamp} 的备份组；先 --list-backups 看一眼");
        return 1;
    };
    let units: Vec<&str> = set.dbs.iter().map(|d| d.unit.as_str()).collect();
    println!(
        "警告：将用备份 {} 覆盖当前库：{units:?}\n输入 yes 确认: ",
        set.stamp
    );
    if set.skipped > 0 {
        println!(
            "      另有 {} 份状态文件（别名/插件状态）不恢复",
            set.skipped
        );
    }
    println!("      恢复前会先做一次快照；剪贴板原图与截图不在备份里。");
    use std::io::BufRead;
    let mut line = String::new();
    let stdin = std::io::stdin();
    match classify_confirmation(stdin.lock().read_line(&mut line), &line) {
        ConfirmRead::Unreadable(why) => {
            eprintln!("读不到确认输入，已取消（没有改动任何数据）: {why}");
            return 1;
        }
        ConfirmRead::Declined => {
            println!("已取消");
            return 0;
        }
        ConfirmRead::Approved => {}
    }
    let _native_guard = match lock_native_for_restore() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("{e}；本次没有改动任何数据");
            return 1;
        }
    };
    match db::maintenance::restore_set(&stamp) {
        Err(e) => {
            eprintln!("恢复失败：{e}");
            1
        }
        Ok(report) => {
            // 快照没兜住 ⇒ 先说那句话（退出码不变：恢复本身做完了）。
            if let Some(w) = report.snapshot.as_deref() {
                eprintln!("{w}");
            }
            println!(
                "已从备份 {} 恢复 {} 份库：{:?}",
                stamp,
                report.restored.len(),
                report.restored
            );
            if !report.skipped.is_empty() {
                println!("这些没有恢复（V1 只恢复数据库）：{:?}", report.skipped);
            }
            println!("剪贴板原图与截图不在备份里，恢复后保持现状。");
            0
        }
    }
}

/// `--stats-year <年份>` 的取值口径：1000..=9999（四位数）。
///
/// 旧代码只 `parse::<i32>()`，于是 `--stats-year 0`、`-5`、`99999` 都能进去跑一圈，
/// 而给出来的却是与"那一年真的没数据"一模一样的那句「总活跃次数: 0」+ 退 0。
/// 下界取 1000 而不是 1970：年份就是年度库文件名的一部分（`focusflow_2026.db`），
/// `paths::is_year_db_file` 只认四位十进制，再小的数字连库都拼不出来；而 1970 **之前**
/// 的记录现在有自己的年份库（core 的 `day_key_to_date` 已能解负 `day_key`，归档那侧
/// 会把它们搬进 `focusflow_1969.db` 这类真实年份），所以 `--stats-year 1969` 是个合法
/// 问题，不该被当成笔误拒掉。
fn parse_stats_year(raw: &str) -> Result<i32, String> {
    let year = raw
        .trim()
        .parse::<i32>()
        .map_err(|_| format!("无效的年份: {raw}（需要 1000..=9999 的四位数字）"))?;
    if !(1000..=9999).contains(&year) {
        return Err(format!(
            "年份 {year} 不在可查范围（1000..=9999）内：年度库的文件名是 focusflow_YYYY.db，\
             四位数之外的年份没有对应的库"
        ));
    }
    Ok(year)
}

/// `--cleanup` 的结论：**先**判有没有失败，再决定说哪句话。
///
/// 旧写法把「已删除 N 条」排在 `incomplete()` 之前，于是一轮"每个库都没打开"的清理
/// 也会先往 stdout 打出「已删除 30 天前的记录 0 条」—— 看着就是成功，而这条命令是
/// 挂在计划任务上的（第 57 轮 `c4aee24` 已经定过口径：结论必须带上失败项）。
/// 返回（要打的那句, 退出码）。
fn cleanup_outcome(days: i64, report: &db::maintenance::MaintenanceReport) -> (String, i32) {
    // 那句话由 core 说一遍（`cleanup_line`，与 `vacuum_line` 同一族）：界面上的
    // 「按日期清理」要把同一个结果说成同一句话，两把尺子就会出现"命令行说未完成、
    // 按钮报已删除 0 条"。这里只决定退出码。
    (
        db::maintenance::cleanup_line(days, report),
        if report.incomplete() { 1 } else { 0 },
    )
}

/// `--backup` 的结论：**先**判有没有失败的库，再决定说哪句话。返回（要打的那句, 退出码）。
///
/// 与 `cleanup_outcome` 同一族、同一条口径（`c4aee24` 定下的）：`Done` 里的 `count` 是
/// "成功份数"，5 个库里只成 1 个也算 `Done`。旧写法先把「备份完成」打到 stdout，
/// 再往 stderr 补一句不完整 ⇒ 挂在计划任务上的那份日志读起来是成功。
///
/// "到底兜住了没有"不在这里重写：判据用 core 的 `BackupOutcome::is_complete()`。
/// 旧设置页那句结论（`backup_message`）调的也是这一个函数；原生设置页没有调它，它按
/// `BackupOutcome` 三个臂各自成句，Done 臂的判据同样是 `failed` 为空 —— 同形，但是第二份。
/// 这个判据先前就在两个界面各抄了一遍 `failed.is_empty()`，桌面那一份抄成了 `Ok`
/// ⇒ 部分失败在设置页上照样是一片绿字。三句话（完成 / 不完整 / 无事可做）都在这里挑。
/// `--vacuum` 的结局：话由 core 的 `vacuum_line` 说**一遍**（设置页的「立即压缩」用的是
/// 同一句），这里只加"原因见日志"与退出码。
///
/// 旧写法是 `if incomplete { eprintln!(压缩未完成) } else { println!("压缩完成") }`：
/// 一套库都没扫到时 `failed_years`/`dir_error` 都空 ⇒ 明明什么都没做，终端却说「压缩完成」。
/// 退出码仍按既有口径保持 0（空目录不是失败，`--backup`/`--reset` 两侧早就这么定了）。
fn vacuum_outcome(report: &db::maintenance::MaintenanceReport) -> (String, i32) {
    let line = db::maintenance::vacuum_line(report);
    if report.incomplete() {
        (format!("{line}（原因见日志）"), 1)
    } else {
        (line, 0)
    }
}

/// 一行话该进 stdout 还是 stderr：只有退出码 0 才归 stdout。
/// 这几条命令都挂在计划任务上，"说了没做"与"失败只出现在另一个流里"都是缺陷。
fn emit_line(line: &str, code: i32) {
    if code == 0 {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
}

/// `--reset` 那句确认读到的三种结局。
///
/// 「批准」「自己不改口」「没问到」必须是三个值：只认退出码的调度器把第三种读成第二种时，
/// 它看到的是"这一轮跑完了、用户自己说不清"，而真实情况是这道确认**根本没被回答过**。
#[derive(Debug, PartialEq, Eq)]
enum ConfirmRead {
    Approved,
    Declined,
    /// `Ok(0)`（EOF，一个字节都没读到）或管道报错。带着能说出口的原因。
    Unreadable(String),
}

/// 把「读这一次确认」的结果分成上面那三种。与真读输入的调用点分开写，是为了让
/// EOF 那一支能被直接钉住 —— 手工喂一个关掉的 stdin 给整条命令不是判据，是眼验。
fn classify_confirmation(read: std::io::Result<usize>, line: &str) -> ConfirmRead {
    match read {
        Err(e) => ConfirmRead::Unreadable(format!("读输入失败: {e}")),
        Ok(0) => ConfirmRead::Unreadable(
            "输入在读到任何一个字节之前就结束了（stdin 是空的或被关掉了）".to_string(),
        ),
        Ok(_) => {
            if line.trim().eq_ignore_ascii_case("yes") {
                ConfirmRead::Approved
            } else {
                ConfirmRead::Declined
            }
        }
    }
}

fn backup_outcome(outcome: &db::maintenance::BackupOutcome) -> (String, i32) {
    use db::maintenance::BackupOutcome as B;
    match outcome {
        B::Done {
            first,
            count,
            failed,
            listing_gaps,
            ..
        } => {
            let line = format!("{}（共 {count} 份）", first.display());
            // 拷贝前那批增量没等到 ⇒ "完成"那句必须带这一条（这条命令挂在计划任务上，
            // 收 stdout 的那一份记录就是唯一的读者）
            let tail = if outcome.missed_batch() {
                format!("；{}", db::maintenance::batch_missed_note())
            } else {
                String::new()
            };
            // 条目连名字都没有、进不了 `failed`，但同样是"没看全"：只报库名会让
            // 「目录里有东西列不出来」整条消失在这句里。
            let mut holes: Vec<String> = Vec::new();
            if !failed.is_empty() {
                holes.push(format!("这些库没能产出通过校验的备份: {failed:?}"));
            }
            if !listing_gaps.is_empty() {
                holes.push(format!("目录里有条目列不出来: {listing_gaps:?}"));
            }
            if outcome.is_complete() {
                (format!("备份完成: {line}{tail}"), 0)
            } else {
                (
                    format!("备份不完整: {}（{line}仍然有效）{tail}", holes.join("；")),
                    1,
                )
            }
        }
        // 没东西可备份不是失败：挂计划任务时退 1 会让用户以为天天在坏，
        // 而真失败的那一次也混在同一句话里看不出来
        B::NothingToDo => (
            "没有需要备份的数据库（新建/刚重置过，或历史库都与上次一致）".to_string(),
            0,
        ),
        B::Failed { reason } => (format!("备份失败: {reason}"), 1),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::lock_native_instance;
    use super::{
        backup_outcome, cleanup_outcome, export_csv, export_html, export_target, import_report,
        max_args, parse_period, parse_stats_year, partial_read_note, period_window,
        print_list_years, print_stats, rank_tail_note, reject_partial_read, run, vacuum_outcome,
        valid_rename_pattern, year_lookup, Period, YearLookup,
    };
    #[cfg(windows)]
    use super::{lock_native_for_reset, lock_native_for_restore, native_instance_names};
    use super::{reset_plan, ResetPlan};
    use focusflow_core::db::maintenance::MaintenanceReport;

    /// `--export` 的格式参数必须先看它自己，而不是先算出一个文件名。
    ///
    /// 旧写法 `if fmt == "csv" { "csv" } else { "html" }` 把任何未知格式都拼成
    /// `focusflow_export.html`，之后才在 match 里拒绝 —— 于是一个拼错的格式名先拿到了
    /// 一个不相干的目标文件，又（因为可读性闸门排在它前面）先讨到一句
    /// 「导出的会是一份偏小的数据」。反向腿钉的就是这一点：认不出来时**不许**报出文件名。
    #[test]
    fn an_unsupported_export_format_never_names_a_target_file() {
        assert_eq!(
            export_target("csv").unwrap(),
            std::path::PathBuf::from("focusflow_export.csv")
        );
        assert_eq!(
            export_target("html").unwrap(),
            std::path::PathBuf::from("focusflow_export.html")
        );
        for bad in ["pdf", "CSV", "", "csv ", "htm"].iter() {
            let e = export_target(bad).expect_err("不是受支持的格式，应当被拒");
            assert!(
                !e.contains("focusflow_export"),
                "被拒的格式不该看到一个目标文件名：{e}"
            );
            assert!(e.contains("格式"), "要说明拒的是哪一类参数：{e}");
        }
    }

    /// 榜单截断那句「共 N 种键鼠」必须两个面板共用，而且没截断时不许说话。
    ///
    /// `--stats` 一直有这句、`--stats-year` 到第 20 名直接 break 一个字不吱 ——
    /// 上面印的总计是全量、榜上只有 20 行，两处口径不一致却看不出来。
    /// 「显示规则抄两遍，改一漏一」是本仓产出最高的一类缺陷（导出转义、同分破平、
    /// 鼠标/键盘分组名都栽过），所以这里把话收成一处，两个面板各调用一次。
    #[test]
    fn the_rank_truncation_note_only_appears_when_rows_were_dropped() {
        let note = rank_tail_note(20, 113).expect("113 种只列了 20，必须声明");
        assert!(
            note.contains("只列前 20") && note.contains("共 113"),
            "既要说出看见了几行、也要说出全量：{note}"
        );
        assert_eq!(
            rank_tail_note(20, 20),
            None,
            "刚好 20 种＝一行没丢，不该有省略号"
        );
        assert_eq!(rank_tail_note(5, 5), None);
        assert_eq!(rank_tail_note(0, 0), None, "空榜不声明");
        assert!(
            rank_tail_note(20, 21).is_some(),
            "多一种也是截断 —— 全量总计与榜上的行数对不上时必须说出来"
        );

        // 接线腿：两个面板都必须真的说这句话。纯函数自己绿不等于有人调它 ——
        // 这条缺陷原本的形状就是"一处说、一处不说"。
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        for name in ["print_stats", "print_year_stats"].iter() {
            let at = prod
                .find(&format!("fn {name}("))
                .unwrap_or_else(|| panic!("面板函数不见了：{name}"));
            let rest = &prod[at..];
            let body = &rest[..rest[1..].find("\nfn ").map(|n| n + 1).unwrap_or(rest.len())];
            assert!(
                body.contains("rank_tail_note(rank, stats.len())"),
                "{name} 调用截断声明时没把**实际行数与全量**传进去 —— 那句话就永远说不出口"
            );
            assert!(
                body.contains("RANK_LIMIT"),
                "{name} 还自己写死着截断行数，两处上限会分叉"
            );
        }
    }

    /// 保留天数与结论那两句都在 core（`parse_keep_days` / `cleanup_line`），这一头只许调用、
    /// 不许再抄一份 —— 界面上的「按日期清理」用的是同一把尺子，命令行自己留一把就会出现
    /// "同一个天数、从按钮删和从命令行删是两种结果"。
    ///
    /// 边界值本身（0 / 负数 / 非整数 / 大得离谱）的用例随函数搬进了 core 的
    /// `keep_days_argument_is_bounded`：旧代码只挡 `< 1`，于是 `--cleanup 3000` 与
    /// `--cleanup 999999` 一路放行，而它们实际等价于"把历史全删了"。
    #[test]
    fn cleanup_takes_both_calipers_from_core() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let at = src.find("#[cfg(test)]").expect("测试模块的起点找不到了");
        let prod = &src[..at];
        assert!(
            !prod.contains("fn parse_keep_days("),
            "命令行又自己定义了一把天数尺子"
        );
        assert!(
            !prod.contains("清理未完成："),
            "结论那句话又在这里重写了一遍（core 的 cleanup_line 是唯一出处）"
        );
        let arm_at = prod
            .find("\"--cleanup\" =>")
            .expect("--cleanup 那条分派不见了");
        let arm = &prod[arm_at..];
        let arm = &arm[..arm
            .find("\"--import-legacy\" =>")
            .expect("下一条分派不见了")];
        assert!(
            arm.contains("db::maintenance::parse_keep_days("),
            "分派没走 core 那把尺子"
        );
    }

    /// 周期参数必须与 UI 的 `set_period` 同一口径，越界值要报错而不是被静默钳制。
    #[test]
    fn period_argument_matches_the_ui_semantics() {
        assert!(matches!(parse_period("today"), Ok(Period::Today)));
        assert!(matches!(parse_period("ALL"), Ok(Period::All)));
        assert!(matches!(parse_period("7"), Ok(Period::Days(7))));
        // -1 / 0 在 UI 里就是今日 / 总计，之前会被印成"最近 -1 天""最近 0 天"
        assert!(matches!(parse_period("-1"), Ok(Period::Today)));
        assert!(matches!(parse_period("0"), Ok(Period::All)));
        // 越界与非法：以前 -5 会被钳成 1 天、99999999999 被钳成上限，
        // 表格照出、标题却印着原始数字
        for bad in ["-5", "99999999999", "abc", "", " "].iter() {
            assert!(parse_period(bad).is_err(), "{bad} 应当被拒绝");
        }
    }
    use std::collections::HashMap;

    /// 回归：CLI 导出曾直接拼接键名 —— 带逗号的键名会让 CSV 串列、
    /// 带 `<`/`&` 的键名会污染 HTML 报告。两者必须与 GUI 导出同样转义。
    #[test]
    fn cli_exports_escape_key_names() {
        let mut stats: HashMap<String, i64> = HashMap::new();
        stats.insert("a,b".to_string(), 5);
        stats.insert("=cmd()".to_string(), 3);
        stats.insert("<b>x&y</b>".to_string(), 2);

        let dir = std::env::temp_dir().join(format!("ff_cli_export_{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let csv = dir.join("out.csv");
        let html = dir.join("out.html");
        let _ = std::fs::remove_file(&csv);
        let _ = std::fs::remove_file(&html);

        export_csv(&csv, 10, &stats, "最近 30 天").expect("CSV 导出应成功");
        export_html(&html, 10, &stats, "最近 30 天").expect("HTML 导出应成功");

        let csv_text = std::fs::read_to_string(&csv).expect("读 CSV");
        assert!(
            std::fs::read(&csv)
                .expect("读 CSV 字节")
                .starts_with(&[0xEF, 0xBB, 0xBF]),
            "CSV 仍要带 UTF-8 BOM（Excel 中文不乱码）"
        );
        // 文件里那个周期名必须就是调用方交来的那一个：以前两处都写死「总计」，
        // 于是 `--export csv 30` 产出的文件自称总计、装的却是 30 天
        assert!(
            csv_text.contains("# 统计周期 最近 30 天"),
            "CSV 的周期名没跟着参数走: {csv_text}"
        );
        assert!(csv_text.contains("\"a,b\""), "逗号字段应加引号: {csv_text}");
        assert!(
            csv_text.contains("'=cmd()"),
            "公式注入应加前导引号: {csv_text}"
        );

        let html_text = std::fs::read_to_string(&html).expect("读 HTML");
        assert!(
            html_text.contains("统计周期：最近 30 天"),
            "HTML 的周期名没跟着参数走: {html_text}"
        );
        assert!(
            html_text.contains("&lt;b&gt;x&amp;y&lt;/b&gt;"),
            "HTML 键名应转义，不得出现原始尖括号: {html_text}"
        );
        assert!(
            !html_text.contains("<b>x&y</b>"),
            "转义后不应残留未转义形式"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI 的每一个排名都必须走那**一个**比较器（`focusflow_core::format::cmp_rank_desc`）。
    ///
    /// 为什么单独给 CLI 钉一条，而不是靠桌面侧那条同名的用例：同一把尺子在三个地方各写
    /// 一遍，已经因此栽过两回 —— 第一次是导出转义（CLI 那份漏了转义，见 `format.rs` 模块头），
    /// 第二次是同分破平（屏幕上先修了，桌面导出与 CLI 这八处全漏）。漏法不报错也不崩溃：
    /// 榜的输入是 `HashMap`，每进程随机序，而排序后面紧跟着 `truncate` / `take` /
    /// `if rank >= N { break }` ⇒ **谁进榜**每次跑 CLI 都可能不一样。
    /// 桌面那条用例管不到这个 crate，所以覆盖面要在这儿自己盯住。
    #[test]
    fn every_cli_rank_goes_through_the_one_comparator() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        let sorts: Vec<usize> = prod.match_indices(".sort_by(").map(|(i, _)| i).collect();
        assert_eq!(
            sorts.len(),
            5,
            "CLI 的排名应当正好五处（两个统计面板 + 应用排行 + CSV / HTML 导出），现在数到 {} 处 ——\
             加了新的榜就要一并进这条断言",
            sorts.len()
        );
        for (n, at) in sorts.iter().enumerate() {
            let line = &prod[*at..prod[*at..].find('\n').unwrap_or(prod.len() - *at) + *at];
            assert!(
                line.contains("cmp_rank_desc"),
                "第 {} 处排名没走共用比较器：{line}\n\
                 只排次数 = 同分键谁进榜随 HashMap 种子变",
                n + 1
            );
        }
    }
    /// 年份取值要夹住。旧代码只要 `parse::<i32>()` 成功就用，于是 `--stats-year 0`、
    /// `-5`、`99999` 一路跑完，给出的却是与"那一年真的没数据"同一句话。
    #[test]
    fn stats_year_argument_is_bounded() {
        assert_eq!(parse_stats_year("2025"), Ok(2025));
        assert_eq!(
            parse_stats_year(" 2026 "),
            Ok(2026),
            "首尾空格是命令行常见写法"
        );
        assert_eq!(parse_stats_year("1000"), Ok(1000), "边界本身合法");
        assert_eq!(parse_stats_year("9999"), Ok(9999), "边界本身合法");
        // 1970 之前是**合法问题**：那一年的记录有自己的年份库（core 那边已经能解负
        // day_key 并按真实年份归档），把它当笔误拒掉会把数据锁死在查不到的地方。
        assert_eq!(
            parse_stats_year("1969"),
            Ok(1969),
            "历元之前的年份照样要能问"
        );
        for bad in ["0", "-5", "999", "10000", "999999", "abc", "", " ", "20.5"] {
            assert!(parse_stats_year(bad).is_err(), "{bad} 应当被拒绝");
        }
        // 文案要能分清"不是数字"与"数字超出可查范围"
        assert!(parse_stats_year("abc").unwrap_err().contains("无效的年份"));
        assert!(
            parse_stats_year("999")
                .unwrap_err()
                .contains("不在可查范围"),
            "实得: {}",
            parse_stats_year("999").unwrap_err()
        );
    }

    /// 导出失败必须说出**哪个文件**与 OS 给的原因。
    ///
    /// 旧写法是 `.is_ok()`：错误当场丢掉，调用方只能印一句"导出失败"，还在 stdout，
    /// 也不说写到哪儿去了 —— 而"当前目录没权限"与"盘满了"是完全不同的两件事，
    /// 计划任务里前者天天坏、后者某天突然坏，用户看到的都是同样四个字。
    #[test]
    fn a_failed_export_names_the_file_and_the_os_error() {
        let mut stats: HashMap<String, i64> = HashMap::new();
        stats.insert("键盘".to_string(), 7);
        let dir = std::env::temp_dir().join(format!("ff_cli_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("造临时目录");
        // 夹具：把一个目录摆在要写的位置上，File::create 与 fs::write 都会失败
        let blocked = dir.join("out.csv");
        std::fs::create_dir_all(&blocked).expect("把 csv 目标做成一个目录");
        let e = export_csv(&blocked, 7, &stats, "总计").expect_err("目标是个目录时必须失败");
        assert!(
            e.contains(&blocked.display().to_string()),
            "要说清楚写不出去的是哪个文件，实得: {e}",
        );
        assert!(e.len() > 20, "还得带上 OS 给的原因，实得: {e}");
        let blocked_html = dir.join("out.html");
        std::fs::create_dir_all(&blocked_html).expect("把 html 目标做成一个目录");
        let e2 = export_html(&blocked_html, 7, &stats, "总计").expect_err("同上");
        assert!(e2.contains("out.html"), "实得: {e2}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI 两条导出也必须走原子写：直接 `File::create`/`fs::write` 会先截断上一份
    /// 可用报告，写盘中途失败时旧报告已被毁掉。扫描范围不含测试模块本身。
    #[test]
    fn cli_exports_replace_reports_atomically() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        for (name, next) in [
            ("fn export_csv(", "fn export_html("),
            ("fn export_html(", "/// `--reset` 在向人要确认"),
        ] {
            let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
            let end = prod[at..].find(next).map(|i| at + i).unwrap_or(prod.len());
            let body = &prod[at..end];
            assert!(
                body.contains("focusflow_core::config::atomic_write(path"),
                "{name} 没有走原子写，写盘中途失败会毁掉旧报告"
            );
            assert!(
                !body.contains("File::create") && !body.contains("std::fs::write"),
                "{name} 里还留着直接截断目标的写法"
            );
        }
    }

    /// 「已删除 N 条」只能在**没有失败项**的时候说。
    ///
    /// 旧写法把成功句排在 `report.incomplete()` 之前 ⇒ 一轮"每个库都没打开"的清理
    /// 也会先往 stdout 打出「已删除 30 天前的记录 0 条」，挂在计划任务上就是成功。
    #[test]
    fn cleanup_says_success_only_when_nothing_failed() {
        let ok = MaintenanceReport {
            deleted: 12,
            deleted_years: vec![],
            cutoff_key: 0,
            failed_years: vec![],
            dir_error: None,
            snapshot_warning: None,
            touched_years: 0,
            ..MaintenanceReport::default()
        };
        let (line, code) = cleanup_outcome(30, &ok);
        assert_eq!(code, 0);
        assert!(
            line.contains("已删除") && line.contains("12"),
            "实得: {line}"
        );

        // 部分失败：这一句绝不能出现
        let partial = MaintenanceReport {
            deleted: 0,
            deleted_years: vec![],
            cutoff_key: 0,
            failed_years: vec![2025],
            dir_error: None,
            snapshot_warning: None,
            touched_years: 0,
            ..MaintenanceReport::default()
        };
        let (line, code) = cleanup_outcome(30, &partial);
        assert_eq!(code, 1);
        assert!(
            !line.contains("已删除"),
            "没做成的那一轮不能报删除数，实得: {line}"
        );
        assert!(
            line.contains("未完成") && line.contains("2025"),
            "实得: {line}"
        );

        // 连目录都列不出来：一套库都没碰
        let nodir = MaintenanceReport {
            deleted: 0,
            deleted_years: vec![],
            cutoff_key: 0,
            failed_years: vec![],
            dir_error: Some("读取数据目录失败".to_string()),
            snapshot_warning: None,
            touched_years: 0,
            ..MaintenanceReport::default()
        };
        let (line, code) = cleanup_outcome(30, &nodir);
        assert_eq!(code, 1, "目录读不出来不是「没东西可删」");
        assert!(!line.contains("已删除"), "实得: {line}");
    }

    /// 多出来的参数不能被静默丢掉：本程序一次只执行一条命令。
    ///
    /// 旧行为：`--cleanup 30 --vacuum` 只清理、`--reset --backup` 不备份，
    /// 两者都退 0，计划任务与用户都以为两件事都做了。
    #[test]
    fn extra_arguments_are_rejected_instead_of_silently_ignored() {
        assert_eq!(
            run(&["--cleanup".into(), "30".into(), "--vacuum".into()]),
            1,
            "多出来的 --vacuum 不能当作没看见"
        );
        assert_eq!(
            run(&["--reset".into(), "--backup".into()]),
            1,
            "多出来的 --backup 不能当作没看见（reset 自己的快照是另一件事）"
        );
        assert_eq!(run(&["--stats".into(), "7".into(), "30".into()]), 1);
        assert_eq!(
            run(&["--rename-device".into(), "a".into(), "b".into(), "c".into()]),
            1
        );
        assert_eq!(
            run(&["--device-keys".into(), "7".into(), "extra".into()]),
            1
        );
        // 合法个数不进拒绝分支：--help 是唯一不开库的合法命令
        assert_eq!(run(&["--help".into()]), 0);
        assert_eq!(max_args("--device-keys"), Some(1));
        assert_eq!(max_args("--reset"), Some(0));
        assert_eq!(max_args("--rename-device"), Some(2));
        assert_eq!(max_args("--nope"), None);
    }

    /// 空/纯空白的匹配文本是所有设备名的子串；预检把它判为非法，分派后也必须同样拒绝，
    /// 不能在单设备数据目录上静默写别名。
    #[test]
    fn blank_rename_pattern_is_rejected_before_touching_the_data() {
        assert!(!valid_rename_pattern(""));
        assert!(!valid_rename_pattern("   \t "));
        assert!(valid_rename_pattern("键盘"));
        assert!(valid_rename_pattern("Keychron"));
        assert_eq!(
            run(&["--rename-device".into(), "   ".into(), "新名字".into()]),
            1,
            "纯空白匹配文本必须被拒"
        );
    }

    /// `--import-legacy` 有错误时不许在 stdout 上说「完成」，也不许说「未发现数据」。
    ///
    /// 旧写法先打「旧数据导入完成」再把错误逐条打到 stdout ⇒ 挂计划任务的日志读起来
    /// 是成功。桌面设置页那条路（`commands::import_outcome`）早已按同一口径修过。
    #[test]
    fn import_never_claims_completion_when_any_year_failed() {
        use focusflow_core::migration::ImportSummary;
        let failed = ImportSummary {
            errors: vec!["focusflow_2024.db 打不开".to_string()],
            ..Default::default()
        };
        let (lines, code) = import_report(&failed);
        assert_eq!(code, 1);
        let stdout: Vec<&str> = lines
            .iter()
            .filter(|(to_stderr, _)| !*to_stderr)
            .map(|(_, line)| line.as_str())
            .collect();
        let stderr: Vec<&str> = lines
            .iter()
            .filter(|(to_stderr, _)| *to_stderr)
            .map(|(_, line)| line.as_str())
            .collect();
        assert!(
            !stdout.iter().any(|l| l.contains("完成")),
            "有错误时 stdout 还在说完成：{stdout:?}"
        );
        assert!(
            !stdout.iter().any(|l| l.contains("未发现可导入的数据")),
            "有错误时「未发现」会把失败读成旧目录本来就没数据：{stdout:?}"
        );
        assert!(
            stderr.iter().any(|l| l.contains("旧数据导入未完成")),
            "失败抬头要走 stderr：{stderr:?}"
        );
        assert!(
            stderr
                .iter()
                .any(|l| l.contains("focusflow_2024.db 打不开")),
            "错误原因要走 stderr：{stderr:?}"
        );
    }

    /// 部分成功：已经导进来的那半句照旧留在 stdout，退出码仍非 0。
    #[test]
    fn import_keeps_the_successful_half_and_still_fails_the_command() {
        use focusflow_core::migration::ImportSummary;
        let partial = ImportSummary {
            year_dbs: vec![2026],
            records_by_year: vec![(2026, 3)],
            errors: vec!["focusflow_2024.db 打不开".to_string()],
            ..Default::default()
        };
        let (lines, code) = import_report(&partial);
        assert_eq!(code, 1, "有一年失败就不是成功");
        assert!(
            lines
                .iter()
                .any(|(to_stderr, l)| !*to_stderr && l.contains("2026 年度键鼠: 3 条记录")),
            "导入成功的那半年不能跟着错误一起消失：{lines:?}"
        );
    }

    /// 干净的成功（含「旧目录本来就没数据」）仍是退出码 0，「未发现」照说。
    #[test]
    fn import_success_still_reports_no_data_when_there_is_none() {
        use focusflow_core::migration::ImportSummary;
        let empty = ImportSummary::default();
        let (lines, code) = import_report(&empty);
        assert_eq!(code, 0);
        assert!(
            lines
                .iter()
                .any(|(to_stderr, l)| !*to_stderr && l.contains("未发现可导入的数据")),
            "{lines:?}"
        );
        assert!(
            lines.iter().all(|(to_stderr, _)| !*to_stderr),
            "干净的成功不该写 stderr：{lines:?}"
        );
    }

    /// 目标里无主的 WAL/SHM 被改名留档后，CLI 要把留档位置说出来：否则用户只看到
    /// “导入完成”，不知道旧边车被移去了哪里。
    #[test]
    fn import_reports_archived_orphan_sidecars() {
        use focusflow_core::migration::ImportSummary;
        let mut summary = ImportSummary {
            year_dbs: vec![2026],
            ..Default::default()
        };
        let kept = "E:\\data\\focusflow_2026.db-wal.import-orphan-20260101_000000000";
        summary.archived_orphans.push(kept.to_string());
        let (lines, code) = import_report(&summary);
        assert_eq!(code, 0);
        assert!(
            lines
                .iter()
                .any(|(to_stderr, l)| !*to_stderr && l.contains("无主的数据库边车已改名留档")),
            "要说清留档的是无主边车：{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|(to_stderr, l)| !*to_stderr && l.contains(kept)),
            "要把留档文件的位置原样告诉用户：{lines:?}"
        );
        assert!(
            lines.iter().all(|(to_stderr, _)| !*to_stderr),
            "留档不是错误，不该写 stderr：{lines:?}"
        );
    }

    /// 每一条读命令都要过**两道**闸：`check_years_readable`（这库开不开得住）与
    /// 读数自己交回的 `unreadable`（开得住、读到一半读不出来）。
    ///
    /// 这道闸原先只罩着其中三条，剩下几条把"读不到"折成 0 / 空表照样印出来并退 0。
    /// 与本文件那条排名守卫同一个理由：**这个 crate 的覆盖面要在这儿自己盯住**，
    /// 桌面侧的用例管不到它，而"加了一条读命令却忘了出声"是这条线上反复出现的漏法。
    ///
    /// 第二道为什么要分开钉：`check_years_readable` 问的是"开得住吗"，而库头合法、
    /// 后半段页坏的那份 SQLite 是开得住的 —— 那种失败只在真读一遍时露头，住在
    /// `RankTotals::unreadable` 这类字段里。所以读命令不许再消费二元组那几个 getter：
    /// 它们把这一支折掉了，接住它的是形状判据而不是编译器。
    #[test]
    fn every_cli_read_command_checks_the_years_are_readable() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        let readers = [
            "print_stats",
            "print_year_stats",
            "print_list_years",
            "print_devices",
            "print_device_keys",
            "print_apps",
            "print_hours",
            "rename_device",
            "export",
        ];
        // `print_list_years` 只列年份：它问的就是闸那一层，没有读数可接
        let with_readouts = [
            "print_stats",
            "print_year_stats",
            "print_devices",
            "print_device_keys",
            "print_apps",
            "print_hours",
            "rename_device",
            "export",
        ];
        let folded_getters = [
            "get_stats(",
            "get_stats_by_date(",
            "get_app_stats(",
            "get_app_stats_by_date(",
            "get_device_stats(",
            "get_device_stats_by_date(",
            "get_hourly_totals(",
            "get_daily_counts(",
        ];
        let strip = |raw: &str| -> String {
            raw.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let body_of = |name: &str| -> String {
            let at = prod
                .find(&format!("fn {name}("))
                .unwrap_or_else(|| panic!("读命令的函数不见了: {name}"));
            let rest = &prod[at..];
            let end = rest[1..].find("\nfn ").map(|n| n + 1).unwrap_or(rest.len());
            rest[..end].to_string()
        };
        for name in readers {
            assert!(
                body_of(name).contains("check_years_readable"),
                "{name} 没有先问年度库读不读得动 —— 它会对着读不到的库印一个自信的数字并退 0",
            );
        }
        for name in with_readouts {
            let body = strip(&body_of(name));
            assert!(
                body.contains("reject_partial_read("),
                "{name} 没接住读数交回的 unreadable —— 读不全时它照样印完整报告并退 0"
            );
            assert!(
                body.contains("_totals"),
                "{name} 消费的还是二元组读数 —— 那条口子说不出是哪一栏哪一年读不出来"
            );
            for g in folded_getters {
                assert!(!body.contains(g), "{name} 又用回分不出两件事的 {g}");
            }
        }
    }

    /// 「这一轮没读全」那句话要说得出是哪几问、并且真的把退出码换成拒绝。
    #[test]
    fn a_partial_read_is_named_and_rejected() {
        assert!(
            partial_read_note("--stats", &[]).is_none(),
            "读全了不许凭空造一句警告"
        );
        let gaps = vec![
            "2025 年库按键统计读不出来: 按键榜读不出来: database disk image is malformed"
                .to_string(),
            "2026 年库每日趋势读不出来: 说不出这一年的库在不在: 拒绝访问".to_string(),
        ];
        let note = partial_read_note("--stats", &gaps).expect("两问没答上来就该有话要说");
        assert!(
            note.contains("2 问") && note.contains("--stats"),
            "要说清这条命令这一轮有几问没答上，实得: {note}"
        );
        for g in &gaps {
            assert!(
                note.contains(g.as_str()),
                "每一问的原因都要原样带出，实得: {note}"
            );
        }
        assert_eq!(
            reject_partial_read("--stats", &gaps),
            Some(1),
            "读不全要与「打不开」那一支同样拒绝出报告"
        );
        assert_eq!(reject_partial_read("--stats", &[]), None);
    }

    /// 读命令的"读不全就拒绝"要对着**真库**跑一遍才算被测到：上面那条只钉得住调用形态，
    /// 而这条线上真正的症状是"对着一份残缺读数印出自信的数字并退 0"。
    ///
    /// 三条腿按两道闸的分工排：
    /// - 库是好的 ⇒ `--stats` 退 0（反向腿，证明这不是恒真的拒绝）；
    /// - 库头合法、后半段页坏 ⇒ `open_ro` 打得开，只有真读一遍才知道读不出来 ⇒ `--stats` 退 1，
    ///   而只问"开得住吗"的 `--list-years` 在这一份上照旧退 0 —— 两道闸各管半边，不许混成一条；
    /// - 文件根本不是库 ⇒ 老的开闸就先拦住，`--stats` 同样退 1（这一支的口径本轮没改）。
    #[test]
    fn the_stats_command_refuses_a_reading_it_cannot_finish() {
        use chrono::{Datelike, Local};
        use focusflow_core::db::connection::{clear_ro_cache, ensure_schema, open_rw};
        use focusflow_core::db::Database;
        use focusflow_core::paths;

        let _serial = focusflow_core::paths::test_app_dir_lock();
        let _app = paths::test_app_dir("cli_partial_read");
        let year = Local::now().year();
        let path = paths::year_db_path(year);
        {
            let conn = open_rw(&path).unwrap();
            ensure_schema(&conn, year).unwrap();
            conn.execute(
                "INSERT INTO daily_counts (date_key, count, seconds) VALUES (1, 1234, 100)",
                [],
            )
            .unwrap();
            // 键名榜铺到文件后半段：坏页落在"读榜"那一步才会露头
            for i in 0..12_000i64 {
                conn.execute(
                    "INSERT INTO key_counts (date_key, key_name, count) VALUES (1, ?1, 1)",
                    [format!("KK{i}")],
                )
                .unwrap();
            }
            let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
        }
        focusflow_core::db::invalidate_years_cache();
        clear_ro_cache();
        let db = Database::init_readonly();
        assert_eq!(
            print_stats(&db, "all"),
            0,
            "库好的时候必须照常出报告 —— 不然上面那些拒绝是恒真的"
        );

        let mut bytes = std::fs::read(&path).unwrap();
        assert!(
            bytes.len() > 4096 * 40,
            "夹具太小，键名榜没铺到文件后半段（实得 {} 字节）",
            bytes.len()
        );
        let cut = bytes.len() / 2;
        for b in bytes.iter_mut().skip(cut) {
            *b = 0xA5;
        }
        std::fs::write(&path, &bytes).unwrap();
        focusflow_core::db::invalidate_years_cache();
        clear_ro_cache();
        assert_eq!(
            print_stats(&db, "all"),
            1,
            "打得开、读到一半坏页时 --stats 不许印出数字并退 0"
        );
        assert_eq!(
            print_list_years(&db),
            0,
            "只问「开得住吗」的那条读命令在这一份上不该被拦 —— 两道闸管的是半边"
        );

        std::fs::write(&path, b"this is not a sqlite database at all").unwrap();
        focusflow_core::db::invalidate_years_cache();
        clear_ro_cache();
        assert_eq!(print_stats(&db, "all"), 1, "打不开那一支的口径没变");
    }
    /// `--stats-year` 的三种"读不到"必须是三句不同的话。
    ///
    /// 旧写法把它们全印成同一句「总活跃次数: 0」并退 0 —— 一个分不清"没有数据"与
    /// "读不到数据"的诊断命令，正是这仓库产出最高的一类 bug。
    #[test]
    fn a_year_that_cannot_be_read_is_not_reported_as_an_empty_year() {
        assert!(matches!(
            year_lookup(2026, Ok(vec![2026, 2025])),
            YearLookup::Queryable
        ));
        match year_lookup(2024, Ok(vec![2026, 2025])) {
            YearLookup::NoLibrary(known) => {
                assert_eq!(known, vec![2026, 2025], "要把可选的年份一起说出来");
            }
            other => panic!("没有库要报 NoLibrary，实得 {other:?}"),
        }
        // 这句只是"core 交回来一段拒绝文字"的替身：这里测的是**原样递给用户**，
        // 措辞本身的判据在 core（`check_years_readable` 那条用例钉年份、文件与下一步）。
        let bad = "这些年度库打不开，它们的计数不会出现在结果里: [2025]";
        match year_lookup(2025, Err(bad.to_string())) {
            YearLookup::Unreadable(e) => assert_eq!(e, bad),
            other => panic!("读不动要报 Unreadable（它不是\"没有数据\"），实得 {other:?}"),
        }
    }
    /// `--reset` 不能对着一份看不见的清单讨一次 yes。
    ///
    /// 旧写法用 `available_years()`（它把「读不出来」折成 `[]`），于是提示里印 `[]`、
    /// 用户照样确认，失败要到 `reset_all_data` 那边才说出口 —— 那时执行前快照都做过了。
    /// 三种结局必须是三句话：能清（逐条列年份）、没得清（直接收工、不讨确认）、
    /// 看不清（拒绝并说明原因，且一个字节都不动）。
    #[test]
    fn reset_never_asks_confirmation_on_a_list_it_cannot_read() {
        match reset_plan(Ok(vec![2026, 2025]), Ok(vec![2026, 2025])) {
            ResetPlan::Confirm(years) => {
                assert_eq!(
                    years,
                    vec![2025, 2026],
                    "确认提示要拿到将要清的年份清单（与 reset_all_data 同源的升序）"
                );
            }
            other => panic!("读得动就该 Confirm，实得 {other:?}"),
        }
        assert!(
            matches!(
                reset_plan(Ok(Vec::new()), Ok(Vec::new())),
                ResetPlan::NothingToClear
            ),
            "一套库都没有时不该讨一次 yes，更不该做执行前快照"
        );
        // 空壳年度库（没有任何聚合行 ⇒ 读侧年份列表为空）在磁盘上仍存在，reset_all_data
        // 会清它的导入指纹/设备登记：确认提示必须列出它，不能报「没有需要清空的」。
        let empty_shell = reset_plan(Ok(Vec::new()), Ok(vec![2020]));
        assert!(
            matches!(&empty_shell, ResetPlan::Confirm(years) if years == &vec![2020]),
            "只有空壳年度库也要进入确认/清理，不能 NothingToClear: {empty_shell:?}"
        );
        // 文件清单是全集；读侧有聚合的年份即使文件枚举异常缺了也要并回来，且排序。
        let merged = reset_plan(Ok(vec![2026]), Ok(vec![2026, 2020]));
        assert!(
            matches!(&merged, ResetPlan::Confirm(years) if years == &vec![2020, 2026]),
            "确认清单要与 reset_all_data 同源（全部现有年度库，升序去重）: {merged:?}"
        );
        // 这句只是"core 交回来一段拒绝文字"的替身：这里测的是**原样递给用户**，
        // 措辞本身的判据在 core（`check_years_readable` 那条用例钉年份、文件与下一步）。
        let bad = "这些年度库打不开，它们的计数不会出现在结果里: [2025]";
        match reset_plan(Err(bad.to_string()), Ok(vec![2026])) {
            ResetPlan::Blocked(e) => assert_eq!(e, bad, "拒绝的原因要原样递给用户"),
            other => panic!("读不出清单必须 Blocked，不能退化成空白确认: {other:?}"),
        }
        match reset_plan(Ok(Vec::new()), Err("目录列不出来".to_string())) {
            ResetPlan::Blocked(e) => assert_eq!(e, "目录列不出来"),
            other => panic!("年度库文件清单读不出来也必须 Blocked: {other:?}"),
        }
        // 汉字统计库存在性用三态 metadata：metadata 失败不能折成「没有」而报无事可做退 0。
        let prod = include_str!("main.rs").replace("\r\n", "\n");
        let at = prod
            .find("fn hanzi_db_exists(")
            .expect("hanzi_db_exists 不见了");
        let rest = &prod[at..];
        let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
        let code: String = body
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            code.contains("std::fs::metadata(&path)")
                && code.contains("ErrorKind::NotFound")
                && code.contains("eprintln!"),
            "hanzi_db_exists 又用 Path::is_file 吞掉 metadata 错误：会把可能有库说成没有东西可清"
        );
    }

    #[cfg(windows)]
    #[test]
    fn reset_mutex_excludes_a_running_native_and_releases_after_drop() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "Global\\FocusFlow.Tests.Reset.{}.{nonce}",
            std::process::id()
        );
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let first = lock_native_instance(&wide).expect("第一次应拿到锁");
        let second = lock_native_instance(&wide)
            .err()
            .expect("原生端持锁时必须拒绝");
        assert!(second.contains("仍在运行"), "实得 {second}");
        drop(first);
        assert!(lock_native_instance(&wide).is_ok(), "释放后应能重新拿到");
    }

    /// CLI 的 --reset/--restore 必须认原生端真正持有的那把互斥体：按当前用户 SID 命名
    /// （受限会话还可能是 Local 作用域、验收可用 FOCUSFLOW_INSTANCE_SUFFIX 加后缀），
    /// 而不是硬编码的无后缀旧名 —— 旧代码对正在运行的原生程序永远抢得到锁。
    #[cfg(windows)]
    #[test]
    fn native_lock_guard_detects_the_sid_scoped_instance_mutex() {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::CreateMutexW;

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tag = format!("cli-test-{}-{nonce}", std::process::id());
        let prev = std::env::var("FOCUSFLOW_INSTANCE_SUFFIX").ok();
        std::env::set_var("FOCUSFLOW_INSTANCE_SUFFIX", &tag);
        let names = native_instance_names();
        let result = (|| -> Result<(), String> {
            assert_eq!(
                names.len(),
                2,
                "要检查 Global 与 Local 两个作用域: {names:?}"
            );
            let sid = focusflow_core::instance_lock::current_user_sid_string();
            if let Some(sid) = sid.as_deref() {
                assert!(
                    names[0].starts_with(&format!("Global\\FocusFlow.Native.P0.{sid}")),
                    "必须按当前用户 SID 命名: {names:?}"
                );
                assert!(
                    names[1].starts_with(&format!("Local\\FocusFlow.Native.P0.{sid}")),
                    "受限会话回退的 Local 名字同样要带 SID: {names:?}"
                );
            }
            assert!(
                names[0].ends_with(&format!(".{tag}")),
                "后缀要跟着环境变量: {names:?}"
            );

            // 模拟原生端在 Local 作用域持有同名互斥体（Global 建不出来时的回退形态）。
            let wide: Vec<u16> = names[1].encode_utf16().chain(std::iter::once(0)).collect();
            let holder = unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) }
                .expect("创建模拟的原生端互斥体");
            let reset_err = lock_native_for_reset().err();
            let restore_err = lock_native_for_restore().err();
            let _ = unsafe { CloseHandle(holder) };
            let reset_err = reset_err.expect("原生端持有同名 Local 互斥体时必须拒绝 --reset");
            let restore_err = restore_err.expect("原生端持有同名 Local 互斥体时必须拒绝 --restore");
            if !reset_err.contains("仍在运行") || !restore_err.contains("仍在运行") {
                return Err(format!(
                    "拒绝原因要说清仍在运行: reset={reset_err} restore={restore_err}"
                ));
            }
            // 释放后应能重新拿到锁（唯一后缀不会撞上真正的 FocusFlow 实例）。
            let _guard = lock_native_for_reset().map_err(|e| format!("释放后应能拿锁: {e}"))?;
            Ok(())
        })();
        match prev {
            Some(v) => std::env::set_var("FOCUSFLOW_INSTANCE_SUFFIX", v),
            None => std::env::remove_var("FOCUSFLOW_INSTANCE_SUFFIX"),
        }
        result.unwrap();
    }

    #[test]
    fn reset_takes_the_native_lock_before_deleting_any_rows() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点")];
        let at = prod.find("fn reset(").expect("reset 函数不见了");
        let end = prod[at..]
            .find("\nfn ")
            .map(|n| at + n)
            .unwrap_or(prod.len());
        let body = &prod[at..end];
        let lock = body
            .find("lock_native_for_reset()")
            .expect("reset 没抢单实例锁");
        let delete = body.find("reset_all_data()").expect("reset 没执行清空");
        assert!(lock < delete, "必须先确认原生端没在跑，再删数据库");
    }

    /// 帮助文本与真正接的命令必须是同一份清单（两个方向都查）。
    ///
    /// 栽过的两种各一条：`--import-legacy` 会改写当前数据目录里的年度库，却从来没
    /// 写进 `USAGE` —— 用户与计划任务的运维者不知道这个入口存在，出错也归不到它头上；
    /// 反过来 `--device-keys [周期]` 写在帮助里，实现根本不读那个参数，于是
    /// 「按 7 天的数去手改别名」拿到的是全量口径。注释与文档说了而代码没做，
    /// 在本仓就是缺陷，不是待办。
    #[test]
    fn usage_lists_exactly_the_commands_the_cli_handles() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let open = src
            .find("const USAGE: &str = \"")
            .expect("USAGE 常量不见了")
            + "const USAGE: &str = \"".len();
        let rel = src[open..].find("\";").expect("USAGE 的结尾找不到");
        let usage = &src[open..open + rel];

        let take = |text: &str| -> std::collections::BTreeSet<String> {
            let b = text.as_bytes();
            let mut set = std::collections::BTreeSet::new();
            let mut i = 0;
            while i + 1 < b.len() {
                if b[i] == b'-' && b[i + 1] == b'-' {
                    let mut k = i + 2;
                    while k < b.len() && (b[k].is_ascii_alphanumeric() || b[k] == b'-') {
                        k += 1;
                    }
                    if k > i + 2 {
                        set.insert(text[i..k].to_string());
                    }
                    i = k;
                } else {
                    i += 1;
                }
            }
            set
        };
        let documented = take(usage);

        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        let mut handled = std::collections::BTreeSet::new();
        let mut at = 0;
        let pb = prod.as_bytes();
        // 只认「紧跟在双引号之后的 --」，不去配对引号：源码里有 `\"` 转义，
        // 按引号成对扫描会错位，然后量出一个不存在的命令。
        while let Some(i) = prod[at..].find("\"--") {
            let start = at + i + 1;
            let mut k = start + 2;
            while k < pb.len() && (pb[k].is_ascii_alphanumeric() || pb[k] == b'-') {
                k += 1;
            }
            // 只有「串正好在这收尾、后面紧跟 `=>`」的才是 run() 的分派臂
            // （`"-h" | "--help" =>` 的后半也算）
            if pb.get(k) == Some(&b'"') && prod[k + 1..].trim_start().starts_with("=>") {
                handled.insert(prod[start..k].to_string());
            }
            at = k;
        }

        let missing_doc: Vec<&String> = handled
            .iter()
            .filter(|c| !documented.contains(*c))
            .collect();
        // 帮助里的每一条 `--xxx` 都得是 run() 里接住的那一条（"选项"这一类随插件系统一起没了）。
        let missing_impl: Vec<&String> = documented
            .iter()
            .filter(|c| !handled.contains(*c))
            .collect();
        assert!(
            missing_doc.is_empty(),
            "这些命令代码里接了、帮助里却没有：{missing_doc:?}"
        );
        assert!(
            missing_impl.is_empty(),
            "帮助里承诺了、run() 却没有分派臂（写了没做＝静默无效）：{missing_impl:?}"
        );
        assert!(
            documented.contains("--import-legacy") && documented.contains("--device-keys"),
            "这两条是本轮补进来的：一条会改写当前库却不该藏在源码里，一条的周期参数现在真起作用了"
        );
    }

    /// 周期尺子必须真的接到 `--device-keys` 那扇门上（纯函数绿不代表调用方读了参数）。
    ///
    /// 这条缺陷原本的形状就是"帮助里写了 `[周期]`、分派臂根本不读 args[1]、函数里
    /// 再自己写死一次全量"。只测 `period_window` 照不出来 —— 它当时也是绿的，
    /// 红点落在没人看的接线处。
    #[test]
    fn the_device_keys_command_actually_reads_its_period() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        // 从分派入口往后找：文件前面还有参数元数据（max_args）也写着同一个串，
        // 从文件头 find 会把那张表当成"分派臂" —— 守卫要盯的是真正执行的那一段。
        let dispatch = prod
            .find("focusflow_core::config::instance()")
            .expect("分派前的配置读取不见了");
        let arm_start = prod[dispatch..]
            .find("\"--device-keys\" =>")
            .map(|n| dispatch + n)
            .expect("--device-keys 的分派臂不见了");
        let arm_end = prod[dispatch..]
            .find("\"--rename-device\" =>")
            .map(|n| dispatch + n)
            .expect("--device-keys 与 --rename-device 之间的边界找不到");
        let arm = &prod[arm_start..arm_end];
        assert!(
            arm.contains("args.get(1)"),
            "分派臂没有把第二个参数传下去 ⇒ 帮助里的 `[周期]` 是假的：{arm}"
        );
        let fn_start = prod
            .find("fn print_device_keys(")
            .expect("print_device_keys 不见了");
        let body = &prod[fn_start
            ..prod[fn_start..]
                .find("\nfn ")
                .map(|n| n + fn_start)
                .unwrap_or(prod.len())];
        assert!(
            body.contains("period_window("),
            "这条命令自己写了第二把周期尺子 —— 两条设备门就会给同一个参数两个答案"
        );
        assert!(
            !body.contains("get_device_stats(None, None)"),
            "又把周期写死成全量了：{body}"
        );
    }

    /// 「备份完成」这一句只许存在于 `backup_outcome` 里，而且 `--backup` 必须真的调它。
    ///
    /// 旧形状是分派臂里无条件 `println!("备份完成")`、失败之后再补一句 stderr ⇒
    /// 计划任务收的 stdout 说的正好是反的。结论串抄成两处，就等于随时可以退回那一版。
    #[test]
    fn the_backup_verdict_only_exists_in_the_outcome_function() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];
        // 只数「会印出去的那一句」：注释里引用旧文案时带书名号，不带后面那个冒号。
        assert_eq!(
            prod.matches("备份完成: ").count(),
            1,
            "结论串抄成了多处：分派臂里再手写一句，计划任务收的 stdout 就又会说谎"
        );
        let arm_start = prod
            .find("\"--backup\" =>")
            .expect("--backup 的分派臂不见了");
        let arm_end = prod[arm_start..]
            .find("\"--cleanup\" =>")
            .map(|n| arm_start + n)
            .expect("--backup 与 --cleanup 之间的边界找不到");
        assert!(
            prod[arm_start..arm_end].contains("backup_outcome("),
            "--backup 没有走结论函数，失败与成功还是各说一句"
        );
    }

    /// `--backup` 的结论必须与 `--cleanup` 同一口径：先判失败，再决定说哪句话。
    ///
    /// 旧写法无条件先往 stdout 打「备份完成」，之后才在 stderr 补一句不完整。
    /// 挂在计划任务上收的是 stdout，那份日志说的正好是反的（`c4aee24` 已经为
    /// `--cleanup` 定过这条口径，`--backup` 是同族的另一半）。
    #[test]
    fn backup_says_incomplete_instead_of_done_when_a_library_failed() {
        use focusflow_core::db::maintenance::BackupOutcome as B;
        let done = |failed: Vec<String>, count: usize| B::Done {
            first: std::path::PathBuf::from("backup/focusflow_2026_20261019.db"),
            count,
            failed,
            listing_gaps: Vec::new(),
            batch: focusflow_core::db::writer::BatchFlush::Landed,
        };

        let (line, code) = backup_outcome(&done(vec!["focusflow_2025.db".to_string()], 1));
        assert_eq!(code, 1, "有库没备份成就不能退 0");
        assert!(
            !line.contains("备份完成"),
            "部分失败那一轮绝不能出现「备份完成」四个字：{line}"
        );
        assert!(
            line.contains("focusflow_2025.db") && line.contains("共 1 份"),
            "要点名失败的库、也说清已经拿到几份：{line}"
        );

        // 库都备份到了，但目录里有条目列不出来：仍是"没看全"，不许退 0 说完成
        let gapped = B::Done {
            first: std::path::PathBuf::from("backup/focusflow_2026_20261019.db"),
            count: 3,
            failed: vec![],
            listing_gaps: vec!["附属库发现：数据目录里有 1 个条目列不出来".to_string()],
            batch: focusflow_core::db::writer::BatchFlush::Landed,
        };
        let (gap_line, gap_code) = backup_outcome(&gapped);
        assert_eq!(gap_code, 1, "有目录条目列不出来时不能退 0");
        assert!(
            !gap_line.contains("备份完成") && gap_line.contains("条目列不出来"),
            "要把「没看全」原样说进不完整那一句：{gap_line}"
        );

        let (ok_line, ok_code) = backup_outcome(&done(vec![], 3));
        assert_eq!(ok_code, 0);
        assert!(
            ok_line.contains("备份完成") && ok_line.contains("共 3 份"),
            "全都成功时才说完成，并把份数带上：{ok_line}"
        );

        // 第三份事实：库全兜住了，这一份仍可能是**少了最近一批**的拷贝（备份前那批增量没等到）。
        // 这一句必须进 stdout 那一行（挂在计划任务上收的就是 stdout），但退码不许升成 1 ——
        // 文件是真产出的，只是短了一截；把口径混进"不完整"那一档会让天天退 1。
        let short = || B::Done {
            first: std::path::PathBuf::from("backup/focusflow_2026_20261019.db"),
            count: 3,
            failed: vec![],
            listing_gaps: Vec::new(),
            batch: focusflow_core::db::writer::BatchFlush::Missed,
        };
        let (short_line, short_code) = backup_outcome(&short());
        assert_eq!(short_code, 0, "少一批不是备份失败，退码不许升成 1");
        assert!(
            short_line.contains("备份完成") && short_line.contains("最近几秒"),
            "「完成」那句必须带着少了哪一截：{short_line}"
        );
        assert!(
            !ok_line.contains("最近几秒"),
            "没少那一批就不许瞎说少了最近几秒：{ok_line}"
        );

        // 三态分开这条口径不能塌：无事可做退 0 且不说"完成"，真失败退 1 并带上原因
        let (nothing, nothing_code) = backup_outcome(&B::NothingToDo);
        assert_eq!(nothing_code, 0, "没有该备份的东西不是失败");
        assert!(
            !nothing.contains("完成"),
            "一份都没写出去，不能说完成：{nothing}"
        );
        let (bad, bad_code) = backup_outcome(&B::Failed {
            reason: "备份目录建不出来".to_string(),
        });
        assert_eq!(bad_code, 1);
        assert!(bad.contains("备份目录建不出来"), "原因要原递给人：{bad}");
    }

    /// 两条设备命令共用同一把周期尺子：`--devices` 认的参数与 `--device-keys` 认的必须一样。
    ///
    /// `--device-keys` 以前把周期写死成全量（还忽略非法值），而它是"照着数字改别名"
    /// 的那条命令 —— 两条门给同一个参数两个答案，比报错更难查。
    #[test]
    fn the_two_device_commands_share_one_period_ruler() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 10, 19).unwrap();
        assert_eq!(
            period_window("all", today),
            Ok((None, None, "总计".to_string()))
        );
        assert_eq!(
            period_window("today", today),
            Ok((None, Some(today), "今日".to_string()))
        );
        assert_eq!(
            period_window("7", today),
            Ok((Some(7), None, "最近 7 天".to_string()))
        );
        // -1 / 0 是 UI 里今日 / 总计的写法，两条门都要翻成同一个窗口
        assert_eq!(period_window("-1", today), period_window("today", today));
        assert_eq!(period_window("0", today), period_window("all", today));
        // 非法值要在入口就报错：旧代码连 `--device-keys abc` 都照旧输出全量并退 0
        for bad in ["-5", "abc", "", " ", "99999999999"].iter() {
            assert!(period_window(bad, today).is_err(), "{bad} 应当被拒绝");
        }
    }

    /// 两道破坏性命令都必须把执行前快照的洞说出口。
    ///
    /// 这一句在 core 里已经 `tracing::error!` 过一遍，但计划任务与终端用户收的是
    /// stdout/stderr —— 不印出来就等于没说。`--reset` 的原话是一句干净的
    /// 「所有统计记录已清空」，而它当时可能一个库的快照都没兜住。
    /// 钉的是接线（两个入口各一处），不是纯函数：core 那边三条臂有自己的用例。
    #[test]
    fn the_destructive_commands_echo_the_snapshot_warning() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点找不到了")];

        let arm = prod
            .find("\"--cleanup\" =>")
            .expect("--cleanup 的分派臂不见了");
        let arm_end = prod[arm..]
            .find("\"--import-legacy\" =>")
            .map(|n| n + arm)
            .expect("--cleanup 与 --import-legacy 之间的边界");
        assert!(
            prod[arm..arm_end].contains("snapshot_warning"),
            "--cleanup 没把快照结局递给用户，只在日志里喊"
        );

        let f = prod.find("fn reset(").expect("reset 函数不见了");
        let f_end = prod[f..].find("\nfn ").map(|n| n + f).unwrap_or(prod.len());
        assert!(
            prod[f..f_end].contains("snapshot_warning"),
            "--reset 在快照没兜住时仍然只说「已清空」"
        );
    }

    /// `--vacuum` 的三种结局必须分开：一套库都没扫到 ≠ 压缩完成。
    ///
    /// 旧写法只看 `incomplete()`，于是空目录/刚重置过的机器上，挂在计划任务里的
    /// `--vacuum` 天天准时报「压缩完成」，而它一个文件都没碰（同目录的 `--backup`
    /// 早就老实说「没有需要备份的数据库」—— 两条臂各写一句话，漏了这条）。
    #[test]
    fn vacuum_says_nothing_was_done_when_no_year_db_was_found() {
        use focusflow_core::db::maintenance::MaintenanceReport;

        let three = MaintenanceReport {
            touched_years: 3,
            ..MaintenanceReport::default()
        };
        let (line, code) = vacuum_outcome(&three);
        assert_eq!(code, 0);
        assert!(
            line.contains("压缩完成") && line.contains("3"),
            "压成了几套要说出来，否则与「什么都没做」同形: {line}"
        );

        let none = MaintenanceReport::default();
        let (line, code) = vacuum_outcome(&none);
        assert_eq!(
            code, 0,
            "没有年度库不是失败（与 --backup/--reset 同一口径）"
        );
        assert!(
            !line.contains("压缩完成") && line.contains("没有可压缩的年度库"),
            "一套都没扫到时不许说「压缩完成」: {line}"
        );

        let failed = MaintenanceReport {
            failed_years: vec![2025],
            touched_years: 1,
            ..MaintenanceReport::default()
        };
        let (line, code) = vacuum_outcome(&failed);
        assert_eq!(code, 1, "有年份没压成必须让退出码非 0");
        assert!(
            line.contains("压缩未完成") && line.contains("日志"),
            "{line}"
        );

        let nodir = MaintenanceReport {
            dir_error: Some("读取数据目录失败".to_string()),
            ..MaintenanceReport::default()
        };
        let (line, code) = vacuum_outcome(&nodir);
        assert_eq!(code, 1, "连年份都问不出来时不是「无事可做」");
        assert!(
            line.contains("压缩未完成"),
            "目录读不出要说成未完成: {line}"
        );
    }

    /// 失败那一轮里，`--backup` 说的每一句都得进 stderr。
    ///
    /// 结论句本来就按退出码分流，而「  目录: …」那行以前无条件 `println!`：
    /// 部分失败的一轮里，只收 stdout 的计划任务看到的仍是一行像成功的话。
    #[test]
    fn the_backup_arm_has_no_unconditional_stdout_print() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        // 锚点必须带 `{`：`max_args` 那张表里也有 `"--backup" => 2`，不带就会从表那里切开
        let at = prod
            .find("\"--backup\" => {")
            .expect("--backup 的分派臂不见了");
        let body = &prod[at..at
            + prod[at..]
                .find("\"--cleanup\" => {")
                .expect("下一条臂不见了")];
        // 比"剥掉所有空白"后的形状：这些调用点会被 rustfmt 折行，拿原始缩进比
        // 要么因为一次无关的格式化而红，要么 needle 根本不可能被满足 —— 后者是假守卫。
        // 串里那两个前导空格一起被剥掉，所以旧写法在扁平文本里就是 `println!("目录`，
        // 撤掉修复时这条判据一定拦得住。
        let flat: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            !flat.contains("println!(\"目录"),
            "「目录」那句不能再无条件走 stdout"
        );
        assert_eq!(
            flat.matches("emit_line(").count(),
            2,
            "目录那句与结论句都要走同一个按退出码分流的出口"
        );

        // 同一条臂旁边的 `--vacuum` 也一起钉：那句话现在归 core 的 `vacuum_line` 说，
        // 臂里再留一句字面量「压缩完成」就是把它绕过去了。
        let vat = prod
            .find("\"--vacuum\" => {")
            .expect("--vacuum 的分派臂不见了");
        let vbody = &prod[vat..vat
            + prod[vat..]
                .find("\"--backup\" => {")
                .expect("下一条臂不见了")];
        let vflat: String = vbody.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            vflat.contains("vacuum_outcome(&report)"),
            "--vacuum 没走那个分退出码的判据"
        );
        assert!(
            !vflat.contains("println!(\"压缩完成"),
            "--vacuum 不许再自己写一句「压缩完成」"
        );
    }

    /// `--reset` 讨确认那一步的三种结局必须是三个值。
    ///
    /// 旧形状只有两支：`Err` 走「读不到」，其它一律按"回答不是 yes" ⇒ 屏上一句「已取消」、
    /// 退出码 0。可计划任务把 stdin 关掉时 `read_line` 回的是 `Ok(0)` —— 一个字节都没读到，
    /// 那是"没问到"，不是"用户说不清"；只认退出码的调度器读到 0 就认为这一轮正常跑完了。
    /// 函数自己上面那段注释早就写了"读不到回答与回答不是 yes 是两件事"，今天才真的分开。
    #[test]
    fn an_unattended_reset_is_not_read_as_a_decline() {
        use super::{classify_confirmation, ConfirmRead};
        let broken = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        assert!(matches!(
            classify_confirmation(Err(broken), ""),
            ConfirmRead::Unreadable(_)
        ));
        match classify_confirmation(Ok(0), "") {
            ConfirmRead::Unreadable(why) => assert!(
                !why.is_empty(),
                "没读到也要说得出为什么，不能只留一个退出码"
            ),
            other => panic!("stdin 被关掉不该读成批准或驳回: {other:?}"),
        }
        // 真的答了话的那两支保持原样：空回车是用户自己不改口，退 0 说得通。
        assert_eq!(classify_confirmation(Ok(1), "\n"), ConfirmRead::Declined);
        assert_eq!(classify_confirmation(Ok(6), "no\n"), ConfirmRead::Declined);
        assert_eq!(classify_confirmation(Ok(4), "yes"), ConfirmRead::Approved);
        assert_eq!(classify_confirmation(Ok(5), "YES\n"), ConfirmRead::Approved);

        // 调用形态也得钉住：读一次、把结果交给分类器，三分支各自去哪。
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("classify_confirmation(stdin.lock().read_line(&mutline),&line)"),
            "确认那一步不再走分类器"
        );
        assert!(
            flat.contains("ConfirmRead::Unreadable(why)=>{eprintln!"),
            "「没问到」那一支必须走 stderr，成功那句话才只属于成功"
        );
    }

    /// `--vacuum` 与 `--cleanup` 两条臂里不许有无条件走 stdout 的一句。
    ///
    /// 同一条规则上一轮只落到了 `--backup` 那一臂的「  目录: …」，这两个同族臂留着想当年
    /// 那条未改的形状：「压缩全部年度库（数据目录 …）」／「清理 30 天前的记录（数据目录 …）」
    /// 在动作**之前** `println!`，于是一行库都没压缩、一条记录都没删的那一轮，
    /// 只收 stdout 的计划任务里仍然躺着一行像开工了的话。这两条命令是挂在计划任务上的，
    /// 收 stdout 就是它们的唯一读者。
    #[test]
    fn the_write_arms_route_every_stdout_line_through_the_exit_code() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
        // (`eprintln!` 的文本里含着 `println!`，所以按"总次数减 e 前缀次数"数裸的那一个)
        for (arm, next) in [
            ("\"--vacuum\" => {", "\"--backup\" => {"),
            ("\"--cleanup\" => {", "\"--import-legacy\" => {"),
        ] {
            let at = prod.find(arm).expect("这条分派臂不见了");
            let rest = &prod[at + arm.len()..];
            let end = rest.find(next).expect("下一条臂不见了");
            let flat: String = rest[..end].chars().filter(|c| !c.is_whitespace()).collect();
            let bare = flat.matches("println!(").count() - flat.matches("eprintln!(").count();
            assert_eq!(bare, 0, "{arm} 里不许有直接进 stdout 的一句: {flat}");
            assert_eq!(
                flat.matches("emit_line(").count(),
                2,
                "{arm} 要说两句（目标目录 + 结论），两句都得走那个按退出码分流的出口"
            );
        }
    }

    /// `--restore` 的参数只认 `backup/` 里的备份：从别处拷来的同名文件不许盖当前库。
    #[test]
    fn restore_refuses_a_path_outside_the_backup_directory() {
        use crate::restore_stamp_from_arg;
        // `restore_stamp_from_arg` 会读 `backup_dir()` → 解析并缓存全局 data_home；
        // 这里不拿锁的话会与切 app_dir 的用例并发，把哨兵目录写进对方刚清过的缓存。
        let _serial = focusflow_core::paths::test_app_dir_lock();
        let _app = focusflow_core::paths::test_app_dir("cli_restore_arg");
        let err = restore_stamp_from_arg(
            "/definitely-not-a-backup-dir/focusflow_2026_20260101_120000.db",
        )
        .expect_err("备份目录外的路径要拒绝");
        assert!(
            err.contains("不在备份目录") || err.contains("读不回来"),
            "拒绝时要说清是目录不对: {err}"
        );
        assert_eq!(
            restore_stamp_from_arg("20260101_120000").expect("时间戳原样通过"),
            "20260101_120000"
        );
        assert!(restore_stamp_from_arg("   ").is_err(), "空时间戳要拒绝");
        assert!(
            restore_stamp_from_arg("not-a-stamp").is_err(),
            "形状不对的时间戳要在读盘前直接拒绝"
        );
        assert!(crate::restore_argument_shape_ok("20260101_120000123"));
        assert!(!crate::restore_argument_shape_ok("20260101_120000_bad"));
        assert!(!crate::restore_argument_shape_ok("missing.db"));
    }

    /// 两条新命令的记账：参数上限登记了、分派臂接了，而 `--restore` 必须先占锁、
    /// 先讨确认，再动库 —— 顺序反了就是「点了 yes 才发现程序还在写」。
    #[test]
    fn the_backup_restore_commands_are_wired_end_to_end() {
        assert_eq!(max_args("--list-backups"), Some(0));
        assert_eq!(max_args("--restore"), Some(1));
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("mod tests").expect("测试模块的起点")];
        assert!(prod.contains("\"--list-backups\" => list_backups()"));
        assert!(prod.contains("\"--restore\" =>"));
        let at = prod.find("fn restore(").expect("restore 函数不见了");
        let rest = &prod[at..];
        let body = &rest[..rest.find("\nfn ").unwrap_or(rest.len())];
        let lock = body
            .find("lock_native_for_restore()")
            .expect("恢复没抢单实例锁");
        let confirm = body.find("classify_confirmation(").expect("恢复没讨确认");
        let run = body.find("restore_set(").expect("恢复没执行 restore_set");
        assert!(lock < run, "必须先确认原生端没在跑，再替换数据库");
        assert!(confirm < run, "必须先问 yes，再动库");
    }
}
