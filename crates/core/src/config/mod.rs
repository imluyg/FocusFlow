//! 配置管理。
//!
//! 镜像 Python 版 `config.py`：
//! - 读取/生成 `config.ini`（与 Python 版同格式，兼容用户既有配置）
//! - 缺失的 section/key 自动补默认值并回写
//! - 提供类型化读取 API 与线程安全的写入 API
//!
//! 注意：Python 版配置大量使用中文值与按键名，config crate 需按 UTF-8 处理。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use crate::paths;

/// 与 Python 版 `config.py` 中 DEFAULT_CONFIG 一致的默认配置。
pub fn default_config() -> HashMap<String, HashMap<String, String>> {
    let mut map = HashMap::new();
    let mut s = |section: &str, items: &[(&str, &str)]| {
        let inner: HashMap<String, String> = items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        map.insert(section.to_string(), inner);
    };

    s(
        "database",
        &[
            ("flush_interval", "10"),
            ("backup_on_exit", "true"),
            ("online_backup_interval_hours", "24"),
            ("max_backups", "5"),
            ("auto_vacuum_days", "7"),
            ("yearly_archive", "true"),
            // `backup_disabled_plugins` 已随 P5 的插件运行时一起退场（R-05）：内置页面各自的库
            // 现在一律进备份，「按停用跳过」这条规则本身没有了。旧 config.ini 里的这一行继续被
            // 容忍（未知键回写保留、不改不删），只是不再有读者。
        ],
    );
    // ⚠ `[stats] cpm_window` 现在**没有任何读者**：唯一的读者是 `stats::CpmCalculator`，
    // 而那条环 2026-10-31 按"每事件写、没人读"摘掉了（屏幕上「次/分」的窗口长度出自
    // `desktop-native/src/collect.rs` 自己那份写死 60 秒的滑窗，从来不读这个键 ——
    // 见 `docs/handoff-20261027-parity.md` 那条）。默认值与"手改的那一行不许被落盘盖掉"
    // 那两条用例都保留（下面 `adopt_external_changes` 的清单还拿它当例子），所以删掉这一行
    // 会让那两条用例失去夹具；要不要连默认值一起清（像 `[pin] renderer` 那样在 load 时删），
    // 与久坐那六格同一句口径，等用户点。
    s("stats", &[("cpm_window", "60")]);
    // 每日目标次数：设置页「每日目标」那一行的值框、主界面目标条、悬浮窗的百分比都读它。
    // 两个读者一直各自写着 20000 的兜底，而默认值表里没有这一键 ⇒ 值框空着、config.ini
    // 里也看不见（设置清单与默认值表对齐的那条用例就是这么发现它的）。
    s("goal", &[("daily_keys", "20000")]);
    // 数据目录（`data/` 与 `backup/` 挂在哪里）。留空 = 跟程序目录走，即"拷走整个
    // 文件夹即迁移"的默认形态；填一个绝对路径就把数据挪到那儿，改完由程序自己
    // 拷贝已有数据并重启生效（读者：paths::data_home）。日志/插件/配置仍留在程序目录。
    s(
        "paths",
        &[
            ("data_home", ""),
            // 待搬运的**旧**数据根：非空 = 下次启动要先把它下面的 data/ 与 backup/
            // 搬进 data_home（读者：data_location::run_pending_migration）。
            // 「更改数据文件夹」只写这两个键然后重启；搬成功就清零，失败就留着，
            // 下次启动重试 —— 源在搬成功并逐文件核对之前一个字都不动。
            ("data_migrate_from", ""),
        ],
    );
    // 设备维度采集的总开关（device_stats.rs 读它；关掉只停采集，历史不动）
    s("device_stats", &[("enabled", "true")]);
    s(
        "app_stats",
        &[
            // 前台应用统计：enabled=false 关停；exclude 命中的进程完全不记录
            ("enabled", "true"),
            ("exclude", ""),
        ],
    );
    s(
        "listener",
        &[
            ("ignore_modifier_keys", "false"),
            ("ignore_function_keys", "false"),
            ("ignore_key_repeat", "true"),
            ("key_repeat_stale_seconds", "15"),
            ("mouse_enabled", "true"),
            ("scroll_burst_window", "0.25"),
        ],
    );
    s(
        "gui",
        &[
            // 主界面快照的**最快档**基准（秒）。读点在 `desktop-native/src/main.rs` 的 snapshot
            // 线程：每一拍重新读一次 ⇒ 设置页那句"改完立即生效"这次是真的。跨一整年及以上
            // 的两档（"1 年"与"总计"）在它上乘 3 —— 为什么是 3、一拍量出多少，只写在
            // `desktop-native/src/main.rs` 的 `LONG_PERIOD_TICKS` 那一段一处（数出自
            // `crates/core/tests/perf_probe.rs`）；这里不再抄一份，抄一次就多一处会漂。
            // 键鼠停下来之后按 `IDLE_STEPS_SECS` 逐级放慢（2/5/10/15/30 秒，上限 30 秒），
            // 见 `desktop-native/src/main.rs` 的 `idle_tier_secs`。
            // 这一节里以前挂着四行都写同一句话而原生端一个都不读，那几行已按现量收掉
            // （见 DEPRECATED_CONFIG）。
            ("active_refresh_interval", "2"),
            // 空闲退避总闸：false = 一直按最快档刷新（旧行为）。留着它是因为退避依赖
            // 系统级"最后一次键鼠输入"，真遇到误判要能一键退回，而不用重新编译。
            ("idle_backoff", "true"),
            // 空闲回收工作集：面板收着/最小化、且键鼠已空这么多秒，就把本进程的工作集页
            // 交回系统（`EmptyWorkingSet`）。0 = 关。读点见 `desktop-native/src/main.rs`
            // 的 `should_trim_working_set` 与 `App::maybe_trim_idle_working_set`。
            // 注意口径：交回的只是**物理页**，私有提交不变；下次唤出按需重页入。现量与
            // 代价见 docs/memory-baseline.md §十二。默认 300 秒：够久，开关窗口的人碰不到。
            ("idle_trim_after_secs", "300"),
            // 主窗口合成路径用哪块 D3D 设备：hardware（默认）/ warp（软件光栅化）。
            // warp 走同一套 D2D/DComp 管线、像素结果相同，省下硬件驱动的几十 MB 私有提交，
            // 付 CPU；给"宁可用 CPU 换内存"的机器留的。读点见
            // `desktop-native/src/ui/render.rs` 的 `Target::comp_driver_type`。
            ("render_device", "hardware"),
            ("theme", "light"),
            // 启动即进托盘：原生端有读点（`desktop-native/src/main.rs` 的 `start_to_tray_cfg`）。
            // 它和开机自启那条快捷方式带的 `--hidden` 是同一个意图的两条入口 —— 改之前两条
            // 都没人读：参数全仓没有解析点，配置键只有设置页那一行（点了、存了、什么都不发生）。
            // 默认**关**：接线之前 true 是个死值，接上之后还留 true 就等于让每个新装用户第一次
            // 打开只看得见托盘图标、找不到程序窗口。
            // ⚠ 验收套件的等窗前提由 `scripts/accept/accept-lib.ps1` 的 `New-AppDir` 兜住：
            // 它给每份夹具都追加一行 `start_to_tray = false`（后写的节赢），翻这个默认值不用改十二套。
            ("start_to_tray", "false"),
            // 看板落地页开关。默认**关**：新装用户第一屏落在键鼠排行，看板要用时在设置里打开。
            // 关掉时顶部少一页（读点：`desktop-native/src/main.rs` 的 `board_on_cfg`；
            // 设置页「常规 → 看板页」那一行是唯一入口）。
            ("show_board", "false"),
            // 内置页面清单的展示顺序（逗号分隔的页面 id）。用户在清单行点 置顶/上移/下移
            // 时写这里；读点是 `Registry::entries_with_order`，缺项按注册顺序补在后面。
            (
                "panel_order",
                "pomodoro,scheduler,accounting,edge_history,scripts",
            ),
            // 悬浮窗显示口径：times / duration / both（原生端有读点：`desktop-native/src/floating.rs`
            // 取出来交给 `floating_render::metric_from`，别的值一律当 times）
            ("floating_metric", "times"),
            // 诊断流水（GUI 侧的 `tracing_note`，落程序目录的 focusflow.log）总开关。
            // 默认**关**：那份文件是给排查用的原始事件流（心跳、点击、截图），不是产品功能；
            // 常开就会在程序目录里攒出一个没人读的文件。设置页「高级」那一行能打开它，
            // 打开/关掉都是下一行立刻生效（读点是 `tracing_note` 自己）。
            // 验收套件的夹具在 `accept-lib.ps1` 的 New-AppDir 里显式追加 `trace_log = true`。
            ("trace_log", "false"),
        ],
    );
    s(
        "hotkey",
        &[
            // 全局热键总开关，各条绑定共用。默认**开**：关掉的语义是"这个程序别占全局键"，
            // 而刚装好的人期待的是"按 shift+f1 就截图"——默认关等于新装用户按不出热键。
            // 读点在 `desktop-native/src/main.rs` 的 `make_hotkeys`（走 `combo_keys`），
            // 关掉之后重启还是关的：这条以前只有"当场生效"那半边。
            ("enabled", "true"),
            ("toggle_window", "ctrl+shift+f"),
            // 区域截图（原生端：`desktop-native/src/main.rs` 的覆盖层，按 `[hotkey] snip` 起）。
            // 默认值刻意避开三类撞车：
            // Win+Shift+S 被系统截图工具占着、裸 PrintScreen 被系统的"使用 Print
            // Screen 按钮"无障碍钩子抢、Ctrl+Alt+A 是微信的默认截图键。
            ("snip", "shift+f1"),
            // 并贴图版截图：框完松手立刻存盘 + 进剪贴板 + 钉到桌面，不进标注工具条、不能标注。
            // 用独立一键而不是把"完成"改成默认贴图：贴图会多出一个常驻浮窗，
            // 只想存图/复制的人不该被强塞一张浮窗。
            ("snip_pin", "shift+f2"),
            // 标注版截图：框完松手不立刻提交，而是进标注态（Enter 才提交、Esc 放弃）。
            // 三条截图键整组落在 shift+f1/f2/f3 一行（Shift+F 组合很少被别的程序抢作全局键，
            // 也不像 Ctrl+F3 那样跟编辑器/浏览器的"查找下一个"抢键）。
            ("snip_annotate", "shift+f3"),
            // 剪贴板历史弹窗。默认 alt+v（单修饰键、左手拇指＋食指，按一次出、再按一次收）。
            // 代价说清楚：全局键会系统级吞掉所有应用的 alt+v，部分本地化软件的"视图"菜单
            // 助记键就是它。换来的是避开 ctrl+shift+v（终端/浏览器的纯文本粘贴）与
            // ctrl+alt+v（Word/Excel 的选择性粘贴）——那两条更常用，撞了更疼。
            // 不想要的人在 config.ini 里改回 ctrl+shift+f3 一类即可。功能关掉时不注册。
            ("clipboard", "alt+v"),
        ],
    );
    s("floating", &[("enabled", "true")]);
    // 截图期间悬浮窗藏多久（`desktop-native/src/snip.rs` 的 `start` 读它）：
    // true = 整场截图都不显示；false = 冻结画面一抓完就还回去（旧观感，覆盖层上屏前会
    // 闪一下真实桌面）。默认 true —— 冻结图里没有卡片，中途再让它冒出来只会多一次闪。
    s("snip", &[("hide_floating", "true")]);
    // 剪贴板历史：文本 / 图片 / 文件。`exclude` 是进程名清单（逗号分隔，缺扩展名按 .exe 补）；
    // 三个隐私格式（应用自己声明"别收"）在运行时另有一层，改这里不会关掉那一层。
    // `max_total_mb` 是未固定条目的总预算（图片按落盘 PNG 算），0 = 不设上限。
    s(
        "clipboard",
        &[
            ("enabled", "true"),
            ("max_items", "500"),
            ("retention_days", "30"),
            ("max_text_bytes", "16384"),
            ("max_image_bytes", "8388608"),
            ("max_total_mb", "64"),
            ("auto_paste", "true"),
            ("exclude", crate::clipboard::DEFAULT_EXCLUDE),
        ],
    );
    // 注：`[pin] renderer` 这一档不再写默认值 —— 它与下面 DEPRECATED_CONFIG 里那几行
    // 同一族（旧前端"一张图一个浏览器页面"的选择，原生端只有一套绘制），
    // 全仓零读点却天天落盘，用户改了没反应。老文件里的那一行在 load 时清掉。
    s(
        "pomodoro",
        &[
            ("work_minutes", "25"),
            ("break_minutes", "5"),
            ("auto_break", "true"),
        ],
    );
    // 久坐提醒（2026-12-13 重建，F-5）：只三键，默认关 —— "默认关"本身就是产品口径：
    // 提醒频率是口味，不该由程序替用户决定开不开。旧版那六格（window_minutes 等）在
    // load 时清掉，只保留 `enabled` 与这两个新键；设置页在「高级 → 休息」里。
    s(
        "rest",
        &[
            ("enabled", "false"),
            ("after_minutes", "50"),
            ("break_gap_minutes", "5"),
        ],
    );
    map
}

/// 明确废弃的配置键（section -> [key...]）：load 时仅清理这些键，
/// 保留所有其他键（含运行时动态写入的合法键，如 [floating] width/height/pos_x/pos_y）。
const DEPRECATED_CONFIG: &[(&str, &[&str])] = &[
    // 已移除：今日计数用写入线程内存缓存，此键不再读取
    ("stats", &["today_count_cache_ttl"]),
    // 像素放大镜已移除，老配置里的开关不再有读点。
    ("snip", &["loupe"]),
    // 以下这些是「每次启动都写进 config.ini、但全仓一个读点都没有」的假开关：
    // 用户改了没反应，比压根没有这个键更糟（同一类问题上一场已经处理过
    // [pomodoro] 的时长三键）。老文件里的这些键在 load 时清掉。
    (
        "gui",
        &[
            "refresh_interval",
            "show_first_run_tip",
            "show_trend_chart",
            "show_key_groups",
            "font",
            // 2026-10-28 按现量收掉的四行「屏上点得到、原生端没人读」（前两行还挂在高级设置页
            // 上写着"改完立即生效"）：full_refresh_interval 是旧 WebView 端那套"打字/空闲两档
            // 刷新"的第二档，原生端只有一个快照循环、没有第二档可分；unload_hidden 与
            // unload_hidden_delay 管的是隐藏主窗口后卸载 WebView2 渲染进程，那间窗口随前端删了；
            // 同一族的 suspend_hidden（TrySuspend 实测无收益、已撤回）也一并清掉。
            "full_refresh_interval",
            "unload_hidden",
            "unload_hidden_delay",
            "suspend_hidden",
            // 两套绘制器（WebView2 / 原生分层窗口）只剩一套 ⇒ 这一档既没人读也没人能改
            "floating_renderer",
            // 原生端当前周期是进程里的一个原子量（切换只 store、退出不写回），
            // 这个键既没有读点也没有写它的地方
            "default_period",
        ],
    ),
    ("floating", &["opacity"]),
    ("tray", &["tooltip_interval"]),
    // 番茄钟的开关现在只有设置页与托盘那两处；这个键从来没被读过
    ("pomodoro", &["enabled"]),
    ("database", &["batch_size"]),
    // 贴图那两套绘制器的同族一行：旧前端"一张图一个浏览器页面"随前端删了，原生端只有一套。
    // 它此前还天天写进新装的 config.ini，值就是那个已经不存在的 `webview` ——
    // 2026-10-30 按"每次落盘、全仓零读点"这把尺子收掉（与上面 gui 那几行同一族）。
    ("pin", &["renderer"]),
    // 久坐提醒的老五格（2026-12-13 重建为三键口径后清掉）。`enabled` 留下来继续用；
    // `after_minutes` / `break_gap_minutes` 是新键、不在废弃表里 —— 所以这一节不会再被
    // 当作空节整块收掉，老文件里剩下的那五行会被逐行清掉。
    (
        "rest",
        &[
            "window_minutes",
            "key_threshold",
            "cooldown_minutes",
            "rest_seconds",
            "check_interval",
        ],
    ),
];

/// 这一键是否在明确的废弃清单里。
fn is_deprecated(section: &str, key: &str) -> bool {
    DEPRECATED_CONFIG
        .iter()
        .any(|(s, ks)| *s == section && ks.contains(&key))
}

/// 解析 INI：兼容 Python configparser 的 `#`/`;` 注释与 `key = value` 语法。
///
/// 对 crate 内开放：`paths::data_home` 要在配置单例就绪之前从 config.ini 里抠出
/// `[paths] data_home` 一个键，用这份现成的解析器（含 BOM、引号、注释的处理）而不是
/// 再手搓一个——两者对同一个文件给出不同结论，比只有一个解析器更糟。
///
/// 开头的 BOM 必须先剥掉：PowerShell 5.1 的 `>`/`Out-File`、记事本另存为 UTF-8 都会
/// 写一个 U+FEFF，而它**不算空白**（`char::is_whitespace` 为 false），`trim()` 去不掉。
/// 一行是不是节头；是的话返回节名。
///
/// 判据原来两处都写成 `starts_with('[') && ends_with(']')`，于是 `[gui] # 备注`
/// **不算节头**：解析时 `current_section` 还停在上一节，紧随其后的 `theme = dark`
/// 被记成 `database.theme`；回写时同一判据把那一行原样留在 `[database]` 的缓冲里，
/// 而 `[gui]` 整节没在文件里出现过 ⇒ 走"追加到文件末尾"，写下默认的 `theme = light`。
/// 净效果：用户的行被复制进错误的节、并被默认值盖掉（下次 parse 后者赢）。
/// Python 的 `configparser` 用 `re.match`，尾注是被接受的 —— 与本文件"同格式、
/// 兼容用户既有配置"的承诺相反。`]` 之后只允许空白或注释起始符（`#` / `;`），
/// 别的字符（例如 `[gui]x`）仍然不算节头。
fn section_header(line: &str) -> Option<&str> {
    let s = line.trim();
    if !s.starts_with('[') {
        return None;
    }
    let close = s.find(']')?;
    let tail = s[close + 1..].trim();
    if tail.is_empty() || tail.starts_with('#') || tail.starts_with(';') {
        Some(s[1..close].trim())
    } else {
        None
    }
}

/// 留着的话首行是 `\u{FEFF}[database]`，不是合法的 section 头 → 第一个 section 的
/// 键全被丢掉；而 `load()` 结尾无条件 `save()`，于是用户自己的 `[database]` 配置
/// 直接被默认值覆盖回写进文件 —— 静默丢配置，不只是这次读错。
pub(crate) fn parse_ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut current_section: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = section_header(line) {
            current_section = Some(section.to_string());
            continue;
        }
        let Some(section) = current_section.clone() else {
            continue;
        };
        if let Some(eq) = line.find('=') {
            // 键名按 Python configparser 的 optionxform 小写化：旧版手写的
            // `Work_Minutes = 45` 在那边是生效的，这里若原样保留，读侧按小写键
            // 永远找不到它，回写时还会再追加一行默认值（用户那行永久失效）。
            let key = line[..eq].trim().to_lowercase();
            let val = line[eq + 1..].trim().to_string();
            // 去掉可能带有的引号
            let val = val
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(&val)
                .to_string();
            out.entry(section).or_default().insert(key, val);
        }
    }
    out
}

/// `config.ini` 的节序，**全仓只有这一份**。
///
/// 原先两个序列化器各抄一份同样的数组（逐行重写里"整节没出现过的新节"那段追加、
/// 与整份重建那条）。抄两遍的病不是难看：新增一节时只改一处，同一份内存快照就会
/// 因"原文件读不读得到"给出两种节序 —— 而走到整份重建那一条的时机恰恰是文件被
/// 别的句柄握着（杀软首扫、OneDrive 占位），用户看到的就是"config.ini 的节顺序自己变了"。
///
/// 前九个与 Python 版一致（便于阅读与 diff），其余是后来加的节。**清单必须盖住
/// `default_config()` 的每一节**：清单外的节在整份重建那条路上过去连名字兜底都没有，
/// 直接按 `HashMap` 迭代序排 ⇒ 实测同一份默认配置，重建路给
/// `app_stats, device_stats`、逐行重写路给 `device_stats, app_stats`，
/// 每跑一次进程都可能换个样子。现在两边都是"清单位置 → 同名兜底"。
const SECTION_ORDER: [&str; 15] = [
    "database",
    "stats",
    "paths",
    "listener",
    "gui",
    "goal",
    "hotkey",
    "snip",
    "clipboard",
    "floating",
    "pin",
    "pomodoro",
    "rest",
    "app_stats",
    "device_stats",
];

/// 逐行重写：**只替换自己认识的键行**，其余一律逐字保留。
///
/// 旧实现是「从内存快照整份重建」：用户手写的注释行、空行、节内顺序全部被抹掉，
/// 节头之前游离的键也会被丢。本项目到处是"你去 config.ini 里加一行"的提示语
/// （`[scheduler] allow_extra` 就是 scheduler 拒绝启动某程序时给的话），用户照着
/// 加的任何一行、写的任何一条注释，都不该被下一次保存抹掉。
///
/// 规则：
/// - 注释行 / 空行 / 解析不了的杂行 / 文件里有而内存里没有的键（含游离在节头前的）→ 原样保留；
/// - 内存里认识的键 → 原位替换成 `key = value`（值以内存为准，规则与旧 `merge_unknown_keys` 一致）；
/// - 废弃键（[`DEPRECATED_CONFIG`]）→ 整行丢掉：`load()` 刻意清理它们，回写等于复活；
/// - 快照里有、文件里没有的键 → 追加到所在**节尾**；整节都没有 → 追加到文件末尾
///   （有固定序的按固定序，其余按名字排 —— 旧重建用 HashMap 迭代序，每次保存都可能变）；
/// - 键全被清掉的节连节头一起丢（留个空节头只会让人以为那里还有什么可配）；
///   还留着注释/未知键的节保留节头 —— 不替用户做主删他写的东西。
fn serialize_preserving_structure(
    snapshot: &HashMap<String, HashMap<String, String>>,
    original: &str,
) -> String {
    // 开头 BOM 先剥掉（PowerShell `>`、记事本另存为都会写，见 parse_ini 的注释）：
    // 保留它等于每次回写都把 `\u{FEFF}` 带回文件开头。
    let original = original.strip_prefix('\u{feff}').unwrap_or(original);
    let mut out = String::new();
    // 已在文件里输出过的键：节尾追加"新增键"时靠它排除
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();
    let mut seen_sections: HashSet<String> = HashSet::new();
    // 当前节的输出缓冲。节头去留要等整个节扫完才知道（键可能全被废弃清掉），
    // 所以先攒着，节结束（下一个节头/EOF）时统一结算。
    let mut cur: Option<(String, Vec<String>)> = None;

    for line in original.lines() {
        let trimmed = line.trim();
        if let Some(section) = section_header(trimmed) {
            if let Some((section, lines)) = cur.take() {
                flush_section(
                    &mut out,
                    &mut seen_keys,
                    &mut seen_sections,
                    snapshot,
                    section,
                    lines,
                );
            }
            cur = Some((section.to_string(), vec![line.to_string()]));
            continue;
        }
        let Some((section, lines)) = cur.as_mut() else {
            // 节头之前的行：旧实现整行丢掉。逐字保留是本次要修的一部分。
            out.push_str(line);
            out.push('\n');
            continue;
        };
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            lines.push(line.to_string());
            continue;
        }
        let Some(eq) = trimmed.find('=') else {
            lines.push(line.to_string());
            continue;
        };
        let key = trimmed[..eq].trim().to_lowercase();
        if DEPRECATED_CONFIG
            .iter()
            .any(|(s, ks)| *s == section.as_str() && ks.contains(&key.as_str()))
        {
            continue;
        }
        match snapshot.get(section.as_str()).and_then(|m| m.get(&key)) {
            Some(v) => {
                // 同一节里大小写不同的重复键只写一条：parse 是"后写的赢"，
                // 回写若两条都保留，下次启动的默认值可能又把用户那条盖掉。
                if seen_keys.insert((section.clone(), key.clone())) {
                    lines.push(format!("{key} = {v}"));
                }
            }
            // 文件里有、内存里没有（load 之后才手加进文件的键走这里）：原样保留
            None => lines.push(line.to_string()),
        }
    }
    if let Some((section, lines)) = cur.take() {
        flush_section(
            &mut out,
            &mut seen_keys,
            &mut seen_sections,
            snapshot,
            section,
            lines,
        );
    }

    // 快照里还有整节没出现过的：追加到文件末尾
    let order = SECTION_ORDER;
    let mut remaining: Vec<&String> = snapshot
        .keys()
        .filter(|s| !seen_sections.contains(*s))
        .collect();
    remaining.sort_by(|a, b| {
        let pa = order.iter().position(|o| o == *a).unwrap_or(usize::MAX);
        let pb = order.iter().position(|o| o == *b).unwrap_or(usize::MAX);
        pa.cmp(&pb).then_with(|| a.cmp(b))
    });
    for section in remaining {
        let keys = &snapshot[section.as_str()];
        if keys.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&format!("[{section}]\n"));
        let mut sorted: Vec<&String> = keys.keys().collect();
        sorted.sort();
        for key in sorted {
            out.push_str(&format!("{key} = {}\n", keys[key.as_str()]));
        }
    }
    out
}

/// 结算一个节：追加快照里这个节还没输出过的键，然后决定节头去留、写进 out。
fn flush_section(
    out: &mut String,
    seen_keys: &mut HashSet<(String, String)>,
    seen_sections: &mut HashSet<String>,
    snapshot: &HashMap<String, HashMap<String, String>>,
    section: String,
    mut lines: Vec<String>,
) {
    seen_sections.insert(section.clone());
    if let Some(keys) = snapshot.get(&section) {
        let mut new_keys: Vec<&String> = keys
            .keys()
            .filter(|k| !seen_keys.contains(&(section.clone(), (*k).clone())))
            .collect();
        new_keys.sort();
        for key in new_keys {
            lines.push(format!("{key} = {}", keys[key.as_str()]));
        }
    }
    // 节头之外还有内容（键/注释，空行不算）才保留整节
    let has_content = lines[1..].iter().any(|l| !l.trim().is_empty());
    if !has_content {
        return;
    }
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
}

/// 整份从内存重建（旧 save 的行为）。只在原文件读不到时兜底：
/// 那种情况下逐行重写同样没有输入可用，注释/未知键本来就已无处可保。
fn serialize_rebuilt(snapshot: &HashMap<String, HashMap<String, String>>) -> String {
    let mut out = String::new();
    // 固定 section 顺序，与 Python 版一致，便于阅读与 diff。
    let order = SECTION_ORDER;
    let mut sections: Vec<&String> = snapshot.keys().collect();
    // 与逐行重写那条**同一个比较器**：先按清单位置，位置相同（清单外的节）再按名字。
    // 过去这里只 `sort_by_key(位置)`，清单外的几节就退回 `HashMap` 的迭代序 ——
    // 那个序每进程随机（SipHash 种子），于是"整份重建"写出的 config.ini 节序会自己变。
    sections.sort_by(|a, b| {
        let pa = order.iter().position(|o| o == *a).unwrap_or(usize::MAX);
        let pb = order.iter().position(|o| o == *b).unwrap_or(usize::MAX);
        pa.cmp(&pb).then_with(|| a.cmp(b))
    });
    for section in sections {
        let mut keys: Vec<&String> = snapshot[section].keys().collect();
        if keys.is_empty() {
            // 一个键都没有就整节不写：清掉废弃键之后可能把一整节掏空
            // （`[tray]` 以前只剩 tooltip_interval 一个死键），留个空节头
            // 只是让人以为那里还有什么可配。
            continue;
        }
        out.push_str(&format!("[{section}]\n"));
        keys.sort();
        for key in keys {
            out.push_str(&format!("{} = {}\n", key, snapshot[section][key]));
        }
        out.push('\n');
    }
    out
}

/// 首次「逐行重写」前把原文件留一份 `.bak`（只留第一份，之后不覆盖）。
///
/// 这是对唯一一份用户配置的结构性改动：`atomic_write` 只保证"不写半截"，
/// 不保证"写出来的内容一定对"。留一份改动前的原貌，最坏情况照它手工恢复。
///
/// "只在没有时创建"交给操作系统一次调用做完（`create_new`），不是先 `exists()` 问一遍
/// 再 `fs::write`：后者是两步，而第一步会失败成"查不动"—— `exists()` 把那一刻读成
/// "没有"，第二步就是**截断写**，唯一那份改前原貌当场被改后的内容盖掉（同形病根见
/// `data_location::copy_file` 那条：保护段被 `to.exists()` 整段绕过）。
/// 名字已经被占住也不等于留档存在：那是目录或属性问不出时，这份原貌其实没留下来，
/// 必须出声——安静返回等于让人以为最坏情况还有退路。实测本机（Windows）目录占名时报的是
/// os error 5（拒绝访问）而不是 `AlreadyExists`，所以"创建失败"那一支同样是出声的落点。
fn backup_original_once(path: &Path, original: &str) {
    use std::io::Write as _;
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    let bak = path.with_file_name(name);
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&bak)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::metadata(&bak) {
            Ok(m) if m.is_file() => return,
            Ok(_) => {
                tracing::warn!(
                    "配置留档（{}）没能留下：这个名字被非文件占着，本次改动之前的原貌没有备份",
                    bak.display()
                );
                return;
            }
            Err(e2) => {
                tracing::warn!(
                    "配置留档（{}）没能留下：这个名字已存在却问不出它是不是文件（{e2}），\
                         不敢把它当留档，也不去覆盖它",
                    bak.display()
                );
                return;
            }
        },
        Err(e) => {
            tracing::warn!("配置留档（{}）创建失败: {e}", bak.display());
            return;
        }
    };
    if let Err(e) = file.write_all(original.as_bytes()) {
        tracing::warn!("配置留档（{}）写入失败: {e}", bak.display());
    }
}

/// 线程安全的配置管理器。
///
/// 通过 `FocusFlowConfig::instance()` 获得进程级单例（镜像 Python 的全局 `config`）。
pub struct FocusFlowConfig {
    /// section -> (key -> value)
    values: Mutex<HashMap<String, HashMap<String, String>>>,
    path: PathBuf,
    /// 本次运行里被 `set()` 改过、还没成功落盘的键。
    /// 它唯一的作用是区分"盘上与内存不一样的值是谁改的"：
    /// 在这个集合里 ⇒ 本进程改的（内存赢，否则设置静默丢失）；
    /// 不在 ⇒ 文件在运行期被外部改过（记事本/`notepad config.ini`/同步盘），
    /// 那种改动必须被采纳，绝不能被下一次 save 悄悄盖掉。
    pending_writes: Mutex<HashSet<(String, String)>>,
    /// 上一次确认在盘上的键（成功 load/save 后的那一份，不含废弃键）。
    ///
    /// 外部编辑器删掉一行时，仅看"盘上现在有什么"无法区分两种缺键：
    /// 一种是用户刚删掉的（要采纳：内置键恢复默认、运行期键移除），另一种是程序新版本
    /// 新增、盘上从来还没有的默认键（要照常补写）。把上一次落盘的键集合记下来，
    /// 只有曾确认存在、现在消失、且本进程没有待写的键，才按外部删除处理。
    known_disk_keys: Mutex<HashSet<(String, String)>>,
    /// 最近一次落盘失败的原因；`None` = 上一次落盘成功。
    ///
    /// 为什么要记在实例上：`set_config` 那条命令**永远返回 Ok** —— 真正写盘的是 300ms
    /// 之后的去抖线程，命令返回时盘上还没动过。所以"设置写好了"这句话在界面上从来
    /// 不是证据，而失败以前只有 `tracing::error!` 一行：用户改完一切看着都对，重启后
    /// 全部回到旧值。读侧那一族"读不出来必须说话"已经修过好几处，这是剩下的写侧一半。
    last_save_error: Mutex<Option<String>>,
    /// 本次启动遇到「配置文件在，但整份读不出来」时，给人看的那一句（`None` = 没发生）。
    ///
    /// 记在实例上的理由与 [`Self::last_save_error`] 同一条：进程级静态会被几十个各自
    /// `init` 一次的用例污染。这条降级原先只有 `tracing::error!` 一行，而它换来的是一
    /// **整份设置都回到默认值**的进程——其中 `[hotkey] enabled` 默认是关的，于是用户
    /// 看到的全部症状就是"截图热键按了没反应"，而他既不知道自己那份配置没生效，
    /// 也不知道原文件被保留成了什么名字。
    corrupt_note: Mutex<Option<String>>,
}

/// `load()` 结尾那次回写失败时，本次运行手里到底拿的是哪一份值。
///
/// 立它的原因：那句 warn 原先对三种状态只有一句话——「配置已读出来…本次运行仍按读出来
/// 的值」，而其中两种恰恰**没有**读出来（文件读失败 ⇒ 内存里是默认值；文件根本不存在 ⇒
/// 也是默认值）。同一渠道会显示到屏上（`corrupt_note` 由原生端写进启动那一行；
/// `last_save_error` 那一栏今天没有生产读者），
/// 于是它把"正在跑默认值"讲成"你的配置还在用"，正好说反。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadedFrom {
    /// 读到了文件里那一份
    ReadFromFile,
    /// 还没有配置文件
    NoFileYet,
    /// 文件在，但读失败（备份成没成另说）——内存里是默认值
    ReadFailed,
}

/// 回写失败那句话：三种状态三种说法。
fn rewrite_failure_note(from: LoadedFrom, err: &str) -> String {
    match from {
        LoadedFrom::ReadFromFile => format!(
            "配置已读出来，但补齐默认键的回写没成功（本次运行仍按读出来的值，不会拿默认值盖掉文件）: {err}"
        ),
        LoadedFrom::NoFileYet => format!(
            "还没有配置文件，而第一次落盘没成功（本次运行按默认值；下次启动文件不在时会再试一次）: {err}"
        ),
        LoadedFrom::ReadFailed => format!(
            "配置文件没读出来，本次运行**按默认值**；补齐默认键的回写也没成功，那份默认值还没落到盘上: {err}"
        ),
    }
}

/// 从"文件在不在、读没读成"推出本次拿的是哪一份值。
fn loaded_from_after_read(file_exists: bool, read_ok: bool) -> LoadedFrom {
    if !file_exists {
        LoadedFrom::NoFileYet
    } else if read_ok {
        LoadedFrom::ReadFromFile
    } else {
        LoadedFrom::ReadFailed
    }
}

impl FocusFlowConfig {
    /// 从指定路径加载配置；`path` 不存在时生成默认配置并保存。
    pub fn load(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let path = path.into();
        let defaults = default_config();
        let mut values = defaults.clone();

        // 「在不在」问成三态：`Path::exists()` 把 stat 的任何一次失败都折成「没有」，
        // 于是下面整段读取被跳过 —— 本进程跑默认值（`[app_stats] exclude` 隐私保险丝
        // 变空、热键与剪贴板上限全回默认），而 `.corrupt-` 保留与 `corrupt_note()` 这两件
        // 「本次为什么降级」的交代也一起不发生。只有 `NotFound` 才是"还没有配置"。
        let mut file_exists = match crate::data_location::probe_open(&path) {
            crate::db::connection::Presence::No => false,
            crate::db::connection::Presence::Yes => true,
            crate::db::connection::Presence::Unreadable(why) => {
                // 问不出来 ⇒ 当成"在、但读失败"，走下面那支（它会试着把原文件改名保留）；
                // 真读得到就照常读，读不到才轮到降级那句说话。
                tracing::error!("配置文件这一刻问不出来（{why}），本次按「在、但读不出来」处理");
                true
            }
        };
        let mut known_disk_keys: HashSet<(String, String)> = HashSet::new();
        let mut read_ok = false;
        let mut corrupt_note: Option<String> = None;
        if file_exists {
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    read_ok = true;
                    for (section, keys) in parse_ini(&text) {
                        for key in keys.keys() {
                            if !is_deprecated(&section, key) {
                                known_disk_keys.insert((section.clone(), key.clone()));
                            }
                        }
                        values.entry(section).or_default().extend(keys);
                    }
                }
                // 刚才问得到、这一刻读不到：期间被删掉了（presence 之后、读取之前）。
                // 那不是"读坏了"，按"还没有配置"办，别报一句不属于本次的降级。
                Err(e) if crate::data_location::is_confirmed_absent(&e) => {
                    file_exists = false;
                }
                Err(e) => {
                    // 文件存在但读取失败（编码损坏/被占用）：先把原文件改名备份，
                    // 避免后续 save() 用默认值覆盖后用户配置彻底丢失。
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let mut name = path
                        .file_name()
                        .map(|s| s.to_os_string())
                        .unwrap_or_default();
                    name.push(format!(".corrupt-{ts}"));
                    let backup = path.with_file_name(name);
                    match std::fs::rename(&path, &backup) {
                        Ok(_) => {
                            tracing::error!(
                                "配置文件读取失败（{e}），原文件已备份到 {}，本次使用默认值",
                                backup.display()
                            );
                            corrupt_note = Some(format!(
                                "配置没读出来，本次按默认值跑；原文件保留在 {}",
                                backup.display()
                            ));
                        }
                        Err(backup_err) => {
                            tracing::error!("配置文件读取失败（{e}）且备份失败，本次使用默认值");
                            // 备份没成 ⇒ 下一次落盘会把那份读不出来的文件盖掉，
                            // 这一句要说清"没能留住"，不能只说"用了默认值"。
                            corrupt_note = Some(format!(
                                "配置没读出来，本次按默认值跑，而原文件没能改名保留（{backup_err}）"
                            ));
                        }
                    }
                }
            }
        }

        // 仅清理明确废弃的配置键。注意：不能按"默认配置白名单"清理，
        // 否则会误删运行时动态写入的合法键（如 [floating] width/height/pos_x/pos_y），
        // 导致悬浮窗位置/尺寸无法在重启后保留。
        for (section, keys) in DEPRECATED_CONFIG {
            if let Some(map) = values.get_mut(*section) {
                for k in *keys {
                    map.remove(*k);
                }
            }
        }

        // 截图热键整组收回到 shift+f1/f2/f3。这里要认两种"旧默认"，只改写**旧默认值**，
        // 用户自定义过的键位原样保留（新装拿到的默认值本身就是 shift+f1/f2/f3，不会命中这里）：
        //   · 很早的默认：snip=shift+f1、snip_annotate=shift+f2（shift+f2 现在归并贴图，必须挪到 shift+f3）；
        //   · 中间版的默认：snip=ctrl+f1、snip_pin=ctrl+f2、snip_annotate=ctrl+f3。
        // 这一步之后紧跟着的 `save()` 会把改好的值落盘，迁移只生效一次。
        let mut migrated_snip = false;
        let mut migrated_pin = false;
        let mut migrated_annotate = false;
        if let Some(hk) = values.get_mut("hotkey") {
            if hk
                .get("snip")
                .map(|v| v.as_str() == "ctrl+f1")
                .unwrap_or(false)
            {
                hk.insert("snip".to_string(), "shift+f1".to_string());
                migrated_snip = true;
            }
            if hk
                .get("snip_pin")
                .map(|v| v.as_str() == "ctrl+f2")
                .unwrap_or(false)
            {
                hk.insert("snip_pin".to_string(), "shift+f2".to_string());
                migrated_pin = true;
            }
            // shift+f2 是很早的默认（现在归并贴图）；ctrl+f3 是中间版的默认。
            let annotate_is_old_default = {
                let v = hk.get("snip_annotate").map(|v| v.as_str()).unwrap_or("");
                v == "shift+f2" || v == "ctrl+f3"
            };
            if annotate_is_old_default {
                hk.insert("snip_annotate".to_string(), "shift+f3".to_string());
                migrated_annotate = true;
            }
        }

        let cfg = Self {
            values: Mutex::new(values),
            path,
            pending_writes: Mutex::new(HashSet::new()),
            known_disk_keys: Mutex::new(known_disk_keys),
            last_save_error: Mutex::new(None),
            corrupt_note: Mutex::new(corrupt_note),
        };
        // 迁移改的是"本进程要落盘的值"，必须记进待写集合：否则下面 save() 的
        // `adopt_external_edits` 会把文件里那行旧默认当成用户手改，反过来盖掉刚迁移好的
        // 内存值 —— 迁移就永远落不了盘。
        {
            let mut pending = cfg.pending_writes.lock().unwrap_or_else(|e| e.into_inner());
            if migrated_snip {
                pending.insert(("hotkey".to_string(), "snip".to_string()));
            }
            if migrated_pin {
                pending.insert(("hotkey".to_string(), "snip_pin".to_string()));
            }
            if migrated_annotate {
                pending.insert(("hotkey".to_string(), "snip_annotate".to_string()));
            }
        }
        // 结尾这次回写只是把"补齐的默认键"落到盘上，它失败**不能**推翻已经读出来、
        // 已经 reconcile 好的那一份。原来的 `cfg.save()?` 会让整个 `load()` 报错，
        // 而 `instance()` 的兜底臂是 `in_memory(path)` = `default_config()` ⇒
        // 本次运行全程跑默认值，接着下一笔成功的 save（退出前强制落盘、改数据目录、
        // 任意 `set()` 唤醒的去抖保存）就拿这份默认快照逐行重写**真实**的 config.ini：
        // `data_home` 被写空（下次启动数据根回到程序目录，真历史静默失联）、
        // `[app_stats] exclude` 那道隐私保险丝失效。
        // 读成功而写失败在 Windows 上是常态：另一个实例握着文件、记事本开着它、
        // 杀软首扫 —— 所以这条链随时走得通，不是假想形状。
        //
        // 那半截"拿默认快照盖真实文件"的后果现在由 `adopt_external_edits` 兜住：
        // `in_memory` 的 `pending_writes` 是空的 ⇒ 它第一次 save 会把文件里读得到的键
        // 全部采纳，于是写回去的就是用户那一份。但**别把它当许可**：采纳只覆盖文件里
        // 已有的键，默认值新增的键照样写进去，而本进程仍然一路跑默认值（`instance()`
        // 已经缓存了这份兜底）—— 所以要 warn，不要静默。
        if let Err(rewrite) = cfg.save() {
            tracing::warn!(
                "{}",
                rewrite_failure_note(
                    loaded_from_after_read(file_exists, read_ok),
                    &format!("{rewrite:#}")
                )
            );
        }
        Ok(cfg)
    }

    /// 保存当前配置到文件（缺失 section/key 已补默认值）。
    ///
    /// 这一层只多干一件事：把**这次到底落没落成**记在实例上，让界面看得见
    /// （见 `last_save_error` 字段）。真正的写在 `save_inner` 里。
    pub fn save(&self) -> anyhow::Result<()> {
        match self.save_inner() {
            Ok(()) => {
                *self
                    .last_save_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                Ok(())
            }
            Err(e) => {
                // 原样递出去，别在这里把错误链换掉；记下的是给人看的那一句
                *self
                    .last_save_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                Err(e)
            }
        }
    }

    /// 最近一次落盘失败的原因（`None` = 上一次落盘成功 / 从没失败）。
    pub fn last_save_error(&self) -> Option<String> {
        self.last_save_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 本次启动「配置整份没读出来」那句人话（`None` = 配置正常读出来了）。
    pub fn corrupt_note(&self) -> Option<String> {
        self.corrupt_note
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 由 save 之外的路径记一句"设置不会落盘"（保存线程死了：那时根本不会再有
    /// 一次 save，光靠 `save()` 里的记录等于什么都没有）。
    pub(crate) fn record_save_error(&self, why: &str) {
        *self
            .last_save_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
    }

    /// 仅在锁内做快照，序列化与写盘在锁外完成：
    /// 落盘期间的磁盘 IO 不会阻塞热路径（键鼠监听/统计线程）的配置读取。
    fn save_inner(&self) -> anyhow::Result<()> {
        // 把「快照 → 序列化 → rename」整体串行化。
        //
        // 落盘刻意不能放在 `values` 锁里做（否则磁盘 IO 会阻塞键鼠监听/统计线程读配置），
        // 但一旦出了锁，两个并发 save 的 **rename 先后** 就和 **快照新旧** 再无关系：
        // 拿着旧快照的线程只要 IO 慢一点，就会把另一个线程刚写好的新配置整个盖回去，
        // 设置静默丢失。调用方确实有两个 —— 去抖的 config-saver 线程，和退出前
        // `RunEvent::Exit` 里主线程那次强制 save（改完设置立刻关窗口时正好撞上）。
        let _write_guard = SAVE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut snapshot: HashMap<String, HashMap<String, String>> = self
            .values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 原文件读得到 → 逐行重写（保注释/空行/节序/未知键，见函数注释）；
        // 确认 NotFound（刚被删）→ 退回整份重建。其它读失败（被占用/权限、
        // 或被 ANSI/GBK 编辑器改成非 UTF-8）绝不能当成「没有旧文件」：那样会把
        // 用户刚在外部改的值、注释和未知键整份覆盖掉，还报保存成功。
        let out = match std::fs::read_to_string(&self.path) {
            Ok(original) => {
                backup_original_once(&self.path, &original);
                let adopted = self.adopt_external_edits(&mut snapshot, &original);
                if !adopted.is_empty() {
                    tracing::info!(
                        "config.ini 在本次运行期间被外部改过，已采纳这些项（现在起按新值读；只在启动时读一次的项仍要重启）: {}",
                        adopted.join(", ")
                    );
                }
                serialize_preserving_structure(&snapshot, &original)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serialize_rebuilt(&snapshot),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "配置文件 {} 本次读不出来，没敢覆盖它（先检查文件是否被占用/编码是否异常）: {e}",
                    self.path.display()
                ));
            }
        };
        if let Some(parent) = self.path.parent() {
            // 父目录已经不在了就**不写**，也不去把它凭空建回来。
            //
            // 这里原先是 `create_dir_all(parent).ok()`：一次迟到的去抖保存（改完设置 300ms
            // 后才落盘、退出前那次强制 save 之外的另一条路）会把一个刚被删掉的目录复活，
            // 里面只躺一份新写的 `config.ini`。产品上这就是"换目录留档 / 拔掉移动盘之后
            // 手工清理过"那些路径上凭空多出来的空壳目录，而那次 `atomic_write` 还报成功 ——
            // 没有任何一句话说明它把目录建回来了。测试侧同样的形状会骗过收尾：目录被
            // `TestAppDir` 删掉之后保存线程才落地，于是每跑一次全套留一个目录。
            //
            // 不建了之后 `atomic_write` 自然失败：待写标记保住（`?` 在摘除之前返回）、
            // `last_save_error` 记下这一句（⚠ 它今天**没有生产读者**，只有本文件的测试读它：
            // 设置页那句显示随旧前端一起没了），比静默复活一个空目录诚实。
            // 屏上真正看得见的那一路是调用方自己拿 `set_now` 问出来的结局。
            if !parent.is_dir() {
                return Err(anyhow::anyhow!(
                    "配置目录不存在，本次没写（也不会替你把它建出来）: {}",
                    parent.display()
                ));
            }
        }
        // 落盘成功 ⇒ 把**这次真的写出去的**那些"本进程改过的键"从待写集合里摘掉，此后这些
        // 键再出现差异就都算外部改动（`the_pending_set_clears_after_a_successful_save`
        // 钉的就是这一半）。判据必须把写出的值与此刻内存里的值对一遍而不只是看名单：
        // 快照取完之后才落进来的 `set()` 即便混进了名单，它那一版也没进这份文件
        // （`a_set_that_landed_mid_save_keeps_its_pending_mark` 钉这一半）。
        // 写失败时 `?` 先返回，摘除整步不执行，待写的值继续保住。
        atomic_write(&self.path, &out)?;
        self.settle_pending_after_write(&snapshot);
        self.remember_written_keys(&snapshot);
        Ok(())
    }

    /// 落盘成功后收敛待写清单：只摘掉"写出去的值就是现在内存里这一版"的键。
    fn settle_pending_after_write(&self, written: &HashMap<String, HashMap<String, String>>) {
        let values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = self
            .pending_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.retain(|(section, key)| {
            let current = values.get(section).and_then(|m| m.get(key));
            let written = written.get(section).and_then(|m| m.get(key));
            current != written
        });
    }

    /// 落盘成功后记下这一份真正写出去的键集合，供下一次外部编辑做删除判据。
    fn remember_written_keys(&self, written: &HashMap<String, HashMap<String, String>>) {
        let mut known = self
            .known_disk_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        known.clear();
        for (section, keys) in written {
            for key in keys.keys() {
                if !is_deprecated(section, key) {
                    known.insert((section.clone(), key.clone()));
                }
            }
        }
    }

    /// 把文件里「不是本进程改的、却与内存不同」的值采纳进内存与快照，返回项名清单。
    ///
    /// 这一步防的是**静默销毁用户手写的那一行**：`[scheduler] allow_extra`、
    /// `[stats] cpm_window`、`[database] flush_interval`、`[gui] floating_metric`、
    /// `[pomodoro] *` 这些键仍然没有界面入口，
    /// 手改 config.ini 是唯一的写法，而程序常驻后台 ⇒ 用户永远是在"程序运行中"改的。
    /// （`[app_stats] exclude`、`[device_stats] enabled` 从前也在这份名单里，现在「设置 →
    /// 高级」那一页能改了；`[rest]` 的老五格也按 `DEPRECATED_CONFIG` 在 load 时清掉，
    /// 但它现在是正式的三键（enabled / after_minutes / break_gap_minutes），手改仍会被采纳。
    /// 这一句话对上面这些键一直成立。）
    /// 旧写法里 `serialize_preserving_structure` 对"文件与内存都有这个键"一律写内存值
    /// （那是启动时读进来的快照），于是退出前那次强制 save 把他刚改的那一行盖回旧值，
    /// 一行日志都没有 —— `app_stats.rs` 与 `stats.rs` 注释里"改文件立刻生效"那句
    /// 因此从来没成立过。
    ///
    /// 只认"本进程没写过"的键：UI 改键走 `set()`，它进 `pending_writes` 直到成功落盘，
    /// 那期间文件上的旧值必须让位给内存里的新值（否则就是上一场修掉的"设置静默丢失"）。
    /// 废弃键不采纳（`load()` 刻意清掉它们，采纳等于复活）。
    /// 外部删掉一个曾落盘的键也按外部改动采纳：内置键恢复默认值，运行期自定义键移除。
    fn adopt_external_edits(
        &self,
        snapshot: &mut HashMap<String, HashMap<String, String>>,
        original: &str,
    ) -> Vec<String> {
        let disk = parse_ini(original);
        let pending = self
            .pending_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let known = self
            .known_disk_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let defaults = default_config();
        // Some(value) = 外部写入/改值；None = 外部删掉的运行期自定义键。
        let mut changes: Vec<((String, String), Option<String>)> = Vec::new();
        for (section, keys) in &disk {
            for (key, value) in keys {
                if is_deprecated(section, key) {
                    continue;
                }
                if pending.contains(&(section.clone(), key.clone())) {
                    continue;
                }
                let same = snapshot
                    .get(section)
                    .and_then(|m| m.get(key))
                    .is_some_and(|v| v == value);
                if same {
                    continue;
                }
                changes.push(((section.clone(), key.clone()), Some(value.clone())));
            }
        }
        // 上一次确认在盘上、这一次盘上没有了、本进程也没在等写它的键 = 用户删了它。
        // 不能把"新版本新增、盘上从未有过"的默认键也算进来，所以必须拿 known 当基线。
        let mut vanished: Vec<(String, String)> = known
            .into_iter()
            .filter(|(section, key)| {
                !is_deprecated(section, key)
                    && !pending.contains(&(section.clone(), key.clone()))
                    && !disk.get(section).is_some_and(|keys| keys.contains_key(key))
            })
            .collect();
        vanished.sort();
        for (section, key) in vanished {
            let Some(current) = snapshot
                .get(&section)
                .and_then(|keys| keys.get(&key))
                .cloned()
            else {
                continue;
            };
            if let Some(default) = defaults.get(&section).and_then(|keys| keys.get(&key)) {
                // 默认值本来就还在原值上时不用改值，但它仍留在 snapshot 里，
                // 序列化时会按"缺失的内置键"补回默认行。
                if &current != default {
                    changes.push(((section, key), Some(default.clone())));
                }
            } else {
                changes.push(((section, key), None));
            }
        }
        // 内存也要跟上：热路径读的是 `values`，只改快照会让"每次判定现读"的那批键
        // 这一轮还是旧值，而写进文件的却是新值 —— 两份真相。
        //
        // 落地前必须再核一次待写集合：上面那次 clone 之后、这把锁之前落进来的 `set()`
        // 内存里已经是新值，盘上读到的那份才是旧值。既不能拿旧值盖内存，也不能把旧值
        // 写进这次的文件（否则退出前那次强制 save 会把用户刚改的一项留在盘外，
        // 而已经没有下一笔去抖保存了）。
        self.apply_adopted_changes(snapshot, changes)
    }

    /// 采纳的第二步：把 `changes` 落到内存与写盘快照，返回真正采纳的项名。
    fn apply_adopted_changes(
        &self,
        snapshot: &mut HashMap<String, HashMap<String, String>>,
        mut changes: Vec<((String, String), Option<String>)>,
    ) -> Vec<String> {
        let mut values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        let pending_now = self
            .pending_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        changes.retain(|((section, key), value)| {
            if pending_now.contains(&(section.clone(), key.clone())) {
                if let Some(current) = values.get(section).and_then(|m| m.get(key)) {
                    snapshot
                        .entry(section.clone())
                        .or_default()
                        .insert(key.clone(), current.clone());
                } else if let Some(keys) = snapshot.get_mut(section) {
                    keys.remove(key);
                }
                return false;
            }
            match value {
                Some(value) => {
                    values
                        .entry(section.clone())
                        .or_default()
                        .insert(key.clone(), value.clone());
                    snapshot
                        .entry(section.clone())
                        .or_default()
                        .insert(key.clone(), value.clone());
                    true
                }
                None => {
                    if let Some(keys) = values.get_mut(section) {
                        keys.remove(key);
                    }
                    if values.get(section).is_some_and(|keys| keys.is_empty()) {
                        values.remove(section);
                    }
                    if let Some(keys) = snapshot.get_mut(section) {
                        keys.remove(key);
                    }
                    if snapshot.get(section).is_some_and(|keys| keys.is_empty()) {
                        snapshot.remove(section);
                    }
                    true
                }
            }
        });
        let mut adopted: Vec<String> = changes
            .iter()
            .map(|((section, key), _)| format!("{section}.{key}"))
            .collect();
        // 顺序要稳定：`disk` 是 HashMap，不排序的话同一批改动每次列出的次序都不同
        adopted.sort();
        adopted
    }

    /// 仅内存的配置实例（加载/落盘失败时的兜底，保证应用可用，只损失持久化）。
    ///
    /// `pending_writes` 空 = 本进程什么都没改 ⇒ `save()` 会把盘上读得到的键全部采纳，
    /// 于是这次兜底不会拿 `default_config()` 去盖真实文件（`load()` 尾部那段注释防的
    /// 正是这个形状：`data_home` 被写空、`[app_stats] exclude` 保险丝失效）。
    fn in_memory(path: PathBuf) -> Self {
        Self {
            values: Mutex::new(default_config()),
            path,
            pending_writes: Mutex::new(HashSet::new()),
            known_disk_keys: Mutex::new(HashSet::new()),
            last_save_error: Mutex::new(None),
            // 这条兜底没有读过那份文件，所以它不能声称"原文件保留在哪里"。
            corrupt_note: Mutex::new(None),
        }
    }

    // ---------- 读取 API ----------

    fn get_raw(&self, section: &str, key: &str) -> String {
        let key = key.to_lowercase();
        let values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        values
            .get(section)
            .and_then(|s| s.get(&key))
            .cloned()
            .unwrap_or_default()
    }

    /// 这一键在配置里**存在**吗？存在但写着空也算存在。
    ///
    /// 为什么要有这条：`get_raw`/`get_or` 把"文件里没这一行"和"这一行被清空了"捏成同一个
    /// 空串，而热键那一格要分开这两种 —— 没有这一行 ⇒ 用默认组合注册（全新安装就是这一态）；
    /// 有这一行但值是空 ⇒ 用户刚点了那颗叉，这条**就是不注册**，不能悄悄退回默认值。
    pub fn has_key(&self, section: &str, key: &str) -> bool {
        let key = key.to_lowercase();
        let values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        values.get(section).is_some_and(|s| s.contains_key(&key))
    }

    /// 读取字符串值，缺省返回空串。
    pub fn get(&self, section: &str, key: &str) -> String {
        self.get_raw(section, key)
    }

    /// 读取字符串值，缺省返回 `default`。
    pub fn get_or(&self, section: &str, key: &str, default: &str) -> String {
        let v = self.get_raw(section, key);
        if v.is_empty() {
            default.to_string()
        } else {
            v
        }
    }

    /// 读取整数。
    pub fn get_int(&self, section: &str, key: &str, default: i64) -> i64 {
        self.get_raw(section, key)
            .trim()
            .parse::<i64>()
            .unwrap_or(default)
    }

    /// 读取浮点数。
    pub fn get_float(&self, section: &str, key: &str, default: f64) -> f64 {
        self.get_raw(section, key)
            .trim()
            .parse::<f64>()
            .unwrap_or(default)
    }

    /// 读取布尔值（`true/1/yes/on` 视为真）。
    pub fn get_bool(&self, section: &str, key: &str, default: bool) -> bool {
        let v = self.get_raw(section, key).trim().to_lowercase();
        match v.as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            "" => default,
            _ => default,
        }
    }

    // ---------- 写入 API ----------

    /// 设置字符串值并持久化。
    pub fn set(&self, section: &str, key: &str, value: &str) -> anyhow::Result<()> {
        self.set_local(section, key, value);
        // 去抖持久化：合并 300ms 窗口内的多次写入，避免高频调用（如悬浮窗位置）频繁整文件重写。
        // 保存线程死了（spawn 失败/通道断）send 会一直报错：热路径只喊一次，
        // 别让悬浮窗每动一下就刷一条。
        if saver_tx().send(()).is_err() {
            warn_saver_dead_once();
        }
        Ok(())
    }

    /// 改一处配置并**当场落盘**，把落盘的结局交回调用方。
    ///
    /// 为什么不能拿 `set()` 的返回值当"这次改动落没落成"：那条永远回 `Ok(())` —— 它只改
    /// 内存 + 叫醒去抖线程，`send` 失败也只 `warn_saver_dead_once()` 一行日志。于是界面上
    /// 「已停用（重启后彻底退出）」「关掉能跨重启记住」这类话从来问不出真假：保存线程没了、
    /// 或 `config.ini` 那个位置成了目录 ⇒ 盘上一个字没变，而屏上一切正常，到下一次开机才露出来。
    ///
    /// 用户点一下开关是**一次可等的写**：这里同步走一遍 `save()`，把真的结局给出去。
    /// 并发安全与去抖线程共用同一把 `SAVE_WRITE_LOCK`（旧快照盖掉新值那一族由它挡），
    /// 写失败时待写标记照旧保住（`save_inner` 的 `?` 在摘除之前返回），退出前那次强制
    /// save 还会再试一次。
    ///
    /// ⚠ 现量（2026-11-03）：改完之后生产侧只剩**一个** `set()` 调用方 ——
    /// `desktop-native/src/main.rs` 的 `arrange_data_move`，它自己紧跟一次 `cfg.save()`
    /// 并把那次的结局用 `?` 递出去，所以那一支问得出真假。原本以为是高频那一路
    /// （悬浮窗拖窗）需要它，现量否掉：`persist_position` 只在 `WM_EXITSIZEMOVE` 跑
    /// （一次拖完写两键），所以也换成这一条。`set()` 与那条去抖线程先留着：删它要连
    /// `saver_tx` / `warn_saver_dead_once` / `record_save_error` 一起收，那是另一笔账。
    pub fn set_now(&self, section: &str, key: &str, value: &str) -> Result<(), String> {
        self.set_local(section, key, value);
        self.save().map_err(|e| format!("{e:#}"))
    }

    /// `set()` 的前半步：只改内存 + 记上"这一处是本进程改的"，不叫醒全局去抖保存线程。
    ///
    /// 单测走这条：那条线程写的是 `instance()` 的路径，而测试用的是自己的临时目录 ——
    /// 叫醒它等于让另一个对象往本次测试的 `config.ini` 里写它那份快照（切全局
    /// app_dir 的测试还会把它引到别人的目录去）。生产侧只有 `set()` 调它。
    fn set_local(&self, section: &str, key: &str, value: &str) {
        // 值和新值标记在同一临界区里落：中间被 save 看见会出现"值已变、标记还没到"
        // 的窗口，那次 save 写完旧值后按"两边一致"摘掉标记 —— 下一笔就把文件里的
        // 旧值当外部改动采纳回来。锁序与 save 侧一致：values → pending。
        let key = key.to_lowercase();
        let mut values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = self
            .pending_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        values
            .entry(section.to_string())
            .or_default()
            .insert(key.clone(), value.to_string());
        pending.insert((section.to_string(), key));
    }
}

/// 原子写入：先写同目录临时文件并 fsync，再 rename 替换目标
/// （Windows 上 rename 同样会替换已存在的目标）。
/// 直接 `fs::write` 截断重写，掉电/崩溃会留下空文件或半截 INI；
/// 原子替换保证任意时刻磁盘上的目标文件要么是旧内容，要么是新的。
///
/// 第三条调用方是**桌面端写用户文件的两条路**（导出 CSV/HTML/JSON 与生成周报，
/// `desktop-native/src/main.rs` 的 `write_user_text`）：那条路径上
/// 用户挑的位置可能已经躺着上一周的报告，`File::create` 一上来就把它截断了，
/// 接着 `write_all` 中途失败（盘满、权限变了）时屏幕上只剩一个半截文件，
/// 而原来那份已经没了 —— 界面上那句"导出失败"说得没错，用户以为"没写成"，
/// 其实"旧的也没了"。
///
/// `pub`：`device_aliases.json` 与导出报告都是同一类"丢了找不回来"的用户文件，
/// 三条写路径共用这一份实现，别再各写一套半成品（别名那边原来用的
/// 固定名 `.json.tmp` + 无 fsync，正是本函数注释里要避免的形态）。
pub fn atomic_write(path: &Path, contents: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    // 每次调用唯一后缀：并发 save 各用各的临时文件，避免一个 rename
    // 把另一个的临时文件"偷走"后报"找不到文件"。
    name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(name);
    let write = || -> anyhow::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(anyhow::Error::new(e).context("配置文件原子替换失败"))
        }
    }
}

/// 全局配置单例（与 Python 版全局 `config` 对应）。
///
/// 首次访问时加载，仅一次。
pub static INSTANCE: OnceLock<FocusFlowConfig> = OnceLock::new();

/// 配置落盘的全局串行锁：保证后完成的写一定基于不早于它的快照。
/// 进程内只有一个配置实例（`INSTANCE`），所以全局锁等价于"每个文件一把"。
static SAVE_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 配置保存信号通道：`set` 写入内存后向后台线程发信号，去抖后落盘。
static SAVE_TX: OnceLock<mpsc::Sender<()>> = OnceLock::new();

/// 获取（必要时启动）配置保存线程，返回信号发送端。
fn saver_tx() -> &'static mpsc::Sender<()> {
    SAVE_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("config-saver".into())
            .spawn(move || loop {
                if rx.recv().is_err() {
                    break;
                }
                // 收集 300ms 内的连续写请求，合并为一次落盘
                while rx.recv_timeout(Duration::from_millis(300)).is_ok() {}
                if let Some(cfg) = INSTANCE.get() {
                    if let Err(e) = cfg.save() {
                        tracing::error!("配置落盘失败: {e:#}");
                    }
                }
            })
            // 全仓曾经唯一一处裸 `.ok()`：spawn 失败连日志都没有，此后所有
            // 设置改动静默不落盘。失败记下；set() 侧还有发送失败的第二道闸。
            .map_err(|e| {
                tracing::error!(
                    "配置保存线程启动失败（{e}）：本次运行的设置改动将不再落盘，重启程序可恢复"
                )
            })
            .ok();
        tx
    })
}

/// 配置保存线程死了只喊一次：`set` 每次都会 send，逐条 warn 会把日志刷爆
/// （同 `warn_bad_clock_once` 的热路径先例）。
fn warn_saver_dead_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let why = "配置保存线程不可用：本次运行的设置改动不会落盘（重启程序可恢复）";
        tracing::error!("{why}");
        // 这条路径上不会再有一次 save ⇒ `save()` 里的记录永远看不到它。
        // 不记这一笔，界面就继续显示"设置已改好"，而真实情况是这次运行的一切都不落盘。
        if let Some(cfg) = INSTANCE.get() {
            cfg.record_save_error(why);
        }
    });
}

/// 获取全局配置实例；未初始化时用默认路径加载并初始化。
///
/// 加载失败（权限/磁盘满等）不 panic：降级为仅内存默认值并记录错误日志，
/// 保证应用仍可启动；`set` 的落盘重试会继续尝试恢复持久化。
pub fn instance() -> &'static FocusFlowConfig {
    INSTANCE.get_or_init(|| {
        let path = paths::config_path();
        match FocusFlowConfig::load(&path) {
            Ok(cfg) => cfg,
            Err(e) => {
                tracing::error!("配置加载失败，使用默认值继续运行: {e:#}");
                FocusFlowConfig::in_memory(path)
            }
        }
    })
}

/// 显式初始化配置（供需要自定义路径/错误处理的场景）。
pub fn init_with_path(path: impl AsRef<Path>) -> anyhow::Result<&'static FocusFlowConfig> {
    // 先构造，再放入 OnceLock
    let cfg = FocusFlowConfig::load(path.as_ref().to_path_buf())?;
    let _ = INSTANCE.set(cfg);
    Ok(INSTANCE.get().expect("INSTANCE 刚刚设置必然存在"))
}

#[cfg(test)]
mod tests;
