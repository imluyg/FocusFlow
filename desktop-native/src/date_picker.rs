//! 日期选择器（插件模态里 kind = "date"）（从 `main.rs` 抽出，逻辑未改）。
//!
//! 一个自绘的六行七列月历窗：上下月、今天、按格选中；尺寸与格子几何全是纯函数，
//! 状态只有一份 `DATE_PICK`（同一时刻只可能开一个）。
use crate::*;

// ===== 日期选择器（插件模态里 kind = "date"） =====
//
// 记账本的「日期」原先是一个自由文本输入框：要手打 `2026-8-6`，格式错了插件还得回一句
// "这一条没生效"。这里给一个真日历：点开就是一格一格的月份，选哪天就回写哪天。
// 与行内 EDIT 一样，它必须是**顶层弹出窗**（主窗是 DComp 合成，子窗口会被盖住）。

pub(crate) const DATE_PICK_CLASS: PCWSTR = w!("FocusFlowDatePick");
pub(crate) const DP_W: f32 = 280.0;
pub(crate) const DP_PAD: f32 = 8.0;
pub(crate) const DP_HEAD_H: f32 = 34.0;
pub(crate) const DP_WEEK_H: f32 = 22.0;
pub(crate) const DP_ROW_H: f32 = 28.0;
pub(crate) const DP_FOOT_H: f32 = 28.0;
pub(crate) const DP_COLS: usize = 7;
pub(crate) const DP_ROWS: usize = 6;
pub(crate) const DP_WEEK_LABELS: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];

pub(crate) fn dp_size() -> (f32, f32) {
    (
        DP_W,
        DP_HEAD_H + DP_WEEK_H + DP_ROW_H * DP_ROWS as f32 + DP_FOOT_H,
    )
}

pub(crate) fn dp_cell_w() -> f32 {
    (DP_W - DP_PAD * 2.0) / DP_COLS as f32
}

pub(crate) fn dp_cell_rect(i: usize, s: f32) -> D2D_RECT_F {
    let col = (i % DP_COLS) as f32;
    let row = (i / DP_COLS) as f32;
    rect(
        (DP_PAD + col * dp_cell_w()) * s,
        (DP_HEAD_H + DP_WEEK_H + row * DP_ROW_H) * s,
        dp_cell_w() * s,
        DP_ROW_H * s,
    )
}

pub(crate) fn dp_prev_rect(s: f32) -> D2D_RECT_F {
    rect(DP_PAD * s, 7.0 * s, 24.0 * s, 20.0 * s)
}

pub(crate) fn dp_next_rect(s: f32) -> D2D_RECT_F {
    rect((DP_W - DP_PAD - 24.0) * s, 7.0 * s, 24.0 * s, 20.0 * s)
}

pub(crate) fn dp_today_rect(s: f32) -> D2D_RECT_F {
    rect(
        DP_PAD * s,
        (DP_HEAD_H + DP_WEEK_H + DP_ROW_H * DP_ROWS as f32 + 3.0) * s,
        52.0 * s,
        20.0 * s,
    )
}

/// 一年 12 个月的加减（`delta` 按月算，跨年自动进位/借位）。
///
/// 年份来自插件交回 / 用户手输的字段值，可以写到 `i32::MAX` 这种量级：整年乘 12 在
/// `i32` 上会溢出 —— debug 是 panic，release 是 `panic = "abort"`，翻一下月整个程序
/// 就没了。用 i64 算完再把结果夹回 `0001-01..=9999-12`：这一档之外的年份日历画得出来
/// 也没有意义。
pub(crate) fn dp_month_add(year: i32, month: u32, delta: i32) -> (i32, u32) {
    // 先把“月份序号”夹进可表示区间，再拆年/月。旧写法先拆再夹年份：在 `9999-12`
    // 按“下个月”会先算到 10000-01、再把年夹成 9999 ⇒ 显示 `9999-01`（从十二月
    // 跳回一月）；`0001-01` 按“上个月”同理跳成 `0001-12`。边界上的箭头应当原地不动。
    let total =
        (i64::from(year) * 12 + i64::from(month) - 1 + i64::from(delta)).clamp(12, 9999 * 12 + 11);
    (
        total.div_euclid(12) as i32,
        (total.rem_euclid(12) + 1) as u32,
    )
}

pub(crate) fn dp_days_in_month(year: i32, month: u32) -> u32 {
    if !(1..=12).contains(&month) {
        return 30;
    }
    match month {
        // 闰年直接问日期构造器：2 月 29 日能造出来就是闰年（不手抄世纪年规则）。
        2 => {
            if chrono::NaiveDate::from_ymd_opt(year, 2, 29).is_some() {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        // 旧写法靠“下个月 1 号减本月 1 号”，9999-12 的 10000-01 构造失败就
        // 退成 30 —— 年份夹到 9999 之后这是可达的边界。
        _ => 31,
    }
}

pub(crate) fn dp_first_weekday(year: i32, month: u32) -> usize {
    use chrono::Datelike;
    chrono::NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.weekday().num_days_from_monday() as usize)
        .unwrap_or(0)
}

pub(crate) fn dp_today() -> (i32, u32, u32) {
    use chrono::Datelike;
    let d = chrono::Local::now().date_naive();
    (d.year(), d.month(), d.day())
}

/// 从字段当前值猜出要看哪个月：认 `YYYY-M-D`（补不补零都行），认不出来就落在今天。
pub(crate) fn dp_parse(value: &str) -> (i32, u32, Option<(i32, u32, u32)>) {
    let mut it = value.trim().split('-');
    let year = it.next().and_then(|s| s.trim().parse::<i32>().ok());
    let month = it.next().and_then(|s| s.trim().parse::<u32>().ok());
    let day = it.next().and_then(|s| s.trim().parse::<u32>().ok());
    if let (Some(year), Some(month)) = (year, month) {
        // 年份也来自字段值：`999999999-01-01` 这种写法要退回今天，而不是把日历
        // 开在一个翻月会溢出的年份上（见 `dp_month_add` 那段）。
        if (1..=9999).contains(&year) && (1..=12).contains(&month) {
            let selected = day
                .filter(|d| (1..=dp_days_in_month(year, month)).contains(d))
                .map(|d| (year, month, d));
            return (year, month, selected);
        }
    }
    let (y, m, _) = dp_today();
    (y, m, None)
}

pub(crate) struct DatePickState {
    /// 主窗句柄（宿主属主）。存 isize 是为了让这份状态能放进 `static Mutex`。
    pub(crate) owner: isize,
    pub(crate) plugin: String,
    pub(crate) field: String,
    pub(crate) year: i32,
    pub(crate) month: u32,
    pub(crate) selected: Option<(i32, u32, u32)>,
    pub(crate) scale: f32,
}

pub(crate) static DATE_PICK: Mutex<Option<DatePickState>> = Mutex::new(None);

pub(crate) fn dp_close(hwnd: HWND) {
    if let Ok(mut g) = DATE_PICK.lock() {
        *g = None;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

pub(crate) fn dp_text(hdc: HDC, font: HFONT, text: &str, r: D2D_RECT_F, color: COLORREF) {
    let wide = HSTRING::from(text);
    let mut sz = SIZE::default();
    unsafe {
        SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
        let x = r.left + ((r.right - r.left) - sz.cx as f32) / 2.0;
        let y = r.top + ((r.bottom - r.top) - sz.cy as f32) / 2.0;
        let _ = TextOutW(hdc, x.round() as i32, y.round() as i32, &wide);
    }
}

pub(crate) unsafe extern "system" fn date_pick_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let st = DATE_PICK.lock().ok().and_then(|g| {
                    g.as_ref()
                        .map(|s| (s.owner, s.year, s.month, s.selected, s.scale))
                });
                if let Some((owner, year, month, selected, scale)) = st {
                    let owner_hwnd = HWND(owner as *mut core::ffi::c_void);
                    if let Some(app) = app_ptr(owner_hwnd) {
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let bg = app.edit_bg;
                        let border = app.edit_border;
                        let fg = app.edit_fg;
                        let white = COLORREF(0x00FF_FFFF);
                        let muted = COLORREF(0x0080_8080);
                        if !bg.is_invalid() {
                            let _ = FillRect(hdc, &rc, bg);
                        }
                        if !border.is_invalid() {
                            let _ = FrameRect(hdc, &rc, border);
                        }
                        dp_text(hdc, app.ui_font, "<", dp_prev_rect(scale), fg);
                        dp_text(hdc, app.ui_font, ">", dp_next_rect(scale), fg);
                        dp_text(
                            hdc,
                            app.ui_font,
                            &format!("{year} 年 {month} 月"),
                            rect(
                                (DP_PAD + 30.0) * scale,
                                7.0 * scale,
                                (DP_W - 2.0 * (DP_PAD + 30.0)) * scale,
                                20.0 * scale,
                            ),
                            fg,
                        );
                        for (i, label) in DP_WEEK_LABELS.iter().enumerate() {
                            dp_text(
                                hdc,
                                app.ui_font,
                                label,
                                rect(
                                    (DP_PAD + i as f32 * dp_cell_w()) * scale,
                                    (DP_HEAD_H + 2.0) * scale,
                                    dp_cell_w() * scale,
                                    18.0 * scale,
                                ),
                                muted,
                            );
                        }
                        let first = dp_first_weekday(year, month);
                        let days = dp_days_in_month(year, month) as i32;
                        let (ty, tm, td) = dp_today();
                        for i in 0..DP_ROWS * DP_COLS {
                            let day = i as i32 - first as i32 + 1;
                            let cell = dp_cell_rect(i, scale);
                            if day >= 1 && day <= days {
                                let picked = selected == Some((year, month, day as u32));
                                if picked && !border.is_invalid() {
                                    let _ = FillRect(hdc, &cell_inset(cell, 2.0 * scale), border);
                                } else if (year, month, day as u32) == (ty, tm, td)
                                    && !border.is_invalid()
                                {
                                    let _ = FrameRect(hdc, &cell_inset(cell, 2.0 * scale), border);
                                }
                                dp_text(
                                    hdc,
                                    app.ui_font,
                                    &day.to_string(),
                                    cell,
                                    if picked { white } else { fg },
                                );
                            }
                        }
                        dp_text(hdc, app.ui_font, "今天", dp_today_rect(scale), fg);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (l.0 & 0xFFFF) as u16 as i16 as f32;
                let y = ((l.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                let st = DATE_PICK.lock().ok().and_then(|g| {
                    g.as_ref().map(|s| {
                        (
                            s.owner,
                            s.plugin.clone(),
                            s.field.clone(),
                            s.year,
                            s.month,
                            s.scale,
                        )
                    })
                });
                let Some((owner, plugin, field, year, month, scale)) = st else {
                    return LRESULT(0);
                };
                if hit(dp_prev_rect(scale), x, y) {
                    let (ny, nm) = dp_month_add(year, month, -1);
                    if let Ok(mut g) = DATE_PICK.lock() {
                        if let Some(s) = g.as_mut() {
                            s.year = ny;
                            s.month = nm;
                        }
                    }
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }
                if hit(dp_next_rect(scale), x, y) {
                    let (ny, nm) = dp_month_add(year, month, 1);
                    if let Ok(mut g) = DATE_PICK.lock() {
                        if let Some(s) = g.as_mut() {
                            s.year = ny;
                            s.month = nm;
                        }
                    }
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }
                if hit(dp_today_rect(scale), x, y) {
                    let (ty, tm, td) = dp_today();
                    let date = format!("{ty:04}-{tm:02}-{td:02}");
                    let owner_hwnd = HWND(owner as *mut core::ffi::c_void);
                    if let Some(app) = app_ptr(owner_hwnd) {
                        app.set_plugin_field(owner_hwnd, &plugin, &field, &date);
                    }
                    dp_close(hwnd);
                    let _ = SetForegroundWindow(owner_hwnd);
                    return LRESULT(0);
                }
                let first = dp_first_weekday(year, month);
                let days = dp_days_in_month(year, month) as i32;
                for i in 0..DP_ROWS * DP_COLS {
                    if !hit(dp_cell_rect(i, scale), x, y) {
                        continue;
                    }
                    let day = i as i32 - first as i32 + 1;
                    if day >= 1 && day <= days {
                        let date = format!("{year:04}-{month:02}-{day:02}");
                        let owner_hwnd = HWND(owner as *mut core::ffi::c_void);
                        if let Some(app) = app_ptr(owner_hwnd) {
                            app.set_plugin_field(owner_hwnd, &plugin, &field, &date);
                        }
                        dp_close(hwnd);
                        let _ = SetForegroundWindow(owner_hwnd);
                    }
                    return LRESULT(0);
                }
                LRESULT(0)
            }
            WM_KEYDOWN if w.0 == 0x1B => {
                dp_close(hwnd);
                LRESULT(0)
            }
            WM_ACTIVATE if (w.0 & 0xFFFF) == 0 => {
                dp_close(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

/// 把矩形四边各缩 `inset`（像素）：日历格子里那圈高亮/描边不贴到邻居格上。
pub(crate) fn cell_inset(r: D2D_RECT_F, inset: f32) -> RECT {
    RECT {
        left: (r.left + inset) as i32,
        top: (r.top + inset) as i32,
        right: (r.right - inset) as i32,
        bottom: (r.bottom - inset) as i32,
    }
}
