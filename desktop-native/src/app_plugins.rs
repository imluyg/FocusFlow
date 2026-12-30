//! 内置页面域（原插件域）：页面的打开/自刷、动作与字段回写、剪贴板入库（`pump_clipboard`）。
//!
//! P5 拆掉插件运行时之后，这里只剩两件事：内置页面的视图与动作，以及剪贴板的采集入附属库。
use crate::*;

/// 页面自刷的判据：`ms == 0` 表示「不按时间自刷」，不是「每 0 毫秒到期」。
///
/// 旧 `Cadence::due` 就是这一句（`0 => false`）。原生化时写成 `elapsed >= ms`，
/// 于是将来任何一页把 `refresh_ms()` 填 0，就会每一拍（100ms）重算一次 —— 症状是
/// 库查询翻十倍而屏上的数一格没变。抽成自由函数只为让桌面端用例能直接钉它。
pub(crate) fn panel_refresh_due(ms: u32, elapsed_ms: u64) -> bool {
    ms > 0 && elapsed_ms >= u64::from(ms)
}

/// 只有真入库成功才记下桌面层去重指纹。入库失败（库被占用等）时不能先记：
/// 同一次复制的下一次重试会被 1 秒内容窗当成重复直接丢掉，core 本来允许的重试
/// 就永远到不了。
pub(crate) fn record_clip_ingest_fingerprint(
    slot: &mut Option<(String, std::time::Instant)>,
    key: Option<String>,
    outcome: &std::result::Result<focusflow_core::clipboard::IngestOutcome, String>,
    now: std::time::Instant,
) {
    if matches!(
        outcome,
        Ok(focusflow_core::clipboard::IngestOutcome::Stored { .. })
    ) {
        if let Some(key) = key {
            *slot = Some((key, now));
        }
    }
}

/// 点了一行后的选中集更新：写回本组，并在这次点击会触发 `onselect` 联动时
/// 清掉其他组的旧选中。联动会重算那些表（如选父分类刷新子分类表），旧 id 已不
/// 在新视图里，留着会让按钮拿看不见的旧 id 发动作。
pub(crate) fn apply_plugin_row_click(
    sel: &mut HashMap<String, Vec<String>>,
    group: &str,
    id: &str,
    onselect: &str,
) {
    let cur: Vec<String> = sel.get(group).cloned().unwrap_or_default();
    let next = apply_row_select(group, &cur, id);
    if next.is_empty() {
        sel.remove(group);
    } else {
        sel.insert(group.to_string(), next);
    }
    if !onselect.is_empty() {
        sel.retain(|g, _| g == group);
    }
}

impl App {
    /// 收监听线程交来的复制件，入附属库。写库留在 UI 线程（单写者）。
    ///
    /// 通道里只有监听线程放进来的 `Captured`，一拍最多几十条；空的时候只花一次 `try_recv`。
    pub(crate) fn pump_clipboard(&mut self, hwnd: HWND) {
        // 关掉记录之后，通道里可能还躺着关掉前 100ms 内收到的一件：直接丢掉。
        let enabled = focusflow_core::config::instance().get_bool("clipboard", "enabled", true);
        let mut changed = false;
        let mut disconnected = false;
        // 探活是兜底：线程正常结束会让收件口断开（下面那支先发现），但"线程没了、
        // 屏上还写着在记录"不能靠猜测，每拍问一次 `is_finished` 很便宜。
        let watcher_dead = self.clip_watcher.as_ref().is_some_and(|w| !w.is_running());
        if let Some(rx) = self.clip_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(c) => {
                        if !enabled {
                            continue;
                        }
                        use focusflow_core::clipboard::{Captured, IngestOutcome};
                        // 剪贴板服务会把一次复制重复发布（实测 3 次）。core 的 `ingest`
                        // 契约仍是"每次调用算一次"（集成测试钉着），所以在这一层按内容 +
                        // 1 秒窗口压掉重复发布：同一次手势只交进去一次，次数台账才对得上。
                        let now = std::time::Instant::now();
                        let republish_key = capture_republish_key(&c);
                        if let Some(key) = &republish_key {
                            if clip_event_is_duplicate(self.clip_ingest_last.as_ref(), key, now) {
                                continue;
                            }
                        }
                        let outcome = c.ingest();
                        record_clip_ingest_fingerprint(
                            &mut self.clip_ingest_last,
                            republish_key,
                            &outcome,
                            now,
                        );
                        let log_line = match &c {
                            Captured::Text { text, .. } => {
                                format!("clip_ingest len={}", text.len())
                            }
                            Captured::Image { stored, .. } => {
                                format!("clip_ingest_image {}x{}", stored.width, stored.height)
                            }
                            Captured::Files { paths, .. } => {
                                format!("clip_ingest_files n={}", paths.len())
                            }
                        };
                        match outcome {
                            Ok(IngestOutcome::Stored { id, dedup }) => {
                                changed = true;
                                // 验收脚本靠这一行判"真的入库了"；只报类型/长度与条目标识，
                                // 内容一个字都不进日志。
                                tracing_note(&format!(
                                    "剪贴板收录 clip_ingest id={id} dedup={dedup} {log_line}"
                                ));
                            }
                            Ok(_) => {}
                            Err(e) => {
                                changed = true;
                                tracing_note(&format!("剪贴板入库失败：{e}"));
                            }
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            tracing_note("剪贴板监听线程已退出：本进程不再收录复制内容");
            self.clip_rx = None;
            // 故障要当场出现在屏上：弹窗开着就重载页脚，管理页开着就重画。
            clipboard_popup::notify_changed();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        if changed {
            // 弹窗开着就标脏，下一帧重查；没开时这一声只是一次原子读。
            clipboard_popup::notify_changed();
            if self.view == V_CLIPBOARD {
                self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
            }
        }
        // 弹窗里做的固定/删除/存收藏不经过收录通道；管理页开着时在这里补一次重查。
        let popup_gen = clipboard_popup::data_generation();
        if popup_gen != self.clip_data_gen {
            self.clip_data_gen = popup_gen;
            if self.view == V_CLIPBOARD && !changed {
                self.reload_clip_page(hwnd, clip_list::ReloadIntent::Keep);
            }
        }
        if watcher_dead && focusflow_core::clipboard::watcher_fault().is_none() {
            // 线程没了却没人说过：屏上必须改口，否则"还在记录"是假象。
            focusflow_core::clipboard::report_watcher_fault(
                "剪贴板监听线程已退出：本进程不再收录复制内容",
            );
            tracing_note("剪贴板监听线程探活失败：已退出（由主循环补报）");
            clipboard_popup::notify_changed();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    /// 关掉当前打开的内置页面（返回钮 / Esc / 取不出视图时）。
    ///
    /// 三个入口原先各自手写 `plugin_open = None; reset_plugin_view_state();`：收敛成一条，
    /// 并且留一行验收日志（`关闭内置页面：<id> reason=back|esc|missing_view`）—— 真窗口
    /// 验收脚本读 `<id> reason=` 就能断言"返回 / Esc 真的回到了清单"，不用靠截图猜。
    /// 页面自己收尾（清提示与草稿）仍由定时那一拍给「上一页」发 `PANEL_CLOSED`，与换页同一条路。
    pub(crate) fn close_panel_view(&mut self, why: &str) {
        let Some(id) = self.plugin_open.take() else {
            self.reset_plugin_view_state();
            return;
        };
        self.reset_plugin_view_state();
        tracing_note(&format!("关闭内置页面：{id} reason={why}"));
    }

    /// 内置页面清单里调整顺序（置顶 / 上移 / 下移）：改内存里的清单并写进 `gui.panel_order`。
    /// 写盘失败不回滚这次移动，只在状态行说明「本次有效但没写进配置」。
    pub(crate) fn move_panel_entry(&mut self, hwnd: HWND, from: usize, to: usize) {
        let len = self.panel_entries.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let entry = self.panel_entries.remove(from);
        self.panel_entries.insert(to, entry);
        let order = self
            .panel_entries
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>()
            .join(",");
        let names = self
            .panel_entries
            .iter()
            .map(|e| e.title)
            .collect::<Vec<_>>()
            .join(" → ");
        self.status = Some(
            match focusflow_core::config::instance().set_now("gui", "panel_order", &order) {
                Ok(()) => format!("内置页面顺序已保存：{names}"),
                Err(e) => format!("内置页面顺序本次有效，但没写进配置：{e}"),
            },
        );
        tracing_note(&format!("内置页面顺序：{order}"));
        self.hover = None;
        self.ctl = None;
        self.pv_hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 打开一个内置页面：出这一帧的视图，再把"开着哪一页"记成页面 id。
    pub(crate) fn open_panel_view(&mut self, hwnd: HWND, id: &'static str) {
        self.reset_plugin_view_state();
        self.panel_view = self.panels.get(id).map(|p| (id.to_string(), p.view()));
        self.panel_refreshed_at = std::time::Instant::now();
        self.plugin_open = Some(id.to_string());
        tracing_note(&format!("打开内置页面：{id} view_open=1"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 切到顶部「汉字统计」页：把它作为当前唯一的页面视图装入既有下拉/滚动/自刷通路，
    /// 但页面本身不是内置清单里的一行（注册表里 `top_level()`，无返回按钮）。
    pub(crate) fn open_hanzi_tab(&mut self) {
        self.reset_plugin_view_state();
        let id = focusflow_core::panels::hanzi::PANEL_ID;
        self.panel_view = self.panels.get(id).map(|p| (id.to_string(), p.view()));
        self.panel_refreshed_at = std::time::Instant::now();
        self.plugin_open = Some(id.to_string());
    }

    /// 离开顶部汉字统计页时收掉它的页面视图，别让「内置页面」清单回来时误以为某页开着。
    pub(crate) fn close_top_tab_panel(&mut self) {
        self.plugin_open.take();
        self.reset_plugin_view_state();
    }

    /// 重算当前打开的内置页面那一帧（自刷节拍与动作之后都走这里）。
    pub(crate) fn refresh_panel_view(&mut self) {
        // 视图内容换了，按 (页名, 宽, 高, 滚动) 复用的命中/悬停矩形就作废：尺寸与滚动位
        // 没变时旧缓存会继续命中已不存在或挪走的行/分页按钮，点击却按新视图重算 ——
        // 手型与高亮落在空处、新控件反而没有反馈。
        self.invalidate_pv_targets();
        let Some(id) = self
            .plugin_open
            .clone()
            .filter(|name| self.panels.has(name))
        else {
            self.panel_view = None;
            return;
        };
        self.panel_view = self.panels.get(&id).map(|p| (id.clone(), p.view()));
        self.panel_refreshed_at = std::time::Instant::now();
    }

    /// 丢掉内置页当前这一帧的控件几何与悬停缓存（[`Self::refresh_panel_view`] 每次换内容前调用）。
    ///
    /// `pv_targets_update` 的缓存键只有页名/宽/高/滚动位，内容（筛选项、自动刷新后的行集合）
    /// 变化不体现在键里；不显式作废就会用旧矩形处理悬停/手型。tooltip 文本也属于旧控件。
    pub(crate) fn invalidate_pv_targets(&mut self) {
        self.pv_targets_key = None;
        self.pv_targets.clear();
        self.pv_hot.clear();
        self.pv_hover = None;
        self.tooltip_text = None;
    }

    /// 当前打开页面的视图。
    ///
    /// 画 / 命中 / 点击 / 滚轮四头必须读同一份。各查各的症状 2026-12-14 在真窗口里抓到过：
    /// 打开的是原生页、点击却按「视图没了」处理，一点就弹回清单。
    pub(crate) fn open_view(&self) -> Option<(String, focusflow_core::ui_model::PluginView)> {
        self.panel_view.clone()
    }

    /// 当前打开的是内置页面时，它到点该重算了吗。
    pub(crate) fn panel_view_due(&self) -> bool {
        let Some(id) = self.plugin_open.as_deref().filter(|n| self.panels.has(n)) else {
            return false;
        };
        let Some(ms) = self.panels.refresh_ms(id) else {
            return false;
        };
        panel_refresh_due(ms, self.panel_refreshed_at.elapsed().as_millis() as u64)
    }

    /// 插件视图里的输入框：把行内 EDIT 摆到那一格上，回车后走 `set_field`。
    pub(crate) fn start_plugin_field_edit(
        &mut self,
        hwnd: HWND,
        plugin: &str,
        field: &str,
        value: &str,
        cell: D2D_RECT_F,
    ) {
        let edit = self.ensure_edit(hwnd);
        self.show_edit_cell(hwnd, cell);
        unsafe {
            let _ = SetWindowTextW(edit, &HSTRING::from(value));
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.edit_target = Some(EditTarget::PluginField(
            plugin.to_string(),
            field.to_string(),
        ));
        self.edit_row = None;
        tracing_note(&format!("开始编辑插件字段：{plugin} / {field}"));
    }

    /// 打开日期选择器：`cell` 是字段框（主窗客户区 DIP），日历默认摆它下面，
    /// 下面放不下就翻到上面。
    pub(crate) fn open_date_picker(
        &mut self,
        hwnd: HWND,
        plugin: &str,
        field: &str,
        value: &str,
        cell: D2D_RECT_F,
    ) {
        let (year, month, selected) = dp_parse(value);
        let s = self.scale(hwnd);
        let (w, h) = dp_size();
        let dh = match self.date_pick.filter(|h| !h.0.is_null()) {
            Some(h) => h,
            None => {
                let hinst = unsafe { GetModuleHandleW(None) }
                    .map(|m| m.into())
                    .unwrap_or_default();
                unsafe {
                    let wc = WNDCLASSW {
                        style: CS_HREDRAW | CS_VREDRAW,
                        lpfnWndProc: Some(date_pick_proc),
                        hInstance: hinst,
                        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                        lpszClassName: DATE_PICK_CLASS,
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);
                }
                let dh = unsafe {
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW,
                        DATE_PICK_CLASS,
                        w!(""),
                        WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
                        0,
                        0,
                        (w * s).round() as i32,
                        (h * s).round() as i32,
                        Some(hwnd),
                        None,
                        None,
                        None,
                    )
                }
                .unwrap_or_default();
                if dh.0.is_null() {
                    return;
                }
                self.date_pick = Some(dh);
                dh
            }
        };
        if let Ok(mut g) = DATE_PICK.lock() {
            *g = Some(DatePickState {
                owner: hwnd.0 as isize,
                plugin: plugin.to_string(),
                field: field.to_string(),
                year,
                month,
                selected,
                scale: s,
            });
        }
        let pw = (w * s).round() as i32;
        let ph = (h * s).round() as i32;
        let mut pt = POINT {
            x: (cell.left * s).round() as i32,
            y: (cell.bottom * s).round() as i32 + 2,
        };
        unsafe {
            let _ = ClientToScreen(hwnd, &mut pt);
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                if pt.y + ph > mi.rcWork.bottom {
                    let mut top = POINT {
                        x: (cell.left * s).round() as i32,
                        y: (cell.top * s).round() as i32 - ph - 2,
                    };
                    let _ = ClientToScreen(hwnd, &mut top);
                    pt.y = top.y;
                }
                if pt.x + pw > mi.rcWork.right {
                    pt.x = mi.rcWork.right - pw - 8;
                }
                if pt.x < mi.rcWork.left {
                    pt.x = mi.rcWork.left + 8;
                }
            }
            let _ = SetWindowPos(dh, None, pt.x, pt.y, pw, ph, SWP_NOZORDER | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(dh), None, true);
            let _ = SetForegroundWindow(dh);
            let _ = SetFocus(Some(dh));
        }
    }

    /// 下拉选中 / 任何字段回写：交给页面自己，再让页面重算视图。
    pub(crate) fn set_plugin_field(&mut self, hwnd: HWND, plugin: &str, field: &str, value: &str) {
        if let Some(panel) = self.panels.get(plugin) {
            panel.set_field(field, value);
            if self.plugin_open.as_deref() == Some(plugin) {
                self.refresh_panel_view();
            }
            tracing_note(&format!(
                "内置页面字段已回写：{plugin} / {field} = {value:?}"
            ));
        } else {
            self.status = Some(format!("没有这一页：{plugin}"));
            tracing_note(self.status.as_deref().unwrap_or(""));
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 关掉插件弹窗：有取消动作就先交给插件（它要清编辑状态），本地打开的直接收起。
    pub(crate) fn close_plugin_modal(&mut self, hwnd: HWND, plugin: &str, m: &ModalRef<'_>) {
        if self.edit_target.is_some() {
            self.finish_edit(hwnd, false);
        }
        let cancel = m.cancel.to_string();
        self.pv_modal = None;
        self.pv_modal_scroll = 0;
        self.pv_select = None;
        if cancel.is_empty() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        } else {
            self.run_plugin_action(hwnd, plugin, &cancel);
        }
    }

    /// 点了一行：更新这一组的选中集，再按 `onselect` 联动写字段。
    /// 真点击与测试钩子都走这一个方法，所以钩子验过的就是点出来的那条路径。
    /// 日志里带 ASCII 的 `sel-row`，验收脚本按它核对（中文日志在 ASCII 脚本里不好匹配）。
    pub(crate) fn select_plugin_row(
        &mut self,
        hwnd: HWND,
        plugin: &str,
        group: &str,
        onselect: &str,
        id: &str,
    ) {
        apply_plugin_row_click(&mut self.plugin_sel, group, id, onselect);
        let count = self.plugin_sel.get(group).map(|v| v.len()).unwrap_or(0);
        tracing_note(&format!(
            "插件表格点行 sel-row group={group:?} id={id:?} 选中数={count}"
        ));
        if onselect.is_empty() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        } else {
            self.set_plugin_field(hwnd, plugin, onselect, id);
        }
    }

    /// 按一颗 `button.sel`：动作 id = 按钮 id 拼上该分组的选中行 id，再交给插件。
    /// 没选中、或"一次只吃一条"的按钮选多了 ⇒ 不发，把原因摆到状态行：
    /// 让 `"1,2"` 进 `tonumber` 的结局就是"点了没反应"。
    pub(crate) fn press_sel_button(
        &mut self,
        hwnd: HWND,
        plugin: &str,
        button_id: &str,
        group: &str,
    ) {
        match sel_action_id(button_id, group, &self.plugin_sel) {
            Ok(action) => self.run_plugin_action(hwnd, plugin, &action),
            Err(why) => {
                tracing_note(&format!("插件按钮 {button_id} 没发送 sel-skip：{why}"));
                self.status = Some(why);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }

    /// 插件视图里的按钮：把动作 id 交给插件，再把视图重算一遍。
    ///
    /// 动作交给页面自己，视图从 core 重算。
    pub(crate) fn run_plugin_action(&mut self, hwnd: HWND, name: &str, action: &str) {
        if let Some(panel) = self.panels.get(name) {
            panel.action(action);
            if self.plugin_open.as_deref() == Some(name) {
                self.refresh_panel_view();
            }
            tracing_note(&format!("内置页面动作：{name} / {action}"));
        } else {
            self.status = Some(format!("没有这一页：{name}"));
            tracing_note(self.status.as_deref().unwrap_or(""));
        }
        // 动作 id 在点击那一刻已经取走；视图可能随动作变了（筛选/翻页/删除），
        // 旧的勾选若留着，下一次删除会把屏幕外那些 id 一起拼进去（点不见的行也被删）。
        // 悬停落点也一起清：同一滚动位下重排之后，旧矩形已经指到别的行。
        self.plugin_sel.clear();
        self.pv_targets_key = None;
        self.pv_hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 换视图看 / 关掉视图时，把视图里的临时状态清干净：滚动、下拉、弹窗、表格选中行。
    /// 选中态不跨视图留存（与旧版前端一致：关掉面板就不留选中），分组之间也一次全清。
    pub(crate) fn reset_plugin_view_state(&mut self) {
        // 内置页面那一帧跟着视图一起收：留着的话关掉页面之后 `paint` 还在画旧的那一帧。
        self.panel_view = None;
        self.pv_scroll = 0;
        self.pv_select = None;
        self.pv_modal = None;
        self.pv_modal_scroll = 0;
        self.plugin_sel.clear();
        self.pv_targets.clear();
        self.pv_targets_key = None;
        self.pv_hot.clear();
        self.pv_hover = None;
    }
}
