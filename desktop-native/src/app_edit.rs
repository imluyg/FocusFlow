//! 行内编辑（搜索框与宿主 EDIT）的 App 侧（从 `main.rs` 抽出，逻辑未改）。
//!
//! 搜索框三件（建/摆/藏）、宿主 EDIT 的建/摆与收、四类编辑入口（设备名/设置值/插件字段/收藏名）
//! 与 `finish_edit` 的落值。GDI 那一侧的窗口过程仍在 `edit_host.rs`。
use crate::*;

/// 行内编辑的客户区矩形（DIP）按当前缩放换成主窗客户区像素。
/// 存 DIP、每次重摆时重算，换 DPI 后框的尺寸与位置才会一起跟着变。
pub(crate) fn edit_cell_px(cell: D2D_RECT_F, scale: f32) -> D2D_RECT_F {
    rect(
        cell.left * scale,
        cell.top * scale,
        (cell.right - cell.left) * scale,
        (cell.bottom - cell.top) * scale,
    )
}

impl App {
    /// 设置页里那个常驻的搜索框：整个进程只建一次。
    pub(crate) fn ensure_search_edit(&mut self, parent: HWND) -> HWND {
        if let Some(e) = self.search_edit {
            return e;
        }
        // 提示文案不交给控件：`EM_SETCUEBANNER` 要 comctl32 v6 的激活上下文，这个 exe
        // 没带那份 manifest —— 现量（2026-11-01）发完这条消息之后空框里什么都不画。
        // 所以提示由父窗画，但**只在控件没拿到焦点时画**：那块矩形属于子窗口，
        // 焦点一进框，父窗再写同样的字就是两块表面抢同一批像素（看得见提示、
        // 看不见光标，重绘交替时就是他报的那句"没有用户输入的字时字体闪烁"）。
        // 焦点状态由 `edit_proc` 在 WM_SETFOCUS / WM_KILLFOCUS 上递回来，
        // 靠的是这里传的子类 id（`SEARCH_EDIT_SUBCLASS`）——不是最后那个 dwRefData。
        // 复用同一个子类过程：为的是 Enter/Esc 也走 WM_EDIT_DONE 那条回执（搜索框这一路
        // `finish_edit` 看到 edit_target 为空会直接返回，不动任何一行）。
        let (host, h) = create_hosted_edit(parent, self.ui_font, SEARCH_EDIT_SUBCLASS);
        self.search_edit_host = Some(host);
        self.search_edit = Some(h);
        h
    }

    /// 把搜索框摆到设置页右上角那块底框里（只在设置页可见）。
    pub(crate) fn place_search_edit(&mut self, hwnd: HWND) {
        if self.view != V_SETTINGS {
            return;
        }
        let (w, _h) = self.client_dip(hwnd);
        let s = self.scale(hwnd);
        let sb = search_box_rect(w);
        let edit = self.ensure_search_edit(hwnd);
        let Some(host) = self.search_edit_host else {
            return;
        };
        if edit.0.is_null() {
            return;
        }
        let (ex, ey, ew, eh) = search_edit_px(sb, s);
        self.place_hosted_edit(
            hwnd,
            host,
            edit,
            rect(ex as f32, ey as f32, ew as f32, eh as f32),
            self.search_focused,
            true,
        );
    }

    pub(crate) fn hide_search_edit(&mut self) {
        if let Some(e) = self.search_edit {
            unsafe {
                let _ = ShowWindow(e, SW_HIDE);
            }
        }
        if let Some(h) = self.search_edit_host {
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }

    /// 懒创建那个原。
    pub(crate) fn ensure_edit(&mut self, parent: HWND) -> HWND {
        if let Some(h) = self.edit {
            return h;
        }
        let (host, h) = create_hosted_edit(parent, self.ui_font, RENAME_EDIT_SUBCLASS);
        self.edit_host = Some(host);
        self.edit = Some(h);
        h
    }

    /// 把行内编辑摆到主窗客户区的 `cell`（DIP）上。
    ///
    /// 宿主是顶层窗 ⇒ 位置要用屏幕坐标；里面的 EDIT 缩 2 px，让宿主画的那圈描边
    /// 留在外面（EDIT 自己没边框，铺满会把整个框吃掉）。
    pub(crate) fn show_edit_cell(&mut self, parent: HWND, cell: D2D_RECT_F) {
        self.edit_cell = Some(cell);
        self.place_row_edit_at(parent, cell, true);
    }

    /// 当前没在编辑就什么都不做；在编时按**当前客户区与布局**重算那一格并重摆宿主
    /// （不再抢前台）。设备/设置/收藏的目标行可从 `edit_row` 重算，插件字段沿用点击时的
    /// 矩形再按新 DPI 缩放。
    pub(crate) fn reposition_edit_cell(&mut self, parent: HWND) {
        let Some(target) = self.edit_target.as_ref() else {
            return;
        };
        let (w, h) = self.client_dip(parent);
        let cell = match target {
            EditTarget::Device(_) => {
                let Some(row) = self.edit_row else { return };
                let g = table_geom(left_card(w, h));
                let vis = row.saturating_sub(self.scroll);
                if vis >= g.max_rows {
                    return;
                }
                let y = g.list_top + vis as f32 * g.row_h;
                rect(
                    device_name_x(&g) - 4.0,
                    y + 1.0,
                    device_name_width(&g) + 4.0,
                    g.row_h - 3.0,
                )
            }
            EditTarget::Setting(_) => {
                let Some(item_idx) = self.edit_row else {
                    return;
                };
                let g = settings_geom(w, h);
                let vis = item_idx.saturating_sub(self.scroll);
                if vis >= g.max_rows {
                    return;
                }
                let y = g.list_top + vis as f32 * g.row_h;
                rect(g.value_x - 4.0, y + 8.0, g.value_w + 8.0, 28.0)
            }
            EditTarget::SnippetName(_) => {
                let Some(row) = self.edit_row else { return };
                let lay = clipboard_page::layout_for(w, h);
                let vis = row.saturating_sub(self.clip_page.scroll);
                if vis >= lay.rows {
                    return;
                }
                let top = lay.list_top + vis as f32 * lay.row_h;
                let left = if self.clip_page.multi {
                    lay.pad() + 34.0
                } else {
                    lay.pad() + 12.0
                };
                rect(left, top + 4.0, 174.0, lay.row_h - 8.0)
            }
            EditTarget::PluginField(..) => {
                let Some(cell) = self.edit_cell else { return };
                cell
            }
        };
        self.edit_cell = Some(cell);
        self.place_row_edit_at(parent, cell, false);
    }

    fn place_row_edit_at(&self, parent: HWND, cell: D2D_RECT_F, activate: bool) {
        let (Some(host), Some(edit)) = (self.edit_host, self.edit) else {
            return;
        };
        let s = self.scale(parent);
        self.place_hosted_edit(parent, host, edit, edit_cell_px(cell, s), true, activate);
    }

    /// 宿主/EDIT 的摆位（客户区像素 → 屏幕坐标）。三个摆位点共用这一份几何。
    /// `show = false` 只挪位置不亮出来（搜索框未拿到焦点时，提示文案仍归主窗画）。
    /// `activate` 只在真正进入编辑态时为真：窗口重摆不能借机把前台抢回来。
    pub(crate) fn place_hosted_edit(
        &self,
        parent: HWND,
        host: HWND,
        edit: HWND,
        cell: D2D_RECT_F,
        show: bool,
        activate: bool,
    ) {
        let s = self.scale(parent);
        let inset = (PV_FIELD_EDIT_INSET * s).round() as i32;
        let flags = if show {
            SWP_NOZORDER | SWP_SHOWWINDOW
        } else {
            SWP_NOZORDER
        };
        let w = (cell.right - cell.left).round() as i32;
        let h = (cell.bottom - cell.top).round() as i32;
        let mut pt = POINT {
            x: cell.left.round() as i32,
            y: cell.top.round() as i32,
        };
        unsafe {
            let _ = ClientToScreen(parent, &mut pt);
            let _ = SetWindowPos(host, None, pt.x, pt.y, w, h, flags);
            let _ = SetWindowPos(
                edit,
                None,
                inset,
                inset,
                (w - inset * 2).max(8),
                (h - inset * 2).max(8),
                flags,
            );
            if show && activate {
                // 宿主是被拥有的顶层弹窗：光 `SetFocus` 不行 —— 焦点只能落到
                // **活动窗口**或它的子窗口上，而不成对地激活宿主时主窗仍是活动窗口，
                // 键盘于是全打到主窗（BUG 表现：字打进去了、EDIT 里其实是空的）。
                let _ = SetForegroundWindow(host);
            }
        }
    }

    pub(crate) fn hide_edit_cell(&mut self) {
        self.edit_cell = None;
        if let Some(edit) = self.edit {
            unsafe {
                let _ = ShowWindow(edit, SW_HIDE);
            }
        }
        if let Some(host) = self.edit_host {
            // 宿主拿着前台：隐藏它之前把前台还给主窗，否则这一次提交之后
            // 焦点会落到别的应用上（屏上像是"程序自己松开了"）。
            let owner = unsafe { GetParent(host) }.unwrap_or_default();
            unsafe {
                let _ = ShowWindow(host, SW_HIDE);
            }
            if !owner.0.is_null() {
                unsafe {
                    let _ = SetForegroundWindow(owner);
                }
            }
        }
    }

    pub(crate) fn start_edit(&mut self, hwnd: HWND, row: usize) {
        let dev = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.devices.get(row).cloned());
        let Some(dev) = dev else { return };
        let edit = self.ensure_edit(hwnd);
        let (w, h) = self.client_dip(hwnd);
        let g = table_geom(left_card(w, h));
        let vis = row.saturating_sub(self.scroll);
        if vis >= g.max_rows {
            return;
        }
        let y = g.list_top + vis as f32 * g.row_h;
        let cell = rect(
            device_name_x(&g) - 4.0,
            y + 1.0,
            device_name_width(&g) + 4.0,
            g.row_h - 3.0,
        );
        self.show_edit_cell(hwnd, cell);
        unsafe {
            let _ = SetWindowTextW(edit, &HSTRING::from(dev.name.clone()));
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.edit_target = Some(EditTarget::Device(dev.key));
        self.edit_row = Some(row);
        self.sel = Some(row);
        tracing_note(&format!("开始编辑 row={row}"));
    }

    /// 设置页的一行：开关直接翻，其它类型开一个原。
    pub(crate) fn start_edit_setting(&mut self, hwnd: HWND, snapshot_idx: usize, item_idx: usize) {
        let row = self.snap.lock().ok().and_then(|s| {
            s.settings
                .get(snapshot_idx)
                .map(|r| (r.value.clone(), r.kind))
        });
        let Some((value, kind)) = row else { return };
        if kind == 0 {
            return;
        }
        let (w, h) = self.client_dip(hwnd);
        let g = settings_geom(w, h);
        // 屏幕行号用列表下标（含分组标题），不是 `settings` 数组下标。
        let vis = item_idx.saturating_sub(self.scroll);
        if vis >= g.max_rows {
            return;
        }
        let edit = self.ensure_edit(hwnd);
        let y = g.list_top + vis as f32 * g.row_h;
        let cell = rect(g.value_x - 4.0, y + 8.0, g.value_w + 8.0, 28.0);
        self.show_edit_cell(hwnd, cell);
        unsafe {
            let _ = SetWindowTextW(edit, &HSTRING::from(value));
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.edit_target = Some(EditTarget::Setting(snapshot_idx));
        self.edit_row = Some(item_idx);
        // 同一时刻只有一种输入态：开了文本框就不可能还在等按键。
        self.capturing = None;
    }

    pub(crate) fn finish_edit(&mut self, hwnd: HWND, commit: bool) {
        let Some(target) = self.edit_target.take() else {
            return;
        };
        if let Some(e) = self.edit {
            // 先藏起来（连同顶层宿主）：藏窗口会触发 WM_KILLFOCUS，它又会投一次"提交"。
            // 而 `edit_target` 已经取空，把这一次挡掉。
            self.hide_edit_cell();
            if commit {
                // 长度现问：排除清单这类长设置超过 255 字时，固定缓冲会**静默截断**，
                // 用户保存的清单后一半根本没写进 config。
                let len = unsafe { GetWindowTextLengthW(e) }.max(0) as usize;
                let mut buf = vec![0u16; len + 1];
                let n = (unsafe { GetWindowTextW(e, &mut buf) }.max(0) as usize).min(len);
                let text = String::from_utf16_lossy(&buf[..n]);
                match target {
                    EditTarget::Device(key) => {
                        let alias = focusflow_core::device_alias::clamp_alias(&text);
                        let result = if alias.is_empty() {
                            focusflow_core::device_alias::clear(&key).map(|_| ())
                        } else {
                            focusflow_core::device_alias::set(&key, &alias).map(|_| ())
                        };
                        match result {
                            Ok(()) => {
                                focusflow_core::device_alias::invalidate_cache();
                                self.refresh_now();
                                tracing_note(&format!("设备别名已保存：{alias:?}"));
                            }
                            Err(err) => {
                                // 失败不能只进日志：编辑框已收起、表里还是旧名字，用户只看到
                                // 「改名没生效」；必须把 core 交回的原因（读不出/另存失败/写盘失败）
                                // 显示到状态栏，才知道稍后重试还是先去处理文件占用。
                                let msg = device_alias_failure_status(&err.to_string());
                                tracing_note(&msg);
                                self.status = Some(msg);
                            }
                        }
                    }
                    EditTarget::Setting(idx) => {
                        let row = self.snap.lock().ok().and_then(|s| {
                            s.settings
                                .get(idx)
                                .map(|r| (r.section, r.key, r.kind, r.default.clone()))
                        });
                        if let Some((section, key, kind, default)) = row {
                            let value = text.trim().to_string();
                            // 热键组合同样先验：写进去解析不了的值会让界面显示的和注册的各说各话。
                            // 空串只有热键那几行是合法值（＝这条不注册），其余项的空串仍是
                            // "恢复默认"那个既有的手势。
                            let hotkey_err = if section == "hotkey"
                                && HOTKEY_KEYS.contains(&key)
                                && !value.is_empty()
                            {
                                combo_reject_reason(key, &value)
                            } else {
                                None
                            };
                            let committed =
                                committed_setting_value(kind, section, &value, &default);
                            if committed.is_err() {
                                tracing_note(&format!(
                                    "设置 {section}.{key} 的值 {value:?} 不是数字，未写入"
                                ));
                                self.status = Some(format!("设置没有改：{value:?} 不是数字"));
                                unsafe {
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                            } else if let Some(why) = hotkey_err {
                                self.status = Some(format!("热键没有改：{why}"));
                                tracing_note(&format!("热键 {key} 未写入：{why}"));
                            } else {
                                // 清空＝恢复默认的换算（含数值项）已由 `committed_setting_value` 做完：
                                // 热键那几行的空串是「这条不注册」，其余项的空串写回该行 default。
                                let v = committed.unwrap_or_default();
                                // 与 `toggle_setting` 同一把尺子：当场落盘、当场问结局。
                                // 这一支从前也写着 `Err` 分支，而 `config::set` 恒回 `Ok`，
                                // 那句"设置写入失败"永远走不到；热键那几行还会顺手把
                                // `reload_hotkeys` 的话盖在状态行上，看着像已经记住了。
                                let write_result =
                                    focusflow_core::config::instance().set_now(section, key, &v);
                                let wrote = write_result.is_ok();
                                let note =
                                    config_write_note(&format!("{section}.{key}"), write_result);
                                if wrote && section == "gui" && key == "active_refresh_interval" {
                                    poke_snapshot();
                                }
                                if section == "hotkey" {
                                    let mut msg = self.reload_hotkeys();
                                    msg.push_str(&note);
                                    self.status = Some(msg);
                                } else {
                                    self.status =
                                        Some(format!("设置已写入 {section}.{key}={v:?}{note}"));
                                }
                                self.refresh_now();
                                if let Some(s) = &self.status {
                                    tracing_note(s);
                                }
                            }
                        }
                    }
                    EditTarget::PluginField(plugin, field) => {
                        // 把这一格交回页面（set_field），再让页面重算视图
                        self.set_plugin_field(hwnd, &plugin, &field, &text);
                    }
                    EditTarget::SnippetName(id) => {
                        match focusflow_core::clipboard::rename_snippet(id, &text) {
                            Ok(true) => {
                                self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
                                self.clip_page.status = Some("收藏已重命名".to_string());
                            }
                            Ok(false) => {
                                self.clip_page.status = Some("这个收藏已经不在了".to_string())
                            }
                            Err(err) => self.clip_page.status = Some(format!("重命名失败：{err}")),
                        }
                    }
                }
            }
        }
        self.edit_row = None;
        unsafe {
            let _ = SetFocus(Some(hwnd));
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 设置行内输入换算成要写入配置的串。
///
/// - 空串：热键组＝空（这条不注册）；其余项＝该行默认值 —— 「清空 = 恢复默认」对
///   数值项（kind 1/2）同样成立，不能先拿空串去 `parse` 然后报「不是数字」。
/// - 非空数值项先验数，解析不了回 `Err(())`：界面提示「设置没有改」且不写。
///   浮点项还要求是**有限值**：Rust 的 `f64::from_str` 认 `NaN`/`inf`/`-inf`，
///   写进 config.ini 后 `get_float` 会原样读回，界面显示 NaN、运行侧只能各自兜底；
///   录入这一步就该按「不是数字」拒绝。
pub(crate) fn committed_setting_value(
    kind: u8,
    section: &str,
    value: &str,
    default: &str,
) -> std::result::Result<String, ()> {
    if value.is_empty() && section != "hotkey" {
        return Ok(default.to_string());
    }
    let numeric_ok = match kind {
        1 => value.parse::<i64>().is_ok(),
        2 => value.parse::<f64>().is_ok_and(|v| v.is_finite()),
        _ => true,
    };
    if numeric_ok {
        Ok(value.to_string())
    } else {
        Err(())
    }
}

/// 行内改设备别名失败时状态栏要说的话（成功不走这里）。
///
/// 旧实现只 `tracing_note`：编辑框照旧关掉、名字没变，屏上没有任何原因，用户
/// 只会觉得改名按钮坏了。core 的 Err 本来就带着可行动说明，原样上屏。
pub(crate) fn device_alias_failure_status(err: &str) -> String {
    format!("设备别名没有改：{err}")
}
