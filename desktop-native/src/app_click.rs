//! 鼠标点击分发（从 `main.rs` 抽出，逻辑未改）。
//!
//! 右上角三颗窗口按钮与 `on_click`：先提交在编的 EDIT，再按「窗口按钮 → 模态弹窗 →
//! 插件详情/视图 → 页面控件 → 页签/药丸 → 行」逐层分发。命中形状由 `app_input::control_at` 算。
use crate::*;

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
        if self.view == V_PLUGINS {
            tracing_note(&format!("点击插件页 at ({x:.0},{y:.0})"));
            // 卸载确认框开着：只认那三颗按钮（点遮罩不关，免得手一抖点到"删除设置"）。
            if let Some(prompt) = self.plugin_uninstall.clone() {
                let (_, buttons) = uninstall_prompt_geometry(w, h);
                if hit(buttons[0], x, y) {
                    self.finish_uninstall(hwnd, &prompt, false);
                } else if hit(buttons[1], x, y) {
                    self.finish_uninstall(hwnd, &prompt, true);
                } else if hit(buttons[2], x, y) {
                    self.plugin_uninstall = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return;
            }
            // 插件视图打开时：弹窗/下拉 → 返回 → 视图里的控件。
            if let Some(name) = self.plugin_open.clone() {
                let card = content_card(w, h, content_top(V_PLUGINS));
                let pv = self.pm.as_ref().and_then(|pm| {
                    pm.get_plugin(&name)
                        .and_then(|p| p.view.as_ref())
                        .map(|v| (name.clone(), v.clone()))
                });
                let Some((n, view)) = pv else {
                    // 插件已经不在了（文件被删、热重载把它卸了）或视图取不出来。屏上这一拍
                    // 画的是**清单**，而点击还按"视图开着"处理就会被这里全吞掉：点哪里都没
                    // 反应，只有 Esc 能出来。先把状态收掉并说一句，下一次点击就落回清单。
                    self.plugin_open = None;
                    self.reset_plugin_view_state();
                    self.status = Some(format!(
                        "插件 {name} 的视图已经没了（文件被删或取不出来），已回到清单"
                    ));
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
                        None => {}
                    }
                    return;
                }
                // 3) 返回按钮
                let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
                if hit(back, x, y) {
                    self.plugin_open = None;
                    self.reset_plugin_view_state();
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
                            tracing_note(&format!("插件弹窗：{n} / {mid}"));
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        } else if *sel {
                            self.press_sel_button(hwnd, &n, id, group);
                        } else {
                            self.run_plugin_action(hwnd, &n, id);
                        }
                        return;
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
                                self.run_plugin_action(hwnd, &n, id);
                                return;
                            }
                        }
                        // 落在表头/空白行上的点击由这张表吞掉；表格矩形之外的点击
                        // 根本到不了这里（`pv_op_claims_click` 已经筛过）。
                        let Some(i) = (0..ids.len()).find(|i| hit(pv_table_row_rect(r, *i), x, y))
                        else {
                            return;
                        };
                        self.select_plugin_row(hwnd, &n, group, onselect, &ids[i]);
                        return;
                    }
                    POp::Select {
                        rect: r,
                        value,
                        field,
                        options,
                        ..
                    } => {
                        let vb = select_value_rect(*r);
                        self.pv_select = Some(PvSelect {
                            plugin: n.clone(),
                            field: field.clone(),
                            value: value.clone(),
                            options: options.clone(),
                            anchor: vb,
                            scroll: 0,
                        });
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return;
                    }
                    // 输入框：点值那一格 → 开同一个行内 EDIT，回车回写给插件
                    POp::Field {
                        rect: r,
                        value,
                        field,
                        ..
                    } => {
                        let vb = pv_field_value_rect(*r);
                        tracing_note(&format!(
                            "点中插件字段 {field} at ({x:.0},{y:.0}) rect=({:.0},{:.0})",
                            vb.left, vb.top
                        ));
                        self.start_plugin_field_edit(hwnd, &n, field, value, vb);
                        return;
                    }
                    _ => {}
                }
                return;
            }
            // 详情页开着：只认「返回」，别的点法一律吞掉 —— 否则一次点击会落到身后那张
            // 清单上（屏上画的是详情，点下去却打开了某个插件的视图）。
            if let Some(stem) = self.plugin_detail_open.clone() {
                // 与画那一支读同一份判断：这一格还在清单里，详情页才成立。
                if matches!(
                    plugin_page_of(None, Some(stem.as_str()), &self.plugin_rows),
                    PluginPage::Detail(_)
                ) {
                    let card = content_card(w, h, content_top(V_PLUGINS));
                    // 有安装记录的那一格右上角才有「卸载…」：与画它的条件同一个布尔值。
                    if self.plugin_detail_installed && hit(detail_uninstall_rect(card), x, y) {
                        if let Some(name) = self
                            .plugin_rows
                            .iter()
                            .find(|r| r.stem == stem)
                            .map(|r| r.name.clone())
                        {
                            self.plugin_uninstall = Some(UninstallPrompt {
                                stem: stem.clone(),
                                name,
                            });
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                        return;
                    }
                    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
                    if hit(back, x, y) {
                        self.close_plugin_detail(hwnd);
                    }
                    return;
                }
                // 那一格已经不在清单里了（文件被删/改名）：退回清单，让这一次点击按清单走。
                self.plugin_detail_open = None;
                self.plugin_detail_source = None;
                self.plugin_detail_installed = false;
            }
            // 清单页右上角的安装入口。
            let card = content_card(w, h, content_top(V_PLUGINS));
            if hit(plugin_install_rect(card), x, y) {
                self.install_plugin_package(hwnd);
                return;
            }
            let section_h = panels_section_h(self.panel_entries.len());
            let (list_top, row_h, max_rows) = plugin_geom(w, h, section_h);
            // 命中读的是与画同一份格子表（[`plugin_slots`]）：表头占一格，
            // 少了这一格，装了内置模块之后每一次点击都会落到上面那一行去。
            let slots = plugin_slots(&self.plugin_rows, &self.panel_entries);
            let scroll = self.scroll.min(slots.len().saturating_sub(max_rows));
            self.scroll = scroll;
            // 内置页面那几格在表格上面一段（不在滚动表里）：自己的矩形、自己的命中。
            let section_top = content_top(V_PLUGINS) + 44.0;
            for (i, entry) in self.panel_entries.iter().enumerate() {
                if hit(builtin_page_rect(w, section_top, i), x, y) {
                    tracing_note(&format!("点击内置页面 {i} at ({x:.0},{y:.0})"));
                    self.open_panel_view(hwnd, entry.id);
                    return;
                }
            }
            if let Some((idx, vis)) =
                plugin_list_row_at(&slots, list_top, row_h, max_rows, w, scroll, x, y)
            {
                let y0 = list_top + vis as f32 * row_h;
                let row_rect = plugin_row_rect(w, y0, row_h);
                // 验收脚本按坐标点插件行：这一句是那条点击唯一的对账痕迹
                // （点偏了与"按钮没反应"在屏上分不开）。
                tracing_note(&format!("点击插件行 {idx} at ({x:.0},{y:.0})"));
                self.sel = Some(idx);
                let vb = rect(row_rect.right - 76.0, y0 + 9.0, 60.0, 24.0);
                // 命中条件与画它的条件同一个（`needs_grant`）：只画一颗不点不动的按钮、
                // 或留一块看着能点其实点到"打开视图"的空格，都是这一页说假话的方式
                let grantable = self
                    .plugin_rows
                    .get(idx)
                    .map(|r| r.needs_grant)
                    .unwrap_or(false);
                if hit(vb, x, y) {
                    self.toggle_plugin(hwnd, idx);
                } else if grantable && hit(plugin_grant_rect(row_rect.right, y0), x, y) {
                    self.grant_plugin(hwnd, idx);
                } else if hit(plugin_detail_rect(row_rect.right, y0), x, y) {
                    self.open_plugin_detail(hwnd, idx);
                } else if let Some((name, stem)) = self
                    .plugin_rows
                    .get(idx)
                    .map(|r| (r.name.clone(), r.stem.clone()))
                {
                    // 点行本身 = 看这一页。已经原生的页面按 stem 认领，走原生视图；
                    // 其余仍是 Lua 插件（`open_plugin_view`）。
                    self.open_plugin_row(hwnd, &name, &stem);
                }
                return;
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
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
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
                        if !self.cats_clear_armed {
                            self.cats_clear_armed = true;
                            self.status = Some(
                                "再点一次「清空应用归类…」确认：归类删掉后要重新点".to_string(),
                            );
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        } else {
                            self.cats_clear_armed = false;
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
                    SItem::Basic(Basic::DataDir) => self.open_data_dir(),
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
        if self.view != V_APPS {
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
