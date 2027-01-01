//! 内置页面的绘制（原「插件页」那一格，O1.1 从 `main.rs` 拆出）。
//!
//! 两档：内置页清单（每页一行）与某一页的视图（`ui_model::View` 的渲染）。
use crate::ui::theme::with_alpha;
use crate::ui::widgets::{
    chart_label_at, chart_label_index, chart_label_rect, heatmap_cell_at, heatmap_cell_rect,
    heatmap_geom, line_grid_y, line_point_x, line_point_y, line_tick_value, plot_width,
    plugin_bar_plot, rect, stat_card_rects, thousands, PV_HEAT_PAD_X, PV_HEAT_SWATCH,
    PV_HEAT_SWATCH_GAP, PV_HEAT_WEEKDAY_W,
};
use crate::{
    builtin_page_actions, builtin_page_rect, cleanup_prompt_geometry, clip_text_lines,
    content_card, content_top, draw_vscroll, empty_select_note, modal_content_cap, modal_field_box,
    modal_geom, note_tooltip, plugin_chart_plan, plugin_content_clip, plugin_scroll_visible,
    plugin_view_ops, plugin_view_title_rect, pv_action_header_rect, pv_data_col_w,
    pv_field_value_rect_w, pv_table_row_rect, select_label, select_menu_geom, select_value_rect_w,
    widgets_ops, ModalRef, POp, PvSelect, ViewState, P, PV_ACTION_HEADER, PV_TABLE_HEAD_H,
    PV_TEXTAREA_MAX_LINES, R_CARD, R_CONTROL, R_MICRO, R_MODAL, V_PLUGINS,
};
use focusflow_core::ui_model::{HeatGrid, StatCard};
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

/// 「内置页面」那一页：每个内置页一行，点开各自的原生页面。
///
/// 插件运行时拆掉（P5）之后这里只剩这一件事：清单、安装、授权、详情、卸载都没有了，
/// 页面本身在 core 的 `panels::Registry` 里注册，这一页只负责把它们列出来。
pub(crate) fn draw_plugins(
    p: &P<'_>,
    w: f32,
    h: f32,
    pages: &[focusflow_core::panels::PanelEntry],
    // 指针压着的那一行（`Ctl::PluginPage` 的行号）；画与命中读同一个数。
    hover: Option<usize>,
) {
    let card = content_card(w, h, content_top(V_PLUGINS));
    p.card(card, R_CARD);
    p.text(
        "内置页面",
        rect(card.left + 16.0, card.top + 12.0, 120.0, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            "这些页面是程序本身的一部分；点行打开，右侧 置顶 / 上移 / 下移 可调整顺序（会记住）。",
            &p.fmt.caption,
            card.right - card.left - 32.0,
        ),
        rect(
            card.left + 16.0,
            card.top + 38.0,
            card.right - card.left - 32.0,
            18.0,
        ),
        &p.fmt.caption,
        &p.br.muted,
    );
    let top = content_top(V_PLUGINS) + 44.0;
    for (i, entry) in pages.iter().enumerate() {
        let r = builtin_page_rect(w, top, i);
        p.round(r, R_CONTROL, &p.br.header, Some(&p.br.border));
        if hover == Some(i) {
            // 悬停与表格行带同一档（主色淡底 + 主色描边）：行矩形就是 `builtin_page_rect`
            // 那一格 —— 画、命中、点击三处读的是同一个函数。
            p.round(r, R_CONTROL, &p.br.accent_soft, Some(&p.br.accent));
        }
        let actions = builtin_page_actions(w, top, i);
        let title_w = (actions.pin.left - (r.left + 12.0) - 8.0).max(0.0);
        p.text(
            &p.clip(entry.title, &p.fmt.body, title_w),
            rect(r.left + 12.0, r.top + 11.0, title_w, 20.0),
            &p.fmt.body,
            &p.br.fg,
        );
        // 排序按钮：首行的「置顶/上移」、末行的「下移」画成禁用态，点它们不生效。
        let last = i + 1 == pages.len();
        for (br, label, enabled) in [
            (actions.pin, "置顶", i > 0),
            (actions.up, "上移", i > 0),
            (actions.down, "下移", !last),
        ] {
            let (bg, fg) = if enabled {
                (&p.br.header, &p.br.fg)
            } else {
                (&p.br.grid, &p.br.muted)
            };
            p.round(br, R_CONTROL, bg, Some(&p.br.border));
            p.text(label, br, &p.fmt.center_small, fg);
        }
        p.text(
            "打开",
            rect(r.right - 60.0, r.top + 11.0, 48.0, 20.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
}

/// 画插件视图；返回"返回"按钮的矩形（点击时用同一份几何）。
#[allow(clippy::too_many_arguments)] // 画这一页就是这么多读数，拆开只是换个地方排
pub(crate) fn draw_plugin_view(
    p: &P<'_>,
    w: f32,
    h: f32,
    name: &str,
    view: &focusflow_core::ui_model::PluginView,
    scroll: i32,
    plugin_sel: &HashMap<String, Vec<String>>,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) -> D2D_RECT_F {
    draw_panel_view(p, w, h, name, view, scroll, plugin_sel, vs, tip, true)
}

/// 画主界面顶部的一级统计页（汉字统计）：与内置页面共用同一套控件排版、裁剪、
/// 滚动条与图表画法，但它是主页面，没有「← 返回」，标题从卡片左边起。
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_top_panel_view(
    p: &P<'_>,
    w: f32,
    h: f32,
    name: &str,
    view: &focusflow_core::ui_model::PluginView,
    scroll: i32,
    plugin_sel: &HashMap<String, Vec<String>>,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    let _ = draw_panel_view(p, w, h, name, view, scroll, plugin_sel, vs, tip, false);
}

#[allow(clippy::too_many_arguments)]
fn draw_panel_view(
    p: &P<'_>,
    w: f32,
    h: f32,
    name: &str,
    view: &focusflow_core::ui_model::PluginView,
    scroll: i32,
    plugin_sel: &HashMap<String, Vec<String>>,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
    with_back: bool,
) -> D2D_RECT_F {
    let card = content_card(w, h, content_top(V_PLUGINS));
    p.card(card, R_CARD);

    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
    if with_back {
        p.round(back, R_CONTROL, &p.br.header, Some(&p.br.border));
        if vs.pv_hover.is_some_and(|h| h.rect == back) {
            p.round(back, R_CONTROL, &p.br.hover, None);
        }
        p.text("← 返回", back, &p.fmt.center_small, &p.br.fg);
    }

    let title = if view.title.is_empty() || view.title == name {
        name.to_string()
    } else {
        format!("{name} · {}", view.title)
    };
    // 标题与插件名都是插件写的，而这块 UI 不按矩形裁切：从前写死 420 宽、文本原样
    // 画出去，长标题会越到卡片右边（甚至窗口外）。按卡片剩下的那一格夹。
    let title_rect = if with_back {
        plugin_view_title_rect(card, back)
    } else {
        rect(
            card.left + 16.0,
            card.top + 12.0,
            card.right - card.left - 32.0,
            20.0,
        )
    };
    p.text(
        &p.clip(&title, &p.fmt.body, title_rect.right - title_rect.left),
        title_rect,
        &p.fmt.body,
        &p.br.fg,
    );

    // 内容区裁剪：视图比卡片高时，滚动到一半的控件不能画到卡片外面去
    let clip = plugin_content_clip(card);
    unsafe {
        p.rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }

    let ops = plugin_view_ops(
        view,
        rect(
            card.left,
            card.top + 40.0,
            card.right - card.left,
            card.bottom - card.top,
        ),
        scroll as f32,
        plugin_sel,
    );
    // 行悬停铺在内容底下：叠在字上会把插件自己写的文字染成另一档颜色。
    if let Some(h) = vs.pv_hover.filter(|h| h.row) {
        p.fill(h.rect, &p.br.row_hover);
    }
    draw_plugin_ops(p, &ops, vs, tip);
    // 控件（按钮/下拉/输入框/行内按钮）的悬停叠在最上面：它们本身就是实底色，
    // 铺在底下看不出来。用圆角半透明色，形状与画它们时那一档一致。
    if let Some(h) = vs.pv_hover.filter(|h| !h.row) {
        p.round(h.rect, R_CONTROL, &p.br.hover, None);
    }
    // 正文的滚动条：从前这一页能滚但屏上没有任何指示。
    let content_top = card.top + 40.0;
    let visible = plugin_scroll_visible(h);
    let content = scroll_content_height(&ops, content_top, scroll);
    draw_vscroll(
        p,
        rect(card.right - 11.0, content_top, 6.0, visible),
        content,
        visible as usize,
        scroll.max(0) as usize,
    );

    unsafe { p.rt.PopAxisAlignedClip() };

    if ops.is_empty() {
        p.text(
            if with_back {
                "这个插件没有可显示的视图（可能未启用、加载失败，或 get_view 返回空）"
            } else {
                "这个页面没有可显示的视图"
            },
            rect(card.left, card.top + 120.0, card.right - card.left, 20.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
    if with_back {
        back
    } else {
        rect(0.0, 0.0, 0.0, 0.0)
    }
}

/// 画一棵排好的插件控件树（正文与弹窗内嵌 widgets 共用这一份画法）。
pub(crate) fn draw_plugin_ops(
    p: &P<'_>,
    ops: &[POp],
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    for op in ops {
        match op {
            POp::Heading { rect: r, text } => {
                // 插件给的字符串长度是作者说了算，而这块 UI 不裁切 ⇒ 一律按自己那一格夹。
                p.text(
                    &p.clip(text, &p.fmt.body, r.right - r.left),
                    *r,
                    &p.fmt.body,
                    &p.br.fg,
                );
            }
            POp::Label { rect: r, text } => {
                p.text(
                    &p.clip(text, &p.fmt.caption, r.right - r.left),
                    *r,
                    &p.fmt.caption,
                    &p.br.muted,
                );
            }
            POp::Kv {
                rect: r,
                key,
                value,
            } => {
                // 键那一格定宽 140，值从 +146 起画：不夹就是两句互相叠上去。
                p.text(
                    &p.clip(key, &p.fmt.caption, 140.0),
                    rect(r.left, r.top, 140.0, 18.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                p.text(
                    &p.clip(value, &p.fmt.small, r.right - r.left - 146.0),
                    rect(r.left + 146.0, r.top, r.right - r.left - 146.0, 18.0),
                    &p.fmt.small,
                    &p.br.fg,
                );
            }
            POp::Sep { rect: r } => p.fill(*r, &p.br.grid),
            POp::Body { rect: r, text } => {
                // 多行文本：行数上限与留高同一个常量（`emit` 那一侧按它算高度），
                // 每行再自己夹宽 —— 整段一起夹会把换行当普通字符，后面的行被整段吃掉。
                p.text(
                    &clip_text_lines(
                        p,
                        text,
                        &p.fmt.caption,
                        r.right - r.left,
                        PV_TEXTAREA_MAX_LINES,
                    ),
                    *r,
                    &p.fmt.caption,
                    &p.br.muted,
                );
            }
            POp::Field {
                rect: r,
                label,
                value,
                field,
                label_w,
            } => {
                p.text(
                    &p.clip(label, &p.fmt.caption, (*label_w - 6.0).max(20.0)),
                    rect(r.left, r.top + 4.0, (*label_w - 6.0).max(20.0), 18.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                let vb = pv_field_value_rect_w(*r, *label_w);
                // 可改的给强调色边框：一眼能看出这格是输入框而不是只读值
                let border = if field.is_empty() {
                    &p.br.border
                } else {
                    &p.br.accent
                };
                p.round(vb, R_CONTROL, &p.br.card, Some(border));
                p.text(
                    &p.clip(value, &p.fmt.caption, vb.right - vb.left - 16.0),
                    rect(vb.left + 8.0, vb.top + 3.0, vb.right - vb.left - 16.0, 18.0),
                    &p.fmt.caption,
                    &p.br.fg,
                );
            }
            POp::Select {
                rect: r,
                label,
                value,
                field,
                options,
                label_w,
            } => {
                p.text(
                    &p.clip(label, &p.fmt.caption, (*label_w - 6.0).max(20.0)),
                    rect(r.left, r.top + 4.0, (*label_w - 6.0).max(20.0), 18.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                let vb = select_value_rect_w(*r, *label_w);
                // 可改的给强调色边框与下拉箭头；没有 field 的与只读输入框同一套画法，
                // 免得屏上看着能选、点了却不生效。
                let editable = !field.is_empty();
                let border = if editable { &p.br.accent } else { &p.br.border };
                p.round(vb, R_CONTROL, &p.br.card, Some(border));
                let value_w = vb.right - vb.left - if editable { 28.0 } else { 16.0 };
                // 值框画选项的标签而不是原始 value：value 是 ASCII 键（today/all），
                // 直接画出来就是这个页签此前被吐槽的「怎么是英文」。
                let shown = select_label(value, options);
                p.text(
                    &p.clip(shown, &p.fmt.caption, value_w),
                    rect(vb.left + 8.0, vb.top + 3.0, value_w, 18.0),
                    &p.fmt.caption,
                    &p.br.fg,
                );
                if editable {
                    p.text(
                        "▾",
                        rect(vb.right - 20.0, vb.top + 3.0, 16.0, 18.0),
                        &p.fmt.center_small,
                        &p.br.muted,
                    );
                }
            }
            POp::Button {
                rect: r,
                text,
                disabled,
                ..
            } => {
                if *disabled {
                    p.round(*r, R_CONTROL, &p.br.grid, None);
                } else {
                    p.round(*r, R_CONTROL, &p.br.accent, None);
                }
                // 按钮文字是插件写的：宽度按字数估、还会被可用宽夹住，超长的一串
                // 必须自己带上界（这块 UI 不按矩形裁切）。
                p.text(
                    &p.clip(text, &p.fmt.center_small, r.right - r.left - 8.0),
                    *r,
                    &p.fmt.center_small,
                    if *disabled { &p.br.muted } else { &p.br.white },
                );
            }
            POp::Table {
                rect: r,
                headers,
                rows,
                buttons,
                column_w,
                ids,
                sel: chosen,
                ..
            } => {
                p.fill(
                    rect(r.left, r.top, r.right - r.left, PV_TABLE_HEAD_H),
                    &p.br.header,
                );
                let cols = headers.len().max(1);
                // 数据列只按插件声明的数据表头均分；行内按钮那一栏是右侧预留区，
                // 它的「操作」表头由宿主补在按钮正上方（与旧 WebView 宿主同一契约）。
                let cw = pv_data_col_w(*column_w, cols);
                // 表头与数据格都是插件给的字符串，列宽又是"插件给的总宽 ÷ 列数"——
                // 五列时一格只剩 ~220 px，而一条记录名可以远超它。卡片那层
                // PushAxisAlignedClip 只在卡片边切一刀（没有省略号），中间各列照叠。
                for (i, htxt) in headers.iter().enumerate() {
                    p.text(
                        &p.clip(htxt, &p.fmt.caption, cw - 12.0),
                        rect(r.left + 6.0 + i as f32 * cw, r.top + 4.0, cw - 12.0, 16.0),
                        &p.fmt.caption,
                        &p.br.muted,
                    );
                }
                if let Some(ar) = pv_action_header_rect(*r, *column_w, !buttons.is_empty()) {
                    p.text(
                        &p.clip(PV_ACTION_HEADER, &p.fmt.caption, ar.right - ar.left),
                        ar,
                        &p.fmt.caption,
                        &p.br.muted,
                    );
                }
                for (ri, row) in rows.iter().enumerate() {
                    let rr = pv_table_row_rect(r, ri);
                    // 选中行整条压主色底（不另开勾选列：布局与内容高度都不该因选中而变）。
                    let picked = ids
                        .get(ri)
                        .map(|id| chosen.iter().any(|c| c == id))
                        .unwrap_or(false);
                    if picked {
                        // 选中行用"主色淡底 + 主色描边"，与表格/设置页的选中行同一套语言：
                        // 实心主色只留给"当前分段"和主操作，不在一屏里出现第三种含义。
                        p.round(rr, R_MICRO, &p.br.accent_soft, Some(&p.br.accent));
                    }
                    let ink = &p.br.fg;
                    for (ci, text) in row.iter().enumerate().take(cols) {
                        let cell_rect = rect(
                            rr.left + 6.0 + ci as f32 * cw,
                            rr.top + 2.0,
                            cw - 12.0,
                            16.0,
                        );
                        let clipped = p.clip(text, &p.fmt.small, cw - 12.0);
                        note_tooltip(tip, vs, cell_rect, text, clipped != text.as_str());
                        p.text(&clipped, cell_rect, &p.fmt.small, ink);
                    }
                }
                // 行内操作按钮
                for (br, _, label) in buttons {
                    p.round(*br, R_MICRO, &p.br.accent, None);
                    p.text(
                        &p.clip(label, &p.fmt.center_small, br.right - br.left - 6.0),
                        *br,
                        &p.fmt.center_small,
                        &p.br.white,
                    );
                }
            }
            POp::Chart {
                rect: r,
                kind,
                labels,
                points,
            } => draw_plugin_chart(p, *r, kind, labels, points),
            POp::StatCards { rect: r, cards } => draw_stat_cards(p, *r, cards),
            POp::Heatmap { rect: r, grid } => draw_heatmap(p, *r, grid, vs, tip),
        }
    }
}
/// 滚动条要表达的内容总高：当前可见操作的最大底边减顶部，**再加上已滚过的距离**。
///
/// `ops` 是按滚动偏移排出来的可见片段（整体上移了 `scroll`），少加回这一截，越往下滚
/// 算出的总高越小；滚到底时它甚至小于可见区，滑块反而消失、或涨成接近满高。
/// 面板正文与弹窗内嵌控件共用这一把尺子。
pub(crate) fn scroll_content_height(ops: &[POp], top: f32, scroll: i32) -> usize {
    (ops.iter().map(|op| op.bounds().bottom).fold(top, f32::max) - top + scroll as f32)
        .ceil()
        .max(0.0) as usize
}

#[allow(clippy::too_many_arguments)] // 与 draw_plugin_view 同理：弹窗与内嵌控件共用这一整套绘制状态
pub(crate) fn draw_plugin_modal(
    p: &P<'_>,
    w: f32,
    h: f32,
    m: &ModalRef<'_>,
    plugin_sel: &HashMap<String, Vec<String>>,
    modal_scroll: i32,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let g = modal_geom(m, w, h);
    p.overlay_card(g.dialog, R_MODAL);
    p.text(
        // 标题是插件写的，弹窗宽夹在 380..560 之间 —— 长标题会一路画到右上角那颗「✕」上。
        &p.clip(m.title, &p.fmt.body, g.dialog.right - g.dialog.left - 72.0),
        rect(
            g.dialog.left + 20.0,
            g.dialog.top + 16.0,
            g.dialog.right - g.dialog.left - 72.0,
            22.0,
        ),
        &p.fmt.body,
        &p.br.fg,
    );
    p.round(g.close, R_CONTROL, &p.br.header, None);
    p.text("✕", g.close, &p.fmt.center_small, &p.br.muted);

    if let Some(cr) = g.content {
        // 每一行自己夹：正文是插件写的，长分类名／错误原因会一路画到卡片外面。
        let text = clip_text_lines(
            p,
            m.content,
            &p.fmt.caption,
            cr.right - cr.left,
            modal_content_cap(m, h),
        );
        p.text(&text, cr, &p.fmt.caption, &p.br.muted);
    }

    for (i, f) in m.fields.iter().enumerate() {
        let Some(row) = g.fields.get(i) else { break };
        p.text(
            // 弹窗里这两格也是插件给的字符串：标签 136 px，值框右边还要留给下拉箭头。
            &p.clip(&f.label, &p.fmt.caption, 136.0),
            rect(row.left, row.top + 7.0, 136.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        let vb = modal_field_box(*row);
        p.round(vb, R_CONTROL, &p.br.card, Some(&p.br.border));
        // 弹窗里的下拉字段与正文值框同一口径：显示 options 里的中文标签，
        // 不把分类 id / 周期键这类内部值直接念给用户。
        let shown = if f.kind == "select" {
            select_label(&f.value, &f.options)
        } else {
            f.value.as_str()
        };
        p.text(
            &p.clip(shown, &p.fmt.caption, vb.right - vb.left - 28.0),
            rect(vb.left + 8.0, vb.top + 3.0, vb.right - vb.left - 28.0, 18.0),
            &p.fmt.caption,
            &p.br.fg,
        );
        if f.kind == "select" {
            p.text(
                "▾",
                rect(vb.right - 20.0, vb.top + 3.0, 16.0, 18.0),
                &p.fmt.center_small,
                &p.br.muted,
            );
        }
    }

    if let Some((nr, note)) = &g.fields_note {
        // 字段没画全是插件那份表单超出窗口兜不住的情况：与正文同一句口径，明说还有几项。
        p.text(
            &p.clip(note, &p.fmt.caption, nr.right - nr.left),
            *nr,
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 内嵌控件（分类管理那两张表与操作按钮）：与正文同一套 widgets_ops / draw_plugin_ops，
    // 裁在弹窗自己的控件区里，状态用的也是正文那一份 plugin_sel（选中行高亮/`sel` 按钮）。
    if let Some(area) = g.widgets {
        let ops = widgets_ops(m.widgets, area, modal_scroll as f32, plugin_sel);
        unsafe {
            p.rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        draw_plugin_ops(p, &ops, vs, tip);
        let content = scroll_content_height(&ops, area.top, modal_scroll);
        draw_vscroll(
            p,
            rect(area.right - 10.0, area.top, 6.0, area.bottom - area.top),
            content,
            (area.bottom - area.top).max(1.0) as usize,
            modal_scroll.max(0) as usize,
        );
        unsafe { p.rt.PopAxisAlignedClip() };
    }

    for (br, label) in &g.buttons {
        p.round(*br, R_CONTROL, &p.br.header, Some(&p.br.border));
        // 按钮文字来自插件：多颗长标签会互相压住（宽度按字数估，没有"装不下就不画"）。
        p.text(
            &p.clip(label, &p.fmt.center_small, br.right - br.left - 8.0),
            *br,
            &p.fmt.center_small,
            &p.br.fg,
        );
    }
    if !m.cancel.is_empty() {
        p.round(g.cancel, R_CONTROL, &p.br.header, Some(&p.br.border));
        p.text("取消", g.cancel, &p.fmt.center_small, &p.br.fg);
    }
    p.round(g.submit, R_CONTROL, &p.br.accent, None);
    p.text(
        &p.clip(
            if m.submit_text.is_empty() {
                "确定"
            } else {
                m.submit_text
            },
            &p.fmt.center_small,
            g.submit.right - g.submit.left - 8.0,
        ),
        g.submit,
        &p.fmt.center_small,
        &p.br.white,
    );
}

/// 画一张插件图表。线、柱、网格、纵轴数字全部复用内置页那一套几何函数。
pub(crate) fn draw_plugin_chart(
    p: &P<'_>,
    r: D2D_RECT_F,
    kind: &str,
    labels: &[String],
    points: &[i64],
) {
    p.card(r, R_CARD);
    let plan = plugin_chart_plan(r, kind, points);
    let plot = plan.plot;
    let grid_weak = p.brush(with_alpha(p.pal.grid, 0.55));
    for i in 0..=4 {
        let y = line_grid_y(plot, i);
        if let Some(g) = &grid_weak {
            p.line(plot.left, y, plot.right, y, g, 1.0);
        }
    }
    if plan.empty {
        // 空数据不许留白（3.2.2）：网格与基线照画，中间说一句「暂无数据」。
        // 「面板是空的但没有任何提示」是这一族 UI 明令禁止的状态 —— 用户只能猜。
        p.text(
            "暂无数据",
            rect(
                plot.left,
                (plot.top + plot.bottom) / 2.0 - 9.0,
                plot_width(plot),
                18.0,
            ),
            &p.fmt.caption_center,
            &p.br.muted,
        );
        return;
    }
    for i in 0..=4 {
        let y = line_grid_y(plot, i);
        p.text(
            &thousands(line_tick_value(plan.top, i).max(0) as u64),
            rect(plot.left - 48.0, y - 7.0, 44.0, 14.0),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
    let n = points.len();
    // 柱状图单独用内缩后的横轴几何：轴刻度仍读原 plot，柱子不再压住纵轴数字/被卡边裁掉。
    let (x_plot, bar_w) = if plan.bars {
        plugin_bar_plot(plot, n)
    } else {
        (plot, 0.0)
    };
    if plan.bars {
        for (i, v) in points.iter().enumerate() {
            let cx = line_point_x(x_plot, n, i);
            let y = line_point_y(plot, plan.top, (*v).max(0));
            p.round(
                rect(cx - bar_w / 2.0, y, bar_w, (plot.bottom - y).max(1.0)),
                R_MICRO,
                &p.br.accent,
                None,
            );
        }
    } else {
        let pt = |i: usize| Vector2 {
            X: line_point_x(plot, n, i),
            Y: line_point_y(plot, plan.top, points[i].max(0)),
        };
        let pts: Vec<Vector2> = (0..n).map(pt).collect();
        p.area(&pts, plot);
        for i in 1..n {
            let a = pt(i - 1);
            let b = pt(i);
            unsafe {
                p.rt.DrawLine(a, b, &p.br.accent, 2.0, None);
            }
        }
        if n == 1 {
            let c = pt(0);
            p.round(
                rect(c.X - 4.0, c.Y - 4.0, 8.0, 8.0),
                R_MICRO,
                &p.br.accent,
                None,
            );
        }
    }
    // 横轴：一格给 `slot × step` 宽（最后一格靠右、按右对齐收），文本自己带长度上界 ——
    // 这块 UI 不按矩形裁切，画得下与否取决于传进去几格宽。
    let slot = plot_width(x_plot) / n.max(1) as f32;
    let cell_w = (slot * plan.label_step as f32).clamp(28.0, 90.0);
    for (j, text) in labels.iter().enumerate() {
        let i = chart_label_index(n, labels.len(), j);
        if !chart_label_at(n, plan.label_step, i) {
            continue;
        }
        let cx = line_point_x(x_plot, n, i);
        let last = i + 1 == n;
        p.text(
            &p.clip(text, &p.fmt.caption, cell_w),
            chart_label_rect(plot, cx, cell_w),
            if last {
                &p.fmt.caption_right
            } else {
                &p.fmt.caption_center
            },
            &p.br.muted,
        );
    }
}

/// 画一排汇总读数卡（`Widget::StatCards`）：标题 / 大号主读数 + 小号单位 / 副说明。
///
/// 每格的矩形来自 `stat_card_rects`（与布局、内容高度同一份）。这里的字全是动态拼的，
/// 而 `p.text` 不会自己省略：标题、读数、单位、副说明与口径说明一律先 `p.clip` 再画。
pub(crate) fn draw_stat_cards(p: &P<'_>, r: D2D_RECT_F, cards: &[StatCard]) {
    for (card, tile) in cards.iter().zip(stat_card_rects(r, cards.len())) {
        p.card(tile, R_CARD);
        let inner_l = tile.left + 12.0;
        let inner_w = (tile.right - tile.left - 24.0).max(1.0);
        p.text(
            &p.clip(&card.label, &p.fmt.caption, inner_w),
            rect(inner_l, tile.top + 10.0, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        let unit = card.unit.trim();
        let unit_w = if unit.is_empty() {
            0.0
        } else {
            p.measure(unit, &p.fmt.caption)
                .unwrap_or(unit.chars().count() as f32 * 13.0)
        };
        let value_budget = (inner_w - if unit.is_empty() { 0.0 } else { unit_w + 4.0 }).max(1.0);
        let shown = p.clip(&card.value, &p.fmt.value, value_budget);
        p.text(
            &shown,
            rect(inner_l, tile.top + 25.0, value_budget, 32.0),
            &p.fmt.value,
            &p.br.fg,
        );
        if !unit.is_empty() {
            // 单位跟着数字实测宽度往右贴（像仪表盘那样 552 字），数字被夹短时用夹后的预算，
            // 免得单位叠在被截断的数字上。
            let value_w = p.measure(&card.value, &p.fmt.value).unwrap_or(0.0);
            let ux = inner_l + value_w.min(value_budget) + 4.0;
            let uw = (tile.right - 12.0 - ux).max(1.0);
            p.text(
                &p.clip(unit, &p.fmt.caption, uw),
                rect(ux, tile.top + 39.0, uw, 18.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
        if !card.sub.is_empty() {
            let sub = p.clip(&card.sub, &p.fmt.caption, inner_w);
            p.text(
                &sub,
                rect(inner_l, tile.top + 60.0, inner_w, 16.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }
}

/// 画日历热力图（`Widget::Heatmap`）：标题与口径、月份刻度、星期文字、五档色块、图例与摘要。
///
/// 格子几何来自 `heatmap_geom` / `heatmap_cell_rect`，悬停命中来自 `heatmap_cell_at`，
/// 两处读同一份矩形。指针压在某一格上时先描一圈边（不用等悬停延时），停稳后由 `note_tooltip`
/// 把「日期 + 字数」交给整屏统一的浮层画出来。
pub(crate) fn draw_heatmap(
    p: &P<'_>,
    r: D2D_RECT_F,
    grid: &HeatGrid,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    p.card(r, R_CARD);
    let inner_l = r.left + PV_HEAT_PAD_X;
    let inner_r = r.right - PV_HEAT_PAD_X;
    let inner_w = (inner_r - inner_l).max(1.0);
    p.text(
        "日历热力图",
        rect(inner_l, r.top + 14.0, 200.0, 24.0),
        &p.fmt.body,
        &p.br.fg,
    );
    // 右上角那句口径说明：右对齐，预算按标题至少占 96px 扣，窄窗里先夹说明不夹标题。
    let note_w = (inner_w - 100.0).max(1.0);
    let note = p.clip(&grid.note, &p.fmt.caption, note_w);
    p.text(
        &note,
        rect(inner_r - note_w, r.top + 16.0, note_w, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    let cols = grid.columns.len();
    let g = heatmap_geom(r, cols);
    // 月份刻度：画在该月跨的列的正中间（首尾两个月只有半个月，也按自己那几列居中）。
    for m in &grid.months {
        if cols == 0 {
            break;
        }
        let last = m.last_col.min(cols - 1);
        let first = m.first_col.min(last);
        let span_l = heatmap_cell_rect(&g, first, 0).left;
        let span_r = heatmap_cell_rect(&g, last, 0).right;
        let tw = 56.0_f32.min((g.grid.right - g.grid.left).max(1.0));
        let left = ((span_l + span_r) / 2.0 - tw / 2.0)
            .clamp(g.grid.left, (g.grid.right - tw).max(g.grid.left));
        p.text(
            &p.clip(&m.label, &p.fmt.caption, tw),
            rect(left, g.grid.top - 20.0, tw, 16.0),
            &p.fmt.caption_center,
            &p.br.muted,
        );
    }
    // 星期文字：只标一 / 三 / 五 / 日，四行，左侧右对齐贴着格子。
    for (row, text) in [(0usize, "一"), (2, "三"), (4, "五"), (6, "日")] {
        let top = g.grid.top + row as f32 * g.step + g.cell / 2.0 - 8.0;
        p.text(
            text,
            rect(inner_l, top, PV_HEAT_WEEKDAY_W - 6.0, 16.0),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
    // 格子：五档都直接取主题里调好的不透明实色（0 = 无记录的网格底色，1..=4 逐档更热）。
    // 不再用主色叠 alpha：那样第一档和空格子几乎一个色，玻璃档还会被半透明卡片透得更淡。
    // 未来日期是 None，留白不画。
    for (col, week) in grid.columns.iter().enumerate() {
        for (row, cell) in week.iter().enumerate() {
            let Some(cell) = cell else { continue };
            let cr = heatmap_cell_rect(&g, col, row);
            if let Some(b) = p.brush(p.pal.heat_color(cell.level)) {
                p.round(cr, R_MICRO, &b, None);
            }
        }
    }
    // 悬停：描边立刻给（不用等悬停延时），读数走整屏的 tooltip（停稳后才出）。
    if let Some((col, row)) = heatmap_cell_at(&g, cols, vs.ptr.0, vs.ptr.1) {
        if let Some(cell) = grid
            .columns
            .get(col)
            .and_then(|w| w.get(row))
            .and_then(|c| c.as_ref())
        {
            let cr = heatmap_cell_rect(&g, col, row);
            p.outline(cr, R_MICRO, &p.br.fg, 1.0);
            if !cell.tip.is_empty() {
                note_tooltip(tip, vs, cr, &cell.tip, true);
            }
        }
    }
    // 图例：少 + 五档色块 + 多；右边是近 12 个月的合计摘要。
    let legend_y = r.bottom - 30.0;
    let mut lx = inner_l;
    p.text(
        "少",
        rect(lx, legend_y - 2.0, 16.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    lx += 20.0;
    for level in 0..=4u8 {
        let sw = rect(lx, legend_y, PV_HEAT_SWATCH, PV_HEAT_SWATCH);
        if let Some(b) = p.brush(p.pal.heat_color(level)) {
            p.round(sw, R_MICRO, &b, None);
        }
        lx += PV_HEAT_SWATCH + PV_HEAT_SWATCH_GAP;
    }
    p.text(
        "多",
        rect(lx + 2.0, legend_y - 2.0, 20.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    let summary_budget = (inner_w - (lx + 26.0 - inner_l) - 12.0).max(1.0);
    let summary = p.clip(&grid.summary, &p.fmt.caption, summary_budget);
    p.text(
        &summary,
        rect(
            inner_r - summary_budget,
            legend_y - 2.0,
            summary_budget,
            16.0,
        ),
        &p.fmt.caption_right,
        &p.br.muted,
    );
}

/// 「清理 30 天前」确认框：遮罩 + 一张小卡 + 两颗按钮（取消在左，是默认结局）。
pub(crate) fn draw_cleanup_prompt(p: &P<'_>, w: f32, h: f32) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, buttons) = cleanup_prompt_geometry(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    let text_w = dialog.right - x - 20.0;
    p.text(
        &p.clip("清理 30 天以前的明细？", &p.fmt.body, text_w),
        rect(x, dialog.top + 16.0, text_w, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            "只删 30 天以前的明细，现在的数据不动。",
            &p.fmt.caption,
            text_w,
        ),
        rect(x, dialog.top + 46.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    p.text(
        &p.clip(
            "不可撤销；执行前会试着留一份快照，兜不住时状态行会说明。",
            &p.fmt.caption,
            text_w,
        ),
        rect(x, dialog.top + 68.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let labels = ["取消", "清理 30 天前"];
    for (i, label) in labels.iter().enumerate() {
        let (bg, fg) = if i == 1 {
            (&p.br.danger, &p.br.white)
        } else {
            (&p.br.header, &p.br.fg)
        };
        p.round(buttons[i], R_CONTROL, bg, Some(&p.br.border));
        p.text(label, buttons[i], &p.fmt.center_small, fg);
    }
}

pub(crate) fn draw_select_menu(p: &P<'_>, w: f32, h: f32, sel: &PvSelect) {
    let (menu, items, start) = select_menu_geom(sel.anchor, sel.options.len(), sel.scroll, w, h);
    p.overlay_card(menu, R_CONTROL);
    // 空下拉不许只留一块空白小卡：那一块与"点坏了"在屏上分不开（与图表空数据那条
    // 「暂无数据」同一个口径）。
    if let Some(note) = empty_select_note(sel.options.len()) {
        p.text(
            &p.clip(note, &p.fmt.caption, menu.right - menu.left - 12.0),
            rect(
                menu.left + 6.0,
                menu.top + 4.0,
                menu.right - menu.left - 12.0,
                18.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
        return;
    }
    for (i, ir) in items.iter().enumerate() {
        let Some((val, label)) = sel.options.get(start + i) else {
            break;
        };
        if *val == sel.value {
            p.fill(*ir, &p.br.accent_soft);
        }
        // 选项文字来自插件（分类名是用户建的，长起来没有边）：不夹就画到菜单外面。
        p.text(
            &p.clip(label, &p.fmt.caption, ir.right - ir.left - 12.0),
            rect(ir.left + 6.0, ir.top + 3.0, ir.right - ir.left - 12.0, 18.0),
            &p.fmt.caption,
            &p.br.fg,
        );
    }
    if start > 0 {
        p.text(
            "▲",
            rect(menu.right - 18.0, menu.top + 2.0, 14.0, 12.0),
            &p.fmt.center_tiny,
            &p.br.muted,
        );
    }
    if start + items.len() < sel.options.len() {
        p.text(
            "▼",
            rect(menu.right - 18.0, menu.bottom - 14.0, 14.0, 12.0),
            &p.fmt.center_tiny,
            &p.br.muted,
        );
    }
}
/// 「清理 90 天前截图…」确认框：遮罩 + 一张小卡 + 两颗按钮（取消在左，是默认结局）。
///
/// 与「清理 30 天前」那张共用几何（`cleanup_prompt_geometry`），差别只在中间那两行是
/// **这一次预演算出来的读数**：点「确认」之前就能看到将删几张、多大，不会"点了才知道"。
pub(crate) fn draw_shot_cleanup_prompt(
    p: &P<'_>,
    w: f32,
    h: f32,
    plan: &crate::app_actions::ShotCleanupPlan,
) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, buttons) = cleanup_prompt_geometry(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    let text_w = dialog.right - x - 20.0;
    p.text(
        &p.clip("清理 90 天前的截图？", &p.fmt.body, text_w),
        rect(x, dialog.top + 16.0, text_w, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(&plan.readout(), &p.fmt.caption, text_w),
        rect(x, dialog.top + 46.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            "删除走回收站（可撤销）；最近 24 小时与最新 20 张不动。",
            &p.fmt.caption,
            text_w,
        ),
        rect(x, dialog.top + 68.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let labels = ["取消", "清理 90 天前"];
    for (i, label) in labels.iter().enumerate() {
        let (bg, fg) = if i == 1 {
            (&p.br.danger, &p.br.white)
        } else {
            (&p.br.header, &p.br.fg)
        };
        p.round(buttons[i], R_CONTROL, bg, Some(&p.br.border));
        p.text(label, buttons[i], &p.fmt.center_small, fg);
    }
}
/// 「从备份恢复…」确认框：遮罩 + 一张小卡 + 两颗按钮（取消在左，是默认结局）。
///
/// 与「清理 30 天前」「清理 90 天前截图」两张共用几何，中间两行是这一次选中的那一组：
/// 哪一刻、哪几个库、要不要重启才执行。恢复是破坏性操作，先留快照那一句必须写在框里。
pub(crate) fn draw_restore_prompt(
    p: &P<'_>,
    w: f32,
    h: f32,
    plan: &crate::app_actions::RestorePlan,
) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, buttons) = cleanup_prompt_geometry(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    let text_w = dialog.right - x - 20.0;
    p.text(
        &p.clip("从备份恢复当前库？", &p.fmt.body, text_w),
        rect(x, dialog.top + 16.0, text_w, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(&plan.units_line(), &p.fmt.caption, text_w),
        rect(x, dialog.top + 46.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            &format!(
                "当前库会先留一份快照；恢复在下次启动时执行{}。剪贴板原图与截图不在备份里。",
                plan.side_note()
            ),
            &p.fmt.caption,
            text_w,
        ),
        rect(x, dialog.top + 68.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let labels = ["取消", "记录恢复"];
    for (i, label) in labels.iter().enumerate() {
        let (bg, fg) = if i == 1 {
            (&p.br.danger, &p.br.white)
        } else {
            (&p.br.header, &p.br.fg)
        };
        p.round(buttons[i], R_CONTROL, bg, Some(&p.br.border));
        p.text(label, buttons[i], &p.fmt.center_small, fg);
    }
}
