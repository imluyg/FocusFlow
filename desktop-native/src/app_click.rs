//! 鼠标点击分发（从 `main.rs` 抽出，逻辑未改）。
//!
//! 右上角三颗窗口按钮与 `on_click`：先提交在编的 EDIT，再按「窗口按钮 → 模态弹窗 →
//! 插件详情/视图 → 页面控件 → 页签/药丸 → 行」逐层分发。命中形状由 `app_input::control_at` 算。
use crate::*;

/// 设置页「清空应用归类…」那颗钮的点击裁决：`(点击后是否还在等确认, 这一下是否真的执行)`。
///
/// 这颗钮是破坏性且不可撤销的：只有「上一次点击已经把它置成待确认」且「这一下还落在同一颗钮上」
/// 才执行；中途切页签/改设置/点开弹窗都不算确认。
pub(crate) fn clear_cats_click(was_armed: bool, on_clear_button: bool) -> (bool, bool) {
    if !on_clear_button {
        (false, false)
    } else if was_armed {
        (false, true)
    } else {
        (true, false)
    }
}

/// 归类菜单只能在应用排行页且没有模态（详情）时打开。
pub(crate) fn cat_menu_allowed(view: usize, detail_open: bool) -> bool {
    view == V_APPS && !detail_open
}

impl App {
    /// 右上角三颗：最小化 / 最大化-还原 / 关闭。
    /// 关闭走 `WM_CLOSE`——退出前的 flush 与备份那条路只在那一处。
    pub(crate) fn press_window_button(&mut self, hwnd: HWND, i: u8) {
        match i {
            0 => unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            },
            1 => {
                let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
                unsafe {
                    let _ = ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                }
            }
            _ => {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    pub(crate) fn on_click(&mut self, hwnd: HWND, px: f32, py: f32) {
        // 「清空应用归类…」的第二次点击必须是紧接着又点这颗钮：任何别的点击都先撤掉待确认。
        // 否则用户切页签、翻分类或改一个普通设置（旧提示已被新状态盖住）之后隔很久回来，
        // 只点一下就会直接清空全部归类。
        let cats_clear_was_armed = self.cats_clear_armed;
        self.cats_clear_armed = false;
        // 点到编辑框外面：先把这一笔提交掉（与网页版一致，失焦即保存）。
        if self.edit_target.is_some() {
            self.finish_edit(hwnd, true);
        }
        let (w, h) = self.client_dip(hwnd);
        let s = self.scale(hwnd);
        let (x, y) = (px / s, py / s);
        // 归类菜单开着时这一层是模态：点菜单项 = 归类；点别处 = 只关菜单（不穿透）。
        if self.cat_menu.is_some() {
            let item = self
                .cat_menu
                .as_ref()
                .and_then(|m| cat_menu_item_at(m, w, h, x, y));
            match item {
                Some(i) => self.apply_category(hwnd, i),
                None => {
                    self.cat_menu = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            return;
        }

        // 最上面一层：窗口按钮 → 详情弹窗（点框外或点关闭都算关）→ 页面。
        match top_owner(self.detail.is_some(), w, x, y) {
            TopOwner::WinBtn(i) => {
                self.press_window_button(hwnd, i);
                return;
            }
            TopOwner::DetailModal => {
                // 弹窗有三个入口（设备 / 应用 / 日历单日），矩形跟着里面那一页走；
                // 关按钮与"点框外"三页共用一条判定，位置来自同一个 `DetailView::rects`。
                let Some(d) = self.detail.as_ref() else {
                    return;
                };
                let (dialog, close) = d.rects(w, h);
                if hit(close, x, y) || !hit(dialog, x, y) {
                    self.close_detail(hwnd);
                }
                return;
            }
            TopOwner::Page => {}
        }
        if period_pills_visible(self.view) {
            for (period, pill) in period_pills() {
                if hit(pill, x, y) {
                    self.set_period(hwnd, period);
                    return;
                }
            }
        }

        // 顶部视图页签。
        for (view, tab) in visible_tabs(self.board_on) {
            if hit(tab, x, y) {
                tracing_note(&format!("点击视图 {view} at ({x:.0},{y:.0})"));
                self.switch_view(hwnd, view);
                return;
            }
        }

        // 看板落地页：点「查看排行」或任意一条 Top 3，去对应的排行页。
        if self.view == V_BOARD {
            let l = board::layout(w, h);
            let counts = self
                .snap
                .lock()
                .map(|s| [s.apps.len(), s.rank.len()])
                .unwrap_or([0, 0]);
            let mut target = None;
            for (c, link) in l.links.iter().enumerate() {
                if hit(*link, x, y) {
                    target = Some(c);
                }
            }
            if target.is_none() {
                for (c, rows) in l.rows.iter().enumerate() {
                    let n = counts[c].min(board::TOP_N);
                    if rows.iter().take(n).any(|row| hit(*row, x, y)) {
                        target = Some(c);
                    }
                }
            }
            if let Some(c) = target {
                tracing_note(&format!(
                    "看板跳转 {} at ({x:.0},{y:.0})",
                    if c == 0 { "应用" } else { "键鼠" }
                ));
                self.rank_tab = 0;
                self.rank_filter = 0;
                self.switch_view(hwnd, if c == 0 { V_APPS } else { V_KEYS });
                return;
            }
        }

        if self.view == V_CLIPBOARD {
            self.on_clip_click(hwnd, w, h, x, y);
            return;
        }

        if self.view == V_ANALYTICS {
            for (i, tab) in atab_tabs().iter().enumerate() {
                if hit(*tab, x, y) {
                    self.atab = i;
                    self.heat_hover = None;
                    self.chart_hover = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return;
                }
            }
            // 日历那一屏：点中哪一格就开那一天的详情（下标 = snap.calendar 里的第几天）。
            // 画、悬停、点击三处读同一个 calendar_geom。
            if self.atab == 4 {
                let card = chart_card(analytics_content(w, h));
                let n = self.snap.lock().map(|s| s.calendar.len()).unwrap_or(0);
                if n > 0 {
                    let g = calendar_geom(card, n, calendar_first_offset(n, local_weekday()));
                    if let Some(i) = calendar_cell_at(&g, n, x, y) {
                        let date = self
                            .snap
                            .lock()
                            .ok()
                            .and_then(|s| s.calendar.get(i).map(|(d, _)| d.clone()));
                        if let Some(date) = date {
                            self.open_day_detail(hwnd, &date);
                            return;
                        }
                    }
                }
            }
            return;
        }
        if self.view == V_PLUGINS || self.view == V_HANZI {
            tracing_note(&format!("点击页面区 at ({x:.0},{y:.0})"));
            // 某一页开着时：弹窗/下拉 → 返回 → 视图里的控件。
            if let Some(name) = self.plugin_open.clone() {
                let card = content_card(w, h, content_top(self.view));
                let pv = self.open_view();
                let Some((n, view)) = pv else {
                    // 视图取不出来。屏上这一拍画的是**清单**，而点击还按"视图开着"处理就会
                    // 被这里全吞掉：点哪里都没反应，只有 Esc 能出来。先把状态收掉并说一句，
                    // 下一次点击就落回清单。
                    self.close_panel_view("missing_view");
                    self.status = Some(format!("页面 {name} 的视图取不出来，已回到清单"));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return;
                };
                // 1) 下拉菜单在最上层：点菜单里就选，点外面就关掉（这次点击继续往下走）。
                if let Some(sel) = self.pv_select.clone().filter(|s| s.plugin == n) {
                    let (menu, items, start) =
                        select_menu_geom(sel.anchor, sel.options.len(), sel.scroll, w, h);
                    if hit(menu, x, y) {
                        for (i, ir) in items.iter().enumerate() {
                            if hit(*ir, x, y) {
                                if let Some((val, _)) = sel.options.get(start + i).cloned() {
                                    self.pv_select = None;
                                    self.set_plugin_field(hwnd, &n, &sel.field, &val);
                                }
                                return;
                            }
                        }
                        return;
                    }
                    // 再点一次值框 = 收起（不然会"关了又立刻打开"）。
                    if hit(sel.anchor, x, y) {
                        self.pv_select = None;
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return;
                    }
                    self.pv_select = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                // 2) 模态：开着就只认它（点遮罩也吞掉，不穿透到后面的控件）。
                if let Some(m) = find_modal(&view, self.pv_modal.as_deref()) {
                    let g = modal_geom(&m, w, h);
                    match modal_hit(&m, &g, x, y) {
                        Some(ModalHit::Close) | Some(ModalHit::Cancel) => {
                            self.close_plugin_modal(hwnd, &n, &m);
                        }
                        Some(ModalHit::Submit) => {
                            let submit = m.submit.to_string();
                            self.pv_modal = None;
                            self.pv_modal_scroll = 0;
                            self.pv_select = None;
                            // 值改完还没回车就点保存：先把 EDIT 里的内容提交掉。
                            if self.edit_target.is_some() {
                                self.finish_edit(hwnd, true);
                            }
                            self.run_plugin_action(hwnd, &n, &submit);
                        }
                        Some(ModalHit::Button(i)) => {
                            if let Some((id, _)) = m.buttons.get(i).cloned() {
                                self.run_plugin_action(hwnd, &n, &id);
                            }
                        }
                        Some(ModalHit::Field(i)) => {
                            if let Some(f) = m.fields.get(i).cloned() {
                                if let Some(row) = g.fields.get(i) {
                                    let vb = modal_field_box(*row);
                                    if f.kind == "select" {
                                        self.pv_select = Some(PvSelect {
                                            plugin: n.clone(),
                                            field: f.field.clone(),
                                            value: f.value.clone(),
                                            options: f.options.clone(),
                                            anchor: vb,
                                            scroll: 0,
                                        });
                                        unsafe {
                                            let _ = InvalidateRect(Some(hwnd), None, false);
                                        }
                                    } else if f.kind == "date" {
                                        // 日期不再走自由文本：点开就是日历，选哪天回写哪天。
                                        self.open_date_picker(hwnd, &n, &f.field, &f.value, vb);
                                    } else {
                                        self.start_plugin_field_edit(
                                            hwnd, &n, &f.field, &f.value, vb,
                                        );
                                    }
                                }
                            }
                        }
                        None => {
                            // 弹窗里嵌的控件（分类管理那两张表与操作按钮）：与正文共用
                            // widgets_ops / pv_claiming_op_in / click_plugin_op 这一整套。
                            if let Some(area) = g.widgets {
                                let ops = widgets_ops(
                                    m.widgets,
                                    area,
                                    self.pv_modal_scroll as f32,
                                    &self.plugin_sel,
                                );
                                if let Some(op) = pv_claiming_op_in(&ops, area, x, y) {
                                    self.click_plugin_op(hwnd, &n, op, x, y);
                                }
                            }
                        }
                    }
                    return;
                }
                // 3) 返回按钮
                let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
                if self.view == V_PLUGINS && hit(back, x, y) {
                    self.close_panel_view("back");
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return;
                }
                // 4) 正文控件
                let sel_map = self.plugin_sel.clone();
                let ops = plugin_view_ops(
                    &view,
                    rect(
                        card.left,
                        card.top + 40.0,
                        card.right - card.left,
                        card.bottom - card.top,
                    ),
                    self.pv_scroll as f32,
                    &sel_map,
                );
                // 谁认领这次点击就由谁处理（判据见 `pv_op_claims_click`）：表格不再
                // 把"落在它矩形外面"的点击也吞掉，排在它后面的分页条才点得到；
                // 而正文可见区之外（标题那一条）的点击谁都不归 —— 滚上去的控件看不见。
                let Some(op) = pv_claiming_op_in(&ops, plugin_content_clip(card), x, y) else {
                    return;
                };
                self.click_plugin_op(hwnd, &n, op, x, y);
                return;
            }
            if self.view == V_HANZI {
                return;
            }
            let section_top = content_top(V_PLUGINS) + 44.0;
            for (i, entry) in self.panel_entries.iter().enumerate() {
                if hit(builtin_page_rect(w, section_top, i), x, y) {
                    let actions = builtin_page_actions(w, section_top, i);
                    let len = self.panel_entries.len();
                    let target = if hit(actions.pin, x, y) {
                        Some(0)
                    } else if hit(actions.up, x, y) {
                        Some(i.saturating_sub(1))
                    } else if hit(actions.down, x, y) {
                        Some((i + 1).min(len.saturating_sub(1)))
                    } else {
                        None
                    };
                    if let Some(to) = target {
                        self.move_panel_entry(hwnd, i, to);
                        return;
                    }
                    tracing_note(&format!("点击内置页面 {i} at ({x:.0},{y:.0})"));
                    self.open_panel_view(hwnd, entry.id);
                    return;
                }
            }
            self.sel = None;
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
        if self.view == V_SETTINGS {
            // 这一页任何一次鼠标按下都先放弃"等热键"的录入态：点分类、点别的行、
            // 点空白都算走了。值框那一支随后会重新置位；不清的话，提示画在原分类里
            // 已经看不见，下一下按键却仍被静默写进旧行。
            self.capturing = None;
            // 从备份恢复确认开着：只认那两颗按钮；点框外/取消都算取消。
            if self.restore_confirm.is_some() {
                let (dialog, buttons) = cleanup_prompt_geometry(w, h);
                let run = cleanup_choice_at(dialog, buttons, x, y);
                let inside = hit(dialog, x, y);
                let cancel_btn = hit(buttons[0], x, y);
                if run {
                    tracing_note("restore-run=1");
                    self.run_action(hwnd, RESTORE_ACTION);
                } else {
                    self.restore_confirm = None;
                    if !inside || cancel_btn {
                        tracing_note("restore-cancel=1");
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return;
            }
            // 截图清理确认开着：只认那两颗按钮；点框外/取消都算取消。
            if self.shot_cleanup.is_some() {
                let (dialog, buttons) = cleanup_prompt_geometry(w, h);
                let run = cleanup_choice_at(dialog, buttons, x, y);
                let inside = hit(dialog, x, y);
                let cancel_btn = hit(buttons[0], x, y);
                if run {
                    tracing_note("shot-cleanup-run=1");
                    self.run_action(hwnd, SHOT_CLEANUP_ACTION);
                } else {
                    self.shot_cleanup = None;
                    if !inside || cancel_btn {
                        tracing_note("shot-cleanup-cancel=1");
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return;
            }
            // 清理确认开着：只认那两颗按钮；点框外/取消都算取消。
            if self.cleanup_confirm {
                let (dialog, buttons) = cleanup_prompt_geometry(w, h);
                let run = cleanup_choice_at(dialog, buttons, x, y);
                let inside = hit(dialog, x, y);
                let cancel_btn = hit(buttons[0], x, y);
                self.cleanup_confirm = false;
                if run {
                    tracing_note("cleanup-run=1");
                    self.run_action(hwnd, CLEANUP_ACTION);
                } else if !inside || cancel_btn {
                    tracing_note("cleanup-cancel=1");
                }
                // 无论执行、点取消/框外，还是点到框内空白：状态已收掉，这一帧必须重画。
                // 只在前两支重画时，框内空白会把确认框留在屏上直到下一次别的重绘。
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return;
            }
            // 搜索框的输入层是顶层弹出窗：平时藏着（提示文案归主窗画），
            // 点框身这一下才把它叫到屏上并接住键盘。
            if hit(search_box_rect(w), x, y) {
                let edit = self.ensure_search_edit(hwnd);
                if let Some(host) = self.search_edit_host {
                    if !edit.0.is_null() {
                        self.place_search_edit(hwnd);
                        unsafe {
                            let _ = ShowWindow(host, SW_SHOW);
                            let _ = SetFocus(Some(edit));
                        }
                        return;
                    }
                }
            }
            let g = settings_geom(w, h);
            // 左侧分类：点标题切分类，滚动回到顶部。
            for (i, _) in SETTINGS_CATS.iter().enumerate() {
                let nr = rect(
                    g.nav_x,
                    g.nav_y + i as f32 * g.cat_h,
                    g.nav_w,
                    g.cat_h - 4.0,
                );
                if hit(nr, x, y) {
                    if self.settings_cat != i {
                        self.settings_cat = i;
                        self.scroll = 0;
                        self.sel = None;
                        self.kbd_focus = None;
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return;
                }
            }
            let items = self.settings_items_cached();
            let count = items.len();
            let scroll = self.scroll.min(count.saturating_sub(g.max_rows));
            self.scroll = scroll;
            if let Some((idx, vis)) = settings_row_at(&items, &g, w, scroll, x, y) {
                // 后台动作占着时这些行画成灰色（执行按钮显示「…」）。disabled 不能只靠
                // 上色：这里若放进去，清理/截图/恢复会先弹确认框，确认时 run_action
                // 又因 busy 直接 return，结果没执行、提示也没有，状态却已被清掉。
                if !settings_row_accepts_pointer(self.busy, &items[idx]) {
                    return;
                }
                self.sel = Some(idx);
                let y0 = g.list_top + vis as f32 * g.row_h;
                match items[idx] {
                    SItem::Header(_) => {}
                    SItem::Action(a) if a == CLEANUP_ACTION => {
                        self.cleanup_confirm = true;
                        tracing_note("cleanup-confirm=1");
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    SItem::Action(a) if a == SHOT_CLEANUP_ACTION => {
                        match app_actions::plan_shot_cleanup() {
                            Ok(Some(plan)) => {
                                self.shot_cleanup = Some(plan);
                                tracing_note("shot-cleanup-confirm=1");
                            }
                            Ok(None) => {
                                self.status = Some(
                                    "没有需要清理的截图（最近 24 小时与最新 20 张永远保留）"
                                        .to_string(),
                                );
                            }
                            Err(e) => {
                                self.status = Some(format!("算不了截图占用：{e}"));
                            }
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    SItem::Action(a) if a == RESTORE_ACTION => {
                        match app_actions::plan_restore() {
                            Ok(Some(plan)) => {
                                self.restore_confirm = Some(plan);
                                tracing_note("restore-confirm=1");
                            }
                            // 用户在文件对话框里按了取消：什么都不做，也不改状态行。
                            Ok(None) => {}
                            Err(e) => {
                                self.status = Some(format!("没有安排恢复：{e}"));
                            }
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    SItem::Action(a) if a == CLEAR_CATS_ACTION => {
                        // 破坏性但可重来：同一颗钮连点两次才执行（第一下只给一句话）。
                        let (armed, execute) = clear_cats_click(cats_clear_was_armed, true);
                        self.cats_clear_armed = armed;
                        if !execute {
                            self.status = Some(
                                "再点一次「清空应用归类…」确认：归类删掉后要重新点".to_string(),
                            );
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        } else {
                            self.run_action(hwnd, a);
                        }
                    }
                    SItem::Action(a) => self.run_action(hwnd, a),
                    SItem::Basic(Basic::Autostart) => self.toggle_autostart(hwnd),
                    SItem::Basic(Basic::Hotkey) => self.toggle_hotkey(hwnd),
                    SItem::Basic(b @ (Basic::Snip | Basic::SnipQuick | Basic::SnipPin)) => {
                        match snip_mode_of(b) {
                            Some(SnipStart::Annotate) => snip::start(hwnd, true),
                            Some(SnipStart::Save) => snip::start(hwnd, false),
                            Some(SnipStart::Pin) => snip::start_pinned(hwnd),
                            None => {}
                        }
                    }
                    SItem::Basic(Basic::ClosePins) => self.close_pins(hwnd),
                    SItem::Basic(Basic::WeeklyReport) => self.make_weekly_report(hwnd),
                    SItem::Basic(Basic::Floating) => {
                        self.status = Some(toggle_floating(hwnd, None));
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    SItem::Basic(Basic::Board) => self.toggle_board(hwnd),
                    SItem::Basic(Basic::Collector) => self.toggle_collector(hwnd),
                    SItem::Basic(Basic::Pause) => self.toggle_pause(hwnd),
                    SItem::Basic(Basic::Theme) => {
                        self.status = Some(toggle_theme(hwnd));
                    }
                    SItem::Basic(Basic::RenderDevice) => self.toggle_render_device(hwnd),
                    SItem::Basic(Basic::DataDir) => self.open_data_dir(hwnd),
                    SItem::Setting(i) => {
                        // 先问值框右沿那颗小钮：点它不该顺手把值框打开。
                        let hk = self.snap.lock().ok().and_then(|s| {
                            s.settings
                                .get(i)
                                .map(|r| (r.section, r.key, r.default.clone(), r.value.clone()))
                        });
                        let vb = rect(g.value_x, y0 + 9.0, g.value_w, 26.0);
                        if let Some((section, key, default, value)) = hk {
                            if hotkey_slot(section, key).is_some() {
                                if hit(hotkey_btn_rect(vb), x, y) {
                                    // 点那颗钮先把录入态收掉：不然他刚清空的那一条，
                                    // 会被下一键随手又绑回去。
                                    self.capturing = None;
                                    // 有值 → 清空（这条从此不注册）；空着 → 写回默认组合。
                                    let v = if value.trim().is_empty() {
                                        default
                                    } else {
                                        String::new()
                                    };
                                    let note = config_write_note(
                                        &format!("热键 {key}"),
                                        focusflow_core::config::instance()
                                            .set_now(section, key, &v),
                                    );
                                    let msg = self.reload_hotkeys();
                                    // 这句留着 `key = 值` 那个 ASCII 形状（与
                                    // `register_combo` 同一形状）：验收脚本只能匹配
                                    // ASCII，中文夹在中间它就逮不到。
                                    tracing_note(&format!(
                                        "热键 {key} = {v:?} 由值框右边那颗钮改过：{msg}"
                                    ));
                                    self.status = Some(format!("{msg}{note}"));
                                    self.refresh_now();
                                    unsafe {
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    }
                                    return;
                                }
                                if hit(vb, x, y) {
                                    // 值框里点一下＝开始录入。这里**不再**开文本框：
                                    // 他要的正是"别让我手打字母"，而两种入口同时开着，
                                    // 屏上就没法说清这一格现在等按键还是等文字。
                                    self.capturing = Some(i);
                                    self.edit_row = None;
                                    unsafe {
                                        // 录入靠主窗口自己收键；焦点不在这里就是收不到。
                                        let _ = SetFocus(Some(hwnd));
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    }
                                    return;
                                }
                            }
                        }
                        let kind = self
                            .snap
                            .lock()
                            .ok()
                            .and_then(|s| s.settings.get(i).map(|r| r.kind))
                            .unwrap_or(3);
                        tracing_note(&format!("设置行 idx={i} kind={kind} at y={y:.0}"));
                        if kind == 0 {
                            self.toggle_setting(hwnd, i);
                        } else {
                            self.start_edit_setting(hwnd, i, idx);
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                return;
            }
            self.sel = None;
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
        if !matches!(self.view, V_KEYS..=V_DEVICES) {
            return;
        }

        // 排行页那两排胶囊先接：它们与表行共用这张卡片，位置在标题那一行里。
        if self.view == V_KEYS {
            let pills = rank_pills(left_card(w, h));
            for (i, pill) in pills.iter().take(2).enumerate() {
                if self.rank_tab != i && hit(*pill, x, y) {
                    self.rank_tab = i;
                    self.scroll = 0;
                    self.sel = None;
                    self.hover = None;
                    self.kbd_focus = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return;
                }
            }
            // 后三格是筛选：分组那一屏不读它（旧版也是整个不画），所以那时不接这一笔。
            if self.rank_tab == 0 {
                for (i, pill) in pills.iter().skip(2).enumerate() {
                    if self.rank_filter != i && hit(*pill, x, y) {
                        self.rank_filter = i;
                        self.scroll = 0;
                        self.sel = None;
                        self.hover = None;
                        self.kbd_focus = None;
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return;
                    }
                }
            }
        }

        let r = left_card(w, h);
        let g = table_geom(r);
        let count = self
            .snap
            .lock()
            .map(|snap| left_rows(&snap, self.view, self.rank_tab, self.rank_filter).len())
            .unwrap_or(0);
        self.scroll = self.scroll.min(count.saturating_sub(g.max_rows));

        match table_row_at(count, &g, r, self.view, self.scroll, x, y) {
            Some((idx, vis)) => {
                self.sel = Some(idx);
                let y0 = g.list_top + vis as f32 * g.row_h;
                // 改名 / 还原这两颗按钮只属于设备页：应用页那一格是「占比」列，
                // 拿同一块矩形去判，点右边会变成一个什么都不做的 `start_edit`。
                if self.view == V_DEVICES {
                    let has_alias = self
                        .snap
                        .lock()
                        .ok()
                        .and_then(|s| s.devices.get(idx).map(|d| d.has_alias))
                        .unwrap_or(false);
                    if has_alias && hit(restore_button(&g, y0), x, y) {
                        self.restore_device(hwnd, idx);
                        return;
                    }
                    if hit(rename_button(&g, y0), x, y) {
                        self.start_edit(hwnd, idx);
                        return;
                    }
                }
                // 点行本身（不在按钮上）= 看详情：设备页开设备详情，应用页开应用详情。
                // 键鼠榜那一屏没有详情页，点了只留选中态（保持原行为）。
                match self.view {
                    V_DEVICES => self.open_detail(hwnd, idx),
                    V_APPS => self.open_app_detail(hwnd, idx),
                    _ => {}
                }
                return;
            }
            None => self.sel = None,
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 右键压在应用行上：开归类菜单。返回 `true` = 这条右键已被菜单接走，
    /// 别再落到「复制截断格」那条路上（两条都开会让菜单一闪就被复制提示顶掉）。
    pub(crate) fn open_cat_menu(&mut self, hwnd: HWND, x: f32, y: f32) -> bool {
        // 详情是盖在页面之上的模态：此时右键仍会在遮罩下开出一份看不见的归类菜单，
        // 下一次左键被它抢走（点到菜单项就悄悄改了分类，点到别处则整下点击被吞）。
        if !cat_menu_allowed(self.view, self.detail.is_some()) {
            return false;
        }
        let (w, h) = self.client_dip(hwnd);
        let r = left_card(w, h);
        let g = table_geom(r);
        let Some((idx, vis)) = self.snap.lock().ok().and_then(|s| {
            let count = left_rows(&s, self.view, self.rank_tab, self.rank_filter).len();
            table_row_at(count, &g, r, self.view, self.scroll, x, y)
        }) else {
            return false;
        };
        let app = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.apps.get(idx).map(|(n, _)| n.clone()));
        let Some(app) = app else {
            return false;
        };
        // 锚点就是那一行（菜单盘在行下方/上方，几何由 `select_menu_geom` 兜边）。
        let anchor = rect(
            g.x_name,
            g.list_top + vis as f32 * g.row_h,
            // 菜单不用整条名字列那么宽（476px 的空白卡片很难看）：220 够放四项。
            name_col_width(&g).min(220.0),
            g.row_h,
        );
        self.cat_menu = Some(CatMenu {
            app,
            anchor,
            hover: None,
        });
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        true
    }

    /// 菜单里点中的那一项：0..3 = 三类，3 = 取消归类。成功立刻重读快照（标签与占比同拍更新）。
    fn apply_category(&mut self, hwnd: HWND, item: usize) {
        let Some(menu) = self.cat_menu.take() else {
            return;
        };
        let app = menu.app;
        use focusflow_core::app_categories::Category;
        let outcome = if let Some(cat) = Category::ALL.get(item) {
            focusflow_core::app_categories::set(&app, *cat).map(|_| cat.label().to_string())
        } else {
            focusflow_core::app_categories::clear_app(&app).map(|_| "未归类".to_string())
        };
        match outcome {
            Ok(label) => {
                self.status = Some(format!("{app} → {label}"));
                self.refresh_now();
            }
            Err(e) => self.status = Some(format!("归类失败：{e:#}")),
        }
        tracing_note(self.status.as_deref().unwrap_or(""));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

impl App {
    /// 点中一个插件控件（正文或弹窗内嵌 widgets 共用这一条）：按钮 / 表格 / 下拉 / 输入框。
    /// 调用方已经用 `pv_claiming_op_in` 按可见区筛过，这里只按控件类型分发。
    pub(crate) fn click_plugin_op(&mut self, hwnd: HWND, plugin: &str, op: &POp, x: f32, y: f32) {
        match op {
            POp::Button {
                id,
                modal,
                sel,
                group,
                ..
            } => {
                if let Some(mid) = modal {
                    self.pv_select = None;
                    self.pv_modal = Some(mid.clone());
                    self.pv_modal_scroll = 0;
                    tracing_note(&format!("插件弹窗：{plugin} / {mid}"));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if *sel {
                    self.press_sel_button(hwnd, plugin, id, group);
                } else {
                    self.run_plugin_action(hwnd, plugin, id);
                }
            }
            // 表格：先认行内操作按钮，再认"点了哪一行"（选中/取消）。
            POp::Table {
                rect: r,
                buttons,
                ids,
                group,
                onselect,
                ..
            } => {
                for (br, id, _) in buttons {
                    if hit(*br, x, y) {
                        self.run_plugin_action(hwnd, plugin, id);
                        return;
                    }
                }
                // 表格自己内部的命中点由调用方按控件矩形判过；这里用同一份行矩形定位行。
                let Some(i) = (0..ids.len()).find(|i| hit(pv_table_row_rect(r, *i), x, y)) else {
                    return;
                };
                self.select_plugin_row(hwnd, plugin, group, onselect, &ids[i]);
            }
            POp::Select {
                rect: r,
                value,
                field,
                options,
                label_w,
                ..
            } => {
                let vb = select_value_rect_w(*r, *label_w);
                self.pv_select = Some(PvSelect {
                    plugin: plugin.to_string(),
                    field: field.clone(),
                    value: value.clone(),
                    options: options.clone(),
                    anchor: vb,
                    scroll: 0,
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            // 输入框：点值那一格 → 开同一个行内 EDIT，回车回写给插件
            POp::Field {
                rect: r,
                value,
                field,
                label_w,
                ..
            } => {
                let vb = pv_field_value_rect_w(*r, *label_w);
                tracing_note(&format!(
                    "点中插件字段 {field} at ({:.0},{:.0}) rect=({:.0},{:.0})",
                    x, y, vb.left, vb.top
                ));
                self.start_plugin_field_edit(hwnd, plugin, field, value, vb);
            }
            _ => {}
        }
    }
}
