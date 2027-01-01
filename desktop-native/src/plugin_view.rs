//! 插件视图（widget 树）：把 `PluginView` 的控件树转成可画/可点的绘制操作（从 `main.rs` 抽出，逻辑未改）。
//!
//! 绘制与命中测试共用同一份 `POp`（避免两套坐标）；滚动、键盘分块、表格/图表/表单/分页的几何都在这里，
//! 只有 `draw_vscroll` 是对外可见的那一个。
use crate::*;
use focusflow_core::ui_model::{HeatGrid, StatCard, Widget};

// ===== 插件视图（widget 树） =====

/// 插件视图里一条渲染操作：绘制与命中测试共用同一份（避免两套坐标）。
pub(crate) enum POp {
    Heading {
        rect: D2D_RECT_F,
        text: String,
    },
    Label {
        rect: D2D_RECT_F,
        text: String,
    },
    Kv {
        rect: D2D_RECT_F,
        key: String,
        value: String,
    },
    Sep {
        rect: D2D_RECT_F,
    },
    Body {
        rect: D2D_RECT_F,
        text: String,
    },
    Field {
        rect: D2D_RECT_F,
        label: String,
        value: String,
        /// 回写给插件的字段名（`set_field`）；空串 = 只读。
        field: String,
        /// 标签列宽：纵排 146，横排里字段用紧凑档（见 `PV_ROW_LABEL_W`）。
        label_w: f32,
    },
    /// 下拉：值框 + 菜单（菜单本体由 [`draw_select_menu`] 画在最上层）。
    Select {
        rect: D2D_RECT_F,
        label: String,
        value: String,
        field: String,
        options: Vec<(String, String)>,
        /// 标签列宽：纵排 146，横排里字段用紧凑档（见 `PV_ROW_LABEL_W`）。
        label_w: f32,
    },
    Button {
        rect: D2D_RECT_F,
        text: String,
        id: String,
        disabled: bool,
        /// 非空 = 点它只打开这个 `modal_form`，不触发插件动作（与 Web 端 `button.modal` 同义）。
        modal: Option<String>,
        /// `button.sel`：动作 id = 本按钮 id 直接拼上该分组选中行的记录 id（无分隔符）。
        sel: bool,
        /// `sel` 按钮读哪个分组的选中行；空 = 读不分组的表（旧版前端的 `__main` 一格）。
        group: String,
    },
    Table {
        rect: D2D_RECT_F,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        /// 行内操作按钮：(矩形, 动作 id, 按钮文字)
        buttons: Vec<(D2D_RECT_F, String, String)>,
        /// 数据列可用宽度（右侧留给操作按钮）
        column_w: f32,
        /// 与 `rows` 平行的记录 id；非空 = 这一行可点选。
        ids: Vec<String>,
        /// 分组名：非空 = 单选，且选中集只属于这一组；空 = 多选自成一格。
        group: String,
        /// 行选中时要写回的插件字段名（空 = 不写）。
        onselect: String,
        /// 当前选中的记录 id（画图用的那一份高亮）。
        sel: Vec<String>,
    },
    /// 图表（折线/柱状）。**没有点击分支**：路线图 3.2.2 本期不做交互，
    /// 它在命中测试那一圈里必须保持惰性（见 `plugin_view_hit_arms` 那条判据），
    /// 否则一块画图的矩形会吃掉它下面的按钮。
    Chart {
        rect: D2D_RECT_F,
        kind: String,
        labels: Vec<String>,
        points: Vec<i64>,
    },
    /// 汇总读数卡：一排等宽小卡，纯展示（与图表一样不认领点击）。
    StatCards {
        rect: D2D_RECT_F,
        cards: Vec<StatCard>,
    },
    /// 日历热力图：按周分列，纯展示 + 悬停读数；悬停由画格那一侧顺手记 tip，
    /// 与图表同一口径不认领点击（不然一整块会吃掉下面控件的点击）。
    Heatmap {
        rect: D2D_RECT_F,
        grid: HeatGrid,
    },
}

impl POp {
    pub(crate) fn bounds(&self) -> D2D_RECT_F {
        match self {
            POp::Heading { rect, .. }
            | POp::Label { rect, .. }
            | POp::Kv { rect, .. }
            | POp::Sep { rect }
            | POp::Body { rect, .. }
            | POp::Field { rect, .. }
            | POp::Select { rect, .. }
            | POp::Button { rect, .. }
            | POp::Table { rect, .. }
            | POp::Chart { rect, .. }
            | POp::StatCards { rect, .. }
            | POp::Heatmap { rect, .. } => *rect,
        }
    }
}

/// 插件视图里一条控件"认不认"这次点击。
///
/// 命中测试按 `ops` 的顺序逐条问，第一条认领的负责处理并吞掉点击。判据必须只看
/// "这次点击落在哪个控件上"：从前 `POp::Table` 对**任何**没落在行或行内按钮上的点击
/// 都直接 `return`，于是排在表格后面的控件（记账本的分页条就是紧挨着表格的那一颗）
/// 永远收不到点击 —— 屏上画得出来、点下去却没反应。表格只在自己那块矩形里认领。
pub(crate) fn pv_op_claims_click(op: &POp, x: f32, y: f32) -> bool {
    match op {
        POp::Button { rect, disabled, .. } => !*disabled && hit(*rect, x, y),
        // 行内操作按钮可能压在表格边上，先认它；其余落在表格矩形里的点击（表头、
        // 行与行之间）由这张表吞掉，免得穿透到下面的控件。
        POp::Table { rect, buttons, .. } => {
            hit(*rect, x, y) || buttons.iter().any(|(br, ..)| hit(*br, x, y))
        }
        POp::Select {
            rect,
            field,
            label_w,
            ..
        } => {
            // 没有 field 就写不回插件（与空 field 的输入框同一条）：菜单选完只会把
            // 值写进空字段、视图照旧，看起来像"选了不生效"。这种下拉按只读展示。
            !field.is_empty() && hit(select_value_rect_w(*rect, *label_w), x, y)
        }
        POp::Field {
            rect,
            field,
            label_w,
            ..
        } => !field.is_empty() && hit(pv_field_value_rect_w(*rect, *label_w), x, y),
        _ => false,
    }
}

/// 按 `ops` 的顺序问第一条认领这次点击的操作；没有就返回 `None`。
/// 与 `on_click` 里那一圈共用同一份判据，用例可以拿它验"分页条排在表格后面也能点到"。
pub(crate) fn pv_claiming_op(ops: &[POp], x: f32, y: f32) -> Option<&POp> {
    ops.iter().find(|op| pv_op_claims_click(op, x, y))
}

/// 正文可见区里这一次点击归谁。可见区之外一律不认领：绘制按 [`plugin_content_clip`]
/// 裁掉了滚出去的那一截，命中不裁就会"点标题那一条却触发了屏上没有的控件"。
pub(crate) fn pv_claiming_op_in(ops: &[POp], clip: D2D_RECT_F, x: f32, y: f32) -> Option<&POp> {
    if !hit(clip, x, y) {
        return None;
    }
    pv_claiming_op(ops, x, y)
}

/// 插件视图里一个"能点"的格子。`row = true` 用行悬停底色，否则用控件那种更淡的叠加。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct PvTarget {
    pub(crate) rect: D2D_RECT_F,
    pub(crate) row: bool,
}

/// 从排好版的控件里挑出真正认领点击的那几格 —— 判据与 [`pv_op_claims_click`] 同一份，
/// 否则会亮着一格、点下去落在别处。
///
/// 表格那张的**整块矩形**不进来：表头与行间空白虽然会吞点击，但那里没有可做的事，
/// 指过去亮起来等于许诺一次不存在的操作。
pub(crate) fn pv_targets_of(ops: &[POp]) -> Vec<PvTarget> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            POp::Button { rect, disabled, .. } if !*disabled => out.push(PvTarget {
                rect: *rect,
                row: false,
            }),
            POp::Select {
                rect,
                field,
                label_w,
                ..
            } if !field.is_empty() => out.push(PvTarget {
                rect: select_value_rect_w(*rect, *label_w),
                row: false,
            }),
            POp::Field {
                rect,
                field,
                label_w,
                ..
            } if !field.is_empty() => out.push(PvTarget {
                rect: pv_field_value_rect_w(*rect, *label_w),
                row: false,
            }),
            POp::Table {
                rect, buttons, ids, ..
            } => {
                for (br, ..) in buttons {
                    out.push(PvTarget {
                        rect: *br,
                        row: false,
                    });
                }
                for i in 0..ids.len() {
                    out.push(PvTarget {
                        rect: pv_table_row_rect(rect, i),
                        row: true,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// 只出悬停读数、不可点的日格矩形（日历热力图）：给 tooltip 的等待计时一个落点。
///
/// 与 `pv_targets_of` 分开：那些是能点的格子（会亮手型），这些不是。
/// 53 列 × 7 行都收进来（含今天之后的空格），缓存就不必因为跨了一天而失效；
/// 真正的读数仍由画格那一侧按 cell.tip 决定。
pub(crate) fn pv_hot_rects(ops: &[POp]) -> Vec<D2D_RECT_F> {
    let mut out = Vec::new();
    for op in ops {
        if let POp::Heatmap { rect, grid } = op {
            let cols = grid.columns.len();
            let g = heatmap_geom(*rect, cols);
            for col in 0..cols {
                for row in 0..7 {
                    out.push(heatmap_cell_rect(&g, col, row));
                }
            }
        }
    }
    out
}

/// 指针落在哪一格。可见区之外不算（滚出去的内容看不见，也不该亮）。
pub(crate) fn pv_target_on(
    targets: &[PvTarget],
    clip: D2D_RECT_F,
    x: f32,
    y: f32,
) -> Option<PvTarget> {
    if !hit(clip, x, y) {
        return None;
    }
    targets.iter().copied().find(|t| hit(t.rect, x, y))
}

/// 键盘能停住的一格：矩形 + 组（0 周期 / 1 页签 / 2 本页）+ 滚动列表里的下标。
#[derive(Clone, Copy)]
pub(crate) struct KbdItem {
    pub(crate) rect: D2D_RECT_F,
    pub(crate) group: u8,
    /// `Some` = 这一格在一条可滚动的列表里；键盘移动要把它滚进可见区。
    pub(crate) list_index: Option<usize>,
}

/// 键盘焦点下一步落在哪一格。
///
/// `same_group` 是上下键：只在同一组里走（列表行之间），到组边界就绕回本组；
/// Tab 走整张表。抽成纯函数是为了能把"绕回"与"跳过别组"两条都钉住。
pub(crate) fn kbd_next(
    groups: &[u8],
    cur: Option<usize>,
    delta: isize,
    same_group: bool,
) -> Option<usize> {
    if groups.is_empty() {
        return None;
    }
    let n = groups.len();
    let Some(i) = cur.filter(|i| *i < n) else {
        if delta < 0 {
            return Some(n - 1);
        }
        if same_group {
            // 上下键从"本页"开始：从周期药丸起步的话，第一下 Down 会去改周期。
            return groups.iter().position(|g| *g == 2);
        }
        return Some(0);
    };
    if !same_group {
        return Some((i as isize + delta).rem_euclid(n as isize) as usize);
    }
    let g = groups[i];
    let mut j = i as isize;
    for _ in 0..n {
        j = (j + delta).rem_euclid(n as isize);
        if groups[j as usize] == g {
            return Some(j as usize);
        }
    }
    Some(i)
}

/// 可滚动列表进键盘焦点表的行：(榜里/条目里的绝对下标, 相对当前 scroll 的屏上行号)。
///
/// 必须是**全部行**，不能只取当前可见的 [scroll, scroll+max_rows)：kbd_next 的上下键
/// 在同一组里循环，焦点表里只有可见行时，末个可见行的下一格就绕回首行，
/// kbd_scroll_to 永远见不到 idx 超出可见区，第二屏起的行键盘永远够不到。
/// vis 允许为负或 >= max_rows：调用方按它算矩形，焦点进入该行时先滚进视口再画。
pub(crate) fn kbd_list_rows(count: usize, scroll: usize) -> Vec<(usize, isize)> {
    (0..count)
        .map(|i| (i, i as isize - scroll as isize))
        .collect()
}

/// 键盘焦点落在可滚动列表的第 idx 行时，scroll 应调到哪。
///
/// 已在可见区 [scroll, scroll+max_rows) 内则不动；在视口上方滚到该行居顶；
/// 在下方做最小滚动，让它成为最后一条可见行。
pub(crate) fn scroll_to_show(scroll: usize, idx: usize, max_rows: usize) -> usize {
    if max_rows == 0 {
        return scroll;
    }
    if idx < scroll {
        idx
    } else if idx >= scroll + max_rows {
        idx + 1 - max_rows
    } else {
        scroll
    }
}

/// 这一条滚动条管的是哪一页（拖动松手前只改它自己的偏移）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollLane {
    Table,
    Settings,
    PluginView,
}

/// 正在拖的那根滑块：轨道、滑块高、按下点距滑块顶部多远、总数与一屏容量。
#[derive(Clone, Copy)]
pub(crate) struct ScrollDrag {
    pub(crate) lane: ScrollLane,
    pub(crate) track: D2D_RECT_F,
    pub(crate) thumb_h: f32,
    pub(crate) grab: f32,
    pub(crate) total: usize,
    pub(crate) visible: usize,
}

/// 滑块矩形（`None` = 装得下，不画）。最短 16 px，否则一百行时只剩一条线。
pub(crate) fn scrollbar_thumb(
    track: D2D_RECT_F,
    total: usize,
    visible: usize,
    offset: usize,
) -> Option<D2D_RECT_F> {
    if visible == 0 || total <= visible {
        return None;
    }
    let h = track.bottom - track.top;
    if h <= 0.0 {
        return None;
    }
    // 轨道本身不足 16 px 时下限只能取 h：直接 clamp(16.0, h) 会因 min > max panic
    // （release 是 panic=abort）。此时滑块占满整条轨道，不画成负高或越出轨道。
    let thumb_h = (h * visible as f32 / total as f32).clamp(16.0_f32.min(h), h);
    let max_scroll = (total - visible) as f32;
    let t = if max_scroll > 0.0 {
        (offset as f32 / max_scroll).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let y = track.top + (h - thumb_h) * t;
    Some(rect(track.left, y, track.right - track.left, thumb_h))
}

/// 拖到 `y` 时该滚到哪一格。
pub(crate) fn scroll_offset_for_y(d: &ScrollDrag, y: f32) -> usize {
    if d.total <= d.visible {
        return 0;
    }
    let span = (d.track.bottom - d.track.top) - d.thumb_h;
    if span <= 0.0 {
        return 0;
    }
    let t = ((y - d.grab - d.track.top) / span).clamp(0.0, 1.0);
    (t * (d.total - d.visible) as f32).round() as usize
}

/// 画一条竖向滚动条：轨道常驻（有东西可滚时才画），滑块跟着偏移走。
pub(crate) fn draw_vscroll(
    p: &P<'_>,
    track: D2D_RECT_F,
    total: usize,
    visible: usize,
    offset: usize,
) {
    let Some(thumb) = scrollbar_thumb(track, total, visible, offset) else {
        return;
    };
    p.round(track, R_MICRO, &p.br.header, None);
    p.round(thumb, R_MICRO, &p.br.accent, None);
}

/// 插件视图内容有多高（用于把滚动位置夹在合法范围内）。
pub(crate) fn plugin_content_height(
    view: &focusflow_core::ui_model::PluginView,
    area: D2D_RECT_F,
) -> f32 {
    let ops = plugin_view_ops(view, area, 0.0, &HashMap::new());
    let bottom = ops
        .iter()
        .map(|op| op.bounds().bottom)
        .fold(0.0f32, f32::max);
    (bottom - area.top).max(0.0)
}

/// 插件正文的滚动窗口：测量内容高、夹偏移、滚轮三处共用这一份几何。
pub(crate) fn plugin_scroll_area(w: f32, h: f32) -> D2D_RECT_F {
    let top = content_top(V_PLUGINS) + 40.0;
    rect(16.0, top, w - 32.0, h - top - 16.0)
}

/// 滚动窗口当前能看见多高（卡片去掉标题条与下边距）。
pub(crate) fn plugin_scroll_visible(h: f32) -> f32 {
    (h - content_top(V_PLUGINS) - 16.0 - 42.0).max(1.0)
}

/// 把滚动偏移夹进 `[0, 内容高 - 可见高]`：刷新之后内容会变短，旧偏移不夹的话整页被推到
/// 可见区上面，屏上只剩一张空卡片 —— 要再滚一下滚轮才会回来。
pub(crate) fn clamp_plugin_scroll(offset: i32, content: f32, visible: f32) -> i32 {
    offset.clamp(0, (content - visible).max(0.0) as i32)
}

/// 插件正文的可见矩形（画与命中共用这一份几何）。滚出去的内容画不出来，
/// 也就不该继续在自己原来的坐标上认领点击。
pub(crate) fn plugin_content_clip(card: D2D_RECT_F) -> D2D_RECT_F {
    rect(
        card.left + 1.0,
        card.top + 40.0,
        card.right - card.left - 2.0,
        card.bottom - card.top - 42.0,
    )
}

/// 插件表格的行几何：表头与行高是画、命中、行内按钮三处共用的同一把尺子。
pub(crate) const PV_TABLE_HEAD_H: f32 = 24.0;
pub(crate) const PV_TABLE_ROW_H: f32 = 24.0;
/// 一张表最多画几行（面板没有表格内滚动，其余行这次就不出现）。
///
/// 单列成常量是因为 `rows` 与 `ids` 必须**一起**截：命中测试按 `ids.len()` 排行矩形，
/// 只截 `rows` 等于给画不出来的行留出一块点击区（见
/// `a_table_with_more_rows_than_drawn_has_no_invisible_hit_rows`）。
///
/// **上限不许小于一页的条数**：内置记账本按每页 10 条查、再靠分页条翻页，上限是 6 时
/// 每页后 4 条被画没而 `total` 照旧把它们算进去 —— 翻到哪一页都只看得到前 6 条，
/// 而且没有任何一处说这件事（见 `the_table_row_cap_does_not_hide_a_page_of_the_ledger`）。
///
/// 这一格是**画得动的安全阀，不是分页**：内置那两张长表（Edge 近 30 天、番茄历史 20 条）
/// 必须整张画得出来，所以上限按它们取，而不是按"一屏塞得下几行"。真超过上限时表下方
/// 会明说还有几行没画（`table_truncated_note`），不许悄悄少画。
pub(crate) const PV_TABLE_MAX_ROWS: usize = 50;
/// 一张插件图表占多高（卡片本体，含轴）。
///
/// 与内置页那张「每日活跃趋势」不同一处：那一块的高度跟着窗口走，这一块的正文没有滚动以外的
/// 自适应，所以钉死一档就行 —— 但必须是**一处**：布局算这个值、画的时候读同一份 plan，
/// 两边各写一遍就会出现卡片高度与绘图区高度对不上。
pub(crate) const PV_CHART_H: f32 = 150.0;
/// 横轴最多标几个刻度文本（面板宽约 900，一格 90 px 已经挤；90 个点全标就是糊成一片）。
pub(crate) const PV_CHART_MAX_LABELS: usize = 7;
/// `row` 里相邻两个控件之间的空隙。
pub(crate) const PV_ROW_GAP: f32 = 10.0;
/// 横排里一个输入框/下拉的紧凑宽度：标签 70 + 值框 150。
///
/// 记账本的筛选栏是 4 个下拉 + 3 个输入框 + 2 颗按钮：按纵排的 406 一格摆，
/// 窗口宽 1000 出头时每行只放得下两颗，整片查询区占掉半屏。紧凑档让 4 个下拉
/// 排成一行、关键词/日期/查询排成一行，控件高度与点击区仍沿用同一套几何。
pub(crate) const PV_ROW_FIELD_W: f32 = 220.0;
/// 横排里字段标签列宽。
pub(crate) const PV_ROW_LABEL_W: f32 = 70.0;
/// 纵排字段标签列宽。
pub(crate) const PV_FIELD_LABEL_W: f32 = 146.0;
/// 字段值框的宽度上限（纵排固定 260，横排里吃满紧凑格剩下的宽度）。
pub(crate) const PV_FIELD_VALUE_W: f32 = 260.0;
/// 分页条：左边那句「第 x / y 页 · 共 n 条」占多宽，右边两颗按钮各多宽。
pub(crate) const PV_PAGER_LABEL_W: f32 = 190.0;
pub(crate) const PV_PAGER_BTN_W: f32 = 76.0;

/// 按钮宽度：按文字量算、不低于 96。画与命中都读这一个数（从前同一个算式在两处各写一遍）。
pub(crate) fn pv_button_width(text: &str, avail: f32) -> f32 {
    ((text.chars().count() as f32) * 15.0 + 28.0)
        .max(96.0)
        .min(avail)
}

/// 行内操作整列的布局：每颗按钮的宽、按钮间的缝、操作列左右两侧的边距。
///
/// 三样必须一起算：只压按钮宽、缝和边距仍按 6 px，操作多到一定程度时仅缝和边距就会
/// 超过 55% 的预算；只改宽不改 `emit` 里的间距，又会画得与预留对不上。画、命中、预留
/// 读同一份布局。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RowActionLayout {
    pub(crate) widths: Vec<f32>,
    pub(crate) gap: f32,
    pub(crate) margin: f32,
}

impl RowActionLayout {
    /// 整列在表宽里占掉多少：按钮宽 + 按钮间缝 + 左右边距。
    pub(crate) fn reserve(&self) -> f32 {
        let n = self.widths.len();
        if n == 0 {
            return 0.0;
        }
        self.widths.iter().sum::<f32>() + (n as f32 - 1.0) * self.gap + 2.0 * self.margin
    }
}

pub(crate) const PV_ACTION_GAP: f32 = 6.0;
pub(crate) const PV_ACTION_MARGIN: f32 = 6.0;
pub(crate) const PV_ACTION_BUDGET_RATIO: f32 = 0.55;

/// 一格里行内操作按钮各占多宽、怎么排（按 `actions` 的顺序）。
///
/// 自然宽按标签字数算，但整列最多占表宽的 55%：从前没有上限，插件写几个长标签
/// 就把数据列挤成 40 px 一格，按钮本身还会从卡片左边伸出去 —— 数据看得见一半、
/// 按钮点得着一半。压窄之后文字由画那一侧按矩形省略，不会画到按钮外面。
///
/// 操作再多也不许用按钮宽下限把 55% 顶破：19 颗时旧的 `.max(20.0)` 就已经让整列
/// 超过 55%，几十颗时甚至超过整个表宽、数据列宽变负。这里只在「缝 + 边距还吃得下」
/// 时保留固定间距、按预算均分按钮宽；连缝和边距都超出预算时整条布局等比压缩，
/// 仍然把所有操作留在表格内，一颗都不悄悄丢。
pub(crate) fn pv_row_action_layout(labels: &[String], table_w: f32) -> RowActionLayout {
    if labels.is_empty() {
        return RowActionLayout {
            widths: Vec::new(),
            gap: 0.0,
            margin: 0.0,
        };
    }
    let n = labels.len() as f32;
    let natural: Vec<f32> = labels
        .iter()
        .map(|l| (l.chars().count() as f32 * 14.0 + 16.0).max(44.0))
        .collect();
    let budget = (table_w.max(0.0) * PV_ACTION_BUDGET_RATIO).max(0.0);
    let total = natural.iter().sum::<f32>() + (n - 1.0) * PV_ACTION_GAP + 2.0 * PV_ACTION_MARGIN;
    if total <= budget {
        return RowActionLayout {
            widths: natural,
            gap: PV_ACTION_GAP,
            margin: PV_ACTION_MARGIN,
        };
    }
    let widths_budget = budget - (n - 1.0) * PV_ACTION_GAP - 2.0 * PV_ACTION_MARGIN;
    if widths_budget > 0.0 {
        let unit = widths_budget / n;
        return RowActionLayout {
            widths: natural.iter().map(|w| w.min(unit)).collect(),
            gap: PV_ACTION_GAP,
            margin: PV_ACTION_MARGIN,
        };
    }
    let scale = if total > 0.0 {
        (budget / total).max(0.0)
    } else {
        0.0
    };
    RowActionLayout {
        widths: natural.iter().map(|w| w * scale).collect(),
        gap: PV_ACTION_GAP * scale,
        margin: PV_ACTION_MARGIN * scale,
    }
}

/// 操作列表头：「宿主在 `actions` 非空时追加操作列」是 `Widget::Table` 的契约（旧 WebView
/// 宿主的 `<th>操作</th>`），列数只按插件声明的那几列数据表头均分。原生重写只画了按钮、
/// 漏了这颗表头，定时任务面板只好把「操作」自行塞进 `headers` —— 它跟着数据列一起均分，
/// 于是「操作」悬在按钮左边的空列上。
pub(crate) const PV_ACTION_HEADER: &str = "操作";

/// 数据列宽：表头与数据格共用这一份（列数 = 插件声明的数据表头数）。
pub(crate) fn pv_data_col_w(column_w: f32, cols: usize) -> f32 {
    column_w.max(40.0) / cols.max(1) as f32
}

/// 操作列表头的矩形：落在右侧给行内按钮预留的那一栏里（左右各留 6 px）。
/// `has_actions` 为假时没有操作列，返回 `None`。
pub(crate) fn pv_action_header_rect(
    r: D2D_RECT_F,
    column_w: f32,
    has_actions: bool,
) -> Option<D2D_RECT_F> {
    if !has_actions {
        return None;
    }
    let left = r.left + column_w + 6.0;
    let width = (r.right - 6.0 - left).max(0.0);
    Some(rect(left, r.top + 4.0, width, 16.0))
}

/// 第 `i` 行的整行矩形（画图高亮与点击命中都从这里算，别各写一遍）。
pub(crate) fn pv_table_row_rect(r: &D2D_RECT_F, i: usize) -> D2D_RECT_F {
    rect(
        r.left,
        r.top + PV_TABLE_HEAD_H + i as f32 * PV_TABLE_ROW_H,
        r.right - r.left,
        PV_TABLE_ROW_H,
    )
}

/// 点一行之后这一组的选中 id。分组表格（`group` 非空）是单选：点谁就只留谁，
/// 再点同一行还是它；不分组的表是多选：再点同一行取消。顺序按点击先后 ——
/// `sel` 按钮拼 id 时要按这个顺序逗号连接。
pub(crate) fn apply_row_select(group: &str, current: &[String], id: &str) -> Vec<String> {
    if !group.is_empty() {
        return vec![id.to_string()];
    }
    let mut out: Vec<String> = current.to_vec();
    match out.iter().position(|x| x == id) {
        Some(i) => {
            out.remove(i);
        }
        None => out.push(id.to_string()),
    }
    out
}

/// `button.sel` 要点火的动作 id：按钮 id 直接拼上该分组选中的记录 id（无分隔符，
/// 多个用逗号 —— 这是插件侧 `on_action` 的契约，记账本 `del_42,43` 就是这么吃的）。
/// 没选中、或"一次只吃一条"的按钮选多了 ⇒ `Err(说明)`：宁可不发也不让插件把
/// `"1,2"` 念成空，那是"点了没反应"的老症状。
pub(crate) fn sel_action_id(
    button_id: &str,
    group: &str,
    plugin_sel: &HashMap<String, Vec<String>>,
) -> std::result::Result<String, String> {
    let ids = plugin_sel.get(group).cloned().unwrap_or_default();
    if ids.is_empty() {
        return Err("先在表格里点选一行，再按这颗按钮".to_string());
    }
    if ids.len() > 1 && button_id == "edit_" {
        return Err("「修改」一次只改一条：请先只选中一行".to_string());
    }
    Ok(format!("{button_id}{}", ids.join(",")))
}

/// 把声明式视图排成一条条操作（内容区宽度，纵向堆叠）。
/// `sel` 是各分组当前的选中行 id（只用来把选中态带到画法上；布局与它无关，
/// 所以量内容高度时传空表就行）。
pub(crate) fn plugin_view_ops(
    view: &focusflow_core::ui_model::PluginView,
    area: D2D_RECT_F,
    offset: f32,
    plugin_sel: &HashMap<String, Vec<String>>,
) -> Vec<POp> {
    widgets_ops(&view.widgets, area, offset, plugin_sel)
}

/// 直接排一棵控件树（弹窗正文里嵌的那份 `ModalForm.widgets` 也走这里）。
/// 外边距、起始高度、行距与 `plugin_view_ops` 完全同一份，画与命中才共用同一套矩形。
pub(crate) fn widgets_ops(
    widgets: &[focusflow_core::ui_model::Widget],
    area: D2D_RECT_F,
    offset: f32,
    plugin_sel: &HashMap<String, Vec<String>>,
) -> Vec<POp> {
    let mut ops = Vec::new();
    let x = area.left + 16.0;
    let w = (area.right - area.left) - 32.0;
    let mut y = area.top + 12.0 - offset;
    walk_widgets(widgets, x, w, &mut y, &mut ops, plugin_sel);
    ops
}

/// 整列排一串控件（纵向堆叠，逐个交给 `emit`）。
fn walk_widgets(
    widgets: &[focusflow_core::ui_model::Widget],
    x: f32,
    w: f32,
    y: &mut f32,
    ops: &mut Vec<POp>,
    plugin_sel: &HashMap<String, Vec<String>>,
) {
    for widget in widgets {
        emit(widget, x, w, y, ops, plugin_sel, false);
    }
}

/// 排一个控件。整列与 `row` 里共用这一份：横排时调用方把宽度缩到这一格的自然宽，
/// 于是画与命中仍然读同一份矩形（`POp` 的 `rect` 是两边唯一的尺子）。
pub(crate) fn emit(
    widget: &Widget,
    x: f32,
    w: f32,
    y: &mut f32,
    ops: &mut Vec<POp>,
    plugin_sel: &HashMap<String, Vec<String>>,
    in_row: bool,
) {
    match widget {
        Widget::Heading(t) => {
            ops.push(POp::Heading {
                rect: rect(x, *y, w, 24.0),
                text: t.clone(),
            });
            *y += 30.0;
        }
        Widget::Label(t) => {
            ops.push(POp::Label {
                rect: rect(x, *y, w, 20.0),
                text: t.clone(),
            });
            *y += 22.0;
        }
        Widget::KeyValue(k, v) => {
            ops.push(POp::Kv {
                rect: rect(x, *y, w, 20.0),
                key: k.clone(),
                value: v.clone(),
            });
            *y += 22.0;
        }
        Widget::Separator => {
            ops.push(POp::Sep {
                rect: rect(x, *y + 8.0, w, 1.0),
            });
            *y += 18.0;
        }
        Widget::TextArea(t) => {
            let lines = t.lines().count().clamp(1, PV_TEXTAREA_MAX_LINES) as f32;
            ops.push(POp::Body {
                rect: rect(x, *y, w, lines * 18.0),
                text: t.clone(),
            });
            *y += lines * 18.0 + 8.0;
        }
        Widget::TextInput {
            field,
            label,
            value,
        } => {
            let label_w = if in_row {
                PV_ROW_LABEL_W
            } else {
                PV_FIELD_LABEL_W
            };
            ops.push(POp::Field {
                rect: rect(x, *y, w, 26.0),
                label: label.clone(),
                value: value.clone(),
                field: field.clone(),
                label_w,
            });
            *y += 30.0;
        }
        Widget::Select {
            field,
            label,
            value,
            options,
            ..
        } => {
            let label_w = if in_row {
                PV_ROW_LABEL_W
            } else {
                PV_FIELD_LABEL_W
            };
            ops.push(POp::Select {
                rect: rect(x, *y, w, 26.0),
                label: label.clone(),
                value: value.clone(),
                field: field.clone(),
                options: options.clone(),
                label_w,
            });
            *y += 30.0;
        }
        Widget::Button {
            id,
            text,
            disabled,
            modal,
            sel,
            group,
        } => {
            let bw = pv_button_width(text, w);
            ops.push(POp::Button {
                rect: rect(x, *y, bw, 30.0),
                text: text.clone(),
                id: id.clone(),
                disabled: *disabled,
                modal: modal.clone(),
                sel: *sel,
                group: group.clone(),
            });
            *y += 38.0;
        }
        Widget::Table {
            headers,
            rows,
            ids,
            actions,
            group,
            onselect,
            ..
        } => {
            let shown: Vec<Vec<String>> = rows.iter().take(PV_TABLE_MAX_ROWS).cloned().collect();
            // `ids` 的契约是"与 rows 平行"（见 `POp::Table` 那一句），而命中测试按
            // `ids.len()` 一路往下摆行矩形 ⇒ 从前只截 rows、ids 整份交回，表格下方
            // 那片空白和排在后面的按钮就被读成"选了第 7、8… 行"：写回一个屏上没有的
            // id（`onselect` 还会让插件按它刷新），并把那次点击吞掉。
            // 展示型表格（汉字/Edge/番茄钟）rows 非空而 ids 为空，行必须照样全画；
            // 所以只把 ids 截到实际画出的行数，不能反向按 ids 长度裁掉行。
            let shown_ids: Vec<String> = ids.iter().take(shown.len()).cloned().collect();
            let h = PV_TABLE_HEAD_H + shown.len() as f32 * PV_TABLE_ROW_H;
            // 有行内操作时，右侧留出按钮列，数据列相应收窄
            let mut buttons: Vec<(D2D_RECT_F, String, String)> = Vec::new();
            let mut reserve = 0.0f32;
            // 只有真的能拼出至少一颗按钮（有 id 且对应行确实画出来）时才需要操作列。
            // 旧 WebView 宿主同样是 `ids.length && actions.length` 才追加操作列；若只看
            // `actions`，展示型表（ids 为空）也会被白留一条空列，数据列跟着被压窄。
            let has_row_actions = !actions.is_empty()
                && shown
                    .iter()
                    .enumerate()
                    .any(|(ri, _)| shown_ids.get(ri).is_some_and(|s| !s.is_empty()));
            if has_row_actions {
                let labels: Vec<String> = actions.iter().map(|(_, l)| l.clone()).collect();
                let layout = pv_row_action_layout(&labels, w);
                let widths = &layout.widths;
                reserve = layout.reserve();
                for (ri, _) in shown.iter().enumerate() {
                    // 这一行没有 id 就没有可拼接的动作 id：不许产出一颗只带前缀
                    // （如 `del:`）的按钮，否则点了会发送一条没有目标的动作。
                    let Some(rid) = shown_ids.get(ri).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let mut bx = x + w - layout.margin;
                    for (k, (prefix, label)) in actions.iter().enumerate().rev() {
                        let bw = widths[k];
                        bx -= bw;
                        let by = *y + PV_TABLE_HEAD_H + ri as f32 * PV_TABLE_ROW_H + 1.0;
                        buttons.push((
                            rect(bx, by, bw, 22.0),
                            format!("{prefix}{rid}"),
                            label.clone(),
                        ));
                        bx -= layout.gap;
                    }
                }
            }
            ops.push(POp::Table {
                rect: rect(x, *y, w, h),
                headers: headers.clone(),
                rows: shown,
                buttons,
                column_w: w - reserve,
                ids: shown_ids,
                group: group.clone(),
                onselect: onselect.clone(),
                sel: plugin_sel.get(group.as_str()).cloned().unwrap_or_default(),
            });
            *y += h + 6.0;
            // 真超过上限时把"少画了几行"写在表下面：悄悄少画等于让用户以为表里就这么多，
            // 而插件那边 `total`/行数说的又是另一个数。内置那几张表都在上限以内，
            // 这一句是给第三方长表兜底的（要翻页请改用 pager）。
            if rows.len() > PV_TABLE_MAX_ROWS {
                ops.push(POp::Label {
                    rect: rect(x, *y, w, 18.0),
                    text: table_truncated_note(rows.len()),
                });
                *y += 22.0;
            }
        }
        Widget::Pager {
            page,
            pages,
            total,
            prev_id,
            next_id,
        } => {
            // 分页条 = 一句读数 + 两颗按钮。从前只画了那句读数、把 `prev`/`next`
            // 直接丢掉：协议带着两个动作 id，屏上却一颗都点不到（记账本翻不了页，
            // 每页只能看到开头那几行）。到首页/末页时按钮画成禁用，点了不发动作 ——
            // 交给插件去夹也行，但"点了没反应"与"这一头已经没有下一页"是两件事。
            ops.push(POp::Label {
                rect: rect(x, *y + 5.0, PV_PAGER_LABEL_W, 18.0),
                text: format!("第 {page} / {pages} 页 · 共 {total} 条"),
            });
            let mut bx = x + PV_PAGER_LABEL_W + PV_ROW_GAP;
            let at_start = *page <= 1;
            let at_end = *page >= *pages;
            for (id, label, disabled) in
                [(prev_id, "上一页", at_start), (next_id, "下一页", at_end)]
            {
                if id.is_empty() {
                    continue;
                }
                ops.push(POp::Button {
                    rect: rect(bx, *y, PV_PAGER_BTN_W, 28.0),
                    text: label.to_string(),
                    id: id.clone(),
                    disabled,
                    modal: None,
                    sel: false,
                    group: String::new(),
                });
                bx += PV_PAGER_BTN_W + 8.0;
            }
            *y += 34.0;
        }
        Widget::Chart {
            kind,
            labels,
            points,
        } => {
            ops.push(POp::Chart {
                rect: rect(x, *y, w, PV_CHART_H),
                kind: kind.clone(),
                labels: labels.clone(),
                points: points.clone(),
            });
            *y += PV_CHART_H + 8.0;
        }
        Widget::StatCards { cards } => {
            // 空清单不占一行（不画一块没有内容的留白）。
            if !cards.is_empty() {
                let h = stat_cards_height(w, cards.len());
                ops.push(POp::StatCards {
                    rect: rect(x, *y, w, h),
                    cards: cards.clone(),
                });
                *y += h + 8.0;
            }
        }
        Widget::Heatmap(grid) => {
            ops.push(POp::Heatmap {
                rect: rect(x, *y, w, PV_HEATMAP_H),
                grid: grid.clone(),
            });
            *y += PV_HEATMAP_H + 8.0;
        }
        Widget::Row { children } => {
            // 横排：按每个子控件的自然宽度从左往右摆，放不下就换行。
            // 从前这里是"先按纵向堆"—— 作者写的一整排按钮与筛选框于是各占一行：
            // 记账本那 8 颗操作按钮排成了八个单行，查询栏的五格也各占一行。
            let mut cx = x;
            let mut line_top = *y;
            let mut line_h = 0.0f32;
            for child in children {
                let cw = row_child_width(child, w);
                if cx > x + 0.01 && cx + cw > x + w + 0.01 {
                    *y = line_top + line_h + PV_ROW_GAP;
                    cx = x;
                    line_top = *y;
                    line_h = 0.0;
                }
                let mut cy = line_top;
                emit(child, cx, cw, &mut cy, ops, plugin_sel, true);
                line_h = line_h.max(cy - line_top);
                cx += cw + PV_ROW_GAP;
            }
            *y = line_top + line_h + PV_ROW_GAP;
        }
        Widget::ModalForm { .. } => {
            // 弹窗不再按普通控件排在正文里：`draw_plugin_modal` 把它画成整屏遮罩上
            // 的一张卡片（点在按钮上会设 `pv_modal`，插件自己 `open=true` 的直接开）。
            // 留出 0 高度，正文不会因为它多一块空白。
        }
    }
}

/// 横排时一个子控件占多宽：按钮按文字量、输入框/下拉按值框那套固定几何，
/// 其余（标题/表格/图/嵌套 row）要整行 —— 它们本来就没有"半行"这一档画法。
pub(crate) fn row_child_width(widget: &Widget, avail: f32) -> f32 {
    match widget {
        Widget::Button { text, .. } => pv_button_width(text, avail),
        Widget::TextInput { .. } | Widget::Select { .. } => PV_ROW_FIELD_W.min(avail),
        _ => avail,
    }
}

/// 插件视图标题那一格：从「返回」右边到卡片右边再留 16。
///
/// 标题与插件名都是插件写的，而这块 UI 不按矩形裁切（`DrawText` 不按矩形裁）——
/// 从前那格写死 420 宽、文本原样画出去，长标题会画到卡片右边甚至窗口外。
pub(crate) fn plugin_view_title_rect(card: D2D_RECT_F, back: D2D_RECT_F) -> D2D_RECT_F {
    let left = back.right + 12.0;
    let right = card.right - 16.0;
    rect(left, card.top + 14.0, (right - left).max(0.0), 20.0)
}

/// 值框几何：标签列宽由调用方给（纵排 146 / 横排紧凑 70），剩余宽度夹到上限。
/// 画、命中、行内 EDIT、下拉菜单锚点全读这一份。
pub(crate) fn pv_field_value_rect_w(r: D2D_RECT_F, label_w: f32) -> D2D_RECT_F {
    let w = ((r.right - r.left) - label_w).clamp(40.0, PV_FIELD_VALUE_W);
    rect(r.left + label_w, r.top, w, 24.0)
}

/// 下拉值框（带标签列宽）。
pub(crate) fn select_value_rect_w(r: D2D_RECT_F, label_w: f32) -> D2D_RECT_F {
    pv_field_value_rect_w(r, label_w)
}

/// 行内 EDIT 相对宿主画的那一格往里缩多少。
///
/// EDIT 控件本身没有边框（`WS_CHILD | ES_AUTOHSCROLL`），铺满整格会把宿主画的
/// 主色描边连四个圆角一起盖掉：浅色主题下白底压白底，那一格看起来像"点一下就没了"。
/// 缩两格，边框与圆角留在外面，输入框始终看得出是个输入框。
pub(crate) const PV_FIELD_EDIT_INSET: f32 = 2.0;

pub(crate) const SELECT_ITEM_H: f32 = 24.0;
pub(crate) const SELECT_MAX_VISIBLE: usize = 10;

/// 下拉菜单的位置与每一项的矩形（画和命中都用这一份）。
///
/// 返回 `(菜单, 可见项矩形, 起始下标)`：选项多于 [`SELECT_MAX_VISIBLE`] 时只画一屏，
/// `scroll` 决定从第几项开始；下面放不下就翻到值框上面。
pub(crate) fn select_menu_geom(
    anchor: D2D_RECT_F,
    n: usize,
    scroll: usize,
    w: f32,
    h: f32,
) -> (D2D_RECT_F, Vec<D2D_RECT_F>, usize) {
    let mw = (anchor.right - anchor.left).max(200.0);
    let visible = n.clamp(1, SELECT_MAX_VISIBLE);
    let mh = visible as f32 * SELECT_ITEM_H + 8.0;
    let mut x = anchor.left;
    if x + mw > w - 8.0 {
        x = (w - 8.0 - mw).max(8.0);
    }
    let mut y = anchor.bottom + 2.0;
    if y + mh > h - 8.0 {
        y = (anchor.top - 2.0 - mh).max(8.0);
    }
    let menu = rect(x, y, mw, mh);
    let start = scroll.min(n.saturating_sub(visible));
    let mut items = Vec::new();
    for i in 0..visible {
        if start + i >= n {
            break;
        }
        items.push(rect(
            menu.left + 4.0,
            menu.top + 4.0 + i as f32 * SELECT_ITEM_H,
            mw - 8.0,
            SELECT_ITEM_H,
        ));
    }
    (menu, items, start)
}

/// 下拉菜单里那一句空态：没有可选项时不能只画一块空卡片。
///
/// `Widget::Select` 的 `options` 来自插件（可能查空了），空菜单在屏上只是一块 32px
/// 的小白卡——与「点了没反应 / 控件坏了」分不开。与图表空数据写「暂无数据」同一条。
pub(crate) fn empty_select_note(options: usize) -> Option<&'static str> {
    (options == 0).then_some("没有可选项")
}

/// 下拉框收起时该显示的文字：拿当前 `value` 去 `options` 里查它自己的 `label`。
///
/// `value` 是稳定的 ASCII 键（`today` / `all` / 分类 id），中文是 `options` 里的标签。
/// 从前值框直接画 `value`：下拉里明明是「今日 / 全部」，收起后却露出 `all`，
/// 用户看到的是一个自己没选过的英文词。查不到（视图换了一拍、选项被删）才退回原值，
/// 不空着也不猜。弹窗字段（`FormField.options`）与内置页下拉共用这一个口径。
pub(crate) fn select_label<'a>(value: &'a str, options: &'a [(String, String)]) -> &'a str {
    options
        .iter()
        .find(|(v, _)| v == value)
        .map(|(_, label)| label.as_str())
        .unwrap_or(value)
}

/// 这个下拉菜单归不归当前页面：`PvSelect.plugin` 存的是页面的稳定 id，
/// 而 `draw_screen` 手里还拿着展示标题（「记账本」而不是 `accounting`）。
/// 画菜单用 id 判断，标题只给标题条用 —— 拿标题来比，菜单就永远画不出来。
pub(crate) fn select_menu_owner<'a>(
    pv_select: Option<&'a PvSelect>,
    page_id: &str,
) -> Option<&'a PvSelect> {
    pv_select.filter(|s| s.plugin == page_id)
}
