//! 周报与导出的文本生成（从 `main.rs` 抽出，逻辑未改）。
//!
//! 周报（Markdown 文件、缺口句子、上周起点、目标判定、设备合并）、三份导出（HTML / JSON / CSV），
//! 以及表格页脚那句「只列了前 N 个」。全部是 `Snapshot` → 文本的纯函数，写盘只在 `write_user_text`。
use crate::*;

/// 一年一份文件（core 那一族各栏读的都是 `paths::year_db_path(year)`），而那一年读不动时
/// 按键统计／应用时长／设备统计三栏**各记一条**：年份相同、域名不同，`sort` + `dedup`
/// 也并不掉。从前周报直接念 `gaps.len()` ⇒ 一本读不动的库被说成三本，跨年那一周说成六本，
/// 而这句话正是"上面那些数字是不是下界"的凭据，数错了没人会去核对。
///
/// 形状对不上的那一条（core 改了那句话而没改这里）整串自成一类：宁可多念一本，
/// 不许把一次读不动吞掉 —— 吞掉等于把下界念成实测。
pub(crate) fn gap_year_count(gaps: &[String]) -> usize {
    let mut seen: Vec<&str> = Vec::new();
    for g in gaps {
        let head = g.split(" 年库").next().unwrap_or(g.as_str());
        let key = if !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()) {
            head
        } else {
            g.as_str()
        };
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen.len()
}

/// Markdown 表格单元格的转义。
///
/// 键名来自旧版导入数据、设备名可以是用户手输的别名：`|` 在 Windows 文件名里不合法、
/// 在别名里完全合法，而它会把一行拆成多列；`<`/`>` 在允许内联 HTML 的 Markdown
/// 查看器里原样生效。CSV 与 HTML 两份导出各自有转义，周报这一份从前一格都没有。
pub(crate) fn md_cell(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        // 反斜杠自己也要转义：原文 `\|` 只换竖线会变成 `\\|`，Markdown 先把
        // `\\` 读成字面反斜杠，后面的竖线仍被当成列分隔符。
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
}

/// 周报开头那句「这一轮没读全」。**纯函数**：`generate_weekly_report` 要读库、要落文件，
/// 无头环境里跑不动，而这一句里的两个数（几本库／几条读数）正是最容易说错的地方。
pub(crate) fn weekly_gap_sentence(gaps: &[String]) -> String {
    if gaps.is_empty() {
        return String::new();
    }
    format!(
        "\n> 有 {} 个年度库没读全（{} 处读数）：{}",
        gap_year_count(gaps),
        gaps.len(),
        gaps.join("；")
    )
}

/// 应用时长：秒 。
/// 生成「上周」周报（周一~周日），返回 Markdown 路径。旧 WebView 版在每周一自动生成，
/// 原生端先做成设置页「目标 → 上周周报」里的一颗手动按钮，内容口径与旧版一致。
/// 上一个完整周的周一（周报覆盖它到 +6 天）。
pub(crate) fn last_week_start(today: chrono::NaiveDate) -> chrono::NaiveDate {
    use chrono::Datelike;
    let since_monday = today.weekday().num_days_from_monday() as i64;
    today - chrono::Duration::days(since_monday + 7)
}

/// 上周那份周报该落在哪：`<data>/reports/weekly-<上周一>.md`。
/// 手动生成与"启动后要不要补一份"都读这一个地址，日期算法只有一份。
pub(crate) fn weekly_report_path(today: chrono::NaiveDate) -> std::path::PathBuf {
    focusflow_core::paths::data_dir()
        .join("reports")
        .join(format!(
            "weekly-{}.md",
            last_week_start(today).format("%Y-%m-%d")
        ))
}

/// 启动后补一份上周周报（旧版口径：每周一 / 启动时生成上一个完整周）。
/// 判据只有"该在的那一份在不在"：在就一个字都不动，缺才生成，且生成走的是设置页
/// 那颗按钮同一条路。日志里的 `weekly-report` 是 ASCII 标记，给验收脚本用。
pub(crate) fn ensure_weekly_report() {
    let today = chrono::Local::now().date_naive();
    let path = weekly_report_path(today);
    if path.exists() {
        tracing_note(&format!("weekly-report exists {}", path.display()));
        return;
    }
    match generate_weekly_report() {
        Ok(p) => tracing_note(&format!("weekly-report auto {}", p.display())),
        Err(e) => tracing_note(&format!("weekly-report failed：{e}")),
    }
}

/// 周报数「达标」用的那把尺子。
///
/// 必须与面板/连续打卡是同一份：`stats::goal_status` 走的都是 `effective_goal`，而这里
/// 原来直接拿原始配置值比 ⇒ 同一个人把 `goal.daily_keys` 设成 0（或负数）时，报告里
/// 「达标天数 7 / 7」按 0 算（连零活动那天都算达标、每日活跃那栏还画 ✅），设置页里
/// 「连续 N 天」按 1 算。0 次不是"没有目标"，`effective_goal` 把它兜成 1，这条注释里
/// 说的两把尺子就是它存在的理由。
///
/// 单独成函数是为了让这两把尺子的相等性能被一条用例钉住（拿 `generate_weekly_report`
/// 整个函数没法在无头环境里跑：它要读库、要落文件）。
pub(crate) fn weekly_goal_met(count: i64, raw_goal: i64) -> bool {
    count >= focusflow_core::stats::effective_goal(raw_goal)
}

/// 周报设备榜的归并：按 `DeviceStat::key`（硬件身份），**不是展示名**。
///
/// `merge_device_rows` 明确保留「两台设备可以起同一个别名，用户说了算」，所以展示名
/// 不唯一：按名字归并会把两台并成一行、次数相加，而设备页上它们是两行 —— 同一份数据
/// 在两处给出两种说法。跨天出现的同一台设备仍按同一个 key 相加。
pub(crate) fn merge_week_devices(rows: Vec<(String, String, i64)>) -> Vec<(String, i64)> {
    let mut by_key: HashMap<String, (String, i64)> = HashMap::new();
    for (key, name, count) in rows {
        match by_key.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().1 += count,
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((name, count));
            }
        }
    }
    let mut devices: Vec<(String, i64)> = by_key.into_values().collect();
    devices.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    devices
}

pub(crate) fn generate_weekly_report() -> std::result::Result<std::path::PathBuf, String> {
    use chrono::{Duration, Local};
    use std::fmt::Write as _;

    let today = Local::now().date_naive();
    let start = last_week_start(today);
    let end = start + Duration::days(6);
    // ⚠ 这是**原始**配置值：判达标只许过 `weekly_goal_met`，显示目标那一句只许过
    // `effective_goal`（两者是同一个兜法）。直接拿它比就是"报告与面板两把尺子"。
    let goal = focusflow_core::config::instance().get_int("goal", "daily_keys", 20000);

    let mut by_day: Vec<(chrono::NaiveDate, i64)> = Vec::new();
    let mut keys: HashMap<String, i64> = HashMap::new();
    let mut apps: HashMap<String, i64> = HashMap::new();
    let mut device_rows: Vec<(String, String, i64)> = Vec::new();
    let mut gaps: Vec<String> = Vec::new();
    let mut total = 0i64;

    for i in 0..7 {
        let d = start + Duration::days(i);
        let t = queries::stats_totals_on(d);
        total += t.total;
        by_day.push((d, t.total));
        gaps.extend(t.unreadable);
        for (k, v) in t.rows {
            *keys.entry(k).or_insert(0) += v;
        }
        let a = queries::app_stats_totals_on(d);
        gaps.extend(a.unreadable);
        for (k, v) in a.rows {
            *apps.entry(k).or_insert(0) += v;
        }
        let dev = queries::device_totals_on(d);
        gaps.extend(dev.unreadable);
        for dstat in dev.devices {
            device_rows.push((dstat.key, dstat.name, dstat.count));
        }
    }
    gaps.sort();
    gaps.dedup();

    let mut keys: Vec<(String, i64)> = keys.into_iter().collect();
    keys.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    keys.truncate(10);
    let mut apps: Vec<(String, i64)> = apps.into_iter().collect();
    apps.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    apps.truncate(10);
    let mut devices = merge_week_devices(device_rows);
    // 「设备输入合计」那一句念的是**整份**设备榜，不是排完序切下来那 10 行 ——
    // 所以求和必须排在 `truncate` 之前。顺序换过来的症状是那句安静地少报：
    // 一周里只用过十几次的设备被排到 10 名开外，报告照出、行数照少、没有一处对不上。
    let device_total: i64 = devices.iter().map(|(_, v)| *v).sum();
    devices.truncate(10);

    let max_day = by_day
        .iter()
        .max_by_key(|(_, v)| *v)
        .map(|(d, v)| (d.format("%m-%d").to_string(), *v))
        .unwrap_or_else(|| ("—".to_string(), 0));
    let hit = by_day
        .iter()
        .filter(|(_, v)| weekly_goal_met(*v, goal))
        .count();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "# FocusFlow 周报 · {} ~ {}\n",
        start.format("%Y-%m-%d"),
        end.format("%Y-%m-%d")
    );
    let _ = writeln!(out, "- 总活跃：{} 次", thousands(total.max(0) as u64));
    let _ = writeln!(out, "- 日均：{} 次", thousands((total / 7).max(0) as u64));
    let _ = writeln!(
        out,
        "- 最高单日：{} 次（{}）",
        thousands(max_day.1.max(0) as u64),
        md_cell(&max_day.0)
    );
    let _ = writeln!(
        out,
        "- 达标天数：{} / 7（每日目标 {} 次）",
        hit,
        thousands(focusflow_core::stats::effective_goal(goal).max(0) as u64)
    );
    if device_total > 0 {
        let _ = writeln!(
            out,
            "- 设备输入合计：{} 次（独立口径，和上面的键鼠次数不直接相加）",
            thousands(device_total.max(0) as u64)
        );
    }
    let gap_say = weekly_gap_sentence(&gaps);
    if !gap_say.is_empty() {
        let _ = write!(out, "{gap_say}");
    }

    let _ = writeln!(out, "\n## 每日活跃\n\n| 日期 | 次数 |\n|---|---:|");
    for (d, n) in &by_day {
        let mark = if weekly_goal_met(*n, goal) {
            " ✅"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "| {} | {}{} |",
            d.format("%Y-%m-%d"),
            thousands((*n).max(0) as u64),
            mark
        );
    }

    let _ = writeln!(out, "\n## 键鼠 TOP 10\n\n| 键 | 次数 |\n|---|---:|");
    for (k, n) in &keys {
        let _ = writeln!(
            out,
            "| {} | {} |",
            md_cell(k),
            thousands((*n).max(0) as u64)
        );
    }
    if keys.is_empty() {
        let _ = writeln!(out, "| （这一周没有记录） | 0 |");
    }

    let _ = writeln!(
        out,
        "\n## 应用 TOP 10（前台时长）\n\n| 应用 | 时长 |\n|---|---:|"
    );
    for (name, secs) in &apps {
        let _ = writeln!(out, "| {} | {} |", md_cell(name), duration_text(*secs));
    }
    if apps.is_empty() {
        let _ = writeln!(out, "| （这一周没有记录） | 0s |");
    }

    let _ = writeln!(out, "\n## 设备 TOP 10\n\n| 设备 | 次数 |\n|---|---:|");
    for (name, n) in &devices {
        let _ = writeln!(
            out,
            "| {} | {} |",
            md_cell(name),
            thousands((*n).max(0) as u64)
        );
    }
    if devices.is_empty() {
        let _ = writeln!(out, "| （这一周没有记录） | 0 |");
    }

    let _ = writeln!(
        out,
        "\n---\n\n生成时间：{} · 数据只来自本机，未上传。\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    );

    let file = weekly_report_path(today);
    match file.parent() {
        Some(dir) => std::fs::create_dir_all(dir).map_err(|e| format!("建报告目录失败：{e}"))?,
        None => return Err("周报路径没有父目录".to_string()),
    }
    write_user_text(&file, &out).map_err(|e| format!("写周报失败：{e}"))?;
    Ok(file)
}

/// 把一份文本落到**用户挑的路径**上：走 core 那份原子替换（同目录临时文件 + rename），
/// 所以目标上原来那一份要么整份被换掉、要么原样留着 —— 直接写会先把旧内容截断，
/// 中途失败（盘满、权限变了）就只剩一个半截文件，而旧的已经没了。
/// 重写成原生的时候这两条路掉回了直接写，`user_file_write_tests` 把它钉住。
pub(crate) fn write_user_text(
    path: &std::path::Path,
    body: &str,
) -> std::result::Result<(), String> {
    focusflow_core::config::atomic_write(path, body).map_err(|e| format!("{e}"))
}

/// 自包含的 HTML 报告：暗色、无外部依赖，双击就能看。
pub(crate) fn export_html_text(s: &Snapshot) -> String {
    let mut out = String::new();
    out.push_str("<!doctype html><meta charset=\"utf-8\"><title>FocusFlow 导出</title>\n");
    out.push_str("<style>body{font:14px/1.6 \"Microsoft YaHei UI\",sans-serif;background:#0f1219;color:#e8ecf4;padding:24px;max-width:900px;margin:0 auto}h1{font-size:20px}h2{font-size:15px;margin-top:26px;color:#9aa4b8}table{border-collapse:collapse;width:100%;margin-top:8px}th,td{border-bottom:1px solid #2e3548;padding:6px 8px;text-align:left;font-size:13px}th{color:#9aa4b8;font-weight:500}td.num{text-align:right}</style>\n");
    out.push_str(&format!(
        "<h1>FocusFlow 导出</h1><p>生成时间 {} · 统计周期 {} · 时间切面 {}</p>\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        html_escape(&period_text(s.period)),
        html_escape(&data::window_text(s.period))
    ));
    let gap_say = gap_line(&s.gaps);
    if !gap_say.is_empty() {
        out.push_str(&format!("<p>{}</p>\n", html_escape(&gap_say)));
    }
    out.push_str("<table><tr><th>今日</th><th>周期总计</th><th>日均</th></tr>");
    out.push_str(&format!(
        "<tr><td>{}</td><td>{}</td><td>{}</td></tr></table>\n",
        s.today, s.period_total, s.avg
    ));

    out.push_str(
        "<h2>键鼠排行</h2><table><tr><th>排名</th><th>键名</th><th>次数</th><th>占比</th></tr>",
    );
    for (i, (k, v)) in s.rank.iter().enumerate() {
        let share = share_text(*v, s.rank_share_base());
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{share}</td></tr>",
            i + 1,
            html_escape(k),
            v
        ));
    }
    out.push_str("</table>\n");
    if s.rank_kinds > s.rank.len() {
        out.push_str(&format!(
            "<p>键名太多，只列了前 {} 个（共 {} 个）。</p>\n",
            s.rank.len(),
            s.rank_kinds
        ));
    }

    out.push_str(
        "<h2>应用排行</h2><table><tr><th>排名</th><th>应用</th><th>时长</th><th>归类</th></tr>",
    );
    for (i, (k, v)) in s.apps.iter().enumerate() {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            i + 1,
            html_escape(k),
            duration_text(*v),
            html_escape(app_cat_label(s, k))
        ));
    }
    out.push_str("</table>\n");
    if s.app_rows_total > s.apps.len() {
        out.push_str(&format!(
            "<p>应用太多，只列了前 {} 个（共 {} 个）。</p>\n",
            s.apps.len(),
            s.app_rows_total
        ));
    }

    out.push_str(
        "<h2>设备排行</h2><table><tr><th>排名</th><th>设备</th><th>类型</th><th>次数</th></tr>",
    );
    for (i, d) in s.devices.iter().enumerate() {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"num\">{}</td></tr>",
            i + 1,
            html_escape(&d.name),
            html_escape(&d.kind),
            d.count
        ));
    }
    out.push_str("</table>\n");

    out.push_str(&format!(
        "<h2>每日次数（{}）</h2><table><tr><th>日期</th><th>次数</th></tr>",
        data::window_text(s.period)
    ));
    for (d, v) in &s.daily {
        out.push_str(&format!(
            "<tr><td>{}</td><td class=\"num\">{v}</td></tr>",
            html_escape(d)
        ));
    }
    out.push_str("</table>\n");

    out.push_str("<h2>每小时合计</h2><table><tr><th>小时</th><th>次数</th></tr>");
    for (h, v) in s.hourly.iter().enumerate() {
        out.push_str(&format!(
            "<tr><td>{h}:00</td><td class=\"num\">{v}</td></tr>"
        ));
    }
    out.push_str("</table>\n");
    out
}

/// 结构化 JSON：脚本/其它工具可直接读。
pub(crate) fn export_json_text(s: &Snapshot) -> String {
    use serde_json::json;
    let rank: Vec<serde_json::Value> = s
        .rank
        .iter()
        .enumerate()
        .map(|(i, (k, v))| json!({"rank": i + 1, "key": k, "count": v}))
        .collect();
    let apps: Vec<serde_json::Value> = s
        .apps
        .iter()
        .enumerate()
        .map(|(i, (k, v))| {
            json!({"rank": i + 1, "app": k, "seconds": v, "category": app_cat_label(s, k)})
        })
        .collect();
    let devices: Vec<serde_json::Value> = s
        .devices
        .iter()
        .enumerate()
        .map(|(i, d)| json!({"rank": i + 1, "name": d.name, "kind": d.kind, "count": d.count}))
        .collect();
    let daily: Vec<serde_json::Value> = s
        .daily
        .iter()
        .map(|(d, v)| json!({"date": d, "count": v}))
        .collect();
    let hourly: Vec<serde_json::Value> = s
        .hourly
        .iter()
        .enumerate()
        .map(|(h, v)| json!({"hour": h, "count": v}))
        .collect();
    let doc = json!({
        "generated_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "period": period_text(s.period),
        // `daily` 与 `hourly` 数的是哪一段：与屏上三张图同一句（`period` 那一项对"总计"
        // 说的是「全部」，按到这里会把 30 天的窗口夸成全部历史）。
        "chart_window": data::window_text(s.period),
        // 交回的总数在下界这一件事必须跟着文件走：读的人拿不到"哪一年没答上来"，
        // 就会把一份残缺的榜当成"那一年真的一个键都没按"。
        "read_gaps": s.gaps,
        "today": s.today,
        "period_total": s.period_total,
        // 三份导出要能互相核对：CSV 与 HTML 那两份由我们自己算好每栏的占比，分母各是
        // 下面这三个数（不是含未落库增量的 `period_total`）。JSON 过去只交出 `period_total`
        // ⇒ 拿 JSON 重算占比的人除出来的一定与同一次点击导出的 CSV 不一样：同一个问题、
        // 两个答案，而两份文件并排放着看不出谁对。
        "rank_total": s.rank_share_base(),
        // 榜只列前 100 行：不交种数，读 JSON 的人会把"前 100 名"当成全部键名。
        "rank_kinds": s.rank_kinds,
        "app_total": s.app_total,
        // `apps` 只列前 100 个：不交这个数，读 JSON 的人会把"前 100 名"当成"全部应用"。
        "app_rows_total": s.app_rows_total,
        "device_total": s.device_total,
        "avg": s.avg,
        "rank": rank,
        "apps": apps,
        "devices": devices,
        "daily": daily,
        "hourly": hourly,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

/// 把当前快照写成一份 CSV（概览 + 四个排行 + 每日/每小时）。
pub(crate) fn export_csv_text(s: &Snapshot) -> String {
    let mut out = String::new();
    // 与 CLI 导出同一口径：UTF-8 BOM 让中文 Windows 的 Excel 双击打开不乱码。
    out.push('\u{feff}');
    out.push_str("FocusFlow 导出\r\n");
    out.push_str(&format!(
        "生成时间,{}\r\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    out.push_str(&format!("统计周期,{}\r\n", period_text(s.period)));
    out.push_str(&format!("时间切面,{}\r\n", data::window_text(s.period)));
    let gap_say = gap_line(&s.gaps);
    if !gap_say.is_empty() {
        out.push_str(&format!("读数完整性,{}\r\n", csv_field(&gap_say)));
    }
    out.push_str(&format!("今日次数,{}\r\n", s.today));
    out.push_str(&format!("周期总计,{}\r\n", s.period_total));
    out.push_str(&format!("日均,{}\r\n", s.avg));
    // 两张榜都只列前 100 行：完整种数跟着文件走，否则"前 100"看起来就是"全部"。
    // 与 JSON 的 `rank_kinds` / `app_rows_total` 是同一对读数。
    out.push_str(&format!("键名种数,{}\r\n", s.rank_kinds));
    out.push_str(&format!("应用个数,{}\r\n", s.app_rows_total));

    out.push_str("\r\n[键鼠排行]\r\n排名,键名,次数,占比\r\n");
    for (i, (k, v)) in s.rank.iter().enumerate() {
        let share = share_text(*v, s.rank_share_base());
        out.push_str(&format!("{},{},{},{share}\r\n", i + 1, csv_field(k), v));
    }

    out.push_str("\r\n[应用排行]\r\n排名,应用,时长(秒),时长,归类\r\n");
    for (i, (k, v)) in s.apps.iter().enumerate() {
        out.push_str(&format!(
            "{},{},{},{},{}\r\n",
            i + 1,
            csv_field(k),
            v,
            duration_text(*v),
            app_cat_label(s, k)
        ));
    }

    out.push_str("\r\n[设备排行]\r\n排名,设备,类型,次数,占比\r\n");
    for (i, d) in s.devices.iter().enumerate() {
        // 分母是设备侧这一趟读回来的总数（`device_total`），不是卡片那个键鼠总数：
        // 设备计数走 Raw Input 侧信道，与主链路本来就两套口径（合成的键盘事件不计数、
        // 鼠标事件计），拿主链路的数去除，除出来的是两把尺子的商——同一份导出里
        // 「键鼠排行」那栏按自己的总数除到 100%，这一栏却只到九成出头。
        let share = share_text(d.count, s.device_total);
        out.push_str(&format!(
            "{},{},{},{},{share}\r\n",
            i + 1,
            csv_field(&d.name),
            csv_field(&d.kind),
            d.count
        ));
    }

    out.push_str(&format!(
        "\r\n[每日次数({})]\r\n日期,次数\r\n",
        data::window_text(s.period)
    ));
    for (d, v) in &s.daily {
        out.push_str(&format!("{},{}\r\n", d, v));
    }

    out.push_str("\r\n[每小时合计]\r\n小时,次数\r\n");
    for (h, v) in s.hourly.iter().enumerate() {
        out.push_str(&format!("{h},{v}\r\n"));
    }
    out
}

/// 左表页脚那一句：应用榜被截断时把"只列了多少"摆在最前面，再念数据源/缺读。
///
/// 截断从前是静默的：100 个以外的应用既不在屏上、也不在导出里，而屏上没有任何
/// 一个字说这是一份前 100 名的榜。`footer_line` 本身不动（有用例钉着它的调用形态）。
pub(crate) fn table_footer_text(snap: &Snapshot, lane: &str, tab: usize) -> String {
    let foot = footer_line(&snap.data_home, &snap.gaps, lane);
    if tab == 1 && snap.app_rows_total > snap.apps.len() {
        return format!(
            "应用太多，只列了前 {} 个（共 {} 个） · {foot}",
            snap.apps.len(),
            snap.app_rows_total
        );
    }
    foot
}

/// 导出里那一列归类：没归类的应用写「未归类」（与屏上、与分析页同一句话）。
fn app_cat_label(s: &Snapshot, app: &str) -> &'static str {
    s.app_cats.get(app).map(|c| c.label()).unwrap_or("未归类")
}
