//! 交互输入：命中、滚动、键盘导航与切页（从 `main.rs` 抽出，逻辑未改）。
//!
//! `control_at` 是命中测试的单一入口（顺序与 `on_click` 一致）；另有滚动条拖拽三件、
//! 键盘停格/移动/激活、设置搜索聚焦与左右页签切换。鼠标移动/点击本身仍在 `main.rs`。
use crate::app_actions::pending_restore_note;
use crate::*;

impl App {
    /// 指针落在哪个可点区域上。顺序与 `on_click` 一致（药丸 → 页签 → 页内控件）。
    ///
    /// 插件视图开着时周期药丸与页签仍然点得动（`on_click` 本来就先处理它们），
    /// 所以这里不再因为"视图开着"整段早退 —— 那会让一排点得动的药丸全变回箭头。
    pub(crate) fn control_at(&mut self, w: f32, h: f32, x: f32, y: f32) -> Option<Ctl> {
        // 窗口按钮在插件视图与详情弹窗里也要亮：它不归页面，归窗口。
        match top_owner(self.detail.is_some(), w, x, y) {
            TopOwner::WinBtn(i) => return Some(Ctl::WinBtn(i)),
            TopOwner::DetailModal => return None,
            TopOwner::Page => {}
        }
        if period_pills_visible(self.view) {
            for (i, (_, r)) in period_pills().iter().enumerate() {
                if hit(*r, x, y) {
                    return Some(Ctl::Period(i as u8));
                }
            }
        }
        for (view, r) in visible_tabs(self.board_on) {
            if hit(r, x, y) {
                return Some(Ctl::ViewTab(view as u8));
            }
        }
        // 看板落地页：两列的「查看排行」与 Top 3 行都可点。
        if self.view == V_BOARD {
            let l = board::layout(w, h);
            for (c, link) in l.links.iter().enumerate() {
                if hit(*link, x, y) {
                    return Some(Ctl::BoardLink(c as u8));
                }
            }
            let counts = self
                .snap
                .lock()
                .map(|s| [s.apps.len(), s.rank.len()])
                .unwrap_or([0, 0]);
            for (c, rows) in l.rows.iter().enumerate() {
                let n = counts[c].min(board::TOP_N);
                for (r, row) in rows.iter().take(n).enumerate() {
                    if hit(*row, x, y) {
                        return Some(Ctl::BoardRow(c as u8, r as u8));
                    }
                }
            }
        }
        match self.view {
            V_KEYS..=V_DEVICES => {
                if self.view == V_KEYS {
                    let pills = rank_pills(left_card(w, h));
                    for (i, r) in pills.iter().enumerate() {
                        // 「分组」那一屏不画筛选三格（`draw_table` 同样只画前两颗）。
                        if self.rank_tab == 1 && i >= 2 {
                            break;
                        }
                        if hit(*r, x, y) {
                            return Some(Ctl::RankPill(i as u8));
                        }
                    }
                }
                let card = left_card(w, h);
                let g = table_geom(card);
                let count = self
                    .snap
                    .lock()
                    .map(|snap| left_rows(&snap, self.view, self.rank_tab, self.rank_filter).len())
                    .unwrap_or(0);
                if let Some((i, _)) = table_row_at(count, &g, card, self.view, self.scroll, x, y) {
                    return Some(Ctl::TableRow(i as u16));
                }
            }
            V_ANALYTICS => {
                for (i, r) in atab_tabs().iter().enumerate() {
                    if hit(*r, x, y) {
                        return Some(Ctl::ATab(i as u8));
                    }
                }
                // 日历那一屏的格子可点（点开单日详情）：手型光标与点击读同一份几何。
                if self.atab == 4 {
                    let card = chart_card(analytics_content(w, h));
                    let n = self.snap.lock().map(|s| s.calendar.len()).unwrap_or(0);
                    if n > 0 {
                        let g = calendar_geom(card, n, calendar_first_offset(n, local_weekday()));
                        if let Some(i) = calendar_cell_at(&g, n, x, y) {
                            return Some(Ctl::ChartCell(i as u16));
                        }
                    }
                }
            }
            V_PLUGINS => {
                let card = content_card(w, h, content_top(V_PLUGINS));
                let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
                if let Some(stem) = self.plugin_detail_open.as_deref() {
                    if matches!(
                        plugin_page_of(None, Some(stem), &self.plugin_rows),
                        PluginPage::Detail(_)
                    ) {
                        if self.plugin_detail_installed && hit(detail_uninstall_rect(card), x, y) {
                            return Some(Ctl::Pv);
                        }
                        if hit(back, x, y) {
                            return Some(Ctl::Pv);
                        }
                        return None;
                    }
                }
                if self.plugin_open.is_some() {
                    if hit(back, x, y) {
                        return Some(Ctl::Pv);
                    }
                    let clip = plugin_content_clip(card);
                    let targets = self.pv_targets_update(w, h)?;
                    return pv_target_on(targets, clip, x, y).map(|_| Ctl::Pv);
                }
                if hit(plugin_install_rect(card), x, y) {
                    return Some(Ctl::Pv);
                }
                let section_h = panels_section_h(self.panel_entries.len());
                let section_top = content_top(V_PLUGINS) + 44.0;
                for (i, _) in self.panel_entries.iter().enumerate() {
                    if hit(builtin_page_rect(w, section_top, i), x, y) {
                        return Some(Ctl::PluginPage(i as u16));
                    }
                }
                let (list_top, row_h, max_rows) = plugin_geom(w, h, section_h);
                let slots = plugin_slots(&self.plugin_rows, &self.panel_entries);
                if let Some((i, _)) =
                    plugin_list_row_at(&slots, list_top, row_h, max_rows, w, self.scroll, x, y)
                {
                    return Some(Ctl::PluginList(i as u16));
                }
            }
            V_SETTINGS => {
                let g = settings_geom(w, h);
                for i in 0..SETTINGS_CATS.len() {
                    let nr = rect(
                        g.nav_x,
                        g.nav_y + i as f32 * g.cat_h,
                        g.nav_w,
                        g.cat_h - 4.0,
                    );
                    if hit(nr, x, y) {
                        return Some(Ctl::SetNav(i as u8));
                    }
                }
                let items = self.settings_items_cached();
                if let Some((i, _)) = settings_row_at(&items, &g, w, self.scroll, x, y) {
                    return Some(Ctl::SetRow(i as u16));
                }
            }
            V_CLIPBOARD => {
                let lay = clipboard_page::layout_for(w, h);
                if self.clip_page.mode != clipboard_page::Mode::Stats {
                    if clipboard_page::search_at(&lay, x, y) {
                        return Some(Ctl::ClipSearch);
                    }
                    if let Some(i) = clipboard_page::toolbar_at(&lay, x, y) {
                        return Some(Ctl::ClipBtn(i as u8));
                    }
                }
                if let Some(i) = clipboard_page::tab_at(&lay, x, y) {
                    return Some(Ctl::ClipTab(i as u8));
                }
                let len = self.clip_page.rows().len();
                if let Some(i) = clipboard_page::row_at(&lay, self.clip_page.scroll, len, x, y) {
                    return Some(Ctl::ClipRow(i as u16));
                }
            }
            _ => {}
        }
        None
    }

    /// 设置页此刻要画的那些行（带缓存）。
    ///
    /// `settings_items` 在一帧里要被问好几遍：画图一遍、`control_at` 每次鼠标移动一遍、
    /// 滚动条几何一遍、键盘焦点表一遍。搜索词非空时它每问一遍都要对每一行做一次
    /// `format!` + `to_lowercase()`（几十行）—— 打字时每敲一个字、鼠标每挪一格都按整表重算。
    ///
    /// 缓存键 = 搜索词 + 分类 + **快照那把 `Arc` 本身**（`Arc::ptr_eq` 比）。
    ///
    /// 键里放 `Arc` 而不是它的地址：缓存握着一份强引用，旧快照在换掉之前不释放，
    /// 新快照就不可能重分配到同一个地址 —— 拿裸指针当键会有 ABA，症状是改了设置项之后
    /// 那一行还显示旧值。后台线程或 `refresh_now` 整体换掉内层 `Arc` 之后，下一次问当场重算。
    ///
    /// 用 `RefCell` 装缓存：读它的几个读者（`scroll_geom` / `kbd_items`）签名是 `&self`，
    /// 而 `draw` 里画布 `P` 已经不可变借用了 `self`，改成 `&mut self` 会撞借用检查。
    pub(crate) fn settings_items_cached(&self) -> Vec<SItem> {
        let snap = match self.snap.lock() {
            Ok(g) => Arc::clone(&g),
            Err(_) => return Vec::new(),
        };
        if let Some((k, items)) = self.settings_items_cache.borrow().as_ref() {
            if k.0 == self.search && k.1 == self.settings_cat && Arc::ptr_eq(&k.2, &snap) {
                return items.clone();
            }
        }
        let items = settings_items(&snap, &self.search, self.settings_cat);
        *self.settings_items_cache.borrow_mut() = Some((
            (self.search.clone(), self.settings_cat, snap),
            items.clone(),
        ));
        items
    }

    /// 确保插件视图的"能点格子"与当前这一页对得上；键不变就复用。
    ///
    /// 只在视图/尺寸/滚动位置变化时重排一次，`WM_MOUSEMOVE` 与 `WM_SETCURSOR`
    /// 都读这份缓存 —— 否则每移动一个像素就要把整页控件连字符串一起重建一遍。
    pub(crate) fn pv_targets_update(&mut self, w: f32, h: f32) -> Option<&[PvTarget]> {
        let name = self.plugin_open.clone()?;
        let key = (name.clone(), w.to_bits(), h.to_bits(), self.pv_scroll);
        if self.pv_targets_key.as_ref() != Some(&key) {
            let view = self
                .pm
                .as_ref()
                .and_then(|pm| pm.get_plugin(&name))
                .and_then(|p| p.view.clone());
            let Some(view) = view else {
                self.pv_targets.clear();
                self.pv_targets_key = None;
                return None;
            };
            let card = content_card(w, h, content_top(V_PLUGINS));
            let area = rect(
                card.left,
                card.top + 40.0,
                card.right - card.left,
                card.bottom - card.top,
            );
            let ops = plugin_view_ops(&view, area, self.pv_scroll as f32, &self.plugin_sel);
            self.pv_targets = pv_targets_of(&ops);
            self.pv_targets_key = Some(key);
        }
        Some(&self.pv_targets)
    }

    /// 当前这一页的滚动条几何：轨道 + 总数 + 一屏容量 + 当前偏移。
    ///
    /// 画、拖动、命中三处读同一份；`None` = 这一页没有可滚的东西。
    pub(crate) fn scroll_geom(
        &self,
        w: f32,
        h: f32,
    ) -> Option<(ScrollLane, D2D_RECT_F, usize, usize, usize)> {
        match self.view {
            V_KEYS..=V_DEVICES => {
                let card = left_card(w, h);
                let g = table_geom(card);
                let total = self
                    .snap
                    .lock()
                    .map(|s| left_rows(&s, self.view, self.rank_tab, self.rank_filter).len())
                    .unwrap_or(0);
                let track = rect(
                    card.right - 11.0,
                    g.list_top,
                    6.0,
                    g.max_rows as f32 * g.row_h,
                );
                Some((ScrollLane::Table, track, total, g.max_rows, self.scroll))
            }
            V_PLUGINS => {
                if self.plugin_open.is_some() {
                    let name = self.plugin_open.as_deref()?;
                    let view = self.pm.as_ref()?.get_plugin(name)?.view.as_ref()?;
                    let area = plugin_scroll_area(w, h);
                    let visible = plugin_scroll_visible(h);
                    let content = plugin_content_height(view, area);
                    let track = rect(w - 32.0 - 11.0, area.top, 6.0, visible);
                    Some((
                        ScrollLane::PluginView,
                        track,
                        content.ceil().max(0.0) as usize,
                        visible as usize,
                        self.pv_scroll.max(0) as usize,
                    ))
                } else {
                    let section_h = panels_section_h(self.panel_entries.len());
                    let (list_top, row_h, max_rows) = plugin_geom(w, h, section_h);
                    let slots = plugin_slots(&self.plugin_rows, &self.panel_entries);
                    let track = rect(w - 32.0 - 11.0, list_top, 6.0, max_rows as f32 * row_h);
                    Some((
                        ScrollLane::Plugins,
                        track,
                        slots.len(),
                        max_rows,
                        self.scroll,
                    ))
                }
            }
            V_SETTINGS => {
                let g = settings_geom(w, h);
                let total = self.settings_items_cached().len();
                let track = rect(
                    w - 32.0 - 11.0,
                    g.list_top,
                    6.0,
                    g.max_rows as f32 * g.row_h,
                );
                Some((ScrollLane::Settings, track, total, g.max_rows, self.scroll))
            }
            _ => None,
        }
    }

    /// 左键落在滑块上 = 开始拖。返回 true 表示这一下已被滚动条吃掉，不当作点击。
    pub(crate) fn begin_scroll_drag(&mut self, hwnd: HWND, px: f32, py: f32) -> bool {
        let s = self.scale(hwnd);
        let (w, h) = self.client_dip(hwnd);
        let (x, y) = (px / s, py / s);
        let Some((lane, track, total, visible, offset)) = self.scroll_geom(w, h) else {
            return false;
        };
        let Some(thumb) = scrollbar_thumb(track, total, visible, offset) else {
            return false;
        };
        if !hit(thumb, x, y) {
            return false;
        }
        self.scroll_drag = Some(ScrollDrag {
            lane,
            track,
            thumb_h: thumb.bottom - thumb.top,
            grab: y - thumb.top,
            total,
            visible,
        });
        unsafe {
            let _ = SetCapture(hwnd);
        }
        true
    }

    /// 拖动中：按滑块位置换算偏移。返回 false = 没有在拖。
    pub(crate) fn drag_scroll(&mut self, hwnd: HWND, _px: f32, py: f32) -> bool {
        let Some(d) = self.scroll_drag else {
            return false;
        };
        let s = self.scale(hwnd);
        let off = scroll_offset_for_y(&d, py / s);
        match d.lane {
            ScrollLane::PluginView => {
                self.pv_scroll = off as i32;
                self.pv_hover = None;
            }
            _ => self.scroll = off,
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        true
    }

    /// 松手/捕获丢失：结束拖动。返回 true 表示刚才确实在拖（松手那一下不该再落成点击）。
    pub(crate) fn end_scroll_drag(&mut self) -> bool {
        self.scroll_drag.take().is_some()
    }

    /// 当前这一页键盘能停住的那些格子（周期 → 页签 → 本页）。
    ///
    /// 与画、点击读同一份几何：列表行用 `settings_row_rect` / `plugin_row_rect` /
    /// `table_row_band`，插件视图用 `pv_targets`。键鼠与应用两屏的行仍然不可点，
    /// 也就不进这张表 —— 焦点停过去再按 Enter 什么都不会发生，那是另一种假反馈。
    pub(crate) fn kbd_items(&self, w: f32, h: f32) -> Vec<KbdItem> {
        let mut out = Vec::new();
        for (_, r) in nav_period_pills(self.view) {
            out.push(KbdItem {
                rect: r,
                group: 0,
                list_index: None,
            });
        }
        for (_, r) in visible_tabs(self.board_on) {
            out.push(KbdItem {
                rect: r,
                group: 1,
                list_index: None,
            });
        }
        let mut page = |rect: D2D_RECT_F, list_index: Option<usize>| {
            out.push(KbdItem {
                rect,
                group: 2,
                list_index,
            })
        };
        match self.view {
            V_DEVICES => {
                let card = left_card(w, h);
                let g = table_geom(card);
                let count = self
                    .snap
                    .lock()
                    .map(|s| left_rows(&s, V_DEVICES, self.rank_tab, self.rank_filter).len())
                    .unwrap_or(0);
                let scroll = self.scroll.min(count.saturating_sub(g.max_rows));
                for i in scroll..count.min(scroll + g.max_rows) {
                    let vis = i - scroll;
                    page(
                        table_row_band(card, g.list_top + vis as f32 * g.row_h, g.row_h),
                        Some(i),
                    );
                }
            }
            V_ANALYTICS => {
                for r in atab_tabs() {
                    page(r, None);
                }
            }
            V_PLUGINS => {
                if self.plugin_open.is_some() {
                    let card = content_card(w, h, content_top(V_PLUGINS));
                    let clip = plugin_content_clip(card);
                    let view = self
                        .plugin_open
                        .as_deref()
                        .and_then(|name| self.pm.as_ref().and_then(|pm| pm.get_plugin(name)))
                        .and_then(|p| p.view.as_ref());
                    if let Some(view) = view {
                        let ops = plugin_view_ops(
                            view,
                            plugin_scroll_area(w, h),
                            self.pv_scroll as f32,
                            &self.plugin_sel,
                        );
                        for t in pv_targets_of(&ops) {
                            let cx = (t.rect.left + t.rect.right) / 2.0;
                            let cy = (t.rect.top + t.rect.bottom) / 2.0;
                            if hit(clip, cx, cy) {
                                page(t.rect, None);
                            }
                        }
                    }
                } else {
                    let section_h = panels_section_h(self.panel_entries.len());
                    let (list_top, row_h, max_rows) = plugin_geom(w, h, section_h);
                    let slots = plugin_slots(&self.plugin_rows, &self.panel_entries);
                    let scroll = self.scroll.min(slots.len().saturating_sub(max_rows));
                    for (slot_i, slot) in slots.iter().enumerate() {
                        if !matches!(slot, PluginSlot::Row(_)) {
                            continue;
                        }
                        if slot_i < scroll || slot_i >= scroll + max_rows {
                            continue;
                        }
                        let vis = slot_i - scroll;
                        page(
                            plugin_row_rect(w, list_top + vis as f32 * row_h, row_h),
                            Some(slot_i),
                        );
                    }
                }
            }
            V_SETTINGS => {
                let g = settings_geom(w, h);
                let items = self.settings_items_cached();
                let scroll = self.scroll.min(items.len().saturating_sub(g.max_rows));
                for (i, item) in items.iter().enumerate() {
                    if matches!(item, SItem::Header(_)) {
                        continue;
                    }
                    if i < scroll || i >= scroll + g.max_rows {
                        continue;
                    }
                    let vis = i - scroll;
                    page(
                        settings_row_rect(&g, w, g.list_top + vis as f32 * g.row_h),
                        Some(i),
                    );
                }
            }
            V_BOARD => {
                let l = board::layout(w, h);
                for link in l.links {
                    page(link, None);
                }
                let counts = self
                    .snap
                    .lock()
                    .map(|s| [s.apps.len(), s.rank.len()])
                    .unwrap_or([0, 0]);
                for (c, rows) in l.rows.iter().enumerate() {
                    for row in rows.iter().take(counts[c].min(board::TOP_N)) {
                        page(*row, None);
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// 把焦点挪一格；`same_group` 见 [`kbd_next`]。焦点落在滚动列表之外时顺手滚过去。
    pub(crate) fn kbd_move(&mut self, hwnd: HWND, delta: isize, same_group: bool) {
        let (w, h) = self.client_dip(hwnd);
        let items = self.kbd_items(w, h);
        let groups: Vec<u8> = items.iter().map(|i| i.group).collect();
        let next = kbd_next(&groups, self.kbd_focus, delta, same_group);
        self.kbd_focus = next;
        if let Some(n) = next {
            let item = items[n];
            self.kbd_scroll_to(w, h, &item);
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn kbd_scroll_to(&mut self, w: f32, h: f32, item: &KbdItem) {
        let Some(idx) = item.list_index else {
            return;
        };
        let max_rows = match self.view {
            V_DEVICES => table_geom(left_card(w, h)).max_rows,
            V_PLUGINS => plugin_geom(w, h, panels_section_h(self.panel_entries.len())).2,
            V_SETTINGS => settings_geom(w, h).max_rows,
            _ => return,
        };
        if idx < self.scroll {
            self.scroll = idx;
        } else if idx >= self.scroll + max_rows {
            self.scroll = idx + 1 - max_rows;
        }
    }

    /// Enter：等于在焦点那一格的中心点一下 —— 命中、滚动与各页自己的处理都走同一条路。
    pub(crate) fn kbd_activate(&mut self, hwnd: HWND) {
        let Some(i) = self.kbd_focus else {
            return;
        };
        let (w, h) = self.client_dip(hwnd);
        let items = self.kbd_items(w, h);
        let Some(item) = items.get(i).copied() else {
            self.kbd_focus = None;
            return;
        };
        let s = self.scale(hwnd);
        let cx = (item.rect.left + item.rect.right) / 2.0 * s;
        let cy = (item.rect.top + item.rect.bottom) / 2.0 * s;
        self.on_click(hwnd, cx, cy);
    }

    /// Ctrl+F：切到设置页并把搜索框叫到屏上、拿到焦点。
    pub(crate) fn focus_search(&mut self, hwnd: HWND) {
        if self.view == V_CLIPBOARD {
            self.focus_clip_search(hwnd);
            return;
        }
        if self.view != V_SETTINGS {
            self.switch_view(hwnd, V_SETTINGS);
        }
        let edit = self.ensure_search_edit(hwnd);
        if let Some(host) = self.search_edit_host {
            if !edit.0.is_null() {
                self.place_search_edit(hwnd);
                unsafe {
                    let _ = ShowWindow(host, SW_SHOW);
                    let _ = SetFocus(Some(edit));
                }
            }
        }
    }

    /// 键盘导航：Tab / 上下 / 左右 / Enter。返回 true = 这一键已经被吃掉。
    ///
    /// 弹层开着时不接：焦点在页面背后按 Enter 会点到一个被盖住的控件。
    pub(crate) fn handle_nav_key(&mut self, hwnd: HWND, vk: usize) -> bool {
        if self.detail.is_some()
            || self.cleanup_confirm
            || self.shot_cleanup.is_some()
            || self.restore_confirm.is_some()
            || self.plugin_uninstall.is_some()
            || self.pv_modal.is_some()
            || self.pv_select.is_some()
            || self.edit_target.is_some()
            || self.capturing.is_some()
        {
            return false;
        }
        let shift = (unsafe { GetKeyState(0x10) } as u16 & 0x8000) != 0;
        if self.view == V_CLIPBOARD && self.handle_clip_key(hwnd, vk) {
            return true;
        }
        match vk {
            0x09 => {
                self.kbd_move(hwnd, if shift { -1 } else { 1 }, false);
                true
            }
            0x26 => {
                self.kbd_move(hwnd, -1, true);
                true
            }
            0x28 => {
                self.kbd_move(hwnd, 1, true);
                true
            }
            0x25 => {
                self.switch_view(hwnd, nav_step(self.view, -1, self.board_on));
                true
            }
            0x27 => {
                self.switch_view(hwnd, nav_step(self.view, 1, self.board_on));
                true
            }
            0x0D => {
                self.kbd_activate(hwnd);
                true
            }
            _ => false,
        }
    }

    /// 切到第 `i` 个视图：鼠标点页签与键盘左右键共用这一份。
    pub(crate) fn switch_view(&mut self, hwnd: HWND, i: usize) {
        self.view = i;
        self.scroll = 0;
        self.sel = None;
        self.hover = None;
        self.heat_hover = None;
        self.chart_hover = None;
        self.pv_select = None;
        self.pv_modal = None;
        self.pv_hover = None;
        self.cleanup_confirm = false;
        self.shot_cleanup = None;
        self.restore_confirm = None;
        self.kbd_focus = None;
        self.tooltip_ready = false;
        self.tooltip_text = None;
        // 录入态也一起清：热键录入吃掉 WM_KEYDOWN（连 Esc 都不再收窗），而它的
        // 提示画在设置页那一格里 —— 换页之后提示看不见、按键照旧被吞，
        // 用户只会觉得"这个键怎么没反应了"。
        self.capturing = None;
        if i == V_SETTINGS {
            self.place_search_edit(hwnd);
            // 有待恢复标记时进设置页就把那句话放回状态行：这条标记只在下次启动才兑现，
            // 用户回头想知道「我刚才安排的那件事还在不在」只能看这里。
            if self.status.is_none() {
                self.status = pending_restore_note();
            }
        } else {
            self.hide_search_edit();
        }
        if i == V_PLUGINS {
            self.reload_plugins();
        }
        if i == V_CLIPBOARD {
            tracing_note("clip_page_open");
            self.clip_page.reset_probes();
            self.reload_clip_page(hwnd, clip_list::ReloadIntent::ResetTop);
            self.place_clip_search_edit(hwnd);
        } else {
            self.hide_clip_search_edit();
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}
