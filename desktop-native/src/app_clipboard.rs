//! 剪贴板管理页（第 8 页）的交互（从 `main.rs` 抽出，逻辑未改）。
//!
//! 点击分发（搜索框 → 模式页签 → 工具钮 → 行）、工具钮动作（复制/贴图/删除/存片段/清空历史）、
//! 行内改名、搜索框的建/摆/藏/焦点/提交，以及这一页的键盘处理。
use crate::*;

/// 这次缩放要不要把筛选词重新写回搜索框。
///
/// 判据是**与控件里现有的字比较**（只差首尾空白不算：`EN_CHANGE` 存的是 trim 过的词）。
/// 相等就一个字都不动 —— `SetWindowTextW` 会清选区、把光标打到 0，并同步投一次
/// `EN_CHANGE`；而这一支挂在 `WM_SIZE` / `WM_EXITSIZEMOVE` 上，拖边框时每拍都会进来。
/// 修前的写法没有这一问：光标放在中间打字、拖一下窗口，下一个字符就被插到最前面。
pub(crate) fn clip_search_needs_write(cur: &str, filter: &str) -> bool {
    cur.trim() != filter
}

impl App {
    /// 第 8 页的点击：搜索框 → 模式页签 → 工具钮 → 行。
    pub(crate) fn on_clip_click(&mut self, hwnd: HWND, w: f32, h: f32, x: f32, y: f32) {
        let lay = clipboard_page::layout_for(w, h);
        if self.clip_page.mode != clipboard_page::Mode::Stats {
            if clipboard_page::search_at(&lay, x, y) {
                self.focus_clip_search(hwnd);
                return;
            }
            if let Some(i) = clipboard_page::toolbar_at(&lay, x, y) {
                self.act_clip_toolbar(hwnd, i);
                return;
            }
        }
        if let Some(i) = clipboard_page::tab_at(&lay, x, y) {
            let mode = clipboard_page::MODES[i];
            self.clip_page.set_mode(mode);
            self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
            if mode == clipboard_page::Mode::Stats {
                self.hide_clip_search_edit();
            } else {
                self.place_clip_search_edit(hwnd);
            }
            self.refresh_clip_page(hwnd);
            return;
        }
        let len = self.clip_page.rows().len();
        if let Some(i) = clipboard_page::row_at(&lay, self.clip_page.scroll, len, x, y) {
            let shift = (unsafe { GetKeyState(0x10) } as u16 & 0x8000) != 0;
            match clipboard_page::row_click_action(self.clip_page.multi, shift, i) {
                clipboard_page::RowClick::Select(row) => self.clip_page.sel = row,
                clipboard_page::RowClick::Toggle(row) => self.clip_page.toggle_checked(row),
                clipboard_page::RowClick::Range(row) => self.clip_page.check_range(row),
            }
            self.refresh_clip_page(hwnd);
        }
    }

    pub(crate) fn act_clip_toolbar(&mut self, hwnd: HWND, slot: usize) {
        match self.clip_page.mode {
            clipboard_page::Mode::History => match slot {
                0 => self.copy_clip_selected(hwnd),
                1 => self.pin_clip_selected(hwnd),
                2 => self.delete_clip_selected(hwnd),
                3 => self.save_clip_snippet(hwnd),
                4 => self.clear_clip_history(hwnd),
                5 => {
                    self.clip_page.toggle_multi();
                    tracing_note(&format!("clip_page_multi on={}", self.clip_page.multi));
                    self.refresh_clip_page(hwnd);
                }
                _ => {}
            },
            clipboard_page::Mode::Snippets => match slot {
                0 => self.copy_clip_selected(hwnd),
                1 => self.start_edit_snippet(hwnd, self.clip_page.sel),
                2 => self.delete_clip_selected(hwnd),
                5 => {
                    self.clip_page.toggle_multi();
                    tracing_note(&format!("clip_page_multi on={}", self.clip_page.multi));
                    self.refresh_clip_page(hwnd);
                }
                _ => {}
            },
            clipboard_page::Mode::Stats => {}
        }
    }

    pub(crate) fn copy_clip_selected(&mut self, hwnd: HWND) {
        let Some(row) = self.clip_page.selected().cloned() else {
            self.clip_page.status = Some("先选一条".to_string());
            self.refresh_clip_page(hwnd);
            return;
        };
        match focusflow_core::clipboard::copy_parts(
            row.kind,
            &row.content,
            row.image_path.as_deref(),
            &row.file_paths,
        ) {
            Ok(msg) => {
                if self.clip_page.mode == clipboard_page::Mode::Snippets {
                    let _ = focusflow_core::clipboard::touch_snippet(row.id);
                }
                tracing_note(&format!("clip_page_copy kind={:?}", row.kind));
                self.clip_page.status = Some(format!("{msg}（Ctrl+V 粘贴）"));
            }
            Err(e) => self.clip_page.status = Some(format!("复制失败：{e}")),
        }
        self.refresh_clip_page(hwnd);
    }

    pub(crate) fn pin_clip_selected(&mut self, hwnd: HWND) {
        let plan = self.clip_page.pin_plan();
        let (ids, target) = match plan {
            clipboard_page::PinPlan::WrongMode => {
                self.clip_page.status = Some("收藏不能固定".to_string());
                self.refresh_clip_page(hwnd);
                return;
            }
            clipboard_page::PinPlan::Empty => {
                self.clip_page.status = Some("先选一条".to_string());
                self.refresh_clip_page(hwnd);
                return;
            }
            clipboard_page::PinPlan::Apply { ids, pinned } => (ids, pinned),
        };
        match focusflow_core::clipboard::set_pinned_many(&ids, target) {
            Ok(n) => {
                tracing_note(&format!("clip_page_pin n={n} pinned={target}"));
                self.clip_page.status = Some(if target {
                    format!("已固定 {n} 条（裁剪时不会删）")
                } else {
                    format!("已取消固定 {n} 条")
                });
            }
            Err(e) => self.clip_page.status = Some(format!("更新固定状态失败：{e}")),
        }
        self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
    }

    pub(crate) fn delete_clip_selected(&mut self, hwnd: HWND) {
        let ids = self.clip_page.action_ids();
        if ids.is_empty() {
            self.clip_page.status = Some("先选一条".to_string());
            self.refresh_clip_page(hwnd);
            return;
        }
        // 删除不可撤销：单条与批量都要先点一次头。历史里固定项也会被删，标题里说清楚。
        let (what, pinned_note) = if self.clip_page.mode == clipboard_page::Mode::Snippets {
            // 收藏没有固定状态，别把"固定项也会被删"这句无关的话塞给用户。
            ("个收藏", "")
        } else {
            ("条记录", "（固定项也会被删）")
        };
        let msg = if ids.len() == 1 {
            format!("删除这 1 {what}？{pinned_note}")
        } else {
            format!("删除选中的 {} {what}？{pinned_note}", ids.len())
        };
        let text = windows::core::HSTRING::from(msg);
        let answer = unsafe {
            MessageBoxW(
                Some(hwnd),
                windows::core::PCWSTR(text.as_ptr()),
                w!("删除剪贴板内容"),
                MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0),
            )
        };
        if answer != IDYES {
            return;
        }
        let result = if self.clip_page.mode == clipboard_page::Mode::Snippets {
            let mut n = 0usize;
            let mut why = None;
            for id in &ids {
                match focusflow_core::clipboard::delete_snippet(*id) {
                    Ok(true) => n += 1,
                    Ok(false) => {}
                    Err(e) => {
                        why = Some(e);
                        break;
                    }
                }
            }
            why.map_or(Ok(n), Err)
        } else {
            focusflow_core::clipboard::delete_many(&ids)
        };
        match result {
            Ok(n) => {
                tracing_note(&format!("clip_page_delete n={n}"));
                self.clip_page.status =
                    Some(if self.clip_page.mode == clipboard_page::Mode::Snippets {
                        format!("已删除 {n} 个收藏")
                    } else {
                        format!("已删除 {n} 条")
                    });
                self.clip_page.clear_checked();
            }
            Err(e) => self.clip_page.status = Some(format!("删除失败：{e}")),
        }
        self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
    }

    pub(crate) fn save_clip_snippet(&mut self, hwnd: HWND) {
        let Some(row) = self.clip_page.selected().cloned() else {
            self.clip_page.status = Some("先选一条历史记录".to_string());
            self.refresh_clip_page(hwnd);
            return;
        };
        if row.kind != focusflow_core::clipboard::ClipKind::Text {
            self.clip_page.status = Some("图片/文件条目不能存为收藏".to_string());
            self.refresh_clip_page(hwnd);
            return;
        }
        match focusflow_core::clipboard::add_snippet("", &row.content) {
            Ok(_) => self.clip_page.status = Some("已存为收藏（Tab 切到收藏）".to_string()),
            Err(e) => self.clip_page.status = Some(format!("存为收藏失败：{e}")),
        }
        self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
    }

    pub(crate) fn clear_clip_history(&mut self, hwnd: HWND) {
        let answer = unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("只清掉未固定的条目；固定项会留下。"),
                w!("清空剪贴板历史"),
                MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0),
            )
        };
        if answer != IDYES {
            return;
        }
        match focusflow_core::clipboard::clear_unpinned() {
            Ok(n) => self.clip_page.status = Some(format!("已清空 {n} 条未固定记录")),
            Err(e) => self.clip_page.status = Some(format!("清空失败：{e}")),
        }
        self.clip_page.clear_checked();
        self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
    }

    /// 收藏改名：复用行内那套顶层 EDIT，落点按当前列表行算。
    pub(crate) fn start_edit_snippet(&mut self, hwnd: HWND, row: usize) {
        let Some(snippet) = self.clip_page.snippets.get(row).cloned() else {
            self.clip_page.status = Some("先选一个收藏".to_string());
            self.refresh_clip_page(hwnd);
            return;
        };
        let (w, h) = self.client_dip(hwnd);
        let lay = clipboard_page::layout_for(w, h);
        let vis = row.saturating_sub(self.clip_page.scroll);
        if vis >= lay.rows {
            return;
        }
        let top = lay.list_top + vis as f32 * lay.row_h;
        let edit = self.ensure_edit(hwnd);
        let left = if self.clip_page.multi {
            lay.pad() + 34.0
        } else {
            lay.pad() + 12.0
        };
        let cell = rect(left, top + 4.0, 174.0, lay.row_h - 8.0);
        self.show_edit_cell(hwnd, cell);
        unsafe {
            let _ = SetWindowTextW(edit, &HSTRING::from(snippet.name.clone()));
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.edit_target = Some(EditTarget::SnippetName(snippet.id));
        self.edit_row = Some(row);
    }

    /// 剪贴板页统一的重查入口：先按当前窗口算可见行数，再让页面按 id 结算选中/视口，
    /// 最后把视口里那几行的失效检查补上并重画。
    pub(crate) fn reload_clip_page(&mut self, hwnd: HWND, intent: clip_list::ReloadIntent) {
        let (w, h) = self.client_dip(hwnd);
        let rows = clipboard_page::layout_for(w, h).rows;
        self.clip_page.reload(intent, rows);
        let fresh = self.clip_page.warm_missing(rows);
        if fresh > 0 {
            tracing_note(&format!("clip_page_missing_files n={fresh}"));
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn refresh_clip_page(&mut self, hwnd: HWND) {
        let (w, h) = self.client_dip(hwnd);
        let lay = clipboard_page::layout_for(w, h);
        self.clip_page.clamp_selection(lay.rows);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 宿主 EDIT 的文字变了（EN_CHANGE 转进来的）：是剪贴板页的搜索框就当场筛。
    ///
    /// 每次按键重查一次库：剪贴板列表上限 500 行、`instr` 扫描，代价与一次翻页同量级。
    /// 同一个词不再重查 —— `place_clip_search_edit` 回填同一段文字也会触发 EN_CHANGE。
    pub(crate) fn live_clip_search(&mut self, hwnd: HWND, edit: HWND) {
        if self.view != V_CLIPBOARD || self.clip_search_edit != Some(edit) {
            return;
        }
        let filter = read_hosted_edit_text(edit).trim().to_string();
        if filter == self.clip_page.filter {
            return;
        }
        let had_checked = self.clip_page.checked_count();
        self.clip_page.filter = filter;
        // 勾住的 id 可能已经不在新列表里：留着它们，下一次删除会动到屏幕外的东西。
        self.clip_page.on_filter_changed();
        if had_checked > 0 {
            self.clip_page.status = Some("筛选已变，已取消勾选".to_string());
        }
        // 收藏页筛的是收藏列表，得走整份 reload；历史页只重查历史，别连带重算收藏与统计。
        if self.clip_page.mode == clipboard_page::Mode::Snippets {
            self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
        } else {
            self.clip_page.reload_items();
        }
        tracing_note(&format!(
            "clip_page_live_filter len={} hits={}",
            self.clip_page.filter.chars().count(),
            self.clip_page.rows().len()
        ));
        self.refresh_clip_page(hwnd);
    }

    /// 剪贴板页的搜索框：与设置页那个分开建，子类 id 不同，焦点回执也分开。
    pub(crate) fn ensure_clip_search_edit(&mut self, parent: HWND) -> HWND {
        if let Some(e) = self.clip_search_edit {
            return e;
        }
        let (host, h) = create_hosted_edit(parent, self.ui_font, CLIP_SEARCH_EDIT_SUBCLASS);
        tracing_note(&format!(
            "剪贴板搜索框已创建 host={} edit={}",
            host.0 as isize, h.0 as isize
        ));
        self.clip_search_host = Some(host);
        self.clip_search_edit = Some(h);
        h
    }

    pub(crate) fn place_clip_search_edit(&mut self, hwnd: HWND) {
        if self.view != V_CLIPBOARD || self.clip_page.mode == clipboard_page::Mode::Stats {
            return;
        }
        let (w, h) = self.client_dip(hwnd);
        let lay = clipboard_page::layout_for(w, h);
        let edit = self.ensure_clip_search_edit(hwnd);
        let Some(host) = self.clip_search_host else {
            return;
        };
        if edit.0.is_null() {
            return;
        }
        let current = read_hosted_edit_text(edit);
        if self.clip_search_focused && clip_search_needs_write(&current, &self.clip_page.filter) {
            // 真的需要同步才写：先记住选区，写完还原（WM_SETTEXT 会把光标复位到 0）。
            let sel = unsafe { SendMessageW(edit, EM_GETSEL, Some(WPARAM(0)), Some(LPARAM(0))) }.0;
            // 取不到选区时 EM_GETSEL 会回 -1：那种情况下按 0..0 还原，不猜
            let sel = sel.max(0) as usize;
            let start = sel & 0xFFFF;
            let end = (sel >> 16) as isize;
            unsafe {
                let _ = SetWindowTextW(edit, &HSTRING::from(self.clip_page.filter.clone()));
                let _ = SendMessageW(edit, EM_SETSEL, Some(WPARAM(start)), Some(LPARAM(end)));
            }
        }
        self.place_hosted_edit(hwnd, host, edit, lay.search, self.clip_search_focused);
    }

    pub(crate) fn hide_clip_search_edit(&mut self) {
        self.clip_search_focused = false;
        if let Some(e) = self.clip_search_edit {
            unsafe {
                let _ = ShowWindow(e, SW_HIDE);
            }
        }
        if let Some(h) = self.clip_search_host {
            // 宿主拿着前台：隐藏它之前把前台还给主窗。与行内编辑那条
            //（`hide_edit_cell`）同一个症状——不还的话，Tab 切到「统计」之后
            // 焦点会落到别的应用上，页面还在，键盘却不再归它。
            let owner = unsafe { GetParent(h) }.unwrap_or_default();
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
            if !owner.0.is_null() {
                let _ = unsafe { SetForegroundWindow(owner) };
            }
        }
    }

    pub(crate) fn focus_clip_search(&mut self, hwnd: HWND) {
        if self.view != V_CLIPBOARD {
            return;
        }
        if self.clip_page.mode == clipboard_page::Mode::Stats {
            // Ctrl+F 是"任何页面都能按"的搜索键；统计页上没有搜索框，
            // 直接返回就是按了没反应。先回历史页，再照常聚焦。
            self.clip_page.set_mode(clipboard_page::Mode::History);
            self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
        }
        let edit = self.ensure_clip_search_edit(hwnd);
        self.clip_search_focused = true;
        self.place_clip_search_edit(hwnd);
        if !edit.0.is_null() {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 搜索框按 Enter：把字变成筛选词并重查；Esc：退出多选或清掉筛选。
    pub(crate) fn commit_clip_search(&mut self, hwnd: HWND, commit: bool) {
        let Some(edit) = self.clip_search_edit else {
            return;
        };
        // 多选中按 Esc：用户要收掉的是"勾选这个模式"，不是把筛选词清掉。
        if !commit && self.clip_page.multi {
            self.clip_page.exit_multi();
            self.clip_page.status = Some("已退出多选（筛选保留）".to_string());
            tracing_note("clip_page_multi_off_by_esc");
            self.refresh_clip_page(hwnd);
            return;
        }
        let text = read_hosted_edit_text(edit);
        let next = if commit {
            text.trim().to_string()
        } else {
            String::new()
        };
        let changed = next != self.clip_page.filter;
        let had_checked = self.clip_page.checked_count();
        self.clip_page.filter = next;
        if !commit {
            unsafe {
                let _ = SetWindowTextW(edit, w!(""));
            }
        }
        if changed {
            self.clip_page.on_filter_changed();
        }
        self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
        tracing_note(&format!(
            "剪贴板搜索提交 commit={commit} qlen={} edit={}",
            self.clip_page.filter.chars().count(),
            edit.0 as isize
        ));
        self.clip_page.status = Some(if changed && had_checked > 0 {
            "筛选已变，已取消勾选".to_string()
        } else if self.clip_page.filter.is_empty() {
            "筛选已清除".to_string()
        } else {
            format!("筛选：{}", self.clip_page.filter)
        });
        self.refresh_clip_page(hwnd);
    }

    /// 剪贴板页的键盘：↑↓/Enter/Del/Tab/Ctrl+P/Ctrl+1..6。
    pub(crate) fn handle_clip_key(&mut self, hwnd: HWND, vk: usize) -> bool {
        let (w, h) = self.client_dip(hwnd);
        let rows = clipboard_page::layout_for(w, h).rows;
        let ctrl = (unsafe { GetKeyState(0x11) } as u16 & 0x8000) != 0;
        const VK_TAB: usize = 0x09;
        if vk == VK_TAB {
            let next = match self.clip_page.mode {
                clipboard_page::Mode::History => clipboard_page::Mode::Snippets,
                clipboard_page::Mode::Snippets => clipboard_page::Mode::Stats,
                clipboard_page::Mode::Stats => clipboard_page::Mode::History,
            };
            self.clip_page.set_mode(next);
            self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
            if next == clipboard_page::Mode::Stats {
                self.hide_clip_search_edit();
            } else {
                self.place_clip_search_edit(hwnd);
            }
            self.refresh_clip_page(hwnd);
            return true;
        }
        if self.clip_page.mode == clipboard_page::Mode::Stats {
            return false;
        }
        match vk {
            0x26 => {
                self.clip_page.move_selection(-1, rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x28 => {
                self.clip_page.move_selection(1, rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x24 => {
                self.clip_page.sel = 0;
                self.clip_page.clamp_selection(rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x23 => {
                self.clip_page.sel = self.clip_page.rows().len().saturating_sub(1);
                self.clip_page.clamp_selection(rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x21 => {
                self.clip_page.move_selection(-(rows as i32), rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x22 => {
                self.clip_page.move_selection(rows as i32, rows);
                self.refresh_clip_page(hwnd);
                true
            }
            0x20 if self.clip_page.multi => {
                self.clip_page.toggle_checked(self.clip_page.sel);
                self.refresh_clip_page(hwnd);
                true
            }
            0x0D => {
                self.copy_clip_selected(hwnd);
                true
            }
            0x2E => {
                self.delete_clip_selected(hwnd);
                true
            }
            0x41 if ctrl => {
                // Ctrl+A：整页勾上（按当前筛选后的列表），并进入多选。
                self.clip_page.check_all();
                tracing_note(&format!(
                    "clip_page_check_all n={}",
                    self.clip_page.checked_count()
                ));
                self.refresh_clip_page(hwnd);
                true
            }
            0x50 if ctrl => {
                self.pin_clip_selected(hwnd);
                true
            }
            v @ 0x31..=0x36 if ctrl => {
                let idx = v - 0x31;
                if let Some(t) = focusflow_core::clipboard::Transform::ALL.get(idx).copied() {
                    let Some(row) = self.clip_page.selected().cloned() else {
                        return true;
                    };
                    if row.kind != focusflow_core::clipboard::ClipKind::Text {
                        self.clip_page.status = Some("只有文本条目能加工".to_string());
                        self.refresh_clip_page(hwnd);
                        return true;
                    }
                    match t.apply(&row.content) {
                        Ok(text) => match focusflow_core::clipboard::write_text(&text) {
                            Ok(()) => {
                                self.clip_page.status =
                                    Some(format!("已{}并复制到剪贴板", t.label()))
                            }
                            Err(e) => self.clip_page.status = Some(format!("复制失败：{e}")),
                        },
                        Err(e) => self.clip_page.status = Some(e),
                    }
                    self.refresh_clip_page(hwnd);
                }
                true
            }
            _ => false,
        }
    }
}
