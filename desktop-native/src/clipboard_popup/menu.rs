//! 剪贴板弹窗的右键菜单（从 `clipboard_popup.rs` 抽出，逻辑未改）。
//!
//! `open_menu` 按当前选中项与否决定哪些项可用（复制/固定/删除/存为片段/统计/清空/暂停/恢复/
//! 文本加工），位置贴着光标；菜单命令本身仍由窗口过程分发。
use super::*;

// ---------------------------------------------------------------------------
// 右键菜单
// ---------------------------------------------------------------------------

pub(super) fn open_menu(hwnd: HWND, x: i32, y: i32) {
    let (mode, pinned, has_row) = with_state(hwnd, |st| {
        (
            st.mode,
            st.selected().map(|r| r.pinned).unwrap_or(false),
            st.selected().is_some(),
        )
    })
    .unwrap_or((Mode::History, false, false));
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    unsafe {
        // 行相关的那几项只在真有行时出现；空白处/空列表只剩全局项。
        if has_row {
            let _ = AppendMenuW(menu, MF_STRING, MENU_COPY as usize, w!("复制"));
            if mode == Mode::History {
                let pin_label = if pinned {
                    w!("取消固定")
                } else {
                    w!("固定")
                };
                let _ = AppendMenuW(menu, MF_STRING, MENU_PIN as usize, pin_label);
            }
            let _ = AppendMenuW(menu, MF_STRING, MENU_DELETE as usize, w!("删除"));
        }
        if has_row && mode == Mode::History {
            let _ = AppendMenuW(menu, MF_STRING, MENU_SNIPPET as usize, w!("存为收藏"));
            if let Ok(sub) = CreatePopupMenu() {
                for (i, t) in Transform::ALL.iter().enumerate() {
                    let label: Vec<u16> = format!("{}\tCtrl+{}", t.label(), i + 1)
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING,
                        (MENU_TRANSFORM_BASE + i as u32) as usize,
                        windows::core::PCWSTR(label.as_ptr()),
                    );
                }
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("文本加工（加工后复制）"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, w!(""));
        let _ = AppendMenuW(menu, MF_STRING, MENU_STATS as usize, w!("统计"));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_PAUSE_15 as usize,
            w!("暂停记录 15 分钟"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_PAUSE_60 as usize,
            w!("暂停记录 60 分钟"),
        );
        // 暂停着的时候才出现：这就是"点错了怎么回去"的唯一入口。
        if clipboard::is_paused() {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_RESUME as usize,
                w!("恢复记录（立即）"),
            );
        }
        if mode == Mode::History {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_CLEAR as usize,
                w!("清空历史（保留固定项）"),
            );
        }
    }

    let mut pt = POINT { x, y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
    }
    let flags = TRACK_POPUP_MENU_FLAGS(TPM_RETURNCMD.0 | TPM_LEFTALIGN.0 | TPM_TOPALIGN.0);
    with_state(hwnd, |st| st.menu_open = true);
    let cmd = unsafe { TrackPopupMenu(menu, flags, pt.x, pt.y, None, hwnd, None) }.0 as u32;
    unsafe {
        let _ = DestroyMenu(menu);
    }
    // `0` = 没选中任何项（点外面取消 / 菜单没拿到键盘）。这一行是"菜单点了没反应"
    // 唯一能区分"没开"与"开在别的窗口上"的现场读数。
    crate::tracing_note(&format!("clip_menu cmd={cmd} has_row={has_row}"));

    match cmd {
        MENU_COPY => {
            let copied = with_state(hwnd, |st| st.copy_selected()).unwrap_or(false);
            finish_copy(hwnd, copied);
        }
        MENU_PIN => {
            with_state(hwnd, |st| st.toggle_pin(hwnd));
        }
        MENU_DELETE => {
            delete_row(hwnd);
        }
        MENU_SNIPPET => {
            with_state(hwnd, |st| st.save_snippet(hwnd));
        }
        MENU_STATS => {
            with_state(hwnd, |st| {
                st.mode = Mode::Stats;
                st.sel = 0;
                st.scroll = 0;
            });
            update_edit_visibility(hwnd);
        }
        MENU_PAUSE_15 => {
            clipboard::pause_for(15 * 60);
            with_state(hwnd, |st| {
                st.status = Some("记录已暂停 15 分钟".to_string())
            });
        }
        MENU_PAUSE_60 => {
            clipboard::pause_for(60 * 60);
            with_state(hwnd, |st| {
                st.status = Some("记录已暂停 60 分钟".to_string())
            });
        }
        MENU_RESUME => {
            clipboard::resume_now();
            with_state(hwnd, |st| st.status = Some("记录已恢复".to_string()));
        }
        MENU_CLEAR => {
            let answer = unsafe {
                MessageBoxW(
                    Some(hwnd),
                    w!("只清掉未固定的条目；固定项会留下。"),
                    w!("清空剪贴板历史"),
                    MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0),
                )
            };
            if answer == IDYES {
                match clipboard::clear_unpinned() {
                    Ok(n) => {
                        bump_data_gen();
                        with_state(hwnd, |st| {
                            st.reload_all(hwnd, ReloadIntent::Keep);
                            st.status = Some(format!("已清空 {n} 条未固定记录"));
                        });
                    }
                    Err(e) => {
                        with_state(hwnd, |st| st.status = Some(format!("清空失败：{e}")));
                    }
                }
            }
        }
        c if c >= MENU_TRANSFORM_BASE => {
            let idx = (c - MENU_TRANSFORM_BASE) as usize;
            if let Some(t) = Transform::ALL.get(idx).copied() {
                let copied = with_state(hwnd, |st| st.apply_transform(t)).unwrap_or(false);
                finish_copy(hwnd, copied);
            }
        }
        _ => {}
    }
    // 菜单（以及「清空」那个确认框）都关掉之后才恢复失活判定；菜单自己的弹开会
    // 让弹窗短暂失活，提前恢复会在确认框还开着时把窗藏掉。
    with_state(hwnd, |st| st.menu_open = false);
    let still_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if still_visible {
        if unsafe { GetForegroundWindow() } != hwnd {
            // 菜单开着的时候用户点去别处了：照旧藏起来。
            hide_palette(hwnd);
        } else if with_state(hwnd, |st| st.mode).unwrap_or(mode) == Mode::History {
            // 菜单关掉后焦点回到搜索框，否则"接着打字没反应"。模式要现问：
            // 「统计」这一项会把页面切走，拿着菜单打开前的模式会把焦点设到已藏起的搜索框。
            if let Some(edit) = with_state(hwnd, |st| st.edit) {
                unsafe {
                    let _ = SetFocus(Some(edit));
                }
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
