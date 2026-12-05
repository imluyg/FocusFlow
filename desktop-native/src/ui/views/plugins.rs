//! 插件页「列表」档的绘制（O1.1 从 `main.rs` 拆出，纯搬家不改逻辑）。
//!
//! 页面的几何、格子表（`plugin_slots`）与命中测试仍留在 `main.rs`：这里只按清单把一屏画出来。
use crate::ui::widgets::rect;
use crate::{
    content_card, content_top, draw_vscroll, note_tooltip, plugin_detail_rect, plugin_geom,
    plugin_grant_rect, plugin_heading, plugin_install_rect, plugin_row_rect, plugin_slots,
    PluginRow, PluginSlot, ViewState, P, R_CARD, R_CONTROL, V_PLUGINS,
};
use windows::Win32::Graphics::Direct2D::Common::*;

pub(crate) fn draw_plugins(
    p: &P<'_>,
    w: f32,
    h: f32,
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

    let (list_top, row_h, max_rows) = plugin_geom(w, h);
    // 一列格子 = 两栏表头 + 各行（[`plugin_slots`]）。滚动与命中都按**格子**走，
    // 而 `vs.sel` / `vs.hover` 记的还是行号 —— 表头不能被选中，也不该顶掉一行的名额。
    let slots = plugin_slots(rows);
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
            rect(card.left, card.top + 120.0, card.right - card.left, 20.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
}
