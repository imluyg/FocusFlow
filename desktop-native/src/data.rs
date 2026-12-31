//! 只读数据快照：按当前统计周期算一屏要显示的数。
//!
//! 为什么是"快照"而不是让界面直接查库：真实版本里统计在后台线程算、算完推给界面，
//! 界面永远只读一份已算好的数。原型照这个形状来，P2 换过去时不用重写视图层。
//!
//! 读库走 `Database::init_readonly()`（CLI 用的那条），所以**不会**启动写入线程、
//! 不会碰正在运行的采集进程的写队列；`FOCUSFLOW_APP_DIR` 指向哪就读哪。

use std::collections::HashMap;

use chrono::Timelike;

use focusflow_core::db::queries;
use focusflow_core::stats::{goal_status, GoalStatus, GOAL_LOOKBACK_DAYS};

/// 设备行。`auto_name` / `has_alias` 是 P2「还原」与「原名副标题」要用的，
/// 这一轮只做改名，先留着字段。
#[allow(dead_code)]
#[derive(Default, Clone, Debug)]
pub struct DevRow {
    pub key: String,
    pub name: String,
    pub auto_name: String,
    pub has_alias: bool,
    pub kind: String,
    pub count: i64,
}

/// 高级设置里的一行。`kind` 是控件类型（0 开关 / 1 整数 / 2 小数 / 3 文本），
/// 由这一侧说出，界面不许自己猜"这个键是不是布尔"。
///
/// `label` / `help` 是给人看的：界面上不再直接摆 `listener.ignore_function_keys`
/// 这种只有作者才懂的键名（2026-10-27 用户反馈"这些都是什么，看不懂"）。
#[derive(Clone, Debug)]
pub struct SettingRow {
    pub section: &'static str,
    pub key: &'static str,
    pub kind: u8,
    pub live: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub value: String,
    pub default: String,
}

/// 「高级设置」这一页的唯一清单：段、键、类型、什么时候生效全在这里。旧桌面端另有一份
/// `EXPOSED_SETTINGS`，两边靠人手对齐；那一页随 WebView 删了，所以现在只剩这一份。
///
/// 元组：段、键、类型、生效时机、中文名、一句话说明（说明以「分组 ·」开头，替掉原来
/// 每行都一样的"改完立即生效"）。`gui.floating_renderer` 这类原生端根本不读的旧键
/// 不再暴露。
const SETTINGS: &[(&str, &str, u8, &str, &str, &str)] = &[
    (
        "goal",
        "daily_keys",
        1,
        "改完立即生效",
        "每日目标",
        "今天的活跃次数目标，主界面目标条用它",
    ),
    (
        "hotkey",
        "toggle_window",
        3,
        "改完立即生效",
        "唤出窗口热键",
        "按下它把主窗口带到前台，如 ctrl+shift+f；右边的叉＝这条不注册",
    ),
    (
        "hotkey",
        "snip",
        3,
        "改完立即生效",
        "区域截图热键",
        "框选后松手即存（PNG + 剪贴板），如 shift+f1；各条热键不能相同",
    ),
    (
        "hotkey",
        "snip_pin",
        3,
        "改完立即生效",
        "并贴图截图热键",
        "框选后松手直接贴到桌面（存 PNG、进剪贴板），如 shift+f2",
    ),
    (
        "hotkey",
        "snip_annotate",
        3,
        "改完立即生效",
        "标注截图热键",
        "按下它框选后进标注窗（方框/箭头/文字），如 shift+f3",
    ),
    (
        "hotkey",
        "clipboard",
        3,
        "改完立即生效",
        "剪贴板历史热键",
        "按下它唤出剪贴板历史弹窗；剪贴板记录关掉时这条不注册",
    ),
    (
        "clipboard",
        "enabled",
        0,
        "改完立即生效",
        "记录剪贴板",
        "开＝收录文本、图片与文件；关＝不再记录，热键也不占",
    ),
    (
        "clipboard",
        "auto_paste",
        0,
        "改完立即生效",
        "复制后自动粘贴",
        "开＝双击/回车后自动向原窗口粘贴；关＝只复制",
    ),
    (
        "clipboard",
        "max_items",
        1,
        "下次收录时生效",
        "最多保留条数",
        "未固定条目的上限；界面只读最近 500 条，固定项不计入",
    ),
    (
        "clipboard",
        "retention_days",
        1,
        "下次收录时生效",
        "保留天数",
        "超过这么多天的未固定条目会被清掉；0＝不按天数清",
    ),
    (
        "clipboard",
        "max_text_bytes",
        1,
        "改完立即生效",
        "单条文本上限（字节）",
        "超过上限的复制整条跳过，不截断保存",
    ),
    (
        "clipboard",
        "max_image_bytes",
        1,
        "下次收录时生效",
        "单张图片上限（字节）",
        "超过上限的图片整张跳过；按落盘 PNG 的大小算",
    ),
    (
        "clipboard",
        "max_total_mb",
        1,
        "下次收录时生效",
        "未固定条目总预算（MB）",
        "未固定条目的总大小上限（图片按落盘 PNG 算）；0＝不设上限",
    ),
    (
        "clipboard",
        "exclude",
        3,
        "改完立即生效",
        "排除的进程",
        "逗号分隔的进程名，这些程序复制的内容不记录；缺扩展名按 .exe 补",
    ),
    (
        "snip",
        "hide_floating",
        0,
        "改完立即生效",
        "截图时隐藏悬浮窗",
        "开＝整场都不显示；关＝冻结后立刻放回（会闪一下桌面）",
    ),
    (
        "listener",
        "ignore_modifier_keys",
        0,
        "改完立即生效",
        "忽略修饰键",
        "Ctrl/Shift/Alt/Win 本身不计入统计",
    ),
    (
        "listener",
        "ignore_function_keys",
        0,
        "改完立即生效",
        "忽略功能键",
        "F1–F12、Insert 等功能键不计入",
    ),
    (
        "listener",
        "ignore_key_repeat",
        0,
        "改完立即生效",
        "过滤长按重复",
        "按住不放只算第一次",
    ),
    (
        "listener",
        "key_repeat_stale_seconds",
        2,
        "改完立即生效",
        "重复判定（秒）",
        "同一键多久没抬起就当新的一次",
    ),
    (
        "listener",
        "mouse_enabled",
        0,
        "改完立即生效",
        "统计鼠标",
        "鼠标点击与滚轮也计入活跃",
    ),
    (
        "listener",
        "scroll_burst_window",
        2,
        "改完立即生效",
        "滚轮合并（秒）",
        "连续滚动只记一批，防止一滚刷几百次",
    ),
    // 久坐提醒（F-5，2026-12-13 重建）：只三键、默认关。出口是悬浮卡片上一行短句，
    // 设置页给的是开关、阈值与"多久算休息过"；旧版那六格里的另外五个已按
    // `config::DEPRECATED_CONFIG` 在 load 时清掉。
    (
        "rest",
        "enabled",
        0,
        "改完立即生效",
        "久坐提醒",
        "开＝连续使用超过阈值后，卡片加一行「久坐 N 分」",
    ),
    (
        "rest",
        "after_minutes",
        1,
        "改完立即生效",
        "提醒阈值（分钟）",
        "连续使用多久开始提醒（1–720）",
    ),
    (
        "rest",
        "break_gap_minutes",
        1,
        "改完立即生效",
        "休息判定（分钟）",
        "键鼠空闲多久算休息过、计时清零（1–120）",
    ),
    (
        "gui",
        "active_refresh_interval",
        1,
        "改完立即生效",
        "刷新间隔（秒）",
        "键鼠活跃时多久重读一次库；空闲后自动放慢，最长 30 秒",
    ),
    (
        "database",
        "max_backups",
        1,
        "改完立即生效",
        "备份保留份数",
        "自动备份最多保留几个",
    ),
    (
        "database",
        "backup_on_exit",
        0,
        "改完立即生效",
        "退出时自动备份",
        "每次正常退出前给各类库各存一份快照",
    ),
    (
        "database",
        "online_backup_interval_hours",
        1,
        "改完立即生效",
        "定时备份间隔（小时）",
        "运行中每隔几小时备份一次；0 = 关闭",
    ),
    (
        "app_stats",
        "enabled",
        0,
        "改完立即生效",
        "应用时长统计",
        "记录前台应用的使用时长",
    ),
    (
        "app_stats",
        "exclude",
        3,
        "改完立即生效",
        "不统计的应用",
        "进程名逗号分隔，如 chrome.exe,code.exe",
    ),
    (
        "gui",
        "start_to_tray",
        0,
        "重启程序后生效",
        "启动即进托盘",
        "开机启动不弹窗，只留托盘图标",
    ),
    (
        "database",
        "auto_vacuum_days",
        1,
        "重启程序后生效",
        "自动压缩（天）",
        "每隔几天重建数据库回收空间",
    ),
    (
        "device_stats",
        "enabled",
        0,
        "重启程序后生效",
        "设备分别统计",
        "按键盘/鼠标设备分别计数（Raw Input）",
    ),
    (
        "gui",
        "trace_log",
        0,
        "改完立即生效",
        "诊断日志",
        "开＝把界面事件与心跳写进 focusflow.log（超 512 KiB 轮转）",
    ),
];

fn load_settings() -> Vec<SettingRow> {
    let c = focusflow_core::config::instance();
    let defaults = focusflow_core::config::default_config();
    SETTINGS
        .iter()
        .map(|&(section, key, kind, live, label, help)| {
            let d = defaults
                .get(section)
                .and_then(|s| s.get(key))
                .cloned()
                .unwrap_or_default();
            // 布尔一律走 `get_bool`：手改 config.ini 写成 `1` / `yes` / `on` 时功能确实是
            // 开的（读者就是 `get_bool`），拿字符串比 "==true" 会画出一个灭勾。
            let value = if kind == 0 {
                c.get_bool(section, key, d.parse::<bool>().unwrap_or(false))
                    .to_string()
            } else if section == "hotkey"
                && crate::hotkey_off_of(c.has_key(section, key), &c.get(section, key))
            {
                // 他清空过的那一条：这一格要显示"未启用"而不是默认那一串。
                // `get_or` 会把"有这行但空"与"没这行"捏成同一个默认值，照它读就会出现
                // "屏上写着 ctrl+shift+f、而这条根本没挂上"——正是这一族最难查的形状。
                String::new()
            } else {
                c.get_or(section, key, &d)
            };
            SettingRow {
                section,
                key,
                kind,
                live,
                label,
                help,
                value,
                default: d,
            }
        })
        .collect()
}

/// 卡片角落那句「较上期 ±N%」要的两份**同口径**读数。
///
/// 两段都是「已经发生、且同一批时间格」的合计：有限周期（7/15/30/365）比紧邻的等长上期；
/// 「今日」比昨天**同样走完的那几个整点**。为什么今日不拿昨天全天比：早上刚开机时
/// 「今日 300 / 较昨日全天 −80%」会把"这一天刚开始"念成"退步八成"，屏上没有任何字
/// 解释那个 −80% 其实只是在说时间还没过完。
#[derive(Clone, Copy, Debug)]
pub struct Compare {
    /// 本期合计。有限周期与卡片主数字同一份账（含未落库增量）；今日档是已完成整点的库值。
    pub recent: i64,
    /// 上期合计（历史库值，没有增量可言）。
    pub prior: i64,
    /// 上期是「昨日同时段」而不是「紧邻的等长窗口」：卡片那句话要照着念。
    pub same_hour: bool,
}

#[derive(Default, Clone, Debug)]
pub struct Snapshot {
    /// 当前周期（-1 今日 / 0 全部 / n 近 n 天）。
    pub period: i64,
    /// 今日次数（不受周期影响）。
    pub today: i64,
    /// 上面那个今日数有没有读全（当前年度库打不开 / 坏页）。
    /// 悬浮窗那一格念「读不出」；面板把它并进 `gaps`，不让 0 冒充答案。
    pub today_unreadable: bool,
    /// 今日前台应用总时长（秒）。悬浮窗的「时长」那一格用（`[gui] floating_metric`
    /// 取 `duration` / `both` 时），与读数卡片的「今日活跃」是同一份快照。
    pub today_app_seconds: i64,
    /// 上面那一读有没有读全（某一年度库的 `app_usage` 读不出来）。
    /// 卡片拿它把那一格念成「读不出」，而不是把"读不来"折成 `0s`。
    pub today_app_unreadable: bool,
    /// 当前周期的键鼠总数。
    pub period_total: i64,
    /// 「较上期」那行小字的读数；`None` = 这一档没有可比的上期（总计）或这一轮没读全。
    /// 见 [`Compare`] 与 core 的 `stats_prior_total`。
    pub compare: Option<Compare>,
    /// 当前周期的日均（有限窗口按窗口含几天算；「总计」按全历史记到过次数的天数算，
    /// 见 [`avg_of`]）。
    pub avg: i64,
    /// 上面那个日均**实际除过去的那个天数**（[`avg_divisor`] 的返回值）。
    ///
    /// 卡片下面那半句要跟着它说话：从前无条件写「按周期窗口」，而「总计」那一档
    /// 除的是全历史里记到过次数的天数 —— 数额没错，话是错的。
    pub avg_days: i64,
    /// 全历史最高单日。
    pub max_day: Option<(String, i64)>,
    pub rank: Vec<(String, i64)>,
    /// 这一轮里出现过的键名**种数**（未截断）。上面那个榜只列
    /// [`RANK_DISPLAY_MAX`] 行，所以"共多少个"不能拿榜的行数去念 —— 切分处见 data.rs 的 rank_split。
    pub rank_kinds: usize,
    /// 键名分组榜（`format::KEY_GROUPS` 那八组的固定顺序），排行页「分组」那一屏的行。
    pub group: Vec<(String, i64)>,
    /// 这一轮里鼠标那一侧的总次数（`MOUSE_GROUPS` 两组之和）。
    pub mouse_total: i64,
    /// 键盘那一侧 = 榜单总数减鼠标：这两条加起来是**这一轮读回来的键鼠总次数**
    /// （[`Snapshot::rank_share_base`]），也就是榜里那些行的分母。
    /// 它比卡片那个「总计」（`period_total`）少一截 —— 少的是还没落库的那批增量，
    /// 它们还没归到键盘或鼠标任何一侧（`main.rs` 标题行写「其中」就是这个理由）。
    pub keyboard_total: i64,
    /// 前台应用时长（当前周期），按秒数降序。只列前 100 个 —— 总数见 [`Self::app_rows_total`]。
    pub apps: Vec<(String, i64)>,
    /// `apps` 被截断之前有多少个应用：超过 100 时屏上与导出都要说一句，
    /// 否则"只列了前 100 个"看起来就是"一共这么多"。
    pub app_rows_total: usize,
    pub app_total: i64,
    /// 当前周期的应用时长那一读有没有读全（某一年度库的 `app_usage` 读不出来）。
    ///
    /// 看板那句「活跃 …」与 KPI 拿它念「读不出」：`app_total` 此时是 0，直接印成
    /// 「0m」就是又一处「没读来」冒充「真的没有」。悬浮窗那一格另有
    /// [`Self::today_app_unreadable`]（今日窗口可能与当前周期不是同一趟读）。
    pub app_unreadable: bool,
    /// 应用归类表（应用名 → 专注/中性/分心）。没进这张表的应用就是「未归类」——
    /// 那是正常状态，不是 0% 也不是"中性"。
    pub app_cats: focusflow_core::app_categories::Table,
    /// 归类文件这一轮读不出来/损坏时的那句话：界面必须看得见（"没归类"与"归类没读到"
    /// 在屏上长得一模一样）。
    pub app_cats_note: Option<String>,
    /// 当前周期三类 + 未归类的**完整**拆分（在应用榜截断到前 100 之前算好）。
    /// 「三类 + 未归类 = 应用总时长」按的是全部应用行，不是面板只列出来的那 100 行。
    pub app_split: focusflow_core::app_categories::Split,
    pub devices: Vec<DevRow>,
    /// 设备侧这一轮读回来的总次数 —— `devices` 那些行的分母。
    ///
    /// ⚠ 它**不是** `period_total` 的另一种写法：设备计数走 Raw Input 那条侧信道，与主链路
    /// 的口径本来就差一截（合成的键盘事件不计数、鼠标事件计），所以拿主链路的总数去除
    /// 设备那一栏的次数，除出来的是两把尺子的商，而不是"这台设备占了多少"。
    /// 与 `app_total` 同一个地位：每一屏的占比只认自己那一趟读回来的总数。
    pub device_total: i64,
    /// 已登记设备总数：`devices` 表跨年按硬件身份去重后的台数，**不随顶部周期变化**。
    ///
    /// 看板「设备数」KPI 读的就是这一格（`focusflow_core::db::queries::device_registry_totals`）。
    /// 与上面的 `devices` / `device_total` 不是一把尺子：那一对问的是「当前窗口里有活动的设备」，
    /// 没活动的设备不会出现 —— 拿它当「设备数」会让这台机器一觉醒来从两台变成零台。
    pub device_registry: i64,
    /// 登记设备数这一读有没有读全（某一年度库的 `devices` 表读不出来时为 true）。
    /// 读不出时 `device_registry` 只是已读到那些年的下界，KPI 那一格要念「读不出」。
    pub device_registry_unreadable: bool,
    /// 每日次数，窗口 = core 的 `chart_window_days(period)`（今日 1 天、总计按 30 天）。
    /// 每项是 `(YYYY-MM-DD, 次数)`：窗口内每天都有格子（当天没数据的是 0），图上刻度与
    /// 导出那一栏念的就是这里交回来的日期，不由调用方按下标反推。
    pub daily: Vec<(String, i64)>,
    /// 当前周期内每小时的合计（今日 = 今天 24 小时）。
    pub hourly: Vec<i64>,
    /// 近一年（`GOAL_LOOKBACK_DAYS` 那一段）的每日次数，升序、含今天：`(YYYY-MM-DD, 次数)`。
    ///
    /// 分析页「日历」那张图读的就是它。它**不跟随顶部周期**：一年就是一年 —— 所以
    /// 不能借用 `daily`（那是图窗口，选「今日」时只有 1 天）。行来自给打卡条的那一趟
    /// 宽段查询（`daily_counts_windows` 的第二个返回值），没为它多扫一遍库。
    pub calendar: Vec<(String, i64)>,
    /// 星期分布（0=周一 … 6=周日），跟随周期窗口。
    pub weekday: [i64; 7],
    /// 7×24 活跃节奏网格：行 = 周一..周日，列 = 0..23 点，跟随周期窗口。
    ///
    /// 与 `hourly` 出自**同一趟** `hourly_window_totals`（core 在那个结构体上一起交回）：
    /// 两维都留着的意义是「周三 10 点」这种可安排的组合，而小时/星期两张图各自把
    /// 另一维加总掉了。读不全时它只是下界，与 `hourly` 共用同一条 gap。
    pub rhythm: [[i64; 24]; 7],
    /// 每日目标与连续打卡。`None` = 这一轮没算出来（页面上要说明）。
    pub goal: Option<GoalStatus>,
    /// 高级设置的行（值 + 类型 + 生效时机）。
    pub settings: Vec<SettingRow>,
    /// 开机自启：**现读**启动文件夹，不读配置键（用户在资源管理器里删掉它时，
    /// 配置里还写着开）。现在它跟着每一拍刷新一起读一次 —— 这条不是成本中心
    /// （`perf_probe` 量的是 31µs/次，同一拍里那些查询是 8~50ms），所以不为此另设一条
    /// "只在进设置页时读"的路：那条一改，屏上这一格就会在别人改快捷方式后停在旧值。
    pub autostart: bool,
    /// 当前**生效**的数据根目录（`[paths] data_home`，建不出来时 core 会回落到程序目录）。
    /// 设置页「数据目录」那一行显示的就是它；`app_dir` 是程序目录，两者不是一回事。
    pub data_home: String,
    /// 已安排搬迁的目标目录：`[paths] data_migrate_from` 非空时取配置里的新
    /// `data_home`，否则为空。显示出来，免得用户以为改完就已经搬走了。
    pub pending_move: String,
    /// 这一轮没答上来的每一栏读数，每项形如「N 年库<域名>读不出来: 原因」；非空 =
    /// 上面那些数是**下界**。界面按 `queries::DOMAIN_*` 那几个域名过滤到各自那一栏去说。
    pub gaps: Vec<String>,
}

impl Snapshot {
    /// 键名/分组那些「占比」的分母：与榜里那些行**同一次读回来**的键鼠总次数。
    ///
    /// 为什么不用 `period_total`：那一个是卡片上要念的周期总数，含写线程内存里还没落库的
    /// 增量（`pending`），而榜里那些行读的是已落库的聚合表。拿含增量的数当分母、分子却是
    /// 不含增量的行，每一行的占比都按 `pending/(总数)` 这一档偏小 ——「分组」那一屏最明显：
    /// 八组本来就盖住全部键名，加起来本该正好 100%，这样除完只到 97% 甚至更少，而屏上没有
    /// 任何一句话解释为什么。两条相加就是这一份（`rank_break` 里 `keyboard_total` 是
    /// `total - mouse_total`），所以这里不另存一个数，免得同一件事有两份答案。
    pub fn rank_share_base(&self) -> i64 {
        self.mouse_total.max(0) + self.keyboard_total.max(0)
    }

    /// 当前周期的三桶 + 未归类（Top 各 3 个）。判据在 core（`Split::adds_up`），
    /// 拆分是在应用榜截断**之前**按全部应用行算好的，这里原样交回。
    pub fn category_split(&self) -> focusflow_core::app_categories::Split {
        self.app_split.clone()
    }
}

/// 一拍 `load()` 面对的"世界状态"指纹：数据代次 + 周期 + 本地日期 + 今日档的当前小时。
///
/// 四个都必须一致才许复用上一份 `Snapshot`：代次管「有没有新按键/新落库」，周期管
/// 「用户是不是换了窗口」，日期管「跨没跨零点」—— 跨零点时今日缓存、日历、日均全要
/// 重算，而这三样都不在写线程的代次里。今日档的「较昨同期」按已走完的整点切片，
/// 小时前进时即使没有任何新输入，那个百分比也要变 —— 所以小时也进指纹（别的周期恒 0，
/// 免得每小时白重查一遍）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotKey {
    pub data_gen: u64,
    pub period: i64,
    /// 本地日期的天数序号（`num_days_from_ce`）：只用来判"是不是同一天"。
    pub day: i32,
    /// 今日档（period == -1）的本地小时；其他周期不看小时，固定为 0。
    pub hour: u32,
}

impl SnapshotKey {
    /// 现在这一刻的指纹。日期取本地时区，与写线程的"今日"缓存同一把尺子。
    pub(crate) fn now(data_gen: u64, period: i64) -> Self {
        use chrono::{Datelike as _, Timelike as _};
        let now = chrono::Local::now();
        Self {
            data_gen,
            period,
            day: now.date_naive().num_days_from_ce(),
            hour: if period == -1 { now.hour() } else { 0 },
        }
    }
}

/// 这一拍能不能直接复用上一份快照：四项指纹**同时**相等才许。
///
/// 任何一项拿不到（还没查过）或变了都必须重查：宁可多跑一拍，不许让屏上的数字停在旧值
/// 上 —— 「数字不更新」不会有任何东西报警，而多一拍查询只是几十毫秒。
pub(crate) fn can_reuse_snapshot(last: Option<SnapshotKey>, now: SnapshotKey) -> bool {
    last == Some(now)
}

/// 按原顺序去掉完全相同的缺口句（`stats` 与「较上期」、今日那一格各自点名同一年的库
/// 故障时会出现同一句两遍）。只合并逐字相同的那条：不同原因/不同域名照常各占一条。
pub(crate) fn dedup_gaps(gaps: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    gaps.into_iter()
        .filter(|g| seen.insert(g.clone()))
        .collect()
}

/// 周期 → 查询窗口天数：`None` = 全部历史。
fn window_days(period: i64) -> Option<i64> {
    match period {
        0 => None,
        -1 => Some(1),
        n if n > 0 => Some(n),
        _ => Some(7),
    }
}

/// 三条时间切面（趋势 / 小时 / 星期）当前数的是哪一段：图上那行小字与导出里那一栏的
/// 标题都念它。窗口本身来自 core 的 `chart_window_days`，所以这句话永远不会与取数错位。
///
/// 为什么不复用界面那份 `period_text`：那一份是排行榜与卡片用的，它对「总计」的说法是
/// 「全部」—— 按到这里就把一个 30 天的窗口夸成了全部历史（旧前端的 `windowText()`
/// 特意分开的就是这两句）。
pub fn window_text(period: i64) -> String {
    let days = queries::chart_window_days(period);
    if days == 1 {
        "今日".to_string()
    } else {
        format!("近 {days} 天")
    }
}

/// 键鼠榜那一屏的"鼠标侧"判据。
///
/// 用 core 的分组尺子（`classify_key` → `MOUSE_GROUPS`），不搬旧前端那句
/// "看键名是不是以『鼠标』『滚轮』开头"：同一件事有两份答案时，`classify_key` 一改产出名，
/// 鼠标那一路会静默拿到 0、键盘拿到总数 —— 数字看着完全正常，没有任何用例会红。
pub fn rank_is_mouse(key: &str) -> bool {
    focusflow_core::format::MOUSE_GROUPS.contains(&focusflow_core::format::classify_key(key))
}

/// 打卡条那一问的读数闸：宽段（`GOAL_LOOKBACK_DAYS` 那 370 天）里只要有**一年没读上来**，
/// 这一轮就不交结论。
///
/// 症状不是报错，是两个安静少报的数：坏掉那一年在 `stats::goal_status` 里按 0 次/天算
/// ⇒「连续打卡 N 天」被截断、「近一年最长 M 天」抬不上去。而屏上本来备着一句
/// 「每日目标读不出来（这一轮统计没答上来）」，因为 `Snapshot::goal` 从前无条件 `Some(..)`，
/// 那一句从来不可达 —— 这一问不走面板那套按域名分栏的 `gaps`（理由见调用点那段），
/// 所以闸只能住在这里。
pub(crate) fn goal_reading_blocked(unreadable: &[String]) -> bool {
    !unreadable.is_empty()
}

/// 把今天还没落库的增量并进日历那一段的今天那一格。
///
/// 日历与打卡条同屏出现（分析页顶上那条目标条），而打卡条读的是「库值 + 未落库增量」
/// （`stats::goal_status` 的第四个参数）。日历若只读库值，悬停今天那一格会念出一个
/// 比同屏进度条小一截的数 —— 同一页两把尺子。
///
/// 三种边界都要有交代：最后一行就是今天（加）、还没到今天（补一行）、
/// 最后一行比今天还新（时钟回拨之类，原样交回，不许把增量贴到别的日子上）。
pub(crate) fn merge_pending_into_calendar(
    mut rows: Vec<(String, i64)>,
    today: &str,
    pending: i64,
) -> Vec<(String, i64)> {
    if pending <= 0 {
        return rows;
    }
    match rows.last_mut() {
        Some(last) if last.0 == today => {
            last.1 += pending;
            rows
        }
        Some(last) if last.0.as_str() < today => {
            rows.push((today.to_string(), pending));
            rows
        }
        Some(_) => rows,
        None => vec![(today.to_string(), pending)],
    }
}

/// 「日均」这一格除过去的那个**分母**（屏上那半句要说清的正是它）。
///
/// 单独成一条是因为卡片下面那句从前无条件写「按周期窗口」，而「总计」那一档吃的
/// 不是窗口、是全历史里记到过次数的那几天 —— 分母与那句话必须算同一个数额，
/// 否则话跟着数值说谎。分母至少 1：一个数都没有时不许除出个 `inf` 或 panic。
pub(crate) fn avg_divisor(window_days: Option<i64>, active_days: i64) -> i64 {
    match window_days {
        Some(d) => d.max(1),
        None => active_days.max(1),
    }
}

/// 「日均」这一格：分子是这一轮的总次数（含还没落库的增量），分母按周期分两档 ——
/// 有限窗口就是窗口本身含几天，「总计」则是全历史里记到过次数的那几天（[`avg_divisor`]）。
///
/// 收成一条纯函数是因为分母的两档过去混在一个内联 `match` 里，而其中一档取错了源：
/// 拿"图上那 30 天里干了事的天数"去除"全部历史的次数"。这样写，两档各吃什么数在签名上就摊开了。
pub(crate) fn avg_of(total: i64, window_days: Option<i64>, active_days: i64) -> i64 {
    total / avg_divisor(window_days, active_days)
}

/// 「昨日同时段」那一问只数**已经走完的整点**（`0..hour`）：今天这一小时只过了一半，
/// 把它算进任何一边都会让百分比随时钟自己往下掉。两边的格子必须来自同一把尺子。
pub(crate) fn completed_hour_slice(hours: &[i64], hour: usize) -> i64 {
    hours.iter().take(hour.min(hours.len())).sum()
}

/// 键名分组榜 + 键/鼠两侧总次数：一次算出，「分组」那一屏与标题行那两个数读同一份。
#[derive(Clone, Debug, Default)]
pub struct RankBreak {
    /// 按 `KEY_GROUPS` 的固定顺序排好的分组行（空组不出行，与旧版一致）。
    pub groups: Vec<(String, i64)>,
    pub mouse_total: i64,
    /// `total - mouse_total`：两条加起来正好等于传进来的那一份 `total`（这一轮读回来的
    /// 键鼠总次数），不留"两边各算一遍"的口子。⚠ 它**不是**卡片那个含未落库增量的
    /// `period_total` —— 差的就是那批还没归到任何一侧的增量。
    pub keyboard_total: i64,
}

/// 榜在面板上列多少行：面板那句"前 N 键"与下面切成两份的读数共用这一个上限，
/// 免得屏上写的和实际列的不是一个数。
pub const RANK_DISPLAY_MAX: usize = 100;

/// 把排好序的整榜切成「显示那一段」与「一共多少种」两份读数。
///
/// 为什么不能只交回截断那一段：屏上「共 N 个键位」念的是**种数**，
/// 拿截断后的行数去念，窗口里键名一多就永远念成上限那个数（CLI 同一件事念的是
/// 未截断的 `stats.len()`，两边对不上）。切这一刀的地方只有一处，
/// 于是两份读数来自同一次读，不会各查各的。
pub(crate) fn rank_split(rank: Vec<(String, i64)>) -> (Vec<(String, i64)>, usize) {
    let kinds = rank.len();
    let mut shown = rank;
    shown.truncate(RANK_DISPLAY_MAX);
    (shown, kinds)
}

/// 分组与总次数必须在**截断之前**算：`RankTotals.rows` 交回的是未截断的整榜
/// （降序与截断由调用方负责），截完再算会把 100 名以后的那些次数静默丢掉。
pub fn rank_break(rows: &HashMap<String, i64>, total: i64) -> RankBreak {
    let mut by_group: HashMap<&'static str, i64> = HashMap::new();
    for (k, v) in rows {
        *by_group
            .entry(focusflow_core::format::classify_key(k))
            .or_insert(0) += v;
    }
    let groups: Vec<(String, i64)> = focusflow_core::format::KEY_GROUPS
        .iter()
        .filter_map(|g| by_group.get(*g).map(|c| (g.to_string(), *c)))
        .collect();
    let mouse_total: i64 = focusflow_core::format::MOUSE_GROUPS
        .iter()
        .map(|g| by_group.get(*g).copied().unwrap_or(0))
        .sum();
    RankBreak {
        groups,
        mouse_total,
        keyboard_total: total - mouse_total,
    }
}

/// 当前周期**全部**应用（未截断）的三分类拆分。
///
/// 面板上的应用榜只列前 100 行，但「三类 + 未归类 = 应用总时长」里的应用总时长是全部
/// 应用的合计：第 101 名以后的应用同样属于某个分类，不能因为榜截断了就从占比里消失。
pub(crate) fn app_category_split(
    apps: &[(String, i64)],
    table: &focusflow_core::app_categories::Table,
) -> focusflow_core::app_categories::Split {
    focusflow_core::app_categories::split(apps, table, 3)
}

/// 只有悬浮窗一个读者时那一拍该问的东西 —— 与 [`load`] 差在查询面，不差在口径。
///
/// 卡片那三格的出处是现量过的：「活跃」当场问 `collect::today_total()`（内存原子，
/// 采集没开着才退到库里那一问），「速度」问 `collect::cpm()`（同一份 60 秒滑窗），
/// 只有「时长」需要一条 SQL。所以这里就只跑那一问：现量 0.4 ms／2 条，
/// 而 [`load`] 的今日档是 6.3 ms／10 条、总计档 49.5 ms／17 条
/// （`crates/core/tests/perf_probe.rs` 的 `pill_arms` 与 `tick_arms`，条数由
/// `connection::stmt_meter` 现量，不是手算）。
///
/// ⚠ 交回的是**半成品**：除 `today` 与 `today_app_seconds` 之外全是默认值。
/// 调用方只许把它推给卡片；整份替掉面板那份快照就是把"没查"念成"是 0"，
/// 那一族的反面（给了薄数据却念成全量）正是本仓一直在挡的形状。
pub fn load_card_only() -> Snapshot {
    let (today, today_why) = match crate::collect::today_total() {
        Some(n) => (n, None),
        None => queries::get_today_count(None),
    };
    let app = queries::app_stats_totals(Some(1), None);
    Snapshot {
        period: -1,
        today,
        today_unreadable: today_why.is_some(),
        today_app_seconds: app.total,
        today_app_unreadable: !app.unreadable.is_empty(),
        gaps: today_why.into_iter().collect(),
        ..Default::default()
    }
}

/// 库值 + 未落库增量，**配成同一份**读出来。
///
/// 原先固定"先读增量、再查库"：写线程每 `flush_interval`（默认 10 秒）把内存那批搬进库，
/// 若它恰好在这两步之间落库完成，库值已含这批、增量又原样加一次 —— 「总计/日均」一拍
/// 多算一批（几十次），而同一屏的「今日」走写线程缓存是真值，两格互相打架；那一拍导出
/// 还会把偏大的数写进文件。反过来"先查库再读增量"也不行：提交完成到清空在途之间那一小段
/// 里，两边都含同一批。所以配对读：读前读后各取一次增量，一致才认；不一致就重查库再配，
/// 连试 [`PENDING_PAIR_TRIES`] 次仍不一致就取较小那份（宁可这一拍少算一批、下一拍从库里
/// 补齐，也不把同一批算两遍）。
const PENDING_PAIR_TRIES: usize = 3;

fn pair_pending_with_stats<P, S>(
    mut pending_now: P,
    mut read_stats: S,
    tries: usize,
) -> (queries::RankTotals, i64)
where
    P: FnMut() -> i64,
    S: FnMut() -> queries::RankTotals,
{
    let mut last: Option<(queries::RankTotals, i64)> = None;
    for _ in 0..tries.max(1) {
        let before = pending_now();
        let stats = read_stats();
        let after = pending_now();
        if after == before {
            return (stats, before);
        }
        last = Some((stats, before.min(after)));
    }
    // `tries.max(1)` 保证循环至少跑一次；这里仍不用 `expect`：UI 路径不 panic。
    // 万一日后 `tries` 的语义被改坏，就退回一份空账（下一拍自会补齐），而不是整进程 abort。
    last.unwrap_or_default()
}

pub fn load(period: i64) -> Snapshot {
    let days = window_days(period);
    // 周期增量与库值必须来自同一个"落库间隙"：为什么"各读一次"会重复计/少算，
    // 见 [`pair_pending_with_stats`]。采集没开时增量恒为 0（没有写线程）。
    let (stats, pending) = pair_pending_with_stats(
        crate::collect::pending_today,
        || queries::stats_totals(days, None),
        PENDING_PAIR_TRIES,
    );
    // 「最高单日」这一趟只问最大值：它交回的全历史总次数此前一个读者都没有
    // （屏上那个「总计」念的是上面 `stats.total + pending`），每拍多算一条每库的 SUM。
    let all = queries::get_alltime_max_day();
    // 三条时间切面（趋势 / 小时 / 星期）与三份导出里那栏"每日次数"共用 core 那把
    // `chart_window_days`：今日 1 天、总计按 30 天，其余就是周期本身。
    // ⚠ 「总计」那一档图上数的是近 30 天，而卡片那句「日均」数的是全历史里记到过次数的
    // 天数（下面 `avg_of` 的第三个入参）—— 两个不是一把尺子，各自在屏上念各自的窗口。
    // `crates/cli/src/main.rs` 的周期参数也读这一把 —— 界面自写一个
    // 固定 30 天，"今日"那一档就会画出 30 个与所选周期无关的点。
    let chart_days = queries::chart_window_days(period);
    // 每日序列连日期一起交回：图上的刻度与导出里那一栏念的是同一串日期，
    // 不由调用方按下标往回推。
    // 一趟查回**两段**：给图的这段（`chart_days`）与给打卡条的那段（`GOAL_LOOKBACK_DAYS`）。
    // 旧形状各扫一遍 `daily_counts`，而宽的那段把窄的整个盖住 ⇒ 同一天问了两遍。
    // 两段的"哪一年没读上"在 core 里按各自窗口的年份清单分头交回（`read_daily_pair`），
    // 所以下面 `gaps` 接的是**窄的那一段**，不会把打卡条扫到的坏年份算在这张图头上。
    let (daily_read, goal_read) = queries::daily_counts_windows(chart_days, GOAL_LOOKBACK_DAYS);
    let daily = daily_read.series;
    // 小时图同样问"带原因的那份读数"：读不全时要能点名是哪一年没答上来。
    let hourly_read = queries::hourly_window_totals(chart_days, None);
    // 卡片角落那句「较上期」：有限周期读紧邻的等长上期，今日读昨天同样走完的整点。
    // ⚠ 总计档没有等长上期（它本身就是全部历史），不硬造一个对比；两臂都只在读全时
    // 交数 —— 缺一年的百分比看起来照样正常，屏上没有第二处会跟它打架。
    let mut compare: Option<Compare> = None;
    let mut compare_gaps: Vec<String> = Vec::new();
    if period > 0 {
        let prior = queries::stats_prior_total(period);
        // 本期读不全时也不画：卡片主数字此时只是下界，再拿它去比另一个下界，
        // 屏上那个百分比会看起来完全正常（缺读只在那行汇总小字里出现）。
        if prior.unreadable.is_empty() && stats.unreadable.is_empty() {
            compare = Some(Compare {
                recent: stats.total + pending,
                prior: prior.total,
                same_hour: false,
            });
        } else {
            compare_gaps = prior.unreadable;
        }
    } else if period == -1 {
        // 今天这一小时才走了一半：两边都只数 0..hour 这些**已经走完**的整点，
        // 否则早上八点那个百分比会随分钟自己往下掉。
        let now = chrono::Local::now();
        let hour = now.hour() as usize;
        if hourly_read.unreadable.is_empty() && hour > 0 {
            if let Some(y) = now.date_naive().checked_sub_days(chrono::Days::new(1)) {
                let prev = queries::hourly_stats_totals(Some(y));
                if prev.unreadable.is_empty() {
                    compare = Some(Compare {
                        recent: completed_hour_slice(&hourly_read.hours, hour),
                        prior: completed_hour_slice(&prev.hours, hour),
                        same_hour: true,
                    });
                } else {
                    compare_gaps = prev.unreadable;
                }
            }
        }
    }
    // 星期分布是每日序列的聚合（core 的 `aggregate_weekday` 就是为复用这一份留的口子），
    // 不再为同一个窗口扫第二遍库；"哪一年没读上"也就继承上面每日趋势那一句。
    let mut weekday = [0i64; 7];
    for (k, v) in queries::aggregate_weekday(&daily) {
        if (0..7).contains(&k) {
            weekday[k as usize] = v;
        }
    }

    // 分组榜与键/鼠总次数：必须吃**未截断**的整榜，所以走在 `truncate` 之前。
    let br = rank_break(&stats.rows, stats.total);
    let mut rank: Vec<(String, i64)> = stats.rows.into_iter().collect();
    // 次数降序；次数相同按名字升序，保证两次刷新之间不会自己换位。
    rank.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    // 显示那一段与"这一轮一共多少种键名"两份读数从同一次切分里拿（见 `rank_split`）：
    // 截断是给面板列行用的，念"共 N 个"的那一格不许跟着它一起被压到上限。
    let (rank, rank_kinds) = rank_split(rank);

    // 日均的分母：窗口天数；"全部"按**全历史记到过次数的天数**。
    // ⚠ 这一档的分母过去取的是 `daily`（窄窗口那一段，「总计」只有 30 天）里有行的天数，
    // 而分子是整个周期的总数 ——「总计」那一档的周期就是全部历史：于是每拍都在拿
    // "全部历史的次数"除以"最近 30 天里干了事的那几天"，两年历史能把这一格抬到真实值的
    // 二十几倍，而卡片下面那句写的却是"按周期窗口"。现在分子与分母同一段：`active_days`
    // 与全历史次数点的是同一批年度库（core 的 `get_alltime_max_day` 那一趟，每库仍一条
    // 语句，没为多要一个数再排一次队）。
    let avg_days = avg_divisor(days, all.active_days);
    let avg = avg_of(stats.total + pending, days, all.active_days);

    let mut hours = hourly_read.hours;
    hours.resize(24, 0);

    let device_read = queries::device_totals(days, None);
    let devices: Vec<DevRow> = device_read
        .devices
        .into_iter()
        .map(|d| DevRow {
            key: d.key,
            name: d.name,
            auto_name: d.auto_name,
            has_alias: d.has_alias,
            kind: d.kind,
            count: d.count,
        })
        .collect();

    // 看板「设备数」KPI：问的是「我一共认得几台」，不跟随顶部周期。走 core 的登记表读数
    // （跨年按硬件身份去重），不是上面那趟只列「窗口里有活动」的 `device_totals`；
    // 读不出来的年份收进 `unreadable`，既不折成「那年没有设备」，也不让 KPI 印个偏小的数。
    let registry_read = queries::device_registry_totals();
    let device_registry = registry_read.devices;
    let device_registry_unreadable = !registry_read.unreadable.is_empty();

    let app_read = queries::app_stats_totals(days, None);
    let mut apps: Vec<(String, i64)> = app_read.rows.into_iter().collect();
    apps.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
    let app_cats = focusflow_core::app_categories::load();
    // 分类占比吃**截断前**的全量应用行：第 101 名以后的应用同样要进对应的类，
    // 否则「三类 + 未归类 = 应用总时长」在应用数超过 100 的窗口里就不成立。
    let app_split = app_category_split(&apps, &app_cats.table);
    let app_rows_total = apps.len();
    apps.truncate(100);

    // 每日目标与连续打卡：要扫近 370 天按日序列 —— 这一趟**已经为图查过了**，
    // 上面 `daily_counts_windows` 交回的就是它的宽段，这里只取那一段的行。
    // ⚠ 宽段自己的"哪一年没读上"**不进**下面那个 `gaps`：面板是按域名把缺读分栏念的，
    // 而「每日趋势」那一栏只画窄窗口那些天，把打卡条扫到的坏年份念进去就是指控错了人。
    // 它走的是自己那条通道：宽段报缺读 ⇒ `goal` 交回 `None`（见 `goal_reading_blocked`），
    // 屏上那句「每日目标读不出来（这一轮统计没答上来）」才是可达的一支。从前这里无条件
    // `Some(..)`，那一句从来不会说出口，而坏年份在 `goal_status` 里是按 0 次/天算的 ——
    // 「连续打卡 N 天 · 近一年最长 M 天」两个数一起念小，没有一处会响。
    let goal_cfg = focusflow_core::config::instance().get_int("goal", "daily_keys", 20000);
    let goal_rows = goal_read.series;
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    // ⚠ 第四个参数必须是上面那份 `pending`，不许图省事填 `0`：core 的那份文档
    // (`stats::goal_status`) 明说判定要读"库值 + 未落库增量"这同一张 map，否则同一页会出现
    // 「进度条已过线、连续打卡还少一天」。症状（现量在屏上）：达标后的那最多 10 秒里，
    // 「今日 20,050 / 20,000」与那条绿进度条读的是写线程缓存（含增量），而「连续打卡 N 天」
    // 和最近七天那七个点读的是已落库的聚合表 —— 今天那一格还灰着。
    let goal = if goal_reading_blocked(&goal_read.unreadable) {
        None
    } else {
        Some(goal_status(goal_cfg, &goal_rows, &today_str, pending))
    };
    // 日历与打卡条共用宽段那一趟查询。今天那一格并上未落库增量，否则同一页上
    // 「打卡条说 20,050、悬停日历说 20,000」—— 同一页两把尺子（见 `merge_pending_into_calendar`）。
    let calendar = merge_pending_into_calendar(goal_rows, &today_str, pending);

    // 采集开着时，今日直接用写线程缓存：它含未落库与在途增量，落库前后都不跳
    // （用「库值 + pending」会在 flush 取走批次、尚未提交的那一瞬读到 0）。
    let (today, today_why) = match crate::collect::today_total() {
        Some(n) => (n, None),
        None => queries::get_today_count(None),
    };
    // 今日前台时长：与上面应用排行同一个口径，只是窗口固定成 1 天（悬浮窗要的是"今天"）。
    // 周期本来就是「今日」时两者是**同一个窗口**（`get_app_stats` 就是 `app_stats_totals`
    // 的二元组包装，两个数本来同一把尺子），直接取上面那一趟的结果，不再为同一张
    // `app_usage` 扫第二遍 —— 现量那一臂每拍自己占 3 条语句（`perf_probe`「每一臂自己几条语句」）。
    // ⚠ 这条 dedup 只在"窗口恰好相等"时成立：`days` 是 7/15/30/总计 时，今日那一格
    // 仍是独立的一问，不许顺手把它也省了（屏上「时长」会变成整个周期的秒数）。
    let (today_app_seconds, today_app_unreadable) = if days == Some(1) {
        (app_read.total, !app_read.unreadable.is_empty())
    } else {
        let today_apps = queries::app_stats_totals(Some(1), None);
        (today_apps.total, !today_apps.unreadable.is_empty())
    };

    // 每一栏"这一轮有没有读全"合成一串，界面按域名分栏去念（该接哪几栏，
    // `queries::PANEL_READ_DOMAINS` 里已经写好答案）。全历史「最高单日」那几条的形状是
    // 「年份: 原因」、不带域名 ⇒ 屏上按域名过滤的那几格接不到它（`main.rs::gap_years`
    // 是按域名字样挑的），它只进导出里那句全句（`main.rs::gap_line` 念整串）。
    let mut gaps: Vec<String> = Vec::new();
    gaps.extend(stats.unreadable);
    let app_unreadable = !app_read.unreadable.is_empty();
    gaps.extend(app_read.unreadable);
    gaps.extend(device_read.unreadable);
    gaps.extend(registry_read.unreadable);
    gaps.extend(daily_read.unreadable);
    gaps.extend(hourly_read.unreadable);
    gaps.extend(all.unreadable);
    gaps.extend(compare_gaps);
    // 今日那一格读不出来也进同一份账：面板按整串念"读数未全"，悬浮窗另有自己的那一格。
    if let Some(g) = &today_why {
        gaps.push(g.clone());
    }
    // 同一个坏年份可能被两趟读数各点名一次（本期与「较上期」都跨那一年、今日那一格
    // 独立再问一遍）：同一句缺口只保留一次，否则页脚把「几条没读全」数重、年份念成
    // 「2025 年、2025 年」。
    let gaps = dedup_gaps(gaps);

    let cfg = focusflow_core::config::instance();
    let pending_move = pending_move_target(
        &cfg.get("paths", "data_migrate_from"),
        &cfg.get("paths", "data_home"),
    );

    Snapshot {
        period,
        today,
        today_unreadable: today_why.is_some(),
        today_app_seconds,
        today_app_unreadable,
        period_total: stats.total + pending,
        compare,
        avg,
        avg_days,
        max_day: all.max_day,
        rank,
        rank_kinds,
        group: br.groups,
        mouse_total: br.mouse_total,
        keyboard_total: br.keyboard_total,
        apps,
        app_rows_total,
        app_total: app_read.total,
        app_unreadable,
        app_cats: app_cats.table,
        app_cats_note: app_cats.note,
        app_split,
        devices,
        device_total: device_read.total,
        device_registry,
        device_registry_unreadable,
        daily,
        hourly: hours,
        rhythm: hourly_read.rhythm,
        calendar,
        weekday,
        goal,
        settings: load_settings(),
        autostart: focusflow_core::autostart::is_autostart_enabled(),
        gaps,
        data_home: focusflow_core::data_location::current_data_home()
            .display()
            .to_string(),
        pending_move,
    }
}

/// 已安排搬迁时，设置页「已安排搬到」要显示的目标。
///
/// `data_migrate_from` 只是"有待搬迁"的标记，它的值是**旧**目录；
/// 新目录写在 `[paths] data_home`。本进程的 `paths::data_home()` 仍钉在旧目录
/// （迁移要到下次启动才执行），所以不能拿当前生效目录来显示目标。
pub(crate) fn pending_move_target(marker: &str, configured_home: &str) -> String {
    if marker.trim().is_empty() {
        String::new()
    } else {
        configured_home.trim().to_string()
    }
}

#[cfg(test)]
mod readout_rulers_tests {
    use super::*;

    /// 日均的分母与卡片下面那句屏上的话必须算同一个数额。
    ///
    /// 两档各吃什么数（窗口天数 / 全历史里记到过次数的天数）从前混在一个内联 `match` 里，
    /// 其中一档取错源已被修过；这一条钉的是**分母本身**，且 `avg_of` 除的就是同一个数额 ——
    /// 卡片那半句现在照着 `Snapshot::avg_days` 说话，两边不同源就等于话又说反了。
    #[test]
    fn the_average_denominator_is_the_number_the_card_names() {
        assert_eq!(
            avg_divisor(Some(30), 3),
            30,
            "有限窗口吃窗口天数，不是窗口里干了事的天数"
        );
        assert_eq!(
            avg_divisor(None, 412),
            412,
            "总计档吃全历史里记到过次数的天数"
        );
        assert_eq!(avg_divisor(Some(0), 0), 1, "两档都不许除出 0");
        assert_eq!(avg_of(900, Some(30), 3), 30, "屏上那句跟着这个数额");
        assert_eq!(avg_of(824, None, 412), 2, "总计档：824 除 412");
    }

    /// 复用上一份快照的四个条件必须同时成立：代次、周期、日期、今日档的当前小时，
    /// 少任何一个都不许省这一拍。
    ///
    /// 反向腿比正向腿更重要：漏掉代次 ⇒ 新按键不显示；漏掉周期 ⇒ 切了药丸数字不动；
    /// 漏掉日期 ⇒ 跨零点后今日/日历/日均停在昨天；漏掉小时 ⇒ 今日档的「较昨同期」
    /// 在没有新输入时冻在上一小时的口径上。复用省下的只是一拍几十毫秒，
    /// 而上面几种症状都不会有任何东西报警。
    #[test]
    fn a_snapshot_is_reused_only_when_the_world_stands_still() {
        let base = SnapshotKey {
            data_gen: 7,
            period: 30,
            day: 100,
            hour: 0,
        };
        assert!(can_reuse_snapshot(Some(base), base), "四项全等才许复用");
        for changed in [
            SnapshotKey {
                data_gen: 8,
                ..base
            },
            SnapshotKey { period: 7, ..base },
            SnapshotKey { day: 101, ..base },
            SnapshotKey { hour: 9, ..base },
        ] {
            assert!(
                !can_reuse_snapshot(Some(base), changed),
                "任意一格变了都不许复用: {changed:?}"
            );
        }
        assert!(
            !can_reuse_snapshot(None, base),
            "还没真查过就没有可复用的快照（否则第一拍什么都不画）"
        );

        // 今日档：同样的代次/周期/日期，小时前进一格，较昨同期的分母分子就变了。
        let today_at_9 = SnapshotKey {
            data_gen: 7,
            period: -1,
            day: 100,
            hour: 9,
        };
        let today_at_10 = SnapshotKey {
            hour: 10,
            ..today_at_9
        };
        assert!(
            !can_reuse_snapshot(Some(today_at_9), today_at_10),
            "今日档跨过整点后必须重算，否则「较昨同期」还会停在 9 点的口径"
        );
        assert_eq!(
            SnapshotKey::now(3, 30).hour,
            0,
            "非今日周期不看小时，免得每小时白重查一遍"
        );
    }

    /// 应用榜只列前 100 行，但专注页的三类占比必须按**全部**应用算：
    /// 否则第 101 名以后的应用会从「三类 + 未归类 = 应用总时长」里消失。
    #[test]
    fn the_category_split_counts_apps_beyond_the_displayed_top_hundred() {
        use focusflow_core::app_categories::{split, Category};
        let _lock = focusflow_core::paths::test_app_dir_lock();
        let _dir = focusflow_core::paths::test_app_dir("data_focus_split_all");
        focusflow_core::app_categories::set("app100.exe", Category::Productive).expect("写归类");
        let table = focusflow_core::app_categories::load().table;

        // 前 100 名各 10 秒；第 101 名 1 秒且已归类为「专注」。
        let mut full: Vec<(String, i64)> =
            (0..100).map(|i| (format!("app{i:03}.exe"), 10)).collect();
        full.push(("app100.exe".to_string(), 1));
        full.sort_by(|a, b| focusflow_core::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));

        let split_all = app_category_split(&full, &table);
        assert_eq!(split_all.total_secs, 1001, "第 101 名那一秒不能丢");
        assert_eq!(
            split_all.by_category[0], 1,
            "榜外的 app100.exe 也要归入专注"
        );
        assert_eq!(split_all.unclassified, 1000);
        assert!(split_all.adds_up(), "三类 + 未归类必须等于全部应用时长");

        // 反向腿：按旧的截断后清单去切，榜外那一行确实会消失 —— 这条就是本回归防的形状。
        let shown = &full[..100];
        assert_eq!(split(shown, &table, 3).total_secs, 1000);

        // 面板读的是截断前算好的那一份，不随 apps 截断缩水。
        let snap = Snapshot {
            apps: shown.to_vec(),
            app_split: split_all.clone(),
            ..Default::default()
        };
        assert_eq!(snap.category_split(), split_all);
    }

    /// 「较上期」在今日档只数已经走完的整点：今天这一小时只过了一半，算进来就会让
    /// 屏上那个百分比随分钟自己往下掉 —— 而那句话本身不包含任何“这才几点”的信息。
    #[test]
    fn the_today_comparison_counts_only_finished_hours() {
        let hours = [10, 20, 30, 40];
        assert_eq!(completed_hour_slice(&hours, 0), 0, "零点刚过没有可比段");
        assert_eq!(completed_hour_slice(&hours, 1), 10, "只数 0 点这一格");
        assert_eq!(completed_hour_slice(&hours, 2), 30);
        assert_eq!(
            completed_hour_slice(&hours, 9),
            100,
            "越界的小时不许 panic，也不许把未来格子算进来"
        );
        assert_eq!(
            completed_hour_slice(&[], 5),
            0,
            "没有小时数据时是 0，不是 panic"
        );
    }

    /// 未落库增量与库值必须配对读：写线程在两次读之间落库完成时不能把同一批算两遍。
    ///
    /// 这条钉的是判据本身（用脚本化的增量序列，不碰真库）：第一次配对前后不一致 ⇒
    /// 必须重查库；连续几对都对不上（写线程一直在落库）就取较小那份，宁少算不重复。
    #[test]
    fn the_delta_and_the_db_reading_are_paired_across_a_flush() {
        use std::cell::Cell;
        // 第一对：读前 30、落库在这中间完成、读后 0 ⇒ 库值已含那批，重查一次；第二对 0/0 收敛。
        let script = [30i64, 0, 0, 0];
        let i = Cell::new(0usize);
        let loads = Cell::new(0usize);
        let (_, pending) = pair_pending_with_stats(
            || {
                let v = script[i.get().min(script.len() - 1)];
                i.set(i.get() + 1);
                v
            },
            || {
                loads.set(loads.get() + 1);
                queries::RankTotals::default()
            },
            3,
        );
        assert_eq!(loads.get(), 2, "第一次配对不一致，必须重查库值再配");
        assert_eq!(pending, 0, "落库后增量归零：库值已含那批，不能再加一次");

        // 连续几对都对不上（写线程一直在落库）⇒ 用较小那份。
        let script = [50i64, 10, 50, 10, 50, 10];
        let i = Cell::new(0usize);
        let (_, pending) = pair_pending_with_stats(
            || {
                let v = script[i.get().min(script.len() - 1)];
                i.set(i.get() + 1);
                v
            },
            queries::RankTotals::default,
            3,
        );
        assert_eq!(pending, 10, "上限到了取较小增量：宁少算一批，不重复计");

        // 一致时只查一次库。
        let loads = Cell::new(0usize);
        let (_, pending) = pair_pending_with_stats(
            || 7,
            || {
                loads.set(loads.get() + 1);
                queries::RankTotals::default()
            },
            3,
        );
        assert_eq!((pending, loads.get()), (7, 1));
    }

    /// 生产文本（整行注释与 `///` 一并滤掉，判据数的是代码）。
    fn prod() -> String {
        let src = include_str!("data.rs").replace("\r\n", "\n");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        src[..cut]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 「连续打卡/最长」那一问不许在坏年份上按 0 次交结论。
    ///
    /// 屏上本来就有那句「每日目标读不出来（这一轮统计没答上来）」，而 `Snapshot::goal`
    /// 从前无条件 `Some(..)` ⇒ 它是一次都说不出口的死臂。四条腿：读全了不许改口念"读不出来"、
    /// 宽段缺一年就要闭嘴、生产段不许再出现无条件 `Some(goal_status(`、
    /// 以及那道闸**确实接在宽段的 unreadable 上**（接错到窄段那一栏就等于没接）。
    #[test]
    fn the_streak_strip_stops_claiming_when_a_year_is_missing() {
        assert!(
            !goal_reading_blocked(&[]),
            "全读到了就不许念成读不出来（真·没有数据是另一回事）"
        );
        assert!(
            goal_reading_blocked(&["2025 年库每日趋势读不出来: 盘睡了".to_string()]),
            "宽段缺了一年，连续与最长就不能照算好的数念"
        );

        let prod = prod();
        assert!(
            !prod.contains("let goal = Some(goal_status("),
            "打卡条又回到无条件 Some：坏年份会被按 0 次算，屏上还一句不响"
        );
        assert_eq!(
            prod.matches("goal_reading_blocked(&goal_read.unreadable)")
                .count(),
            1,
            "闸没接在打卡条那一段的缺读上，实得 {}",
            prod.matches("goal_reading_blocked(&goal_read.unreadable)")
                .count()
        );
    }

    /// 设置清单上的每一行都必须在 `default_config()` 里真有默认值。
    ///
    /// 段名/键名写错一个字母时，屏上照样画出这一行（值走 `unwrap_or_default()` 显示成空，
    /// 开关类就画成「关」），点一下又会往 config.ini 里写一个**新键** —— 而真正那个开关
    /// 从头到尾没人碰过。这条用例把清单与默认值表对齐。
    #[test]
    fn every_settings_row_has_a_default_in_the_shipped_config() {
        let defaults = focusflow_core::config::default_config();
        for (section, key, ..) in SETTINGS {
            assert!(
                defaults.get(*section).is_some_and(|s| s.contains_key(*key)),
                "设置行 {section}.{key} 在 default_config() 里没有默认值"
            );
        }
    }

    /// 「高级」那一页的分组小标题、左侧那句话与 `advanced_group` 必须对得上。
    /// 行加一组（或删空一组）却忘了改那句，屏上就多一句许诺 —— `[rest]` 那六格被摘掉时，
    /// 左侧「键鼠、休息、…」就是残留的半句。这里钉三件事：每一行都落进一个分组、
    /// 每组至少一行、导航那句里的每一段都对得上真实的分组。
    #[test]
    fn the_advanced_nav_line_names_exactly_the_groups_on_the_page() {
        assert_eq!(
            crate::SETTINGS_CATS.len(),
            5,
            "分类数变了，下面的高级索引与导航那句都要跟着改"
        );
        let desc = crate::SETTINGS_CATS[4].1;
        let mut groups: Vec<&str> = Vec::new();
        for (section, key, ..) in SETTINGS {
            if crate::setting_cat(section, key) != 4 {
                continue;
            }
            let g = crate::advanced_group(section, key)
                .unwrap_or_else(|| panic!("高级行 {section}.{key} 没有落进任何分组"));
            let label = crate::ADVANCED_GROUPS[g];
            if !groups.contains(&label) {
                groups.push(label);
            }
        }
        assert_eq!(
            groups.len(),
            crate::ADVANCED_GROUPS.len(),
            "有分组在页面上没有行：{groups:?}"
        );
        assert!(
            desc.contains(&format!("{} 组", groups.len())),
            "左侧那句的「N 组」与真实分组数不一致: {desc}"
        );
        for seg in desc.split('、') {
            assert!(
                groups.iter().any(|p| seg.contains(p)),
                "左侧那句里的「{seg}」对不上页面上任何一组: {groups:?}"
            );
        }
    }

    /// 每一行都得能经得住一次真正的 `load()`：值写在文件里、读回来还在。
    ///
    /// 这条盯的是「屏上给改、加载时又抹掉」这一族 —— `DEPRECATED_CONFIG` 里那几行正是被
    /// 抹掉的一半，而清单与那份名单分属两个 crate，谁都不会红。`[rest]` 那六格从前就卡在
    /// 中间：加载不清它（所以不是废弃键），可全仓零读点（所以不该出现在这一页）。
    #[test]
    fn every_exposed_row_survives_a_real_load() {
        let dir = std::env::temp_dir().join(format!(
            "ff_settings_survive_{}_{}",
            std::process::id(),
            "exposed_rows"
        ));
        std::fs::create_dir_all(&dir).ok();
        let path = dir.join("config.ini");
        let mut text = String::new();
        for (section, key, ..) in SETTINGS {
            text.push_str(&format!("[{section}]\n{key} = keepme\n"));
        }
        std::fs::write(&path, text).unwrap();
        let cfg = focusflow_core::config::FocusFlowConfig::load(&path).unwrap();
        let mut wiped: Vec<String> = Vec::new();
        for (section, key, ..) in SETTINGS {
            if cfg.get(section, key) != "keepme" {
                wiped.push(format!("{section}.{key}"));
            }
        }
        std::fs::remove_dir_all(&dir).ok();
        assert!(
            wiped.is_empty(),
            "这些行在设置页上改得到，但加载时被当作废弃键抹掉了（清单与 DEPRECATED_CONFIG 撞车）: {wiped:?}"
        );
    }

    /// 每一行的说明都必须装得进它那一列：值框从 x=720 起画，说明从 `body_left + 12` 起、
    /// 列宽 `(value_x - body_left - 30)`。这块 UI **不按矩形裁切**（`NO_WRAP`、不设
    /// `DWRITE_TRIMMING`），超出去的字照画；而值框在说明**之后**画，越出去那截于是藏进
    /// 框底，用户看到的是半句。
    ///
    /// 两条改口都是现量逼出来的：
    /// - 从前只查 `kind == 0`（开关行），可热键那几行吃的是同一个格子、说明还更长 ——
    ///   "清单行是静态文字所以自带上界"这句话的破口就在这儿。
    /// - 尺子换成产品自己那一把（`measure_text` + 画那一行的 `text12` 档）。原来的近似
    ///   "全角一个字号、半角半个"在拉丁串上偏保守、在混合串上偏乐观，两把尺子迟早分家。
    #[test]
    fn every_help_row_fits_before_its_value_box() {
        use windows::Win32::Graphics::DirectWrite::{
            DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        // 列宽从设置页自己的几何算（`settings_geom` 与画那一行用的是同一份），字号取自
        // 画那一行的那一档 —— 字号一改，这条判据跟着改，不会按旧字号放行。
        // 右锚之后 960 才是最紧的一档，只量 1200 等于量了最松的那一档。
        let dw: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.expect("DWrite 工厂");
        let f = crate::build_formats(&dw).expect("Formats");
        for width in [960.0_f32, 1200.0] {
            let g = crate::settings_geom(width, 860.0);
            let col = (g.value_x - g.body_left - 30.0).max(120.0);
            let mut over: Vec<String> = Vec::new();
            for (section, key, _, _, _, help) in SETTINGS {
                let w = crate::measure_text(&dw, help, &f.text12).expect("量不出来");
                if w > col {
                    over.push(format!(
                        "{section}.{key} 的说明实测 {w:.1} px > {width:.0} 宽时的列宽 {col:.1} px：{help}"
                    ));
                }
            }
            assert!(
                over.is_empty(),
                "这些设置行的说明越到值框后面（值框在它之后画，越出去那截藏进框底）：\n{}",
                over.join("\n")
            );
        }
    }

    /// 「日均」那两档的分母各吃什么数。
    ///
    /// 换掉之前症状是一格数字：「总计」那一档的周期是全部历史，分子也是全部历史，
    /// 而分母数的是**图上那 30 天**里干了事的那几天 —— 两年历史能把这一格抬到真实值的
    /// 十几二十倍，卡片下面那句"按周期窗口"却没有第二个地方会响一声。
    #[test]
    fn the_average_uses_the_window_or_the_whole_history() {
        // 有限窗口：1000 次摊到窗口含的那 30 天
        assert_eq!(avg_of(1000, Some(30), 400), 33);
        // 「总计」：分母换成全部历史里记到过次数的那 400 天
        assert_eq!(avg_of(1000, None, 400), 2);
        assert_ne!(
            avg_of(1000, None, 400),
            avg_of(1000, Some(30), 400),
            "两档若吃同一个分母，这条纯函数就白分了 —— 说明有一档接错了入参"
        );
        // 一个数都没有也只是除不动，不许除出荒唐值（分母至少 1）
        assert_eq!(avg_of(1000, None, 0), 1000);
        assert_eq!(avg_of(1000, Some(0), 5), 1000);
    }

    /// 占比的分母 = 这一轮读回来的键鼠总数，不含还没落库的那批增量。
    #[test]
    fn the_share_base_is_the_landed_total_not_the_card_number() {
        // 卡片那个「总计」念的是 100（已落库）+ 50（还没落库）= 150
        let rank = vec![
            ("字母键".to_string(), 70i64),
            ("鼠标点击".to_string(), 30i64),
        ];
        let s = Snapshot {
            period_total: 150,
            mouse_total: 30,
            keyboard_total: 70,
            group: rank.clone(),
            rank,
            ..Default::default()
        };
        assert_eq!(
            s.rank_share_base(),
            100,
            "分母要和榜里那些行同一个出处，不能含没落库的增量"
        );
        assert_ne!(
            s.rank_share_base(),
            s.period_total,
            "卡片那个数含增量，不是分母"
        );

        // 「分组」那一屏的判据：八组盖住全部键名，按这个分母除，占比加起来正好 100%。
        // 旧的分母（150）除出来是 66.7% —— 而屏上没有任何一句话解释为什么不满一百。
        let sum: f64 = s
            .group
            .iter()
            .map(|(_, n)| *n as f64 * 100.0 / s.rank_share_base() as f64)
            .sum();
        assert!(
            (sum - 100.0).abs() < 0.001,
            "八组加起来该正好 100%，实得 {sum:.3}%"
        );
    }

    /// 榜列多少行与窗口里有多少种键名是两件事：前者是显示上限，后者是屏上那句「共多少个」。
    ///
    /// 旧写法只交回截断那一段，于是卡片拿 `rank.len()` 念种数 —— 键名一多就永远念成上限，
    /// 而 CLI 同一件事念的是未截断的那份（`stats.len()`），两屏数字对不上。
    #[test]
    fn the_display_cap_and_the_kind_count_are_read_apart() {
        let rows: Vec<(String, i64)> = (0..(RANK_DISPLAY_MAX + 37))
            .map(|i| (format!("键 {i}"), i as i64))
            .collect();
        let (shown, kinds) = rank_split(rows);
        assert_eq!(shown.len(), RANK_DISPLAY_MAX, "面板那一段照旧按上限截");
        assert_eq!(
            kinds,
            RANK_DISPLAY_MAX + 37,
            "种数被显示上限压住，就是屏上那句念错"
        );
        // 没到上限时两者相等：不许出现「截出 2 行、种数念成上限」
        let (shown, kinds) = rank_split(vec![("A".into(), 1), ("B".into(), 2)]);
        assert_eq!((shown.len(), kinds), (2, 2));
        // 切这一刀不许动顺序：同一份榜在两次刷新之间不能自己换位
        let (shown, _) = rank_split(vec![("甲".into(), 9), ("乙".into(), 5)]);
        assert_eq!(shown[0].0, "甲");
    }

    /// 接线腿：种数与截断必须由同一次切分交回，并一起进快照。
    /// 纯函数绿不代表 `load()` 真的用了它 —— 那样屏上念的还是榜的行数。
    #[test]
    fn the_load_path_hands_both_halves_of_the_split_to_the_snapshot() {
        let flat: String = prod().chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            flat.contains("let(rank,rank_kinds)=rank_split(rank);"),
            "榜的截断与种数又分成两处算了"
        );
        assert!(
            flat.contains("rank,rank_kinds,"),
            "切出来的种数没进快照：卡片那一格只能拿到榜的行数"
        );
    }

    /// 接线腿：「日均」现在吃的是全历史那份天数，不是图上那一段。
    #[test]
    fn the_average_is_fed_the_alltime_day_count() {
        let prod = prod();
        let call = "avg_of(stats.total + pending, days, all.active_days)";
        assert_eq!(
            prod.matches(call).count(),
            1,
            "「日均」的分子、窗口与全历史天数要按这三个入参交进去，实得:\n{prod}"
        );
        assert!(
            !prod.contains(".filter(|v| *v > 0)"),
            "分母又回到拿图上那一段数天数了 —— 那正是「总计」那一档抬起来的原因"
        );
    }

    /// 接线腿：打卡条那一问要把未落库的增量并进去。
    ///
    /// 填 `0` 的症状在同一页上：「今日 20,050 / 20,000」与那条绿进度条读的是写线程缓存
    /// （含增量），而「连续打卡 N 天」和最近七天那七个点读的是已落库的聚合表 ——
    /// core 那份文档（`stats::goal_status`）写的就是"不并上它这半边就停在上次落库为止"。
    #[test]
    fn the_goal_strip_is_fed_the_unflushed_delta() {
        let prod = prod();
        let call = "goal_status(goal_cfg, &goal_rows, &today_str, pending)";
        assert_eq!(
            prod.matches(call).count(),
            1,
            "打卡条要吃到那份未落库增量（第四个参数是 pending），实得形状不对"
        );
        assert!(
            !prod.contains("goal_status(goal_cfg, &goal_rows, &today_str, 0)"),
            "又填回 0 了：同一页就会出现「进度条已过线、连续打卡还少一天」"
        );
    }
}

/// 排名尺子只许有一份：这一屏的两份榜（以及 `main.rs` 周报那三处）必须走
/// `focusflow_core::format::cmp_rank_desc`，不许再各自手写"次数降序、同分按名字升序"。
#[cfg(test)]
mod rank_ruler_tests {
    /// 生产文本 = 本文件 `#[cfg(test)]` 之前的部分。判据用的针要拼出来，否则这条用例
    /// 自己的字面量会被它正在查的样式数进去（`main.rs` 里同一手）。
    fn prod(self_file: bool) -> String {
        if self_file {
            let src = include_str!("data.rs").replace("\r\n", "\n");
            let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
            src[..cut].to_string()
        } else {
            // 导出那几段已在 O1.1 拆到 `report.rs`，所以走 main.rs 的统一夹具。
            crate::src_scan_util::prod_src_without_ui()
        }
    }

    #[test]
    fn the_rank_boards_use_the_one_comparator() {
        let hand = [".cmp(&a.1)", ".then_with"].concat();
        let wired = ["cmp_rank_desc", "("].concat();
        for what in [("data.rs", prod(true)), ("main.rs", prod(false))] {
            assert!(
                !what.1.contains(hand.as_str()),
                "{} 里又手写了一遍排名尺子 ⇒ 与 cmp_rank_desc 分叉时没有任何用例会红",
                what.0
            );
        }
        assert_eq!(
            prod(true).matches(wired.as_str()).count(),
            2,
            "键鼠榜与应用榜这两处都要走那一份尺子"
        );
        assert_eq!(
            prod(false).matches(wired.as_str()).count(),
            3,
            "周报的键、应用、设备三个 Top 榜都要走那一份尺子"
        );
    }
}

/// 键名分组榜与键/鼠总次数：尺子在 core，这边只管"在截断之前用它"。
#[cfg(test)]
mod rank_break_tests {
    use super::*;

    /// 生产文本（连整行注释一起滤掉，判据数的是代码）：本文件 `#[cfg(test)]` 之前的部分。
    fn prod() -> String {
        let src = include_str!("data.rs").replace("\r\n", "\n");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        src[..cut]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn rows() -> HashMap<String, i64> {
        [
            ("a", 10i64),
            ("1", 5),
            ("F1", 7),
            ("Shift", 3),
            ("空格", 2),
            ("鼠标左键", 20),
            ("滚轮上滑", 8),
            ("某输入法标点", 1),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    #[test]
    fn the_groups_follow_the_core_order_not_the_counts() {
        let br = rank_break(&rows(), 56);
        let names: Vec<&str> = br.groups.iter().map(|(g, _)| g.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "字母键",
                "数字键",
                "功能键",
                "修饰键",
                "编辑键",
                "鼠标点击",
                "滚轮",
                "其他"
            ],
            "行序必须是 KEY_GROUPS 那一份固定顺序，不是按次数重排"
        );
        assert_eq!(br.groups[5].1, 20);
        assert_eq!(br.groups[6].1, 8);
    }

    #[test]
    fn an_empty_group_takes_no_row_and_the_two_sides_add_up() {
        let only_keys: HashMap<String, i64> = [("a", 4i64)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let br = rank_break(&only_keys, 4);
        assert_eq!(br.groups.len(), 1, "没按过的组不许占一行（与旧版一致）");
        assert_eq!(br.groups[0].0, "字母键");
        assert_eq!(br.mouse_total, 0);
        assert_eq!(br.keyboard_total, 4);

        let br = rank_break(&rows(), 56);
        assert_eq!(br.mouse_total, 28, "鼠标点击 20 + 滚轮 8");
        // 这条钉的是"两边加起来就是总数"这个不变量，不是"两个数都非零"：
        // 鼠标那一路静默拿到 0 时，一个 0 一个 56 看着完全不像坏了。
        assert_eq!(br.mouse_total + br.keyboard_total, 56);
    }

    #[test]
    fn the_mouse_side_is_the_group_ruler_not_a_name_prefix() {
        assert!(rank_is_mouse("鼠标左键"));
        assert!(rank_is_mouse("滚轮上滑"));
        assert!(!rank_is_mouse("a"));
        assert!(!rank_is_mouse("Shift"));
        // 尺子只许有一份：这边再出现"看键名前缀"的写法，就是与 `classify_key` 分叉的第二把。
        let hand = ["starts_with(", "\"鼠标\"", ")"].concat();
        assert!(
            !prod().contains(hand.as_str()),
            "界面这边自己按前缀认鼠标键了 ⇒ `classify_key` 改产出名时它会静默失灵"
        );
    }

    /// 分组必须在**截断之前**算。挪到 `truncate` 之后，100 名开外的次数会静默丢掉：
    /// 榜看着一切正常，分组那一屏与标题上那两个数却比总数小，没有用例红。
    #[test]
    fn the_groups_are_made_before_the_board_is_truncated() {
        let prod = prod();
        let made_at = ["rank_break", "(&stats.rows"].concat();
        let cut_at = ["truncate", "(100"].concat();
        let made = prod.find(made_at.as_str()).expect("分组这一问不见了");
        let cut = prod.find(cut_at.as_str()).expect("截断那一句不见了");
        assert!(
            made < cut,
            "分组算在截断之后了：100 名开外的次数会静默从分组榜与键鼠总次数里消失"
        );
        assert_eq!(
            prod.matches(["rank_break", "("].concat().as_str()).count(),
            2,
            "一处定义 + 一处调用，数量变了说明接线动过"
        );
    }
}

/// 三条时间切面（趋势 / 小时 / 星期）的窗口与图上那行小字。
///
/// 两件事分开钉：一是"标题说的是不是真窗口"（旧前端把 `period_text` 与 `windowText`
/// 分成两句，就是因为「总计」在排行榜里念「全部」、在图里其实只数 30 天）；
/// 二是"窗口这把握尺子不许有第二份"（写死 30 天、或为星期分布扫第二遍库，都算分叉）。
#[cfg(test)]
mod chart_window_tests {
    use super::window_text;

    /// 生产文本 = 本文件 `#[cfg(test)]` 之前的部分，并且**去掉整行注释**：
    /// 接线守卫数的是调用点，注释里提一次函数名（带括号的写法很自然）不该把计数抬起来。
    /// 针脚仍旧拼出来，免得用例自己的字面量被它正在查的样式数进去。
    fn prod() -> String {
        let src = include_str!("data.rs").replace("\r\n", "\n");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        src[..cut]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 六颗周期胶囊各自数到哪一段，图上就怎么说。
    #[test]
    fn the_window_says_what_the_chart_actually_counts() {
        assert_eq!(window_text(-1), "今日", "今日那一档就一天");
        assert_eq!(window_text(7), "近 7 天");
        assert_eq!(window_text(15), "近 15 天");
        assert_eq!(window_text(30), "近 30 天");
        assert_eq!(window_text(365), "近 365 天");
        // 「总计」那一格数的是近 30 天（图上画的就是这 30 根柱子）。
        // 跟着排行榜那句写成「全部」，图就对着 30 根柱子夸口自己是全部历史。
        // ⚠ 卡片那句「日均」在这一档不吃这把尺子：它的分母是全历史里记到过次数的天数。
        assert_eq!(window_text(0), "近 30 天");
        assert_ne!(window_text(0), "全部", "这一栏不许借排行榜那句「全部」");
    }

    /// 接线腿：钉的是调用形态，不是函数名 —— 只数名字的话，"尺子调了、取数仍旧写死
    /// 30 天"这一种接法能整个蒙过去。
    #[test]
    fn the_charts_read_the_one_window_ruler() {
        let prod = prod();
        let ruler = ["chart_window_days", "("].concat();
        assert_eq!(
            prod.matches(ruler.as_str()).count(),
            2,
            "两处：取数那一头与图上那行小字，必须问同一个入口"
        );
        let hard_30 = ["get_daily_counts", "(30"].concat();
        assert_eq!(
            prod.matches(hard_30.as_str()).count(),
            0,
            "写死 30 天那一档不许回来：它会让「今日」画出 30 个与所选周期无关的点"
        );
        let second_scan = ["get_weekday_stats", "("].concat();
        assert_eq!(
            prod.matches(second_scan.as_str()).count(),
            0,
            "星期分布不再为同一个窗口扫第二遍库"
        );
        let reuse = ["aggregate_weekday", "("].concat();
        assert_eq!(
            prod.matches(reuse.as_str()).count(),
            1,
            "复用上面那串已查得的每日序列（core 那份文档就是为这个留的口子）"
        );
        for needle in [
            // 每日序列现在是**一趟查两段**（图 + 打卡条），入口改名 `daily_counts_windows`：
            // 旧的 `daily_counts_totals(chart_days)` 与 `get_daily_counts(370)` 两问合成一问，
            // 宽的那段把窄的整个盖住，同一天不该问两遍（core 里 `read_daily_pair`）。
            ["daily_counts_windows", "("].concat(),
            ["hourly_window_totals", "("].concat(),
            ["app_stats_totals", "("].concat(),
            ["device_totals", "("].concat(),
        ] {
            assert!(
                prod.contains(needle.as_str()),
                "少了 {needle} 这一问：那一栏就说不出「这一轮有没有读全」"
            );
        }
    }

    /// 周期选「今日」时不许把同一张 `app_usage` 为同一个窗口扫两遍。
    ///
    /// 悬浮窗那一格要的是"今天的前台秒数"，排行那一屏要的是"本周期的秒数" —— 周期就是
    /// 今日时这两个窗口**是同一个**，旧形状每拍各问一次（现量：多出来的那一臂每拍 3 条
    /// 语句，`crates/core/tests/perf_probe.rs`「每一臂自己几条语句」）。
    ///
    /// ⚠ 这一刀的判据钉的是"这一问还待在它该待的分支里"，不钉快慢：整拍毫秒实测没降
    /// （SQLite 的这几问本来就不是时间瓶颈），省下的是一趟重复读。
    /// 而分支被摘掉的症状不是红、是**数字错** —— 悬浮窗会把整个周期的秒数当"今日"念，
    /// 屏上没有任何东西会因此响一声。
    #[test]
    fn the_today_app_seconds_reuses_the_rank_read_when_the_window_is_the_same() {
        let prod = prod();
        // 数的是**面板那一拍内部**的入口。整篇只许一处是旧写法：2026-10-31 加了
        // `load_card_only()`（只有卡片一个读者时那一拍）之后，全篇确实有了第二处，
        // 而那一支根本不跑排行 —— 同一次读数里并不存在"同一窗口扫两遍"。
        // 所以判据挪到它真正管的范围：`load()` 自己那一身。摘掉去重分支照样红。
        let at = prod
            .find("pub fn load(period: i64) -> Snapshot {")
            .expect("面板那一拍的入口不见了");
        let load_body = &prod[at..at + prod[at..].find("\n}").expect("load 的函数体没收尾")];
        let today_entry = ["app_stats_totals", "(Some(1)"].concat();
        assert_eq!(
            load_body.matches(today_entry.as_str()).count(),
            1,
            "今日那一问在 `load()` 里出现了第二处：同一个窗口又被扫了两遍"
        );
        assert_eq!(
            prod.matches(today_entry.as_str()).count(),
            2,
            "全篇该有两处：面板那一拍与卡片那一拍各一处 —— 少一处说明薄臂不再问时长，\
             多一处说明有人往 `load()` 里加了第二遍"
        );
        assert!(
            prod.contains(
                [
                    "today_app_seconds, today_app_unreadable) = if days == Some(1)",
                    " {"
                ]
                .concat()
                .as_str()
            ),
            "「窗口相同就不另问」那道分支不见了 —— 剩下那一问会变成无条件重复扫。\
             （另一半不用钉：`else` 那支要是被删，`today_app_seconds` 就没定义，编不过）"
        );
    }

    /// 看板「设备数」的登记表读数必须接在整份快照 `load()` 里，读不全的年份并进 gaps。
    ///
    /// 只改 board.rs 的话夹具能给字段赋 5、用例全绿，而真实刷新那条路的字段永远是默认 0 ——
    /// 屏上「设备数」直接变成 0。所以这里钉的是接线本身。
    #[test]
    fn the_board_device_registry_read_is_wired_into_the_full_snapshot() {
        let prod = prod();
        let at = prod
            .find("pub fn load(period: i64) -> Snapshot {")
            .expect("面板那一拍的入口不见了");
        let body = &prod[at..at + prod[at..].find("\n}").expect("load 的函数体没收尾")];
        assert!(
            body.contains("device_registry_totals()"),
            "看板「设备数」KPI 的登记表读数没接进 load()：那一格会退回有活动的设备行数"
        );
        assert!(
            body.contains("device_registry,") && body.contains("device_registry_unreadable,"),
            "登记表读数没进 Snapshot：KPI 拿不到「一共认得几台」与「有没有读全」"
        );
        assert!(
            body.contains("gaps.extend(registry_read.unreadable)"),
            "登记表读不出来的年份没并进 gaps：屏上会把下界当成确定台数"
        );
    }

    /// 卡片那一拍只许问它那两问 —— 与 `main.rs::readers` 那三档是同一件事的两面。
    ///
    /// 为什么这条值得钉：`load_card_only()` 里要是哪天混进面板那一臂（排行、三份切面、
    /// 设备榜、应用榜、打卡条、设置清单），**屏幕上什么都看不出来** —— 卡片照样是对的，
    /// 只是用户全天挂着卡片时又回到整批的账上。那两个数都是现量的：
    /// 卡片 0.4 ms／2 条 vs 今日档 6.3 ms／10 条、总计档 49.5 ms／17 条
    /// （`crates/core/tests/perf_probe.rs` 的 `pill_arms` / `tick_arms`）。
    #[test]
    fn the_card_only_tick_asks_only_the_card_question() {
        let src = include_str!("data.rs").replace("\r\n", "\n");
        let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
        let prod = &src[..cut];
        let at = prod
            .find("pub fn load_card_only() -> Snapshot {")
            .expect("卡片那一问的入口不见了");
        let body = &prod[at..at + prod[at..].find("\n}").expect("函数体没收尾")];
        for banned in [
            "queries::stats_totals(",
            "get_alltime_max_day(",
            "daily_counts_windows(",
            "hourly_window_totals(",
            "device_totals(",
            "app_stats_totals(days",
            "load_settings(",
            "goal_status(",
        ] {
            assert!(
                !body.contains(banned),
                "卡片那一拍里出现了面板那一臂 {banned}：整批查询又被带回常驻态"
            );
        }
        assert!(
            body.contains("app_stats_totals(Some(1), None)")
                && body.contains("get_today_count(None)"),
            "卡片那一拍不再问它该问的那两格（今日前台时长 / 采集没开时的今日退路）"
        );
        assert!(
            body.contains("today_app_unreadable: !app.unreadable.is_empty()"),
            "读没读全这一格没跟着那一问走：卡片会把读不动的时长念成 0s"
        );
        assert!(
            body.contains("today_unreadable: today_why.is_some()"),
            "今日数读没读全没跟着那一问走：卡片会把读不动的今日念成 0"
        );
    }
}

#[cfg(test)]
mod pending_pair_tests {
    use super::*;

    /// `tries = 0` 在语义上不该出现（调用点固定传 3），但哪怕被改成 0 也不许 panic：
    /// `panic = "abort"` 下一次参数笔误就是整进程闪退。`max(1)` 保证至少配一次。
    #[test]
    fn a_zero_try_pairing_still_pairs_once_and_never_panics() {
        let (stats, pending) = pair_pending_with_stats(|| 7, queries::RankTotals::default, 0);
        assert_eq!(pending, 7, "tries=0 也要按 max(1) 至少配一次");
        assert_eq!(stats.total, 0);
        assert!(stats.rows.is_empty());
    }
}
