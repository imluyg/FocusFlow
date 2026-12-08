//! 剪贴板弹窗的绘制（从 `clipboard_popup.rs` 抽出，逻辑未改）。
//!
//! `paint` 取 DC、`draw` 铺底与分区、`draw_rows` 画条目、`draw_stats` 画统计条、`draw_str`/`fill`/
//! `rect` 是最小的 GDI 助手。所有取数都走 `State`，这里不推进状态机。
use super::*;

// ---------------------------------------------------------------------------
// 绘制
// ---------------------------------------------------------------------------

pub(super) fn paint(hwnd: HWND) {
    let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    unsafe {
        let _ = with_state(hwnd, |st| draw(hdc, hwnd, st));
        let _ = EndPaint(hwnd, &ps);
    }
}

/// 页脚右侧状态槽的宽度（DIP）：字号随 DPI 放大，槽也必须跟着放大，
/// 否则 150% 下同一句话会被多省略一截。
pub(super) const FOOTER_NOTE_DIP: f32 = 260.0;

/// 弹窗底栏两槽的几何：右侧状态占固定的 DIP 宽度，左侧正文让出那块再加 8px 间隔。
pub(super) fn footer_slots(w: i32, pad: i32, right_present: bool, dpi: f32) -> (i32, i32) {
    let right_w = if right_present {
        (FOOTER_NOTE_DIP * dpi / 96.0).round() as i32
    } else {
        0
    };
    let gap = if right_present { 8 } else { 0 };
    let left_w = (w - pad * 2 - right_w - gap).max(20);
    (left_w, w - pad - right_w)
}

/// 标题右侧那一格计数。
///
/// 读失败时列表已经被清空，照 `len()` 念就是「0 条」—— 与下面那句「这一轮没读出来」
/// 同一屏互相打脸，还会把"库打不开"说成"你没有记录"。真没记录时才念 0。
pub(super) fn header_count(mode: Mode, len: usize, load_failed: bool) -> String {
    match mode {
        Mode::Stats => String::new(),
        Mode::History | Mode::Snippets if load_failed => "读不出来".to_string(),
        Mode::History | Mode::Snippets => format!("{len} 条"),
    }
}

pub(super) unsafe fn draw(hdc: HDC, hwnd: HWND, st: &mut State) {
    let (w, h) = client_size(hwnd);
    let lay = layout_for(w, h, st.dpi);
    let bg = CreateSolidBrush(st.pal.bg);
    let card = CreateSolidBrush(st.pal.card);
    let line = CreateSolidBrush(st.pal.line);
    let accent = CreateSolidBrush(st.pal.accent);
    let selected = CreateSolidBrush(st.pal.selected);

    fill(hdc, 0, 0, w, h, bg);

    // 标题 + 当前模式
    let title = match st.mode {
        Mode::History => "剪贴板历史",
        Mode::Snippets => "收藏",
        Mode::Stats => "剪贴板统计",
    };
    let count = header_count(st.mode, st.rows().len(), st.load_failed());
    draw_str(
        hdc,
        title,
        &rect(lay.pad, 12, 240, 24),
        st.pal.text,
        st.font,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    if !count.is_empty() {
        draw_str(
            hdc,
            &count,
            &rect(w - lay.pad - 120, 14, 120, 20),
            st.pal.muted,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }

    // 搜索框底（EDIT 子窗自己画字）
    if st.mode == Mode::History {
        fill(
            hdc,
            lay.search.left,
            lay.search.top,
            lay.search.right,
            lay.search.bottom,
            card,
        );
        let _ = FrameRect(hdc, &lay.search, line);
    }

    match st.mode {
        Mode::Stats => draw_stats(hdc, st, lay, w),
        _ => draw_rows(hdc, st, lay, w, card, selected),
    }

    // 底部提示 / 状态
    let mut footer = if let Some(status) = &st.status {
        status.clone()
    } else {
        match st.mode {
            Mode::History => {
                history_footer(focusflow_core::clipboard::auto_paste_enabled()).to_string()
            }
            Mode::Snippets => "Enter 复制收藏 · Del 删除 · Tab 统计 · Esc 关闭".to_string(),
            Mode::Stats => "Tab 回历史 · Esc 关闭".to_string(),
        }
    };
    if focusflow_core::clipboard::is_paused() {
        footer.push_str(" · 记录已暂停");
    }
    if let Some(note) =
        focusflow_core::clipboard::capture_notice(focusflow_core::clipboard::now_ms())
    {
        // 这一笔没收进来的原因：最多占 60 秒，成功收录一次就清。
        footer = format!("{note} · {footer}");
    }
    let right_note = if !focusflow_core::config::instance().get_bool("clipboard", "enabled", true) {
        Some("记录已关闭（只显示已有条目）".to_string())
    } else {
        // 监听线程起不来/退出：旧记录还画得出来，但新的复制一条都不会进来。
        focusflow_core::clipboard::watcher_fault().map(|why| format!("监听未运行：{why}"))
    };
    // 页脚分两槽：右侧状态是固定宽度，左侧正文只能用到它前面 —— 右边那句
    // 以前直接盖在整宽正文上，关掉记录/监听坏掉时两行字叠在一起。
    let (left_w, right_x) = footer_slots(w, lay.pad, right_note.is_some(), st.dpi);
    let muted = st.pal.muted;
    draw_str(
        hdc,
        &footer,
        &rect(lay.pad, lay.footer_top, left_w, 20),
        muted,
        st.font_small,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    if let Some(note) = right_note {
        draw_str(
            hdc,
            &note,
            &rect(
                right_x,
                lay.footer_top,
                (FOOTER_NOTE_DIP * st.dpi / 96.0).round() as i32,
                20,
            ),
            st.pal.accent,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }

    let _ = DeleteObject(HGDIOBJ(bg.0));
    let _ = DeleteObject(HGDIOBJ(card.0));
    let _ = DeleteObject(HGDIOBJ(line.0));
    let _ = DeleteObject(HGDIOBJ(accent.0));
    let _ = DeleteObject(HGDIOBJ(selected.0));
}

pub(super) unsafe fn draw_rows(
    hdc: HDC,
    st: &mut State,
    lay: Layout,
    w: i32,
    card: HBRUSH,
    selected: HBRUSH,
) {
    let list_bottom = lay.list_top + lay.row_h * lay.rows as i32;
    fill(hdc, lay.pad, lay.list_top, w - lay.pad, list_bottom, card);

    let len = st.rows().len();
    if len == 0 {
        let msg = if st.load_failed() {
            // 读失败时列表也是空的，但这句话不能说成"还没有"。
            match st.mode {
                Mode::History => "历史这一轮没读出来（稍后重开这一页再试）",
                Mode::Snippets => "收藏这一轮没读出来（稍后重开这一页再试）",
                Mode::Stats => "",
            }
        } else if st.mode == Mode::History && !st.query.trim().is_empty() {
            "没有匹配的记录"
        } else if st.mode == Mode::Snippets {
            "还没有收藏：在历史条目上右键「存为收藏」"
        } else {
            "还没有记录：复制一段文字试试"
        };
        let text = st.pal.muted;
        let font = st.font_small;
        draw_str(
            hdc,
            msg,
            &rect(lay.pad + 8, lay.list_top + 18, w - lay.pad * 2 - 16, 24),
            text,
            font,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        return;
    }

    let visible = lay.rows.min(len.saturating_sub(st.scroll));
    // 只对将要画出来的文件行问磁盘：500 条历史每条最多 20 个路径，全查会卡住每一键。
    st.fill_missing_visible(st.scroll, visible);
    let rows = match st.mode {
        Mode::History => &st.history,
        Mode::Snippets => &st.snippets,
        Mode::Stats => return,
    };
    for i in 0..visible {
        let idx = st.scroll + i;
        let Some(row) = rows.get(idx) else { break };
        let top = lay.list_top + i as i32 * lay.row_h;
        if idx == st.sel {
            fill(hdc, lay.pad, top, w - lay.pad, top + lay.row_h, selected);
        }
        let text_color = st.pal.text;
        let muted = st.pal.muted;
        let pin_color = st.pal.accent;
        let font = st.font_small;
        if st.mode == Mode::History {
            let time_w = 86;
            let source_w = 118;
            draw_str(
                hdc,
                &row.time,
                &rect(lay.pad + 8, top + 9, time_w, 18),
                muted,
                font,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            draw_str(
                hdc,
                &row.source,
                &rect(lay.pad + 8 + time_w, top + 9, source_w, 18),
                muted,
                font,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            let preview = row_label(row);
            draw_str(
                hdc,
                &preview,
                &rect(
                    lay.pad + 8 + time_w + source_w,
                    top + 9,
                    (w - lay.pad * 2 - 16 - time_w - source_w - 28).max(20),
                    18,
                ),
                text_color,
                font,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if row.pinned {
                draw_str(
                    hdc,
                    "★",
                    &rect(w - lay.pad - 28, top + 8, 20, 20),
                    pin_color,
                    font,
                    DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                );
            }
        } else {
            let name_w = 160;
            draw_str(
                hdc,
                &row.name,
                &rect(lay.pad + 8, top + 9, name_w, 18),
                text_color,
                font,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            let preview = preview_text(&row.content);
            draw_str(
                hdc,
                &preview,
                &rect(
                    lay.pad + 8 + name_w,
                    top + 9,
                    (w - lay.pad * 2 - 16 - name_w).max(20),
                    18,
                ),
                muted,
                font,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
    }

    // 细分割线 + 滚动指示
    let line = CreateSolidBrush(st.pal.line);
    for i in 1..=visible {
        let y = lay.list_top + i as i32 * lay.row_h;
        // `fill` 的四个参数是左/上/右/下；用 `rect(左, 上, 宽, 高)` 会把宽高再当坐标加一遍，
        // 症状是一整块灰色矩形盖住列表（屏证逮到的）。
        fill(hdc, lay.pad + 8, y, w - lay.pad - 8, y + 1, line);
    }
    let _ = DeleteObject(HGDIOBJ(line.0));
    if rows.len() > lay.rows {
        let label = format!("{}/{}", st.scroll + visible, rows.len());
        draw_str(
            hdc,
            &label,
            &rect(w - lay.pad - 70, lay.footer_top - 18, 60, 16),
            st.pal.muted,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
}

pub(super) fn draw_stats(hdc: HDC, st: &mut State, lay: Layout, w: i32) {
    let Some(s) = &st.stats else {
        draw_str(
            hdc,
            "统计读不出来",
            &rect(lay.pad + 8, lay.list_top + 18, w - lay.pad * 2, 24),
            st.pal.muted,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
        return;
    };
    let lines = vec![
        format!("今日复制 {} 次", s.today),
        format!("最近 {} 天 {} 次", s.window_days, s.window_count),
        format!(
            "库里 {} 条（固定 {} 条） · {} {} 次",
            s.total_items,
            s.pinned_items,
            clipboard::TOTAL_COPIES_LABEL,
            s.total_copies
        ),
    ];
    let mut y = lay.list_top + 10;
    for line in &lines {
        draw_str(
            hdc,
            line,
            &rect(lay.pad + 8, y, w - lay.pad * 2 - 16, 22),
            st.pal.text,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        y += 26;
    }
    y += 8;
    draw_str(
        hdc,
        "来源（最近 7 天）",
        &rect(lay.pad + 8, y, w - lay.pad * 2, 20),
        st.pal.muted,
        st.font_small,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    y += 24;
    if s.per_app.is_empty() {
        draw_str(
            hdc,
            "还没有来源数据",
            &rect(lay.pad + 8, y, w - lay.pad * 2, 20),
            st.pal.muted,
            st.font_small,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    } else {
        for (app, count) in &s.per_app {
            let name = if app.is_empty() { "未知来源" } else { app };
            let line = format!("{name} · {count} 次");
            draw_str(
                hdc,
                &line,
                &rect(lay.pad + 8, y, w - lay.pad * 2 - 16, 20),
                st.pal.text,
                st.font_small,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            y += 22;
        }
    }
}

pub(super) fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width.max(0),
        bottom: top + height.max(0),
    }
}

pub(super) fn fill(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32, brush: HBRUSH) {
    let r = RECT {
        left,
        top,
        right,
        bottom,
    };
    unsafe {
        let _ = FillRect(hdc, &r, brush);
    }
}

pub(super) fn draw_str(
    hdc: HDC,
    text: &str,
    r: &RECT,
    color: COLORREF,
    font: HFONT,
    flags: DRAW_TEXT_FORMAT,
) {
    if text.is_empty() {
        return;
    }
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rr = *r;
        DrawTextW(hdc, &mut wide, &mut rr, flags);
        SelectObject(hdc, old);
    }
}
