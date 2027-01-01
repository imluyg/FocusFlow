//! 设置页：分栏、行模型、几何与动作表（从 `main.rs` 抽出，逻辑未改）。
//!
//! `SettingsGeom`/`SItem`/`Basic` 与 `SETTINGS_CATS`/`BASIC_ROWS` 是「这一页有什么」，
//! `settings_items`/`setting_cat`/`snap_setting` 把配置翻成行，几何函数让绘制与命中用同一份矩形；
//! 具体画法与写盘仍在 `ui/views/settings.rs` 与 `main.rs`。
use crate::*;

// ===== 设置页 =====

pub(crate) struct SettingsGeom {
    pub(crate) list_top: f32,
    pub(crate) row_h: f32,
    pub(crate) max_rows: usize,
    /// 高级项的值框（两行排版，左边留给中文名与说明）。
    pub(crate) value_x: f32,
    pub(crate) value_w: f32,
    /// 左侧分类导航与右侧内容区的分界。
    pub(crate) nav_x: f32,
    pub(crate) nav_y: f32,
    pub(crate) nav_w: f32,
    pub(crate) cat_h: f32,
    pub(crate) body_left: f32,
}

/// 设置页里的一行是什么。
#[derive(Clone, Copy)]
pub(crate) enum SItem {
    /// 分组小标题（不可点）：基础 / 高级设置 / 数据操作。
    Header(&'static str),
    Basic(Basic),
    Setting(usize),
    Action(usize),
}

/// 设置页这一行此刻是否接受指针命中（悬停高亮、手型光标与点击共用）。
///
/// 后台动作占着时动作行画成灰色、点击在 `on_click` 里直接忽略；悬停也必须
/// 同样视为不可命中，否则灰行仍亮起并出手型，承诺了一个实际不会发生的动作。
pub(crate) fn settings_row_accepts_pointer(busy: bool, item: &SItem) -> bool {
    !(busy && matches!(item, SItem::Action(_)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Basic {
    Autostart,
    Collector,
    Pause,
    Hotkey,
    Snip,
    SnipQuick,
    SnipPin,
    ClosePins,
    Floating,
    Board,
    Theme,
    /// 面板可见时的渲染设备：hardware（显卡）↔ warp（省内存、走 CPU）。
    RenderDevice,
    DataDir,
    WeeklyReport,
}

pub(crate) fn basic_label(b: Basic) -> &'static str {
    match b {
        Basic::Autostart => "开机自启",
        Basic::Collector => "采集",
        Basic::Pause => "暂停采集",
        Basic::Hotkey => "全局热键",
        Basic::Snip => "区域截图（进标注）",
        Basic::SnipQuick => "区域截图（松手即存）",
        Basic::SnipPin => "区域截图（并贴图）",
        Basic::ClosePins => "关掉所有贴图",
        Basic::Floating => "悬浮窗",
        Basic::Board => "看板页",
        Basic::Theme => "主题",
        Basic::RenderDevice => "低内存渲染",
        Basic::DataDir => "数据目录",
        Basic::WeeklyReport => "上周周报",
    }
}

/// 设置页左侧分类（按原生端现有的项收敛成 5 类；悬浮窗只有一行，并入「常规」）。
pub(crate) const SETTINGS_CATS: [(&str, &str); 5] = [
    ("常规", "启动、采集、主题、悬浮窗"),
    ("热键与截图", "呼出窗口、区域截图"),
    ("目标", "每日目标、上周周报"),
    ("数据", "目录、备份、导入导出"),
    ("高级", "剪贴板、键鼠、休息、界面、应用与设备等 6 组"),
];

/// 「高级」页里的分组小标题，顺序就是屏上从上到下的顺序。
pub(crate) const ADVANCED_GROUPS: [&str; 6] =
    ["剪贴板", "键鼠", "休息", "界面", "应用与设备", "调试"];

pub(crate) fn advanced_group(section: &str, key: &str) -> Option<usize> {
    match (section, key) {
        ("clipboard", _) => Some(0),
        ("listener", _) => Some(1),
        ("rest", _) => Some(2),
        ("gui", "active_refresh_interval") => Some(3),
        ("app_stats" | "device_stats", _) => Some(4),
        ("gui", "trace_log") => Some(5),
        _ => None,
    }
}

pub(crate) fn basic_cat(b: Basic) -> usize {
    match b {
        Basic::Autostart
        | Basic::Collector
        | Basic::Pause
        | Basic::Theme
        | Basic::RenderDevice
        | Basic::Floating
        | Basic::Board => 0,
        Basic::Hotkey | Basic::Snip | Basic::SnipQuick | Basic::SnipPin | Basic::ClosePins => 1,
        Basic::WeeklyReport => 2,
        Basic::DataDir => 3,
    }
}

/// 设置页里的截图入口各开哪一档。点下去的分支读这张表，为的是"哪一行开哪一档"
/// 有用例可判——写在 wndproc 里时，把几颗都改成同一档，现有腿一条都不会红。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SnipStart {
    /// 松手即存（PNG + 剪贴板）
    Save,
    /// 松手即贴图（PNG + 剪贴板 + 钉到桌面）
    Pin,
    /// 选区后进标注工具条
    Annotate,
}

pub(crate) fn snip_mode_of(b: Basic) -> Option<SnipStart> {
    match b {
        Basic::Snip => Some(SnipStart::Annotate),
        Basic::SnipQuick => Some(SnipStart::Save),
        Basic::SnipPin => Some(SnipStart::Pin),
        _ => None,
    }
}

/// 设置页上"按钮型"的行，按显示顺序。漏在这一张表里的变体不会出现在屏上，
/// 而画它的分支、点它的分支照旧编得过——所以这两张表各由一条用例钉着。
pub(crate) const BASIC_ROWS: [Basic; 14] = [
    Basic::Autostart,
    Basic::Collector,
    Basic::Pause,
    Basic::Theme,
    Basic::RenderDevice,
    Basic::Hotkey,
    Basic::Snip,
    Basic::SnipQuick,
    Basic::SnipPin,
    Basic::ClosePins,
    Basic::Board,
    Basic::Floating,
    Basic::DataDir,
    Basic::WeeklyReport,
];

/// 低内存渲染那一行点一下换到哪一档（纯函数，便于用例判方向）。
pub(crate) fn next_render_device(cur: &str) -> &'static str {
    if cur.trim().eq_ignore_ascii_case("warp") {
        "hardware"
    } else {
        "warp"
    }
}

pub(crate) fn setting_cat(section: &str, key: &str) -> usize {
    match (section, key) {
        ("hotkey" | "snip", _) => 1,
        ("goal", _) => 2,
        ("database", _) => 3,
        ("gui", "start_to_tray") => 0,
        _ => 4,
    }
}

/// 快照里某一行设置的当前值。画面上要说"现在用的是哪个组合"时读它，
/// 别再自己抄一遍硬编码——抄一次就已经错过一次。
pub(crate) fn snap_setting(snap: &Snapshot, section: &str, key: &str) -> String {
    snap.settings
        .iter()
        .find(|r| r.section == section && r.key == key)
        .map(|r| r.value.clone())
        .unwrap_or_else(|| "（没有这一行）".to_string())
}

/// 当前分类 / 搜索词下要显示的行。
pub(crate) fn settings_items(snap: &Snapshot, filter: &str, cat: usize) -> Vec<SItem> {
    let f = filter.trim().to_lowercase();
    let searching = !f.is_empty();
    let mut out = Vec::new();
    for b in BASIC_ROWS {
        if !searching && basic_cat(b) != cat {
            continue;
        }
        if f.is_empty() || basic_label(b).to_lowercase().contains(&f) {
            out.push(SItem::Basic(b));
        }
    }
    let mut last_group: Option<usize> = None;
    for (i, row) in snap.settings.iter().enumerate() {
        if !searching && setting_cat(row.section, row.key) != cat {
            continue;
        }
        // 那串"拿去比对的全文"只在**真的在搜**的时候才拼：没打搜索词时它一整行都用不上，
        // 而这一句每帧要被问好几遍（画图、`control_at` 每次鼠标移动、滚动条几何、键盘焦点表）。
        // 短路之前是不打搜索词也照样对几十行做一遍 `format!` + `to_lowercase()`。
        let hit = f.is_empty() || {
            let hay = format!(
                "{} {} {}.{} {}",
                row.label, row.help, row.section, row.key, row.value
            )
            .to_lowercase();
            hay.contains(&f)
        };
        if hit {
            if !searching && cat == 4 {
                if let Some(g) = advanced_group(row.section, row.key) {
                    if last_group != Some(g) {
                        out.push(SItem::Header(ADVANCED_GROUPS[g]));
                        last_group = Some(g);
                    }
                }
            }
            out.push(SItem::Setting(i));
        }
    }
    let actions: Vec<usize> = (0..ACTIONS.len())
        .filter(|&i| {
            if !searching && cat != 3 {
                return false;
            }
            if f.is_empty() {
                return true;
            }
            let (label, desc, _) = ACTIONS[i];
            label.to_lowercase().contains(&f) || desc.to_lowercase().contains(&f)
        })
        .collect();
    if !actions.is_empty() {
        if !searching {
            out.push(SItem::Header("数据操作"));
        }
        for i in actions {
            out.push(SItem::Action(i));
        }
    }
    out
}

pub(crate) fn settings_geom(w: f32, h: f32) -> SettingsGeom {
    let card_top = content_top(V_SETTINGS);
    let list_top = card_top + 52.0;
    // 高级项两行：中文名 + 一句话说明；基础行/操作也跟着这个行高，整页不再挤成一列键名。
    let row_h = 44.0;
    let max_rows = (((h - 32.0 - 30.0 - list_top) / row_h).floor() as usize).max(1);
    // 值列右锚：宽窗时贴着卡片右边，不在中间留一大块死白；窗口再窄也先保住
    // 说明那一列最少 120 px 的宽度（真实下限 960 远在这条线右边）。
    let value_w = 150.0;
    let value_x = (w - 32.0 - value_w - 24.0).max(240.0 + value_w);
    // 分类导航从 list_top 一直排到卡片底：矮窗口按可用高度压缩每格，否则最后两格
    // 会落到卡片外面（这一栏没有滚动）。560 以上仍是原来的 44。
    let cat_h = ((h - list_top - 16.0) / SETTINGS_CATS.len() as f32).clamp(28.0, 44.0);
    SettingsGeom {
        list_top,
        row_h,
        max_rows,
        value_x,
        value_w,
        nav_x: 28.0,
        nav_y: list_top,
        nav_w: 190.0,
        cat_h,
        body_left: 240.0,
    }
}

/// 设置页里一行可画 / 可悬停 / 可点的矩形（三个读者共用这一份）。
///
/// 悬停从前只判 `y`：指针压在左边的分类导航上、或落在右侧卡片的边距里，正文那一行
/// 也会亮起来 —— 亮的区域与点得到的区域不是同一个。宽度与画那一行读同一个表达式。
pub(crate) fn settings_row_rect(g: &SettingsGeom, w: f32, y: f32) -> D2D_RECT_F {
    rect(g.body_left, y, w - 32.0 - g.body_left, g.row_h - 2.0)
}

/// 设置页里指针落在哪一行（返回 `(items 下标, 屏上第几行)`）。分组标题只画不点，不算控件。
///
/// 悬停、手型、点击三个读者都走这里：从前三处各写一遍循环，行高一改就有人漏改，
/// 症状是"亮的是一行、点下去改的是另一行"。
pub(crate) fn settings_row_at(
    items: &[SItem],
    g: &SettingsGeom,
    w: f32,
    scroll: usize,
    x: f32,
    y: f32,
) -> Option<(usize, usize)> {
    let scroll = scroll.min(items.len().saturating_sub(g.max_rows));
    for vis in 0..g.max_rows {
        let idx = scroll + vis;
        let Some(item) = items.get(idx) else {
            break;
        };
        if matches!(item, SItem::Header(_)) {
            continue;
        }
        let y0 = g.list_top + vis as f32 * g.row_h;
        if hit(settings_row_rect(g, w, y0), x, y) {
            return Some((idx, vis));
        }
    }
    None
}

/// 值控件那一格：宽度不同（配置项 150、基础行/操作 80），但右沿统一落在
/// `value_x + value_w`，同一条值列上不再一前一后。
pub(crate) fn value_box(g: &SettingsGeom, y: f32, w: f32) -> D2D_RECT_F {
    rect(g.value_x + g.value_w - w, y + 9.0, w, 26.0)
}

/// 设置行里说明文字那一列的宽度：从行内左边距（`r.left + 12`）画到值框/按钮之前，留 18 px。
///
/// 几行"基础项"从前各自写死 560 / 640：而这一列真正的空位只有 `720 - 240 - 12 - 18 ≈ 450`，
/// 于是 `data_home` 这种一条真实路径（~490 px）会整句画到右边「打开」按钮身上；写死宽度的
/// 那一侧又让 `clip_middle` 把长路径的尾巴当废物省掉 —— 屏上既看不到真正的家，也分不清字
/// 压在哪颗按钮上。现在设置行与基础行都按自己那颗值控件的左沿算，宽窄只有一份来源。
pub(crate) fn settings_note_w(r: D2D_RECT_F, vb_left: f32) -> f32 {
    (vb_left - (r.left + 12.0) - 18.0).max(120.0)
}

/// 设置页底部的数据操作（后台线程跑，结果回投 `WM_OP_DONE`）。
/// 设置页底部那十颗「执行」：标题 / 说明 / **点下去之后状态行那句"正在…"**。
///
/// 第三栏必须住在这张表里：从前它只有两栏，`run_action` 自己再 match 一遍 `which`，
/// 而那 match 只写了 `0`/`1` 两支、其余全落进 `_ => "正在清理 30 天前的数据…"`。
/// 于是点「导出 CSV」的人屏上看到的是"正在删 30 天以前的明细"——那正是这张表里唯一
/// 标着「不可撤销」那一档才会说的话；同时三颗钮被 `busy` 灰掉、存盘对话框还开在后台线程，
/// 人就在这时候强关软件。加一栏 ⇒ 少写一栏编译就不过，话不会再借到别的动作上。
pub(crate) const ACTIONS: [(&str, &str, &str); 11] = [
    ("立即备份", "把年度库各快照一份到 backup/", "正在备份…"),
    ("压缩数据库", "重建年度库，回收空闲页", "正在压缩数据库…"),
    (
        "清理 30 天前",
        "删掉 30 天以前的明细（含汉字统计，不可撤销）",
        "正在清理 30 天前的数据…",
    ),
    ("导出 CSV", "把当前周期的数据写成表格", "正在导出 CSV…"),
    (
        "导出 HTML",
        "写成一份可直接打开的网页报告",
        "正在导出 HTML…",
    ),
    ("导出 JSON", "写成结构化数据（脚本可读）", "正在导出 JSON…"),
    (
        "导入旧数据…",
        "从旧版数据目录合并进来（先留档再覆盖）",
        "正在导入旧数据…",
    ),
    (
        "更改数据文件夹…",
        "把 data/ 与 backup/ 搬到新目录；重启后执行",
        "正在安排更换数据文件夹…",
    ),
    // 第 9 颗**只能追加在末尾**：上面所有下标都是按位置读的（`CLEANUP_ACTION=2`、
    // 三份导出 3..=5、导入 6、换目录 7），插到中间会把每一颗的意思整体挪一位。
    (
        "清理 90 天前截图…",
        "删除 90 天前的截图（走回收站，可撤销）",
        "正在把旧截图移进回收站…",
    ),
    (
        "从备份恢复…",
        "选一份备份，整组覆盖当前库；重启后执行（先留快照）",
        "正在安排从备份恢复…",
    ),
    // 第 11 颗同样只能追加在末尾（上面那些按位置读的下标都写死了）。
    (
        "清空应用归类…",
        "删掉全部应用的归类（可重新点，不可撤销；连点两次才执行）",
        "正在清空应用归类…",
    ),
];

/// 「清理 30 天前」在 `ACTIONS` 里的下标：唯一不可撤销的一颗，点击要先问一句。
pub(crate) const CLEANUP_ACTION: usize = 2;

/// 「清理 90 天前截图…」在 `ACTIONS` 里的下标。它也要先问一句（预演 + 确认），
/// 但那一问带着"将删 N 张 · X MB"的读数，所以确认层不共用 `cleanup_confirm` 那条
/// 只有固定文案的布尔，而是把预演结果整个存在 `App::shot_cleanup` 里。
pub(crate) const SHOT_CLEANUP_ACTION: usize = 8;

/// 「从备份恢复…」在 `ACTIONS` 里的下标。与截图清理同一条路子：先预演（选文件 + 认组），
/// 确认后只写 `restore.pending` 标记 —— 真正替换库发生在下次启动早期（那时写线程还没起来）。
pub(crate) const RESTORE_ACTION: usize = 9;

/// 「清空应用归类…」在 `ACTIONS` 里的下标：破坏性，但代价只是重新点一遍归类，
/// 所以确认层用"同一颗钮连点两次"而不是另开一个模态。
pub(crate) const CLEAR_CATS_ACTION: usize = 10;

/// 这一颗「执行」交回状态行的那句清理结论 = core 那一句话 + 执行前快照没兜住的那半句。
///
/// `snapshot_warning` 这一格在 core 里刻意**不进 `incomplete()`**（操作本身做完了，退码不该
/// 因为"退路没备好"而变），它的注释还写着"绝不能只进日志"。CLI 那两头都单独把它喊出去
/// （`crates/cli/src/main.rs` 里读 `report.snapshot_warning` 的两处），而屏上这一支从前只念
/// `cleanup_line` ⇒ 刚删掉的明细**没有回滚用的快照**这件事在界面上一字不留 ——
/// 而「不可撤销」正是这颗钮自己说明栏里写着的那两个字。
pub(crate) fn cleanup_status_line(
    days: i64,
    report: &focusflow_core::db::maintenance::MaintenanceReport,
) -> String {
    let mut line = focusflow_core::db::maintenance::cleanup_line(days, report);
    if let Some(w) = report.snapshot_warning.as_deref() {
        line.push('；');
        line.push_str(w);
    }
    line
}

/// 这一颗钮按下去，状态行该说的那一句。越界一支不冒充任何具体动作
/// （它只可能来自新加的调用方，而「正在清理」那种话借不得）。
pub(crate) fn action_busy_line(which: usize) -> &'static str {
    match ACTIONS.get(which) {
        Some((_, _, busy)) => busy,
        None => "正在执行…",
    }
}

/// 搜索框那块底框（真正的输入是叠在它上面的原生 EDIT，见 `ensure_search_edit`）。
pub(crate) fn search_box_rect(w: f32) -> D2D_RECT_F {
    rect(
        w - 16.0 - 16.0 - 260.0,
        content_top(V_SETTINGS) + 10.0,
        260.0,
        26.0,
    )
}

/// 搜索框的提示文案。由父窗画，但只在控件**没有**焦点时画（见 `draw_settings` 那一处与
/// `edit_proc` 递回来的焦点位）：那块矩形属于子窗口，两块表面同时往上写就是闪烁。
pub(crate) const SEARCH_CUE: &str = "搜索设置（名称或段.键）…";

/// 叠在底框里的原生 EDIT 的位置与尺寸（物理像素）：底框内缩 8/3，两边各再留 8、上下各留 3。
///
/// 抽成独立函数是为了让"输入框必须跟着自己那块底框走"这条能被用例钉住 —— 底框是按
/// **客户区宽度右边**定位的，窗口一改尺寸它就挪，输入框不跟着重算就与底框分家
/// （屏上剩一个点不动的空框，占位文案还在原地跟着每一拍重绘闪）。
pub(crate) fn search_edit_px(sb: D2D_RECT_F, s: f32) -> (i32, i32, i32, i32) {
    (
        ((sb.left + 8.0) * s) as i32,
        ((sb.top + 3.0) * s) as i32,
        ((sb.right - sb.left - 16.0) * s) as i32,
        ((sb.bottom - sb.top - 6.0) * s) as i32,
    )
}
