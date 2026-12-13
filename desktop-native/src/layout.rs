//! 插件页与表格的版面几何（从 `main.rs` 抽出，逻辑未改）。
//!
//! 插件列表/授权钮/详情钮/安装钮的矩形、`TableGeom` 与各列宽、五个排名药丸、表格行带与命中、
//! 图表卡与插件图的落点 —— 全是纯函数，绘制与命中用同一份数。
use crate::*;

// ===== 插件 =====

/// 插件页那一列的几何。
///
/// ⚠ 第三个读数 `max_rows` 数的是**格子**（表头 + 行），不是行数 —— 两栏分组之后
/// 一屏能装的行数少了最多两格。三个读者（画 / 悬停 / 点击 / 滚轮上限）都必须按
/// [`plugin_slots`] 的那张表来数，各数各的就会"亮一行、点另一行"。
pub(crate) fn plugin_geom(_w: f32, h: f32, section_h: f32) -> (f32, f32, usize) {
    let list_top = content_top(V_PLUGINS) + 44.0 + section_h;
    let row_h = 46.0;
    let max_rows = ((((h - 32.0) - list_top) / row_h).floor() as usize).max(1);
    (list_top, row_h, max_rows)
}

/// 「内置页面」那一段占多高（0 = 一个都没有，不留空）。
///
/// 画与命中都从这里减：`plugin_geom` 的 `list_top` 把它算在里面，三处读者只传同一个数。
pub(crate) fn panels_section_h(count: usize) -> f32 {
    if count == 0 {
        0.0
    } else {
        24.0 + count as f32 * 46.0
    }
}

/// 内置页面清单里第 `i` 格的矩形：画它、点亮它、点它都读这一份。
pub(crate) fn builtin_page_rect(w: f32, top: f32, i: usize) -> D2D_RECT_F {
    rect(32.0, top + 24.0 + i as f32 * 46.0, w - 64.0, 42.0)
}

/// 插件清单里一行可画 / 可悬停 / 可点的矩形。
///
/// 三个读者共用这一份：从前悬停只判 `y`，指针落在卡片左右 16px 的边距里也会亮起
/// 那一行 —— "亮的区域"与"点得到的区域"不是同一个。左右边界由卡片的内边距决定
/// （卡片从 16 起、内容再缩 16），与 [`plugin_geom`] 的纵向几何各管一维。
pub(crate) fn plugin_row_rect(w: f32, y: f32, row_h: f32) -> D2D_RECT_F {
    rect(32.0, y, w - 64.0, row_h - 4.0)
}

/// 插件清单里指针落在哪一行（返回 `(清单行下标, 屏上第几格)`）。
///
/// 表头占一格但不能点，与 [`plugin_slots`] 那张表同一口径：少算这一格，
/// 鼠标停在 N 行、亮/点的却是 N+1 行。
#[allow(clippy::too_many_arguments)] // 七个读数都是画那一列自己的几何，拆开传反而多一层转手
pub(crate) fn plugin_list_row_at(
    slots: &[PluginSlot],
    list_top: f32,
    row_h: f32,
    max_rows: usize,
    w: f32,
    scroll: usize,
    x: f32,
    y: f32,
) -> Option<(usize, usize)> {
    let scroll = scroll.min(slots.len().saturating_sub(max_rows));
    for vis in 0..max_rows {
        let Some(slot) = slots.get(scroll + vis) else {
            break;
        };
        let PluginSlot::Row(idx) = *slot else {
            continue;
        };
        let y0 = list_top + vis as f32 * row_h;
        if hit(plugin_row_rect(w, y0, row_h), x, y) {
            return Some((idx, vis));
        }
    }
    None
}

/// 「授权」那颗按钮的位置：画它的这一头与点它的（`on_click` 里的命中）那一头共用这一个表达式。
///
/// 两处各写一遍是本仓反复出现过的那类缺陷：画在 A、命中在 B ⇒ 屏上有一颗看得见的按钮
/// 点下去没反应，而没有任何一条用例说得清它为什么不动。摆在启用开关**左边**，
/// 同一行同一高度，用户视线不用跳。
pub(crate) fn plugin_grant_rect(row_right: f32, y: f32) -> D2D_RECT_F {
    rect(row_right - 76.0 - 66.0, y + 9.0, 58.0, 24.0)
}

/// 「详情」那颗按钮的位置：画它的这一头与点它的那一头共用这一个表达式。
///
/// 位置**不跟着授权按钮跳**：授权只在两档出现，这一颗每一行都有 —— 让它在两种行里
/// 摆两个位置，用户第二次找它就得重新找一遍。空出来的那一格留着，也是给"这一行有没有
/// 授权要办"留的一个固定读法。
///
/// 它也是这一页最左边的那颗按钮，第二行正文的宽度按它的左沿收（见 `draw_plugins`）。
pub(crate) fn plugin_detail_rect(row_right: f32, y: f32) -> D2D_RECT_F {
    rect(row_right - 76.0 - 66.0 - 66.0, y + 9.0, 58.0, 24.0)
}

/// 插件页右上角的「安装插件包…」按钮。画与命中读同一个表达式。
pub(crate) fn plugin_install_rect(card: D2D_RECT_F) -> D2D_RECT_F {
    rect(card.right - 16.0 - 132.0, card.top + 8.0, 132.0, 26.0)
}

/// 安装那一次的结论那一句（纯函数：worker 线程拼好，GUI 只显示）。
pub(crate) fn install_line(
    result: std::result::Result<focusflow_core::plugins::install::Installed, String>,
) -> String {
    match result {
        Err(e) => format!("安装失败：{e}"),
        Ok(done) => {
            let mut line = format!(
                "{}：{}（{} 个文件，{} 字节）",
                if done.replaced {
                    "已更新"
                } else {
                    "已安装"
                },
                done.stem,
                done.entries,
                done.bytes
            );
            if done.problems > 0 {
                line.push_str(&format!(
                    "；校验器对这份包说了 {} 条问题（不阻塞安装）",
                    done.problems
                ));
            }
            line.push_str("；重启程序（或停用再启用）之后加载");
            line
        }
    }
}

/// 卸载那一次的结论那一句。三档数据结局各说各的。
pub(crate) fn uninstall_line(
    result: std::result::Result<focusflow_core::plugins::install::Uninstalled, String>,
) -> String {
    use focusflow_core::plugins::install::StateAfter;
    match result {
        Err(e) => format!("卸载失败：{e}"),
        Ok(done) => match done.state {
            StateAfter::Kept(path) => format!(
                "已卸载 {}（包已删除），设置还在 {}",
                done.stem,
                path.display()
            ),
            StateAfter::Purged => format!("已卸载 {}（包与设置都删了）", done.stem),
            StateAfter::PurgeFailed { path, why } => format!(
                "已卸载 {}（包已删除）；设置目录删不干净（{}：{why}）—— 设置还留在原处",
                done.stem,
                path.display()
            ),
            StateAfter::NeverExisted => format!("已卸载 {}（它没有留下设置目录）", done.stem),
            StateAfter::Unreadable { path, why } => format!(
                "已卸载 {}（包已删除）；设置目录问不出来（{}：{why}）—— 这次没敢说它没有",
                done.stem,
                path.display()
            ),
        },
    }
}

/// 插件页顶上那句话：「N 个 · 已加载 M 个常驻（每格内存上限 X MB）· 目录 …」。
///
/// 只报**数得清**的两样：常驻里**真装上了**的个数，与每格的配置上限。**不印合计占用** ——
/// mlua 只有 `set_memory_limit`、没有"这个 VM 此刻占多少"的读数；按进程私有字节摊出来的
/// 那个数不是每插件的事实，拿它当读数等于把估算印成测量（方案 ADR-10）。
pub(crate) fn plugin_heading(rows: &[PluginRow], cap_mb: u64, dirs: &str) -> String {
    let residents = rows.iter().filter(|r| r.resident && r.loaded).count();
    format!(
        "{} 个 · 已加载 {residents} 个常驻（每格内存上限 {cap_mb} MB） · 目录 {dirs}",
        rows.len()
    )
}

/// 详情页四类钩子那张表的表头 y（相对卡片顶边）与行高。
///
/// 抽成常量是为了让"表最后一行压到错误历史标题上"这种只在像素层看得出来的错，
/// 有一条测试能直接核的先后关系（见 `plugin_page_tests`）。
pub(crate) const DETAIL_TABLE_HEAD_Y: f32 = 150.0;
pub(crate) const DETAIL_ROW_H: f32 = 22.0;
pub(crate) const DETAIL_ERRORS_TITLE_Y: f32 = 266.0;
pub(crate) const DETAIL_ERRORS_TOP: f32 = 290.0;

/// 错误历史那一栏至少装得下一行（16 高 + 2 余量）才画；480 这一档正好放不下。
pub(crate) fn detail_errors_have_room(card: D2D_RECT_F) -> bool {
    (card.bottom - 8.0) - (card.top + DETAIL_ERRORS_TOP) >= 18.0
}

/// 左表的几何：画图与命中测试共用同一份，避免两处各算一套坐标。
///
/// 数字列一律给**右沿**、按右对齐画：这块 UI 不按矩形裁切（`NO_WRAP` 且不设
/// `DWRITE_TRIMMING`），数一长就照画到下一列上。设备那一页「596,600」被「还原」
/// 按钮盖住、屏上只剩「596,6」，就是列宽按左沿安排的结果。
pub(crate) struct TableGeom {
    pub(crate) pad: f32,
    pub(crate) head_y: f32,
    pub(crate) list_top: f32,
    pub(crate) row_h: f32,
    pub(crate) max_rows: usize,
    pub(crate) x_rank: f32,
    pub(crate) x_name: f32,
    /// 次数列的右沿（键鼠 / 应用 / 分组三张榜）：右边 12 px 之外是占比列。
    pub(crate) x_count_right: f32,
    /// 设备页的次数列右沿：右边是「还原」那一整颗按钮，要再多让出 64 px。
    pub(crate) x_count_right_ops: f32,
    /// 「改名」按钮的左沿（也是设备页最后一列的左沿）。
    pub(crate) x_last: f32,
    /// 「占比」这一列的左沿。它的右沿与「改名」按钮的右沿同一条线（`x_last + 58`），
    /// 但这一列更窄（[`SHARE_COL_W`]），省下的宽度给名字列。
    pub(crate) x_share_left: f32,
}

/// 全套界面的圆角只有四档：卡片 / 浮层 / 控件 / 微元素。
///
/// 以前散着 11 种（1/2/3/4/5/6/7/8/12/14/16），同一个"按钮"在不同页面圆得不一样。
/// `P::round` 会按矩形短边再夹一刀，所以小元素（8px 圆点、4px 滚动条）照样是圆的。
pub(crate) const R_CARD: f32 = 14.0;
pub(crate) const R_MODAL: f32 = 16.0;
pub(crate) const R_CONTROL: f32 = 8.0;
pub(crate) const R_MICRO: f32 = 4.0;

/// 数字列（次数 / 占比）的宽度。七个数字加两个千分位逗号在 11 号字下约 55 px：
/// 次数 72 留得下，占比「100.0%」约 40 px、52 够。两列原来分别是 96 / 58，
/// 他 2026-10-30 说"占比太多、匀一点给名称"，就从这两格各收一刀 —— 收出来的宽度
/// 全进了名字列（`name_col_width`），数字列仍不许顶到下一列（那条用例还在）。
pub(crate) const NUM_COL_W: f32 = 72.0;
/// 占比列宽度（右沿与「改名」按钮的右沿对齐，见 `table_geom`）。
pub(crate) const SHARE_COL_W: f32 = 52.0;

/// 设备页行首类型标签的宽度与到名字的间距。类型最多两个字（键盘 / 鼠标 / 键鼠 / 未知），
/// 40 是 `caption` 那一档下两个字加两侧内边距。
pub(crate) const KIND_CHIP_W: f32 = 40.0;
pub(crate) const KIND_CHIP_GAP: f32 = 8.0;

/// 设备页「设备名」文字的起点：类型标签钉在行首、左对齐，名字跟在标签后面。
/// 行文字、编辑中那圈框、原生 EDIT 的落点三处都读它。
pub(crate) fn device_name_x(g: &TableGeom) -> f32 {
    g.x_name + KIND_CHIP_W + KIND_CHIP_GAP
}

/// 设备页「设备名」那一列的宽度：右边只剩 12 px 缝 + 次数 `NUM_COL_W`、8、
/// 还原 58、6、改名 58 —— 类型从右端挪到了名字前面（见 [`device_name_x`]），
/// 这一列因此比原来宽 12 px。
pub(crate) fn device_name_width(g: &TableGeom) -> f32 {
    g.x_count_right_ops - NUM_COL_W - 12.0 - device_name_x(g)
}

/// 键鼠 / 应用 / 分组三张榜的名字列宽度（次数列左边留 12 px）。
pub(crate) fn name_col_width(g: &TableGeom) -> f32 {
    g.x_count_right - NUM_COL_W - 12.0 - g.x_name
}

/// 胶囊的宽与横向步进（都相对组原点 `x0`）。最后一颗的右沿 = `x0 + rank_pill_group_w()`。
pub(crate) const PILL_W: f32 = 56.0;
pub(crate) const PILL_DX: [f32; 5] = [32.0, 90.0, 188.0, 246.0, 304.0];
/// 胶囊组右沿到卡片右边距的距离。
pub(crate) const PILL_RIGHT_GAP: f32 = 12.0;
/// 摘要格右沿到胶囊组原点之间留的缝：把"读数"和"按钮"分开，不许贴着脸。
pub(crate) const SUMMARY_PILL_GAP: f32 = 8.0;

/// 胶囊组相对原点的总宽度，由 `PILL_DX` 最后一档导出。
/// 写成表达式而不是第二个手抄常数：加一颗胶囊时这里跟着变，倒推出来的原点才不会又顶出去。
pub(crate) fn rank_pill_group_w() -> f32 {
    PILL_DX[PILL_DX.len() - 1] + PILL_W
}

/// 胶囊组原点：从**卡片右沿倒推**，画图与命中测试都读这一个表达式。
///
/// 原来这里写的是 `card.left + 322`，那颗数是按 1200px 窗口量出来的：窗口一窄，最后一颗就
/// 越出卡片右沿（960px 超 132px）。这块 UI 不按矩形裁切（`NO_WRAP`），越出去的字照画，症状是
/// 胶囊画到右边那张卡上、点还点不中。现量：1200px 下改成右对齐只挪 0.4px（698 → 697.6），
/// 默认宽度的验收坐标因此不动 —— 这是它优于"抬高窗口下限"的理由。
pub(crate) fn rank_pills_x0(card: D2D_RECT_F) -> f32 {
    card.right - PILL_RIGHT_GAP - rank_pill_group_w()
}

/// 排行页标题行里那排胶囊。下标 0..1 = 视图（排行 / 分组），2..4 = 筛选（全部 / 键盘 / 鼠标）。
/// 「分组」那一屏不读筛选，那时后面三格既不画也不接 —— 与画图共用这一份位置，
/// 照的是 `visible_tabs` / `atab_tabs` 那个做法。
pub(crate) fn rank_pills(card: D2D_RECT_F) -> [D2D_RECT_F; 5] {
    let y = card.top + 8.0;
    let x0 = rank_pills_x0(card);
    let mut out = [rect(0.0, 0.0, 0.0, 0.0); 5];
    for (i, dx) in PILL_DX.iter().enumerate() {
        out[i] = rect(x0 + dx, y, PILL_W, 26.0);
    }
    out
}

/// 两排胶囊前那两句小字（视图 / 筛选），原点与 `rank_pills` 同一份。
pub(crate) fn rank_pill_captions(card: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
    let y = card.top + 11.0;
    let x0 = rank_pills_x0(card);
    (rect(x0, y, 30.0, 16.0), rect(x0 + 148.0, y, 30.0, 16.0))
}

/// 标题行里那句摘要（共 N 次 / 共 时长）的矩形：右边界由胶囊组原点决定。
///
/// 宽度以前写死 220：窗口拖窄时胶囊往左走，这一格却不动，右沿就压到「视图」那两个字底下。
/// 抽成函数是因为判据盯的是这个矩形，而画图那一处没法单测。
pub(crate) fn rank_summary_box(card: D2D_RECT_F, pad: f32) -> D2D_RECT_F {
    let left = card.left + pad + 74.0;
    let w = (rank_pills_x0(card) - SUMMARY_PILL_GAP - left).max(0.0);
    rect(left, card.top + 10.0, w, 18.0)
}

/// 左表这一屏该显示哪几行，交回的是 `snap` 里那份榜的下标。
///
/// 屏上行号 → 榜里下标只许有这一条路：画图、悬停、点击三处都读它。两边各筛一遍就会
/// 出现"点第 3 行、选中第 5 条"。应用榜与设备榜没有筛选，交回恒等下标。
pub(crate) fn left_rows(
    snap: &Snapshot,
    view: usize,
    rank_tab: usize,
    rank_filter: usize,
) -> Vec<usize> {
    match view {
        V_APPS => return (0..snap.apps.len()).collect(),
        V_DEVICES => return (0..snap.devices.len()).collect(),
        V_KEYS => {}
        _ => return Vec::new(),
    }
    if rank_tab == 1 {
        return (0..snap.group.len()).collect();
    }
    snap.rank
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| match rank_filter {
            1 => !data::rank_is_mouse(k),
            2 => data::rank_is_mouse(k),
            _ => true,
        })
        .map(|(i, _)| i)
        .collect()
}

pub(crate) fn table_geom(r: D2D_RECT_F) -> TableGeom {
    let pad = 12.0;
    let row_h = 24.0;
    // 标题行下面还有一行「其中 鼠标 … · 键盘 …」（见 `draw_dashboard` 那段），所以表头
    // 比标题行内只有一句摘要时低 2 px，给那一行留出位置。
    let head_y = r.top + 44.0;
    let list_top = head_y + 22.0;
    let foot_h = 26.0;
    let max_rows = (((r.bottom - foot_h - list_top) / row_h).floor() as usize).max(1);
    let x_last = r.right - pad - 78.0;
    // 占比列的右沿与「改名」按钮的右沿对齐（按钮 58 宽，`rename_button` 用同一个 58）。
    let x_share_left = x_last + 58.0 - SHARE_COL_W;
    TableGeom {
        pad,
        head_y,
        list_top,
        row_h,
        max_rows,
        x_rank: r.left + pad + 10.0,
        x_name: r.left + pad + 56.0,
        x_count_right: x_share_left - 8.0,
        x_count_right_ops: x_last - 64.0 - 8.0,
        x_last,
        x_share_left,
    }
}

/// 排行表一行的命中/悬停带：横向是整张卡片（与点击一致），纵向是这一行。
///
/// 画那一行的高亮左右各缩 12（与列内容对齐），但"亮起来"与"点得到"必须是同一个
/// 区域：从前悬停只判 `y`，指针压在右侧趋势图上也会点亮左表那一行，而点下去什么
/// 都不会发生。
pub(crate) fn table_row_band(card: D2D_RECT_F, y: f32, row_h: f32) -> D2D_RECT_F {
    rect(card.left, y, card.right - card.left, row_h)
}

/// 排行/应用/设备三屏里指针落在哪一行（返回 `(榜里下标, 屏上第几行)`）。
///
/// **设备屏与应用屏的行可点**：设备页点了开设备详情（行上还有改名/还原两颗按钮），
/// 应用页点了开应用详情。键鼠那一屏没有点击下游 —— 从前三屏都画悬停、也记选中，
/// 等于让高亮许诺一件不会发生的事 —— 这里直接返回 `None`，画与光标一起保持安静。
pub(crate) fn table_row_at(
    count: usize,
    g: &TableGeom,
    card: D2D_RECT_F,
    view: usize,
    scroll: usize,
    x: f32,
    y: f32,
) -> Option<(usize, usize)> {
    if view != V_DEVICES && view != V_APPS {
        return None;
    }
    let scroll = scroll.min(count.saturating_sub(g.max_rows));
    for vis in 0..g.max_rows {
        let idx = scroll + vis;
        if idx >= count {
            break;
        }
        let y0 = g.list_top + vis as f32 * g.row_h;
        if hit(table_row_band(card, y0, g.row_h), x, y) {
            return Some((idx, vis));
        }
    }
    None
}

pub(crate) fn rename_button(g: &TableGeom, y: f32) -> D2D_RECT_F {
    rect(g.x_last, y + 1.0, 58.0, 22.0)
}

pub(crate) fn restore_button(g: &TableGeom, y: f32) -> D2D_RECT_F {
    rect(g.x_last - 64.0, y + 1.0, 58.0, 22.0)
}

/// 分析页那张图卡：画图与命中测试算的是同一个矩形，两边不许各摆一份数字。
///
/// **撑满内容区，不设上限。** 从前这里压着 300 这一刀，而热力板那一档从来没走这个函数、
/// 直接用整块内容区 —— 于是默认窗口（1200×860，内容区 552 高）下，趋势/小时/星期三张图只有
/// 300 高、底下空着 252px，切到「热力」时整张卡片从 300 跳到 552。
/// 四张图现在读同一份矩形：卡片跟着窗口走，矮窗口（960×480，内容区只有 172）也照旧不会
/// 伸到窗口下面 —— 那条保障由"高度取内容区自己"给出，不再靠一个写死的上限。
pub(crate) fn chart_card(content: D2D_RECT_F) -> D2D_RECT_F {
    rect(
        content.left,
        content.top,
        content.right - content.left,
        (content.bottom - content.top).max(0.0),
    )
}

/// 趋势图的绘图区：卡片之内、标题与坐标字之外。
pub(crate) fn line_plot(card: D2D_RECT_F) -> D2D_RECT_F {
    rect(
        card.left + 46.0,
        card.top + 46.0,
        (card.right - card.left) - 62.0,
        (card.bottom - card.top) - 74.0,
    )
}

/// 图上那枚读数小条：贴着命中的那个点或那根柱的顶画，出界就往里收。
/// 三张图共用这一个画法，免得长出"趋势有、小时没有"这种半边货。
pub(crate) fn chart_tip(p: &P<'_>, card: D2D_RECT_F, at: Vector2, text: &str) {
    chart_tip_w(p, card, at, text, 150.0);
}

/// 同 [`chart_tip`]，但气泡宽度由调用方给：日历那条读数要一次放下「日期 + 星期几 +
/// 千分位次数」（`2026-11-20 · 周五 · 12,345 次`），150 那一档会把日期夹成「2026-…」，
/// 恰好把"读了哪一天"这个答案吃掉。
pub(crate) fn chart_tip_w(p: &P<'_>, card: D2D_RECT_F, at: Vector2, text: &str, want: f32) {
    let w = want.min((card.right - card.left) - 16.0).max(60.0);
    let lo = card.left + 8.0;
    let x = (at.X + 10.0).clamp(lo, (card.right - w - 8.0).max(lo));
    let y = (at.Y - 26.0).clamp(card.top + 4.0, (card.bottom - 20.0).max(card.top + 4.0));
    p.round(rect(x, y, w, 18.0), R_CONTROL, &p.br.header, None);
    p.text(
        // 气泡是定宽那颗（150 与卡片宽取小），而句子里吃的是库里的日期串与千分位数字：
        // "2026-11-01 · 1,234,567 次" 就到 ~165 px。不夹就是字越出圆角框自己的边。
        &p.clip(text, &p.fmt.small, w - 12.0),
        rect(x + 6.0, y + 1.0, w - 12.0, 16.0),
        &p.fmt.small,
        &p.br.fg,
    );
}

/// 一张**插件**图表的画法（纯函数，不碰 D2D）：绘图区、纵轴顶格、横轴标哪几格、空数据怎么说。
///
/// 抽出来是因为这几条都是"看着对、其实各算了一遍"的高发地：
/// · 点高与纵轴刻度必须共用 `axis_top` 那一个分母 —— 内置页就栽过"每档少报 12%"，
///   只有拿刻度反推高度才看得出来（`the_peak_point_reads_back_as_the_peak_count_through_the_ticks`）；
/// · 绘图区边距沿用 [`line_plot`]，两处各挑一套边距，同一份数据在插件面板与内置看板页
///   会画出两个不一样的高度；
/// · 顶格**永不取 0**：空数据时 `axis_top(0)` 自己兜成 4，除数那一头不留坑；
/// · 横轴文本从**最新那一格**往前每隔 `label_step` 标一个，所以最后一天一定有文本
///   （90 个点全标就是一片糊）。
#[derive(Debug)]
pub(crate) struct PluginChartPlan {
    pub(crate) plot: D2D_RECT_F,
    /// 纵轴顶格（也是点高的分母），恒 ≥ 4
    pub(crate) top: i64,
    /// 0 = 一个都不标（没有文本或没有数据）；否则从最后一格往前每这么多格标一个
    pub(crate) label_step: usize,
    pub(crate) empty: bool,
    pub(crate) bars: bool,
}

pub(crate) fn plugin_chart_plan(card: D2D_RECT_F, kind: &str, points: &[i64]) -> PluginChartPlan {
    let plot = line_plot(card);
    let peak = points.iter().copied().max().unwrap_or(0);
    PluginChartPlan {
        plot,
        top: axis_top(peak),
        label_step: if points.is_empty() {
            0
        } else {
            points.len().div_ceil(PV_CHART_MAX_LABELS)
        },
        empty: points.is_empty(),
        bars: chart_is_bar(kind),
    }
}
