//! 悬停与杂项（从 `main.rs` 抽出，逻辑未改）。
//!
//! `on_move`（悬停/提示气泡）、贴图与数据目录、设备改名还原、周报生成、设置开关、
//! 快照刷新与周期切换、设备详情开合。至此 `impl App` 的全部方法都在 `app_*` 模块里。
use crate::*;

impl App {
    /// 收进托盘/最小化时把所有破坏性确认态一起撤掉。
    ///
    /// 清理确认、截图清理与恢复确认各自带着按下那一刻的预演读数/计划；窗口藏起来后
    /// 文件与备份可能已变化，唤回时若还弹着旧框，直接确认就会按旧读数执行。
    /// 「清空应用归类」的第二次点击也属于这一类：藏窗再唤回不算紧接着连点。
    pub(crate) fn dismiss_settings_confirmations(&mut self) {
        self.cleanup_confirm = false;
        self.shot_cleanup = None;
        self.restore_confirm = None;
        self.cats_clear_armed = false;
    }

    /// 鼠标移动：排行页更新悬停行，分析页更新悬停键 / 悬停那一格；返回是否需要重画。
    pub(crate) fn on_move(&mut self, hwnd: HWND, px: f32, py: f32) -> bool {
        let mut changed = false;
        let (w, h) = self.client_dip(hwnd);
        let s = self.scale(hwnd);
        let (x, y) = (px / s, py / s);
        self.ptr = (x, y);
        // 归类菜单开着时只更新它自己那一项的高亮（模态：底下那层不亮）。
        if self.cat_menu.is_some() {
            let item = self
                .cat_menu
                .as_ref()
                .and_then(|m| cat_menu_item_at(m, w, h, x, y));
            let mut changed = false;
            if let Some(m) = self.cat_menu.as_mut() {
                changed = m.hover != item;
                m.hover = item;
            }
            changed |= self.hover.take().is_some() | self.ctl.take().is_some();
            return changed;
        }
        // 设备详情弹窗开着 = 页面模态：这一屏除了右上角三颗什么都不许亮着。
        if self.detail.is_some() {
            let ctl = self.control_at(w, h, x, y);
            changed |= self.hover.take().is_some();
            changed |= self.heat_hover.take().is_some();
            changed |= self.chart_hover.take().is_some();
            changed |= self.pv_hover.take().is_some();
            changed |= self.tooltip_ready;
            self.tooltip_ready = false;
            changed |= ctl != self.ctl;
            self.ctl = ctl;
            return changed;
        }
        // 控件悬停只影响底色与光标，不参与点击判定；每一条早退分支之前算完，
        // 免得"在分析页上药丸不亮"。
        let ctl = self.control_at(w, h, x, y);
        // 换了一个控件/行：tooltip 的等待重新计时（同一个目标里挪一格不算）。
        if ctl != self.ctl {
            self.hover_since = std::time::Instant::now();
            if self.tooltip_ready {
                self.tooltip_ready = false;
                changed = true;
            }
        }
        changed |= ctl != self.ctl;
        self.ctl = ctl;

        if self.view == V_ANALYTICS {
            changed |= self.hover.take().is_some();
            let content = analytics_content(w, h);
            if self.atab == 3 {
                changed |= self.chart_hover.take().is_some();
                let (u, ox, oy) = heat_geom(content);
                let idx = heat_keys().iter().position(|k| {
                    let kx = ox + k.x * u;
                    let ky = oy + k.y * u;
                    x >= kx && x <= kx + k.w * u - 2.0 && y >= ky && y <= ky + k.h * u - 2.0
                });
                if idx != self.heat_hover {
                    self.heat_hover = idx;
                    changed = true;
                }
            } else {
                changed |= self.heat_hover.take().is_some();
                let card = chart_card(content);
                let idx = match self.atab {
                    0 => {
                        let n = self.snap.lock().map(|g| g.daily.len()).unwrap_or(0);
                        line_nearest(line_plot(card), n, x, y)
                    }
                    1 => {
                        let n = self.snap.lock().map(|g| g.hourly.len()).unwrap_or(0);
                        slot_nearest(hourly_plot(card), n, HOURLY_GAP, x, y)
                    }
                    // 日历：下标是「这一段序列里的第几天」，与趋势/小时那两个数组的下标
                    // 不是一个东西 —— 画与命中都走 `calendar_geom` 那一份几何。
                    4 => {
                        let n = self.snap.lock().map(|g| g.calendar.len()).unwrap_or(0);
                        let g = calendar_geom(card, n, calendar_first_offset(n, local_weekday()));
                        calendar_cell_at(&g, n, x, y)
                    }
                    // 节奏那一屏：下标是 `row * 24 + col`（周一..周日 × 0..23 点），
                    // 画与命中走同一个 `rhythm_geom`。
                    5 => rhythm_cell_at(&rhythm_geom(card), x, y),
                    // 星期那一屏不接悬停：那七根的数本来就在柱顶上。
                    _ => None,
                };
                if idx != self.chart_hover {
                    self.chart_hover = idx;
                    changed = true;
                }
            }
            return changed;
        }

        // 行悬停与光标读同一份命中：`control_at` 已经把"哪一行"算出来了，这里不再
        // 各写一遍循环（从前三处各数一遍，行高一改就有一处漏改，亮一行点另一行）。
        changed |= self.heat_hover.take().is_some();
        changed |= self.chart_hover.take().is_some();
        let hover = match ctl {
            Some(Ctl::SetRow(i)) | Some(Ctl::TableRow(i)) | Some(Ctl::ClipRow(i)) => {
                Some(i as usize)
            }
            // 内置页面清单那一列：切换出来之后，行也要跟着指针亮（原生化时漏了这一格，
            // 症状正是"点得到、却不亮"）。行号与 `builtin_page_rect` 的 i 是同一个。
            Some(Ctl::PluginPage(i)) => Some(i as usize),
            _ => None,
        };
        if hover != self.hover {
            self.hover = hover;
            changed = true;
        }
        // 插件视图上的悬停：弹窗/下拉/卸载确认开着时不亮（它们把整页压住了）。
        let pv_hover = if self.pv_select.is_some() || self.pv_modal.is_some() {
            None
        } else {
            match ctl {
                Some(Ctl::Pv) => {
                    let card = content_card(w, h, content_top(self.view));
                    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
                    if self.view == V_PLUGINS && hit(back, x, y) {
                        Some(PvTarget {
                            rect: back,
                            row: false,
                        })
                    } else {
                        let clip = plugin_content_clip(card);
                        self.pv_targets_update(w, h)
                            .and_then(|ts| pv_target_on(ts, clip, x, y))
                    }
                }
                _ => None,
            }
        };
        if pv_hover != self.pv_hover {
            self.pv_hover = pv_hover;
            changed = true;
        }
        changed
    }

    /// 设置页「关掉所有贴图」：一次收掉桌面上开着的贴图。已存的 PNG 一个字都不动。
    pub(crate) fn close_pins(&mut self, hwnd: HWND) {
        let n = close_all_pins();
        self.status = Some(if n == 0 {
            "桌面上没有开着的贴图".to_string()
        } else {
            format!("已关掉 {n} 张贴图（截图文件都还在 data/screenshots）")
        });
        tracing_note(self.status.as_deref().unwrap_or(""));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 数据目录：交给资源管理器打开（不自己实现文件浏览）。
    /// 打开的是**当前生效**的数据根，不是程序目录 —— 两者一旦分开（用户改过数据文件夹），
    /// 按程序目录打开会让人以为数据没搬过去。
    ///
    /// 走 `reveal::open_dir` 而不是在这里自己起 Explorer：`data_home` 是允许手写成正斜杠
    /// 形式的，而本机实测 `explorer C:/…`（含给它整串加引号那一版）开出来的是「文档」——
    /// 不报错也不提示，屏上只多一个看错地方的窗口。斜杠那把尺子 core 里已经有一份。
    pub(crate) fn open_data_dir(&mut self, hwnd: HWND) {
        let dir = focusflow_core::data_location::current_data_home();
        match focusflow_core::reveal::open_dir(&dir) {
            Ok(_) => {
                let msg = format!("已打开数据目录：{}", dir.display());
                tracing_note(&msg);
                self.status = Some(msg);
            }
            Err(e) => {
                let msg = format!("打不开数据目录：{e}");
                tracing_note(&msg);
                self.status = Some(msg);
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 还原设备名：清别。
    pub(crate) fn restore_device(&mut self, hwnd: HWND, idx: usize) {
        let key = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.devices.get(idx).map(|d| d.key.clone()));
        if let Some(key) = key {
            match focusflow_core::device_alias::clear(&key) {
                Ok(_) => {
                    focusflow_core::device_alias::invalidate_cache();
                    self.refresh_now();
                    tracing_note("设备名已还原");
                    self.status = Some("设备名已还原".to_string());
                }
                Err(e) => {
                    // 别名文件读不出/坏文件另存失败时不能只进日志：列表仍是旧名，用户只
                    // 看到按钮没反应；把 core 交回的原因写到状态栏并进警告色。
                    let msg = format!("设备名没有还原：{e}");
                    tracing_note(&msg);
                    self.status = Some(msg);
                }
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 设置页「上周周报」：把上一个完整周（周一~周日）汇总成 Markdown。
    pub(crate) fn make_weekly_report(&mut self, hwnd: HWND) {
        match generate_weekly_report() {
            Ok(path) => self.status = Some(format!("周报已生成：{}", path.display())),
            Err(e) => self.status = Some(format!("周报生成失败：{e}")),
        }
        if let Some(s) = &self.status {
            tracing_note(s);
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 开关类设置：读当前。
    pub(crate) fn toggle_setting(&mut self, hwnd: HWND, idx: usize) {
        let row = self.snap.lock().ok().and_then(|s| {
            s.settings
                .get(idx)
                .map(|r| (r.section, r.key, r.value.clone()))
        });
        if let Some((section, key, cur)) = row {
            let next = if cur == "true" { "false" } else { "true" };
            // 当场落盘并问一次结局：`config::set` 恒回 `Ok(())`（真正写盘的是另一头的去抖
            // 线程），拿它的 `Err` 分支当"没写进去"永远是死路 —— 屏上读的是刚改的内存值，
            // `config.ini` 里还是老一档，两边分家要到下一次开机才露出来。
            let note = config_write_note(
                &format!("{section}.{key}"),
                focusflow_core::config::instance().set_now(section, key, next),
            );
            // 没落成也照样刷：内存里的值确实变了，这一格当场要显示新状态，
            // 而"只到本次运行"由那句 note 说清楚。
            self.refresh_now();
            let mut msg = format!("设置已切换 {section}.{key}={next}{note}");
            if section == "clipboard" && key == "enabled" {
                // 剪贴板开关会改变"第 4 条热键要不要占用全局键"以及托盘那颗勾。
                self.sync_clipboard_item();
                msg.push_str(&format!("；{}", self.reload_hotkeys()));
                clipboard_popup::notify_changed();
            }
            self.status = Some(msg.clone());
            tracing_note(&msg);
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn refresh_now(&mut self) {
        // 先抬代数再载入：这一趟载入之前启动的后台结果都会在落盘前对不上代数而作废，
        // 不会把刚画上的新值盖回一拍。
        self.snap_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // 设置页里改的 `[listener] *` 写着"改完立即生效"：这里当场让 listener 重拍
        // 原子配置，不等下一拍 WM_REFRESH（暂停/空闲时快照复用根本不会发那条消息）。
        collect::refresh_config();
        let next = data::load(self.period.load(std::sync::atomic::Ordering::Relaxed));
        publish_floating(&next);
        // 数据变了（或刚改了设置），让卡片马上重画一帧，不用等它那一秒。
        floating::refresh();
        if let Ok(mut g) = self.snap.lock() {
            *g = Arc::new(next);
        }
    }

    pub(crate) fn set_period(&mut self, hwnd: HWND, period: i64) {
        self.period
            .store(period, std::sync::atomic::Ordering::Relaxed);
        self.scroll = 0;
        self.sel = None;
        self.hover = None;
        // 换周期后列表内容与 scroll 都变了：键盘焦点行下标可能指向另一条，清掉。
        self.kbd_focus = None;
        // 换周期就是换窗口：趋势图那个下标原本指哪天，现在指别的日子了 ⇒ 当场撤掉，
        // 不然光标没动、读数会跟着周期自己换内容。
        self.chart_hover = None;
        self.refresh_now();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn open_detail(&mut self, hwnd: HWND, idx: usize) {
        let key = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.devices.get(idx).map(|d| d.key.clone()));
        let Some(key) = key else { return };
        let period = self.period.load(std::sync::atomic::Ordering::Relaxed);
        // 这条查询在 UI 线程上跑，2026-10-30 按现量收口（旧注释写的是"正式版要挪到后台线程"，
        // 一句没量过的许愿）：他真实数据的副本上最贵的一档 1.8ms；`perf_probe` 那组合成数据
        // （比他真实库更密：365 天 × 150 键/天 × 5 设备 × 40 键/天）里
        // 「总计」32.8ms、「近 30 天」6.4ms、「今日」4.6ms。
        // 参照线是 >16ms 掉一帧、>100ms 可感知 ⇒ 眼下这一档只是点下去少几帧，
        // 真到要挪的那天得由 `perf_probe` 的数说话，不凭"看起来在 UI 线程上"动手。
        self.detail = Some(DetailView::Device(focusflow_core::db::get_device_detail(
            &key, period,
        )));
        tracing_note(&format!("打开设备详情 key={key:?} period={period}"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 应用详情：点「应用排行」的任意一行。
    ///
    /// 查询在 UI 线程上跑，成本与应用榜那一趟同一量级（`app_usage` 按 `(date_key, app)`
    /// 索引；`perf_probe` 合成数据里最贵的「总计」一档与设备详情同量级），点了少一两帧，
    /// 还没有到要挪后台线程的那条线（>16ms 掉帧、>100ms 可感知）。
    pub(crate) fn open_app_detail(&mut self, hwnd: HWND, idx: usize) {
        let name = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.apps.get(idx).map(|(n, _)| n.clone()));
        let Some(name) = name else { return };
        let period = self.period.load(std::sync::atomic::Ordering::Relaxed);
        // 详情打开后归类菜单不再可达；顺手清掉旧状态，避免隐藏菜单还留着悬停位。
        self.cat_menu = None;
        self.detail = Some(DetailView::App(focusflow_core::db::get_app_detail(
            &name, period,
        )));
        tracing_note(&format!("打开应用详情 app={name:?} period={period}"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 单日详情：点分析页「日历」里的某一格。
    ///
    /// 查询在 UI 线程上跑：三个读数都按 date_key 精确匹配，走的是按天主键/索引；
    /// 与设备/应用详情同一量级（最贵的一档也在毫秒级），点了少一两帧，没有到要挪后台
    /// 线程的那条线。
    pub(crate) fn open_day_detail(&mut self, hwnd: HWND, date: &str) {
        let Ok(day) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
            return;
        };
        let mut detail = queries::get_day_detail(day);
        // 今天那一格在日历上已经并了未落库增量；弹窗读的是库，这里补上同一笔，
        // 否则同一屏上两处对今天的口径会差一截（键名/应用/小时分项仍只含库值，
        // 页面另有一句说明）。
        if day == chrono::Local::now().date_naive() {
            let pending = crate::collect::pending_today().max(0);
            detail.pending = pending;
            detail.total = detail.total.saturating_add(pending);
        }
        self.detail = Some(DetailView::Day(detail));
        tracing_note(&format!("打开单日详情 date={date}"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn close_detail(&mut self, hwnd: HWND) {
        if self.detail.take().is_some() {
            tracing_note("关闭设备详情");
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    /// 长时间没人看、键鼠也空了：把本进程的工作集交回系统。
    ///
    /// 为什么值得：合成目标隐藏后私有提交回到 7–9 MB，但**工作集**（任务管理器"内存"
    /// 那一列）仍是 20–35 MB —— 那些是 D2D/D3D/DWM 的代码页与驱动页，进程已经不用它们，
    /// 系统却仍把它们算在这个进程头上。`EmptyWorkingSet` 把它们交回；下次唤出按需重页入
    /// （本机现量：唤出 97–135 ms 对 103–109 ms，差在噪声边缘；多约 4 千次缺页）。
    ///
    /// 口径必须说清：**交回的只是物理页，私有提交一个字节都不变**。判据与读数见
    /// `should_trim_working_set` 与 docs/memory-baseline.md §十二。
    pub(crate) fn maybe_trim_idle_working_set(&mut self, hwnd: HWND) {
        let after_secs = focusflow_core::config::instance()
            .get_int("gui", "idle_trim_after_secs", 300)
            .max(0) as u64;
        if after_secs == 0 {
            return;
        }
        let hidden = unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() };
        let idle_ms = self.idle.idle_ms();
        let since_last = self.last_trim.map(|t| t.elapsed());
        if !should_trim_working_set(hidden, idle_ms, after_secs, since_last) {
            return;
        }
        let ok = unsafe {
            windows::Win32::System::ProcessStatus::EmptyWorkingSet(
                windows::Win32::System::Threading::GetCurrentProcess(),
            )
        }
        .is_ok();
        if ok {
            self.last_trim = Some(std::time::Instant::now());
            tracing_note(&format!(
                "空闲回收工作集：hidden={hidden} idle_ms={idle_ms} after_secs={after_secs}"
            ));
        }
    }
}
