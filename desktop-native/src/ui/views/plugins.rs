//! 插件页「列表」档的绘制（O1.1 从 `main.rs` 拆出，纯搬家不改逻辑）。
//!
//! 页面的几何、格子表（`plugin_slots`）与命中测试仍留在 `main.rs`：这里只按清单把一屏画出来。
use crate::ui::theme::with_alpha;
use crate::ui::widgets::{
    chart_label_at, chart_label_index, chart_label_rect, line_grid_y, line_point_x, line_point_y,
    line_tick_value, one_line, plot_width, rect, thousands,
};
use crate::{
    builtin_page_rect, cleanup_prompt_geometry, clip_text_lines, content_card, content_top,
    detail_errors_have_room, detail_uninstall_rect, draw_vscroll, empty_select_note,
    modal_content_cap, modal_field_box, modal_geom, note_tooltip, panels_section_h,
    plugin_chart_plan, plugin_content_clip, plugin_detail_rect, plugin_geom, plugin_grant_rect,
    plugin_heading, plugin_install_rect, plugin_row_rect, plugin_scroll_visible, plugin_slots,
    plugin_view_ops, plugin_view_title_rect, pv_field_value_rect, pv_table_row_rect,
    select_menu_geom, select_value_rect, uninstall_prompt_geometry, ModalRef, POp, PluginRow,
    PluginSlot, PvSelect, UninstallPrompt, ViewState, DETAIL_ERRORS_TITLE_Y, DETAIL_ERRORS_TOP,
    DETAIL_ROW_H, DETAIL_TABLE_HEAD_Y, P, PV_TABLE_HEAD_H, PV_TEXTAREA_MAX_LINES, R_CARD,
    R_CONTROL, R_MICRO, R_MODAL, V_PLUGINS,
};
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

#[allow(clippy::too_many_arguments)] // 与 draw_screen 同一条：一屏的读数就在这儿凑齐，拆开只多一层转手
pub(crate) fn draw_plugins(
    p: &P<'_>,
    w: f32,
    h: f32,
    pages: &[focusflow_core::panels::PanelEntry],
    rows: &[PluginRow],
    err: Option<&str>,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    let card = content_card(w, h, content_top(V_PLUGINS));
    p.card(card, R_CARD);
    p.text(
        "插件",
        rect(card.left + 16.0, card.top + 12.0, 80.0, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    // 这一行说的必须是清单真正来自的那几处：抄一份"内置 + 数据目录"的字面量，
    // 用户开着回滚开关时就会照屏上那个目录放插件、放下去不加载。
    let dirs = focusflow_core::paths::plugin_scan_dirs(
        focusflow_core::config::instance().get_bool("plugins", "legacy_layout", false),
    )
    .iter()
    .map(|d| d.display().to_string())
    .collect::<Vec<_>>()
    .join(" / ");
    let cap_mb =
        focusflow_core::plugins::manager::memory_limit_mb(focusflow_core::config::instance())
            as u64;
    // 这一格的宽度：左边让给「插件」那两个字，右边让给安装按钮（148 + 12 的缝）。
    // 目录路径的尾巴才是"到底在哪儿"，所以 `p.clip` 夹中间、两头都留。
    let heading_w = card.right - card.left - 32.0 - 58.0 - 160.0;
    p.text(
        &p.clip(
            &plugin_heading(rows, cap_mb, &dirs),
            &p.fmt.caption,
            heading_w,
        ),
        rect(card.left + 58.0, card.top + 15.0, heading_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    // 安装入口的按钮位置固定在这一页右上角：与命中读同一份几何。
    let install = plugin_install_rect(card);
    p.round(install, R_CONTROL, &p.br.header, Some(&p.br.border));
    p.text("安装插件包…", install, &p.fmt.center_small, &p.br.fg);

    if let Some(e) = err {
        p.text(
            &p.clip(
                &format!("插件目录读不出来：{e}"),
                &p.fmt.caption,
                card.right - card.left - 32.0,
            ),
            rect(
                card.left + 16.0,
                card.top + 36.0,
                card.right - card.left - 32.0,
                18.0,
            ),
            &p.fmt.caption,
            &p.br.danger,
        );
        return;
    }

    // 「内置页面」：已经原生的页面（迁移期它们顶掉同名 .lua），排在插件表之前。
    // 高度从 `panels_section_h` 来，`plugin_geom` 把它算进 `list_top` —— 画与命中同一个数。
    let section_h = panels_section_h(pages.len());
    if !pages.is_empty() {
        let top = content_top(V_PLUGINS) + 44.0;
        p.text(
            "内置页面",
            rect(card.left + 16.0, top, 120.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        for (i, entry) in pages.iter().enumerate() {
            let r = builtin_page_rect(w, top, i);
            p.round(r, R_CONTROL, &p.br.header, Some(&p.br.border));
            p.text(
                entry.title,
                rect(r.left + 12.0, r.top + 11.0, r.right - r.left - 96.0, 20.0),
                &p.fmt.body,
                &p.br.fg,
            );
            p.text(
                "打开",
                rect(r.right - 60.0, r.top + 11.0, 48.0, 20.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    let (list_top, row_h, max_rows) = plugin_geom(w, h, section_h);
    // 一列格子 = 两栏表头 + 各行（[`plugin_slots`]）。滚动与命中都按**格子**走，
    // 而 `vs.sel` / `vs.hover` 记的还是行号 —— 表头不能被选中，也不该顶掉一行的名额。
    let slots = plugin_slots(rows, pages);
    let scroll = vs.scroll.min(slots.len().saturating_sub(max_rows));
    for vis in 0..max_rows {
        let Some(slot) = slots.get(scroll + vis) else {
            break;
        };
        let y = list_top + vis as f32 * row_h;
        let idx = match slot {
            PluginSlot::Header(title) => {
                p.text(
                    title,
                    rect(
                        card.left + 16.0,
                        y + 4.0,
                        card.right - card.left - 32.0,
                        18.0,
                    ),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                continue;
            }
            PluginSlot::Row(i) => *i,
        };
        let row = &rows[idx];
        let r = plugin_row_rect(w, y, row_h);
        if vs.sel == Some(idx) {
            p.round(r, R_CONTROL, &p.br.accent_soft, None);
        } else if vs.hover == Some(idx) {
            p.fill(r, &p.br.row_hover);
        }
        let name_cell = rect(r.left + 8.0, y + 5.0, 240.0, 18.0);
        let clipped = p.clip(&row.name, &p.fmt.body, 240.0);
        note_tooltip(tip, vs, name_cell, &row.name, clipped != row.name);
        p.text(&clipped, name_cell, &p.fmt.body, &p.br.fg);
        p.text(
            &p.clip(
                &format!("v{} · {}", row.version, row.author),
                &p.fmt.caption,
                260.0,
            ),
            rect(r.left + 250.0, y + 7.0, 260.0, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        // 声明那一格：宽度与画它的矩形取同一个表达式（这一页的字体全是 NO_WRAP，
        // 而 `DrawText` 不按矩形裁切 —— 不夹就是画到窗口外）。右边留的是**最左那颗
        // 按钮**（详情）的左沿，不是开关的左沿：留成 92 时这一段会画到按钮底下。
        let decl_w = r.right - (r.left + 520.0) - 216.0;
        let decl = row.declaration();
        if !decl.is_empty() && decl_w > 20.0 {
            p.text(
                &p.clip(&decl, &p.fmt.caption, decl_w),
                rect(r.left + 520.0, y + 7.0, decl_w, 16.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
        // 启用开关（只画；命中在 on_click 里用同一份几何）
        let vb = rect(r.right - 76.0, y + 9.0, 60.0, 24.0);
        p.round(
            vb,
            R_CONTROL,
            if row.enabled {
                &p.br.success
            } else {
                &p.br.grid
            },
            None,
        );
        p.text(
            if row.enabled { "开" } else { "关" },
            vb,
            &p.fmt.center_small,
            if row.enabled {
                &p.br.white
            } else {
                &p.br.muted
            },
        );
        // 「授权」那颗只在真需要点的那两档出现（没授权过 / 权限变了）：给内置模块或
        // 已经授权过的插件画一颗点了没用的按钮，是这一页最容易让人怀疑"是不是坏了"的东西。
        if row.needs_grant {
            let gb = plugin_grant_rect(r.right, y);
            p.round(gb, R_CONTROL, &p.br.danger, None);
            p.text("授权", gb, &p.fmt.center_small, &p.br.white);
        }
        // 「详情」每一行都有：四类钩子的耗时与错误历史只在那一页看得到，而它不加载插件
        // （读的是台账与清单），所以给停用/加载失败的格子也留一条入口。
        let db = plugin_detail_rect(r.right, y);
        p.round(db, R_CONTROL, &p.br.header, Some(&p.br.border));
        p.text("详情", db, &p.fmt.center_small, &p.br.fg);
        // 第二行：坏消息说坏消息，否则说它是什么。
        // 分支收在 [`PluginRow::second_line`] 里（这一格与画它的矩形取同一个宽度表达式）——
        // `one_line` 那个 72 是"多少个字符"，不是"这一格装得下多少"：72 个汉字约 900 px，
        // 比格子宽一倍，所以夹取必须按 desc_w 算。
        // 第二行与声明那一格共用同一条右界（最左那颗按钮的左沿）：只留开关那 92 的话，
        // 一句长原因会画到「详情」「授权」两颗按钮底下 —— 这一条在加详情那颗时就该并进来。
        let desc_w = r.right - r.left - 216.0;
        let (line, bad) = row.second_line();
        p.text(
            &p.clip(&line, &p.fmt.caption, desc_w),
            rect(r.left + 8.0, y + 23.0, desc_w, 16.0),
            &p.fmt.caption,
            if bad { &p.br.danger } else { &p.br.muted },
        );
    }

    draw_vscroll(
        p,
        rect(w - 32.0 - 11.0, list_top, 6.0, max_rows as f32 * row_h),
        slots.len(),
        max_rows,
        scroll,
    );

    if rows.is_empty() {
        p.text(
            // 说的是**用户能写的那一格**：内置那一处随包发布、也不该由用户改。
            // 具体路径页顶那一行已经印着（与清单同一把尺子 `plugin_scan_dirs`），
            // 这一句只指方向，别在这里抄第二份路径。
            &p.clip(
                // 两条入口都说出来：右上角那颗按钮是"装进来的包"，`.lua` 是"手放的脚本"。
                &format!(
                    "还没有插件：点右上角安装插件包，或把一个 .lua 放进 {}",
                    focusflow_core::paths::plugins_user_dir().display()
                ),
                &p.fmt.center_small,
                card.right - card.left,
            ),
            // 表格起点之上那一段现在归「内置页面」用（panels_section_h），空清单那句
            // 得跟着表格一起下移 —— 写死在 card.top + 120 会正好压在第二个药丸上。
            rect(card.left, list_top + 8.0, card.right - card.left, 20.0),
            &p.fmt.center_small,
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
    let card = content_card(w, h, content_top(V_PLUGINS));
    p.card(card, R_CARD);

    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
    p.round(back, R_CONTROL, &p.br.header, Some(&p.br.border));
    if vs.pv_hover.is_some_and(|h| h.rect == back) {
        p.round(back, R_CONTROL, &p.br.hover, None);
    }
    p.text("← 返回", back, &p.fmt.center_small, &p.br.fg);

    let title = if view.title.is_empty() || view.title == name {
        name.to_string()
    } else {
        format!("{name} · {}", view.title)
    };
    // 标题与插件名都是插件写的，而这块 UI 不按矩形裁切：从前写死 420 宽、文本原样
    // 画出去，长标题会越到卡片右边（甚至窗口外）。按卡片剩下的那一格夹。
    let title_rect = plugin_view_title_rect(card, back);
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
    for op in &ops {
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
            } => {
                p.text(
                    &p.clip(label, &p.fmt.caption, 140.0),
                    rect(r.left, r.top + 4.0, 140.0, 18.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                let vb = pv_field_value_rect(*r);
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
                ..
            } => {
                p.text(
                    &p.clip(label, &p.fmt.caption, 140.0),
                    rect(r.left, r.top + 4.0, 140.0, 18.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
                let vb = select_value_rect(*r);
                // 可改的给强调色边框与下拉箭头；没有 field 的与只读输入框同一套画法，
                // 免得屏上看着能选、点了却不生效。
                let editable = !field.is_empty();
                let border = if editable { &p.br.accent } else { &p.br.border };
                p.round(vb, R_CONTROL, &p.br.card, Some(border));
                let value_w = vb.right - vb.left - if editable { 28.0 } else { 16.0 };
                p.text(
                    &p.clip(value, &p.fmt.caption, value_w),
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
                let cw = (*column_w).max(40.0) / cols as f32;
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
        }
    }
    // 控件（按钮/下拉/输入框/行内按钮）的悬停叠在最上面：它们本身就是实底色，
    // 铺在底下看不出来。用圆角半透明色，形状与画它们时那一档一致。
    if let Some(h) = vs.pv_hover.filter(|h| !h.row) {
        p.round(h.rect, R_CONTROL, &p.br.hover, None);
    }
    // 正文的滚动条：从前这一页能滚但屏上没有任何指示。
    let content_top = card.top + 40.0;
    let visible = plugin_scroll_visible(h);
    let content = ops
        .iter()
        .map(|op| op.bounds().bottom)
        .fold(content_top, f32::max)
        - content_top
        + scroll as f32;
    draw_vscroll(
        p,
        rect(card.right - 11.0, content_top, 6.0, visible),
        content.ceil().max(0.0) as usize,
        visible as usize,
        scroll.max(0) as usize,
    );

    unsafe { p.rt.PopAxisAlignedClip() };

    if ops.is_empty() {
        p.text(
            "这个插件没有可显示的视图（可能未启用、加载失败，或 get_view 返回空）",
            rect(card.left, card.top + 120.0, card.right - card.left, 20.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
    back
}

pub(crate) fn draw_plugin_modal(p: &P<'_>, w: f32, h: f32, m: &ModalRef<'_>) {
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
        p.text(
            &p.clip(&f.value, &p.fmt.caption, vb.right - vb.left - 28.0),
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

/// 插件详情页：权限 / 占用 / 四类钩子耗时 / 错误历史（方案 21 步）。
///
/// 三条约定：
/// · 一个数都不在这里算 —— `detail` 是 core 的 `plugin_health::detail_for` 排好的那一份，
///   同一份账在行上与这一页才不会念成两个数；
/// · 每一格按**像素**再夹一次：core 那一把管"多少个字符"，这一把管"这一格画得下多少"
///   （本页字体全是 `NO_WRAP`，`DrawText` 不按矩形裁切）；
/// · 这一页**不加载插件**：它读的是台账与清单，所以停用、加载失败的格子也进得来。
pub(crate) fn draw_plugin_detail(
    p: &P<'_>,
    w: f32,
    h: f32,
    row: &PluginRow,
    source: Option<&str>,
    installed: bool,
    detail: &focusflow_core::plugins::plugin_health::PluginDetail,
) {
    let card = content_card(w, h, content_top(V_PLUGINS));
    p.card(card, R_CARD);

    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
    p.round(back, R_CONTROL, &p.br.header, Some(&p.br.border));
    p.text("← 返回", back, &p.fmt.center_small, &p.br.fg);
    // 有安装记录 = 盘上有一份包可卸；手工放进目录的单文件插件不画这颗
    // （`uninstall` 也只收拾安装进来的那一类）。
    if installed {
        let ub = detail_uninstall_rect(card);
        p.round(ub, R_CONTROL, &p.br.danger, None);
        p.text("卸载…", ub, &p.fmt.center_small, &p.br.white);
    }
    p.text(
        "插件详情",
        rect(back.right + 12.0, card.top + 14.0, 120.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );

    let x = card.left + 16.0;
    let inner_w = card.right - card.left - 32.0;

    // 名字/版本/作者都是插件自己写的，长度不受控，所以按像素夹。
    let title = p.clip(
        &format!("{} · v{} · {}", row.name, row.version, row.author),
        &p.fmt.body,
        inner_w,
    );
    p.text(
        &title,
        rect(x, card.top + 44.0, inner_w, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );

    // 第二行：身份、声明、占用、授权结论 —— 全部读 core 交回的那份清单。
    let mut meta: Vec<String> = vec![
        format!("API {}", row.api),
        if row.builtin {
            "内置模块".to_string()
        } else {
            "扩展插件".to_string()
        },
        if row.resident {
            "常驻".to_string()
        } else {
            "随面板".to_string()
        },
    ];
    if !row.enabled {
        meta.push("已停用".to_string());
    }
    if row.permissions > 0 {
        meta.push(if row.permission_names.is_empty() {
            format!("权限 {} 项", row.permissions)
        } else {
            format!(
                "权限 {} 项：{}",
                row.permissions,
                row.permission_names.join("、")
            )
        });
    }
    if let Some(n) = row.store_bytes {
        meta.push(if n < 1024 {
            format!("占用 {n} B")
        } else {
            format!("占用 {} KB", n.div_ceil(1024))
        });
    }
    // 内置那一档的 `grant_note` 是「内置模块，免授权」：身份那一格已经说了「内置模块」，
    // 照抄会念成「内置模块 · 常驻 · 内置模块，免授权」。这里只留它多出来的那半句。
    meta.push(if row.builtin {
        "免授权".to_string()
    } else {
        row.grant_note.clone()
    });
    let meta = p.clip(&meta.join(" · "), &p.fmt.caption, inner_w);
    p.text(
        &meta,
        rect(x, card.top + 68.0, inner_w, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    // 来源那一句（P2 第 19 步）：包从哪来、装进来的那一串字节的校验和前几位。
    // 三档（有记录 / 手放的 / 记录坏了）由 core 的 `source_line` 说，页面只画。
    if let Some(source) = source {
        p.text(
            &p.clip(source, &p.fmt.caption, inner_w),
            rect(x, card.top + 88.0, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 行上那一格不只有"加载失败"：按键/视图/事件某一路被熔断停掉也写在这里，
    // 所以前缀不能写成「加载失败」。它不经过台账（加载失败时 VM 都没起来），
    // 单独占最前面一条；不写的话这一页只念台账，作者看到的就是"没有错误记录"。
    let mut lines: Vec<String> = Vec::new();
    if let Some(e) = &row.error {
        lines.push(format!("最近报错 · {}", one_line(e, 108)));
    }
    lines.extend(detail.errors.iter().cloned());

    // 失败/停用/降频的计数；正文在下面那一栏。矮窗口里错误历史放不下，
    // 把条数并进这一句——总比整段消失、让人以为什么都没发生强。
    let mut note_text = detail.note.clone();
    if !detail_errors_have_room(card) {
        if lines.is_empty() {
            note_text.push_str(" · 没有错误记录");
        } else {
            note_text.push_str(&format!(" · 错误历史 {} 条（窗口太矮未展开）", lines.len()));
        }
    }
    let note = p.clip(&note_text, &p.fmt.caption, inner_w);
    p.text(
        &note,
        rect(x, card.top + 110.0, inner_w, 16.0),
        &p.fmt.caption,
        if detail.has_trouble {
            &p.br.danger
        } else {
            &p.br.muted
        },
    );

    // --- 四类钩子那张表 ---
    p.text(
        "四类钩子",
        rect(x, card.top + 128.0, 200.0, 18.0),
        &p.fmt.body,
        &p.br.fg,
    );
    let window_note = p.clip(&detail.window_note, &p.fmt.caption, inner_w - 90.0);
    p.text(
        &window_note,
        rect(x + 90.0, card.top + 130.0, inner_w - 90.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    // 六列的宽度：表头与每一行读同一个数组，两处各写一套就会让数字错列。
    let head_y = card.top + DETAIL_TABLE_HEAD_Y;
    let mut col_w: Vec<f32> = vec![120.0, 90.0, 90.0, 90.0, 100.0];
    let taken: f32 = col_w.iter().sum();
    col_w.push((inner_w - taken).max(60.0));
    let mut cx = x;
    for (i, label) in ["钩子", "次数", "最近", "p95", "超预算", "预算"]
        .into_iter()
        .enumerate()
    {
        p.text(
            &p.clip(label, &p.fmt.caption, col_w[i]),
            rect(cx, head_y, col_w[i], 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        cx += col_w[i];
    }
    for (i, hr) in detail.hooks.iter().enumerate() {
        // 四行恒在（[`PluginDetail::hooks`] 一一对应四档）：少画一档，屏上读成"没跑过"。
        let y = head_y + 20.0 + i as f32 * DETAIL_ROW_H;
        let cells = [
            &hr.label, &hr.calls, &hr.last, &hr.p95, &hr.over, &hr.budget,
        ];
        let mut cx = x;
        for (j, cell) in cells.into_iter().enumerate() {
            let brush = if j == 4 && hr.over_flag {
                &p.br.danger
            } else if j == 0 {
                &p.br.fg
            } else {
                &p.br.muted
            };
            p.text(
                &p.clip(cell, &p.fmt.caption, col_w[j]),
                rect(cx, y, col_w[j], 16.0),
                &p.fmt.caption,
                brush,
            );
            cx += col_w[j];
        }
    }

    // 矮窗口里错误历史连标题都放不下：上面那句已经带了条数，这里不再画。
    if !detail_errors_have_room(card) {
        return;
    }

    // --- 错误历史：新的在最上面 ---
    p.text(
        "错误历史（新的在最上面）",
        rect(x, card.top + DETAIL_ERRORS_TITLE_Y, inner_w, 18.0),
        &p.fmt.body,
        &p.br.fg,
    );
    if lines.is_empty() {
        p.text(
            "没有错误记录",
            rect(x, card.top + DETAIL_ERRORS_TOP, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    } else {
        let room = ((card.bottom - 8.0 - (card.top + DETAIL_ERRORS_TOP)) / 18.0)
            .floor()
            .max(0.0) as usize;
        // 装不下时留最后一格说"还有几条"：悄悄少画等于让用户以为只有这几条。
        let shown = if lines.len() > room {
            room.saturating_sub(1)
        } else {
            lines.len()
        };
        for (i, line) in lines.iter().take(shown).enumerate() {
            p.text(
                &p.clip(line, &p.fmt.caption, inner_w),
                rect(
                    x,
                    card.top + DETAIL_ERRORS_TOP + i as f32 * 18.0,
                    inner_w,
                    16.0,
                ),
                &p.fmt.caption,
                &p.br.danger,
            );
        }
        if lines.len() > shown {
            let more = format!(
                "还有 {} 条没画出来（窗口高一些就能看全）",
                lines.len() - shown
            );
            p.text(
                &p.clip(&more, &p.fmt.caption, inner_w),
                rect(
                    x,
                    card.top + DETAIL_ERRORS_TOP + shown as f32 * 18.0,
                    inner_w,
                    16.0,
                ),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }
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
    if plan.bars {
        let slot = plot_width(plot) / n.max(1) as f32;
        let bw = (slot * 0.6).max(2.0);
        for (i, v) in points.iter().enumerate() {
            let cx = line_point_x(plot, n, i);
            let y = line_point_y(plot, plan.top, (*v).max(0));
            p.round(
                rect(cx - bw / 2.0, y, bw, (plot.bottom - y).max(1.0)),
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
    let slot = plot_width(plot) / n.max(1) as f32;
    let cell_w = (slot * plan.label_step as f32).clamp(28.0, 90.0);
    for (j, text) in labels.iter().enumerate() {
        let i = chart_label_index(n, labels.len(), j);
        if !chart_label_at(n, plan.label_step, i) {
            continue;
        }
        let cx = line_point_x(plot, n, i);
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

/// 卸载确认框：遮罩 + 一张小卡 + 三颗按钮。
///
/// 三档结局写在按钮上（保留 / 删除 / 取消）—— 卸载时"问一句"是本方案第 17 步的硬要求，
/// 而把"删设置"做成默认那一颗是这一族里最常见的误删来源。
pub(crate) fn draw_uninstall_prompt(p: &P<'_>, w: f32, h: f32, prompt: &UninstallPrompt) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, buttons) = uninstall_prompt_geometry(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    let text_w = dialog.right - x - 20.0;
    p.text(
        &p.clip(&format!("卸载「{}」？", prompt.name), &p.fmt.body, text_w),
        rect(x, dialog.top + 16.0, text_w, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        // 这两句要**整句画得下**：框内宽 420 px，`NO_WRAP` + 不按矩形裁切，
        // 夹中间会留下一个没闭合的括号（这一版第一张屏证就是这样）。
        &p.clip(
            "插件包会被删除；设置可以留下，也可以一并删掉。",
            &p.fmt.caption,
            text_w,
        ),
        rect(x, dialog.top + 46.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    p.text(
        &p.clip("「一并删除」不可恢复；默认是留下。", &p.fmt.caption, text_w),
        rect(x, dialog.top + 68.0, text_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let labels = ["卸载，保留设置", "卸载并删除设置", "取消"];
    for (i, label) in labels.iter().enumerate() {
        let (bg, fg) = match i {
            1 => (&p.br.danger, &p.br.white),
            _ => (&p.br.header, &p.br.fg),
        };
        p.round(buttons[i], R_CONTROL, bg, Some(&p.br.border));
        p.text(label, buttons[i], &p.fmt.center_small, fg);
    }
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
