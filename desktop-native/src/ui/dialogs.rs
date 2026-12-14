//! 模态弹窗：插件 modal_form 的只读视图、几何与命中测试，以及两个确认框的框体几何。
//!
//! O1.1 从 main.rs 纯搬出、不改逻辑。画（ui/views 与 main.rs）与命中（ui/wndproc.rs）
//! 读同一份表达式，这正是拆出来的理由：两处各写一遍就会出现「看得见、点不中」。
use crate::*;

/// 一个 `modal_form` 的只读视图（借用插件视图里的字段，不复制）。
pub(crate) struct ModalRef<'a> {
    pub(crate) id: &'a str,
    pub(crate) title: &'a str,
    pub(crate) submit: &'a str,
    pub(crate) submit_text: &'a str,
    pub(crate) cancel: &'a str,
    pub(crate) content: &'a str,
    pub(crate) open: bool,
    pub(crate) fields: &'a [focusflow_core::ui_model::FormField],
    pub(crate) buttons: &'a [(String, String)],
    /// 弹窗主体内嵌控件（表格/按钮等，画在正文与字段之后）。
    pub(crate) widgets: &'a [focusflow_core::ui_model::Widget],
}

pub(crate) fn modal_from_widget(w: &focusflow_core::ui_model::Widget) -> Option<ModalRef<'_>> {
    use focusflow_core::ui_model::Widget;
    match w {
        Widget::ModalForm {
            id,
            title,
            submit,
            submit_text,
            cancel,
            content,
            open,
            fields,
            buttons,
            widgets,
            ..
        } => Some(ModalRef {
            id,
            title,
            submit,
            submit_text,
            cancel,
            content,
            open: *open,
            fields,
            buttons,
            widgets,
        }),
        _ => None,
    }
}

/// 当前该显示哪个弹窗：本地点开的优先，其次插件自己 `open=true` 的第一个。
pub(crate) fn find_modal<'a>(
    view: &'a focusflow_core::ui_model::PluginView,
    local: Option<&str>,
) -> Option<ModalRef<'a>> {
    let mut first_open = None;
    for w in &view.widgets {
        let Some(m) = modal_from_widget(w) else {
            continue;
        };
        if local == Some(m.id) {
            return Some(m);
        }
        if m.open && first_open.is_none() {
            first_open = Some(m);
        }
    }
    first_open
}

pub(crate) struct ModalGeom {
    pub(crate) dialog: D2D_RECT_F,
    pub(crate) close: D2D_RECT_F,
    pub(crate) content: Option<D2D_RECT_F>,
    /// 每个字段一行（label 在左，值框用 [`modal_field_box`]）。
    pub(crate) fields: Vec<D2D_RECT_F>,
    /// 字段多到装不下时，最后那一行的说明（还有几项没显示）。
    pub(crate) fields_note: Option<(D2D_RECT_F, String)>,
    /// 底部自定义按钮：(矩形, 文字)。
    pub(crate) buttons: Vec<(D2D_RECT_F, String)>,
    pub(crate) submit: D2D_RECT_F,
    pub(crate) cancel: D2D_RECT_F,
    /// 内嵌控件区（正文/字段之下、底部按钮之上）；空 = 这个弹窗没有内嵌控件。
    pub(crate) widgets: Option<D2D_RECT_F>,
    /// 内嵌控件内容高于可见区时，滚轮最多能滚多少。
    pub(crate) widgets_scroll_max: f32,
}

pub(crate) fn modal_field_box(row: D2D_RECT_F) -> D2D_RECT_F {
    let width = (row.right - row.left - 146.0).min(300.0);
    rect(row.left + 146.0, row.top + 3.0, width, 26.0)
}

/// 弹窗正文一行的高度，以及卡片里除正文外那几块的固定高度：几何与行数上限共用。
/// （`modal_geom` 的 `58 + content_h + fields + buttons + 52` 与这张表同源。）
pub(crate) const MODAL_LINE_H: f32 = 18.0;
pub(crate) const MODAL_HEAD_H: f32 = 58.0;
pub(crate) const MODAL_CONTENT_GAP_H: f32 = 10.0;
pub(crate) const MODAL_FIELDS_ROW_H: f32 = 38.0;
pub(crate) const MODAL_BUTTONS_H: f32 = 36.0;
pub(crate) const MODAL_BOTTOM_H: f32 = 52.0;
/// 弹窗高度最多到 `窗口高 - 这个边距`。
pub(crate) const MODAL_WINDOW_MARGIN: f32 = 60.0;

/// 弹窗正文最多排几行：以**窗口放得下**为准，而不是一个写死的 8。
/// 分类明细那种"行越多越说明记得多"的内容，写死上限会把后半截直接藏掉
/// （从前是画出去压按钮，修完绘制溢出之后也不能换成"只显示前 8 行"）。
pub(crate) fn modal_content_cap(m: &ModalRef<'_>, h: f32) -> usize {
    let fields_h = m.fields.len() as f32 * MODAL_FIELDS_ROW_H;
    let buttons_h = if m.buttons.is_empty() {
        0.0
    } else {
        MODAL_BUTTONS_H
    };
    let fixed = MODAL_HEAD_H + MODAL_CONTENT_GAP_H + fields_h + buttons_h + MODAL_BOTTOM_H;
    let avail = (h - MODAL_WINDOW_MARGIN) - fixed;
    (avail / MODAL_LINE_H).floor().max(1.0) as usize
}

/// 滚动文本区最多画几行：与弹窗正文同一套口径（高度与绘制读同一个常量）。
pub(crate) const PV_TEXTAREA_MAX_LINES: usize = 5;

/// 多行动态文本实际要排出来的那几行。行数一旦超过 `max`，最后一行让给
/// 「还有几行没显示」—— 悄悄少画等于让用户以为内容就这么多，而分类明细恰好
/// 是"越多行越说明本月记得多"的那一类内容。
pub(crate) fn capped_lines(content: &str, max: usize) -> Vec<String> {
    let all: Vec<&str> = content.lines().collect();
    let max = max.max(1);
    if all.len() <= max {
        return all.into_iter().map(str::to_string).collect();
    }
    let kept = max - 1;
    let mut out: Vec<String> = all[..kept].iter().map(|s| s.to_string()).collect();
    out.push(format!("…（还有 {} 行没显示）", all.len() - kept));
    out
}

pub(crate) fn modal_geom(m: &ModalRef<'_>, w: f32, h: f32) -> ModalGeom {
    let pad = 20.0;
    let has_widgets = !m.widgets.is_empty();
    // 带内嵌控件的弹窗（分类管理那两张表）要宽一些：560 放不下两列表格。
    let dw = if has_widgets {
        (w - 64.0).clamp(380.0, 760.0)
    } else {
        (w - 64.0).clamp(380.0, 560.0)
    };
    let lines = if m.content.is_empty() {
        0
    } else {
        m.content.lines().count().min(modal_content_cap(m, h))
    };
    let content_h = if lines == 0 {
        0.0
    } else {
        lines as f32 * MODAL_LINE_H + MODAL_CONTENT_GAP_H
    };
    let fields_h = m.fields.len() as f32 * MODAL_FIELDS_ROW_H;
    let buttons_h = if m.buttons.is_empty() {
        0.0
    } else {
        MODAL_BUTTONS_H
    };
    // 内嵌控件的高度实测：与正文共用同一套 widgets_ops，画出来多高就留多高。
    let widgets_h = if has_widgets {
        let area = rect(0.0, 0.0, dw - pad * 2.0, 0.0);
        let ops = widgets_ops(m.widgets, area, 0.0, &std::collections::HashMap::new());
        let bottom = ops
            .iter()
            .map(|op| op.bounds().bottom)
            .fold(0.0f32, f32::max);
        bottom.max(0.0) + 4.0
    } else {
        0.0
    };
    let dh = (MODAL_HEAD_H + content_h + fields_h + buttons_h + widgets_h + MODAL_BOTTOM_H)
        .min(h - MODAL_WINDOW_MARGIN);
    let left = (w - dw) / 2.0;
    let top = ((h - dh) / 2.0).max(30.0);
    let dialog = rect(left, top, dw, dh);
    let close = rect(dialog.right - pad - 24.0, dialog.top + 14.0, 24.0, 24.0);
    let content = if lines == 0 {
        None
    } else {
        Some(rect(
            dialog.left + pad,
            dialog.top + 52.0,
            dw - pad * 2.0,
            lines as f32 * MODAL_LINE_H,
        ))
    };
    let mut y = dialog.top + 52.0 + content_h;
    // 字段是插件给的、数量没有上限，而 `dh` 被窗口高度夹住：从前照着
    // `m.fields.len()` 一路往下排，多出来的行画到「取消/确定」底下、再画到卡片外面。
    // 装得下几行就画几行，最后一行让给「还有 N 项没显示」——与正文 `capped_lines`
    // 同一套口径：可以少画，不许悄悄少画。
    let bottom_row_top = dialog.bottom - 48.0;
    let room = ((bottom_row_top - y) / MODAL_FIELDS_ROW_H).floor().max(0.0) as usize;
    let (shown, hidden) = if m.fields.len() <= room {
        (m.fields.len(), 0)
    } else {
        // 一行都放不下时连说明也没有落脚处：这时没有"说了也看得见"的选项。
        let keep = room.saturating_sub(1);
        (keep, m.fields.len() - keep)
    };
    let mut fields = Vec::new();
    for _ in 0..shown {
        fields.push(rect(dialog.left + pad, y, dw - pad * 2.0, 32.0));
        y += MODAL_FIELDS_ROW_H;
    }
    let fields_note = if hidden == 0 || shown == 0 {
        // 一行都放不下时连说明也没有落脚处（写在动作行上等于盖住按钮）：
        // 这一档只剩"窗口太矮"，不是字段太多。
        None
    } else {
        Some((
            rect(dialog.left + pad, y, dw - pad * 2.0, 30.0),
            format!("…（还有 {hidden} 项没显示）"),
        ))
    };
    // 内嵌控件区：字段之后到底部按钮行上面（留 8px 缝）。内容超高时靠滚轮滚。
    let widgets = if has_widgets {
        let bottom_limit = dialog.bottom - 48.0 - 8.0;
        Some(rect(
            dialog.left + pad,
            y,
            dw - pad * 2.0,
            (bottom_limit - y).max(0.0),
        ))
    } else {
        None
    };
    let widgets_scroll_max = match widgets {
        Some(area) => (widgets_h - (area.bottom - area.top)).max(0.0),
        None => 0.0,
    };
    let submit = rect(dialog.right - pad - 88.0, dialog.bottom - 48.0, 88.0, 28.0);
    let cancel = rect(submit.left - 8.0 - 72.0, dialog.bottom - 48.0, 72.0, 28.0);
    // 自定义按钮排在左半边。右边是「取消 / 确定」，而命中先问它们：伸过去的那一颗
    // 画得出来却永远点不到（按下去归了取消/确定）。宽度先按剩余空间均分，再夹自然宽；
    // 文字那一侧已经逐格夹过，被压窄也不会画到按钮外面。
    let start = dialog.left + pad;
    let row_right = if m.cancel.is_empty() {
        submit.left
    } else {
        cancel.left
    } - 8.0;
    let n = m.buttons.len() as f32;
    let gap = 8.0;
    let unit = if n > 0.0 {
        ((row_right - start - gap * (n - 1.0)) / n).max(28.0)
    } else {
        0.0
    };
    let mut buttons = Vec::new();
    let mut bx = start;
    for (_, label) in m.buttons {
        let natural = (label.chars().count() as f32 * 14.0 + 20.0).max(64.0);
        let bw = natural.min(unit).max(28.0);
        buttons.push((rect(bx, dialog.bottom - 48.0, bw, 28.0), label.clone()));
        bx += bw + gap;
    }
    ModalGeom {
        dialog,
        close,
        content,
        fields,
        fields_note,
        buttons,
        submit,
        cancel,
        widgets,
        widgets_scroll_max,
    }
}

pub(crate) enum ModalHit {
    Close,
    Submit,
    Cancel,
    Field(usize),
    Button(usize),
}

pub(crate) fn modal_hit(m: &ModalRef<'_>, g: &ModalGeom, x: f32, y: f32) -> Option<ModalHit> {
    if hit(g.close, x, y) {
        return Some(ModalHit::Close);
    }
    if hit(g.submit, x, y) {
        return Some(ModalHit::Submit);
    }
    if !m.cancel.is_empty() && hit(g.cancel, x, y) {
        return Some(ModalHit::Cancel);
    }
    for (i, (br, _)) in g.buttons.iter().enumerate() {
        if hit(*br, x, y) {
            return Some(ModalHit::Button(i));
        }
    }
    for (i, row) in g.fields.iter().enumerate() {
        if hit(modal_field_box(*row), x, y) {
            return Some(ModalHit::Field(i));
        }
    }
    None
}
/// 「清理 30 天前」的确认框：框体 + 两颗按钮（左起：取消 / 清理）。
///
/// 左边那颗是**默认结局**：遮罩、Esc、切页都走取消，只有显式点右边才真的删。
/// 与卸载确认同一条道理 —— 不可撤销那一档不该由"手一抖"完成。
pub(crate) fn cleanup_prompt_geometry(w: f32, h: f32) -> (D2D_RECT_F, [D2D_RECT_F; 2]) {
    let width = 460.0;
    let height = 170.0;
    let box_ = rect((w - width) / 2.0, (h - height) / 2.0, width, height);
    let bw = 132.0;
    let gap = 12.0;
    let left = box_.left + (width - (bw * 2.0 + gap)) / 2.0;
    let y = box_.bottom - 16.0 - 28.0;
    let buttons = [rect(left, y, bw, 28.0), rect(left + bw + gap, y, bw, 28.0)];
    (box_, buttons)
}

/// 确认框里这一下点的是不是"真的清理"那颗。框外、框内空白、取消都返回 false。
pub(crate) fn cleanup_choice_at(
    _dialog: D2D_RECT_F,
    buttons: [D2D_RECT_F; 2],
    x: f32,
    y: f32,
) -> bool {
    hit(buttons[1], x, y)
}
