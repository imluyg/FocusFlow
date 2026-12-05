//! 剪贴板管理页视图（O1.1 从 `main.rs` 拆出，纯搬家不改逻辑）。
//!
//! 历史 / 收藏两档的列表、工具钮与页脚、`draw_clipboard_stats`（统计档）与
//! `draw_clip_thumb`（缩略图）都在这里；页面状态仍住在 `clipboard_page.rs`。
use crate::clipboard_page;
use crate::ui::widgets::{footer_count, rect};
use crate::{Ctl, ViewState, P, R_CARD, R_CONTROL};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(crate) fn draw_clipboard_page(
    p: &P<'_>,
    w: f32,
    h: f32,
    clip: &clipboard_page::ClipPage,
    vs: ViewState,
) {
    use clipboard_page::Mode;

    let lay = clipboard_page::layout_for(w, h);

    // 三个模式页签：历史 / 收藏 / 统计。
    for (i, mode) in clipboard_page::MODES.iter().enumerate() {
        let r = lay.tabs[i];
        let active = clip.mode == *mode;
        if active {
            p.round(r, R_CONTROL, &p.br.accent, None);
        } else {
            p.round(r, R_CONTROL, &p.br.card, Some(&p.br.border));
            if vs.ctl == Some(Ctl::ClipTab(i as u8)) {
                p.round(r, R_CONTROL, &p.br.hover, None);
            }
        }
        p.text(
            mode.label(),
            rect(r.left, r.top, r.right - r.left, r.bottom - r.top),
            &p.fmt.tab,
            if active { &p.br.white } else { &p.br.muted },
        );
    }

    // 搜索框：底框由主窗画，真正的输入是叠在上面的原生 EDIT（拿到焦点才显示）。
    if clip.mode != Mode::Stats {
        let sr = lay.search;
        p.round(sr, R_CONTROL, &p.br.card, Some(&p.br.border));
        let cue = if !clip.filter.trim().is_empty() {
            format!("筛选：{}", clip.filter)
        } else {
            "筛选历史 / 收藏（边打边筛）".to_string()
        };
        if !vs.clip_search_focused {
            let cue = p.clip(&cue, &p.fmt.caption, sr.right - sr.left - 20.0);
            p.text(
                &cue,
                rect(
                    sr.left + 10.0,
                    sr.top,
                    sr.right - sr.left - 20.0,
                    sr.bottom - sr.top,
                ),
                &p.fmt.caption,
                if clip.filter.trim().is_empty() {
                    &p.br.muted
                } else {
                    &p.br.fg
                },
            );
        }
    }

    // 工具钮：历史与收藏两套文案，同一份几何。
    if clip.mode != Mode::Stats {
        let labels: [&str; 6] = if clip.mode == Mode::History {
            ["复制", "固定", "删除", "存为收藏", "清空", "多选"]
        } else {
            ["复制", "重命名", "删除", "", "", "多选"]
        };
        let has_row = clip.selected().is_some();
        for (i, base) in labels.iter().enumerate() {
            if base.is_empty() {
                continue;
            }
            // 多选开着时这颗钮是出口，文案要说出来：用户找不到"怎么退出来"时会去按 Esc，
            // 而以前的 Esc 只会把窗口收进托盘。
            let label = if i == 5 && clip.multi {
                "退出多选"
            } else {
                *base
            };
            let r = lay.toolbar[i];
            let enabled = has_row || *base == "清空" || *base == "多选";
            p.round(r, R_CONTROL, &p.br.card, Some(&p.br.border));
            if vs.ctl == Some(Ctl::ClipBtn(i as u8)) && enabled {
                p.round(r, R_CONTROL, &p.br.hover, None);
            }
            p.text(
                label,
                rect(r.left, r.top, r.right - r.left, r.bottom - r.top),
                &p.fmt.caption,
                if enabled { &p.br.fg } else { &p.br.muted },
            );
        }
        if clip.multi {
            let count = clip.checked_count();
            p.text(
                &format!("已选 {count} 条"),
                rect(
                    lay.toolbar[5].right + 10.0,
                    lay.toolbar[5].top,
                    160.0,
                    lay.toolbar[5].bottom - lay.toolbar[5].top,
                ),
                &p.fmt.caption,
                &p.br.accent,
            );
        }
    }

    // 列表卡片
    let card = rect(
        lay.pad(),
        lay.list_top - 8.0,
        w - lay.pad() * 2.0,
        lay.list_bottom - (lay.list_top - 8.0),
    );
    p.card(card, R_CARD);

    match clip.mode {
        Mode::Stats => draw_clipboard_stats(p, clip, lay, w),
        _ => {
            let rows = clip.rows();
            if rows.is_empty() {
                // 读失败与"真的没有"不许共用一句：前者说读不出来，后者才说还没有。
                let msg = clipboard_page::ClipPage::empty_state_text(
                    clip.mode,
                    !clip.filter.trim().is_empty(),
                    clip.load_failed(),
                );
                p.text(
                    msg,
                    clipboard_page::empty_text_rect(&lay, w),
                    &p.fmt.body,
                    &p.br.muted,
                );
            } else {
                let visible = lay.rows.min(rows.len().saturating_sub(clip.scroll));
                // 失效检查只为画出来的行做（见 `ClipPage::missing_files_for`）；这里
                // 数一下"这次现问了磁盘且真有失效"的行，验收脚本靠这行日志判屏上标了。
                let mut fresh_missing_rows = 0usize;
                for i in 0..visible {
                    let idx = clip.scroll + i;
                    let Some(row) = rows.get(idx) else { break };
                    let top = lay.list_top + i as f32 * lay.row_h;
                    let selected = !clip.multi && idx == clip.sel;
                    let checked = clip.multi && clip.checked.contains(&row.id);
                    // 多选里 ✓ 只说明"勾了"，不说明键盘现在停在哪一行（↑↓ 只挪焦点）。
                    let focused = clip.multi && idx == clip.sel;
                    let rr = rect(lay.pad() + 4.0, top, w - lay.pad() * 2.0 - 8.0, lay.row_h);
                    if selected || checked {
                        p.round(rr, R_CONTROL, &p.br.hover, None);
                    }
                    if focused {
                        p.outline(rr, R_CONTROL, &p.br.accent, 1.5);
                    }
                    let mut left = rr.left + 8.0;
                    if clip.multi {
                        p.text(
                            if checked { "✓" } else { "○" },
                            rect(left, top + 9.0, 18.0, 20.0),
                            &p.fmt.caption,
                            if checked { &p.br.accent } else { &p.br.muted },
                        );
                        left += 22.0;
                    }
                    if clip.mode == Mode::History {
                        // 类型列：图片有缩略图就画图，否则画一个「图」「件」小签。
                        // 位置对所有行都留出来，时间/来源列不会随类型左右跳。
                        if row.kind != focusflow_core::clipboard::ClipKind::Text {
                            let slot = rect(left, top + 6.0, 28.0, rr.bottom - 6.0 - (top + 6.0));
                            let drew = row
                                .thumb_path
                                .as_deref()
                                .and_then(|path| clip.thumb(path))
                                .is_some_and(|t| draw_clip_thumb(p, &t, slot));
                            if !drew {
                                p.round(slot, R_CONTROL, &p.br.card, Some(&p.br.border));
                                p.text(
                                    clipboard_page::kind_badge(row.kind),
                                    slot,
                                    &p.fmt.caption,
                                    &p.br.accent,
                                );
                            }
                        }
                        left += 30.0;
                        p.text(
                            &row.time,
                            rect(left, top + 9.0, 86.0, 20.0),
                            &p.fmt.caption,
                            &p.br.muted,
                        );
                        let source = p.clip(&row.source, &p.fmt.caption, 112.0);
                        p.text(
                            &source,
                            rect(left + 88.0, top + 9.0, 112.0, 20.0),
                            &p.fmt.caption,
                            &p.br.muted,
                        );
                        let (missing, fresh) = clip.missing_files_for(row);
                        if fresh && missing > 0 {
                            fresh_missing_rows += 1;
                        }
                        let preview = clipboard_page::row_preview(row, missing);
                        let preview = p.clip(
                            &preview,
                            &p.fmt.body,
                            (rr.right - left - 88.0 - 112.0 - 26.0).max(20.0),
                        );
                        p.text(
                            &preview,
                            rect(
                                left + 202.0,
                                top + 8.0,
                                rr.right - left - 202.0 - 26.0,
                                22.0,
                            ),
                            &p.fmt.body,
                            &p.br.fg,
                        );
                        if row.pinned {
                            p.text(
                                "★",
                                rect(rr.right - 24.0, top + 8.0, 18.0, 20.0),
                                &p.fmt.caption,
                                &p.br.accent,
                            );
                        }
                    } else {
                        let name = p.clip(&row.name, &p.fmt.body, 180.0);
                        p.text(
                            &name,
                            rect(left, top + 8.0, 180.0, 22.0),
                            &p.fmt.body,
                            &p.br.fg,
                        );
                        let preview = clipboard_page::preview_text(&row.content);
                        let preview = p.clip(
                            &preview,
                            &p.fmt.caption,
                            (rr.right - left - 188.0).max(20.0),
                        );
                        p.text(
                            &preview,
                            rect(left + 188.0, top + 9.0, rr.right - left - 188.0, 20.0),
                            &p.fmt.caption,
                            &p.br.muted,
                        );
                    }
                }
                if fresh_missing_rows > 0 {
                    crate::tracing_note(&format!("clip_page_missing_files n={fresh_missing_rows}"));
                }
            }
        }
    }

    // 底部：状态 / 条数 / 暂停与筛选口径。
    let total = clip.rows().len();
    // 多选里报"勾了几条"；没进多选时焦点行就是唯一目标。
    let selected = if clip.multi {
        clip.checked_count()
    } else {
        usize::from(clip.selected().is_some())
    };
    let mut footer = if let Some(status) = &clip.status {
        status.clone()
    } else if clip.multi {
        // 三个手势各管什么，一句话说全：收藏页焦点行是"复制/改名"的目标，历史页
        // 没有改名；勾选（没勾时退回焦点行）是删除（历史页还有固定）的目标。
        if clip.mode == Mode::Snippets {
            format!(
                "已勾选 {selected} 条 · 焦点行：复制/改名 · 勾选（无勾时焦点行）：删除 · Space 勾选 · Esc 退出多选"
            )
        } else {
            format!(
                "已勾选 {selected} 条 · 焦点行：复制/存为收藏 · 勾选（无勾时焦点行）：删除/固定 · Space 勾选 · Esc 退出多选"
            )
        }
    } else {
        match clip.mode {
            Mode::History => {
                "↑↓ 选择 · Enter 复制 · Del 删除 · Ctrl+P 固定 · Tab 切模式".to_string()
            }
            Mode::Snippets => "↑↓ 选择 · Enter 复制 · Del 删除 · Tab 切模式".to_string(),
            Mode::Stats => "Tab 切回历史 · 只统计次数，不展示内容".to_string(),
        }
    };
    if clip.mode != Mode::Stats {
        footer.push_str(" · ");
        footer.push_str(&footer_count(total, clip.load_failed()));
        if !clip.filter.trim().is_empty() {
            footer.push_str(" · 已筛选");
        }
    }
    if focusflow_core::clipboard::is_paused() {
        footer.push_str(" · 记录已暂停");
        if let Some(left) = clipboard_page::format_remaining(
            focusflow_core::clipboard::pause_until_ms(),
            focusflow_core::clipboard::now_ms(),
        ) {
            footer.push_str(&format!("（剩 {left}）"));
        }
    }
    if let Some(note) =
        focusflow_core::clipboard::capture_notice(focusflow_core::clipboard::now_ms())
    {
        // 这一笔没收进来的原因：60 秒内看得见、成功收录一次就清，不永久顶页脚。
        footer = format!("{note} · {footer}");
    }
    if let Some(why) = focusflow_core::clipboard::watcher_fault() {
        // 排在最前面：页脚会被夹取，把结论放尾部会被省略号吃掉。原因限一句，
        // 全文在日志里。
        let why: String = why.chars().take(40).collect();
        footer = format!("监听未运行（复制不会收录）：{why} · {footer}");
    }
    // 页脚分两槽：右侧 x/y 是固定宽度的位置读数，左侧正文只能用到它前面 ——
    // 以前两段各自按整窗宽画，长句会从左槽伸到右槽底下。
    let right_w = if clip.mode != Mode::Stats { 70.0 } else { 0.0 };
    let left_w = (w - lay.pad() * 2.0 - right_w - 8.0).max(20.0);
    let footer = p.clip(&footer, &p.fmt.caption, left_w);
    p.text(
        &footer,
        rect(lay.pad(), lay.footer_y, left_w, 20.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    if right_w > 0.0 {
        let pos = if total == 0 {
            "0/0".to_string()
        } else {
            format!("{}/{}", (clip.scroll + lay.rows).min(total), total)
        };
        p.text(
            &pos,
            rect(w - lay.pad() - 70.0, lay.footer_y, 60.0, 20.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
}

/// 第 8 页：剪贴板管理。列表/模式/多选的状态在 `clipboard_page.rs`，这里只排版。
/// 把一份已解码的缩略图画进 `r`（等比缩放、居中）。建位图失败就当这一张没有，
/// 调用方会退回文字徽标 —— 缩略图是加分项，不该让整行画不出来。
pub(crate) fn draw_clip_thumb(p: &P<'_>, t: &clipboard_page::Thumb, r: D2D_RECT_F) -> bool {
    if t.w == 0 || t.h == 0 || r.right <= r.left || r.bottom <= r.top {
        return false;
    }
    // D2D 的预乘 alpha：直通会把半透明缩略图画成一圈黑边。
    let mut bgra = Vec::with_capacity(t.rgba.len());
    for px in t.rgba.as_chunks::<4>().0 {
        let a = px[3] as u32;
        let f = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        bgra.extend_from_slice(&[f(px[2]), f(px[1]), f(px[0]), a as u8]);
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        let Ok(bmp) = p.rt.CreateBitmap(
            D2D_SIZE_U {
                width: t.w,
                height: t.h,
            },
            Some(bgra.as_ptr() as *const core::ffi::c_void),
            t.w * 4,
            &props,
        ) else {
            return false;
        };
        let bw = r.right - r.left;
        let bh = r.bottom - r.top;
        let scale = (bw / t.w as f32).min(bh / t.h as f32);
        let (dw, dh) = (t.w as f32 * scale, t.h as f32 * scale);
        let dest = D2D_RECT_F {
            left: r.left + (bw - dw) / 2.0,
            top: r.top + (bh - dh) / 2.0,
            right: r.left + (bw + dw) / 2.0,
            bottom: r.top + (bh + dh) / 2.0,
        };
        p.rt.DrawBitmap(
            &bmp,
            Some(&dest),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
    true
}

pub(crate) fn draw_clipboard_stats(
    p: &P<'_>,
    clip: &clipboard_page::ClipPage,
    lay: clipboard_page::Layout,
    w: f32,
) {
    let Some(s) = &clip.stats else {
        p.text(
            "统计读不出来",
            clipboard_page::empty_text_rect(&lay, w),
            &p.fmt.body,
            &p.br.muted,
        );
        return;
    };
    let lines = [
        format!("今日复制 {} 次", s.today),
        format!("最近 {} 天 {} 次", s.window_days, s.window_count),
        format!(
            "库里 {} 条（固定 {} 条） · {} {} 次",
            s.total_items,
            s.pinned_items,
            focusflow_core::clipboard::TOTAL_COPIES_LABEL,
            s.total_copies
        ),
    ];
    let mut y = lay.list_top + 8.0;
    for line in &lines {
        p.text(
            line,
            rect(lay.pad() + 8.0, y, w - lay.pad() * 2.0 - 16.0, 22.0),
            &p.fmt.body,
            &p.br.fg,
        );
        y += 26.0;
    }
    y += 8.0;
    p.text(
        "来源（最近 7 天）",
        rect(lay.pad() + 8.0, y, w - lay.pad() * 2.0, 20.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    y += 24.0;
    if s.per_app.is_empty() {
        p.text(
            "还没有来源数据",
            rect(lay.pad() + 8.0, y, w - lay.pad() * 2.0, 20.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        return;
    }
    for (app, count) in &s.per_app {
        let name = if app.is_empty() { "未知来源" } else { app };
        p.text(
            &p.clip(
                &format!("{name} · {count} 次"),
                &p.fmt.caption,
                w - lay.pad() * 2.0 - 16.0,
            ),
            rect(lay.pad() + 8.0, y, w - lay.pad() * 2.0 - 16.0, 20.0),
            &p.fmt.caption,
            &p.br.fg,
        );
        y += 22.0;
    }
}
