//! 插件域（从 `main.rs` 抽出，逻辑未改）。
//!
//! 插件管理器的懒创建与热重载通道、插件页/视图/详情的动作（启用、授权、安装、卸载）、
//! 表单字段与日期选择器落值，以及把剪贴板事件泵给插件（`pump_clipboard`）。
use crate::*;

impl App {
    /// 插件管理器懒创建：Lua 不是 Send，只能挂。
    pub(crate) fn ensure_plugin_manager(&mut self) {
        if self.pm.is_none() {
            let cfg = focusflow_core::config::instance();
            self.pm = Some(PluginManager::new(cfg, Arc::clone(&self._db)));
            // 建起来这一刻就把检测线程开掉：「改一行 Lua 要重启」这件症状跟用户去没去过
            // 插件页无关，而懒创建意味着"没人碰过插件"时本来就没有重载可做。
            // 线程只扫目录 mtime、不碰 Lua；真换上/卸下留在 GUI 线程的 `pump_plugin_reloads`。
            // 退出时不 join 它：那一轮 sleep 是 2 秒，join 会把退出拖成"点了没反应"，
            // 而进程一退，线程自己就没了（它不参与落盘，存储那一步在 quit 前已经问过了）。
            if let Some(pm) = self.pm.as_mut() {
                pm.enable_hot_reload();
            }
        }
    }

    /// 一问热重载通道，把盘上改过的脚本换上来（删除的那些走卸载）。
    /// 每拍一次，通道空着时就是一次空的 `try_recv`。
    pub(crate) fn pump_plugin_reloads(&mut self, on_plugin_page: bool) {
        let changed = match self.pm.as_mut() {
            Some(pm) => pm.poll_reload_requests(),
            None => return,
        };
        let (rescan, note) = reload_followup(on_plugin_page, &changed);
        if let Some(note) = note {
            tracing_note(&note);
        }
        if rescan {
            self.reload_plugins();
        }
    }

    /// 问一次内置看板页的那一屏数（切到这一页、换范围、以及停在这一页每 30 秒各来一次）。
    ///
    /// 「今日」那一档必须吃上还没落库的增量：主页顶部那颗卡片念的是"库值 + 增量"，
    /// 这一页只读库值的话，同一屏上就会有两个今日数（打卡条那颗点为这件事改过一次，
    /// 同一个症状不该在新页面上重犯）。代价也是同一份：落库那一瞬可能重复计一次，
    /// 那是既有读数一起承担的窗口，不是这一页新引入的。
    /// 重扫插件目录（进插件页、切换开关之后各来一次）。
    pub(crate) fn reload_plugins(&mut self) {
        self.ensure_plugin_manager();
        // 第一次进来先把「启用中的插件」真的加载一遍：只有加载才会产出错误。
        if !self.plugins_loaded {
            if let Some(pm) = self.pm.as_mut() {
                // 闩只认「这一轮清单真的拿到了」：`load_all` 在目录读不动时一个插件都没试，
                // 那时抬起闩等于把整个会话的加载机会一起关掉 —— 之后每次进页只重扫清单，
                // 行上写着「已启用，尚未加载」而不说原因，唯一出路是把每个插件关一下再开。
                self.plugins_loaded = pm.load_all();
            }
        }
        // 进这一页先把存储里攒着的改动落一次盘：这一格要说"占用多少"与"最近一次写没写成"，
        // 去抖那 300ms 里进来看，说的就是上一次的值。失败的原因不在这里重复出声 ——
        // 它已经写在每一行的第二格上（`store_error`）。清单也不每秒重扫：它在进页、
        // 开关之后，以及热重载真换上来东西时各重扫一次（见 `reload_followup`）。
        focusflow_core::plugins::plugin_store::flush_all();
        let Some(pm) = self.pm.as_ref() else { return };
        match pm.list_discovered() {
            Ok(list) => {
                self.plugin_rows = list
                    .into_iter()
                    .map(|p| {
                        // 先在 `p` 上问完（结构体字面量会把它部分移走）
                        let builtin = p.source == focusflow_core::plugins::PluginSource::Builtin;
                        let resident = p.lifecycle()
                            == focusflow_core::plugins::manager::PluginLifecycle::Always;
                        let stem = p.file.clone();
                        let store_bytes = focusflow_core::plugins::plugin_store::used_bytes(&stem);
                        let store_error = focusflow_core::plugins::plugin_store::last_error(&stem);
                        // 授权那一句读 core 算好的那份，页面不自己判"哈希对不对"
                        let grant_note = p.authorization.note();
                        let needs_grant = p.authorization.needs_action();
                        let focusflow_core::plugins::PluginManifest {
                            name,
                            desc,
                            version,
                            author,
                            api,
                            permissions,
                            refresh_ms,
                            min_app,
                            lifecycle: _,
                        } = p.manifest;
                        // 耗时与历史那一句话读 core 算好的那一份（每一格最多摸一次文件：
                        // 台账那一格在本进程第一次被问时才读盘，之后都在内存里）
                        let health = focusflow_core::plugins::plugin_health::summary_for(&stem);
                        PluginRow {
                            name,
                            desc,
                            version,
                            author,
                            enabled: p.enabled,
                            loaded: p.loaded,
                            error: p.error,
                            stem,
                            builtin,
                            resident,
                            api,
                            permission_names: permissions.clone(),
                            permissions: permissions.len(),
                            grant_note,
                            needs_grant,
                            slow: p.slow,
                            note: p.note.clone(),
                            refresh_ms,
                            min_app,
                            // 存储那一格按**文件名**问（键从来进不了路径，见 plugin_store）
                            store_bytes,
                            store_error,
                            health,
                        }
                    })
                    .collect();
                self.plugin_err = None;
                tracing_note(&format!("插件扫描：{} 个", self.plugin_rows.len()));
            }
            Err(e) => {
                tracing_note(&format!("插件目录读不出来：{e}"));
                self.plugin_err = Some(e);
                self.plugin_rows.clear();
            }
        }
        // 打开着的那一页所属插件已经不在了（文件被删、热重载把它卸了）：把视图状态
        // 一起收掉。留着的话屏上画的是清单，点击却被 `on_click` 的视图分支吞掉 ——
        // 看起来像程序卡死，只有 Esc 能出来。
        if let Some(name) = self.plugin_open.clone() {
            let alive = self
                .pm
                .as_ref()
                .and_then(|pm| pm.get_plugin(&name))
                .and_then(|p| p.view.as_ref())
                .is_some();
            // 内置页面没有 Lua 那一份，`pm` 里当然查不到它 —— 它只要还注册着就算活着。
            if !alive && !self.panels.has(&name) {
                self.plugin_open = None;
                self.reset_plugin_view_state();
            }
        }
    }

    /// 取一次攒批的按键增量，投给已加载的插件（钩子没声明的那個会在分发器里自己安静下来）。
    ///
    /// 这一跳必须留在 GUI 线程：`Lua` 不是 Send，插件的 VM 不能被别的线程碰。写线程那一侧
    /// 只把 `(键名, 这一批的增量)` 并进取件口，所以每 10 秒一批、每批每个键只进一次 VM ——
    /// 逐键进 VM 等于把"插件钩子死循环炸启动"那一族事故请回按键热路径。
    /// 到期定时器与事件回调：在这一拍跑（方案 3.6「GUI 线程 tick 到期回调」）。
    ///
    /// 放在按键攒批旁边是刻意的：两条都是"后台只投请求、进 Lua 的那一跳在 GUI 线程"，
    /// 同一拍里跑完，插件事件就不会与按键投递抢同一份 VM。
    /// 这一句只在真的有到期时出声，空表不占日志（一拍一次，一秒十条）。
    pub(crate) fn pump_plugin_timers(&mut self) {
        let Some(pm) = self.pm.as_mut() else {
            return;
        };
        let ran = pm.pump_timers();
        if ran.is_empty() {
            return;
        }
        let total: usize = ran.iter().map(|(_, n)| *n).sum();
        tracing_note(&format!(
            "定时器：{} 个插件跑了 {total} 格 timers_fired={total}",
            ran.len()
        ));
    }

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
                        if let Some(key) = capture_republish_key(&c) {
                            if clip_event_is_duplicate(self.clip_ingest_last.as_ref(), &key, now) {
                                continue;
                            }
                            self.clip_ingest_last = Some((key, now));
                        }
                        let outcome = c.ingest();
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
                                // 插件订阅（`on("clipboard")`）：只在有插件管理器时才投，
                                // 否则那口队列只会攒满再丢。投的是**文本**，与 API 同一版口径。
                                // 同一内容 1 秒内只投一次：剪贴板服务会把一次复制重复发布，
                                // 不压这一道，一个手势会变成两三次回调（实测 3 次）。
                                if self.pm.is_some() {
                                    if let Captured::Text { text, .. } = &c {
                                        let hash =
                                            focusflow_core::clipboard::sha256_hex(text.as_bytes());
                                        let now = std::time::Instant::now();
                                        if !clip_event_is_duplicate(
                                            self.clip_event_last.as_ref(),
                                            &hash,
                                            now,
                                        ) {
                                            self.clip_event_last = Some((hash, now));
                                            let kept = focusflow_core::plugins::plugin_events::post_clipboard_text(text);
                                            if !kept {
                                                tracing_note(
                                                    "剪贴板：待投插件的事件队列已满，丢了最旧的一条",
                                                );
                                            }
                                        }
                                    }
                                }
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

    pub(crate) fn pump_plugin_key_batches(&mut self) {
        let batches = focusflow_core::plugins::manager::take_key_batches();
        if batches.is_empty() {
            return;
        }
        let Some(pm) = self.pm.as_mut() else {
            // 管理器没建起来：放回去，别把这批数悄悄吃掉
            focusflow_core::plugins::manager::queue_key_batch(batches);
            return;
        };
        let names = pm.loaded_plugin_names();
        // 这一行只在真的有批的时候出声（一拍一次、每十秒最多一条），它把"件口有货"与
        // "有收件方"这两件事一次量清：缺了它，屏上那一栏是 0 时只能靠猜。
        // ASCII 尾巴同上：验收脚本靠 `keybatch_lines=` 匹配。
        tracing_note(&format!(
            "攒批投递：{} 条增量 × {} 个已加载插件 keybatch_lines={} plugins={}",
            batches.len(),
            names.len(),
            batches.len(),
            names.len()
        ));
        for (key, count) in &batches {
            for name in &names {
                pm.plugin_key_event(name, key, *count);
            }
        }
    }

    /// 启动即加载插件。以前管理器只在进插件页时才建，于是「本阶段键鼠」这一栏在没人
    /// 打开过插件页时永远是 0 —— 攒批的分发也就没有收件方。
    pub(crate) fn load_plugins_at_startup(&mut self) {
        self.ensure_plugin_manager();
        if !self.plugins_loaded {
            if let Some(pm) = self.pm.as_mut() {
                self.plugins_loaded = pm.load_all();
            }
        }
        // 这一行是给"面板那栏为什么还是 0"留的读数：攒批有没有收件方，全看这里加载了几个。
        // ASCII 尾巴 `plugins_loaded=` 是给验收脚本匹配的（PowerShell 5.1 读无 BOM 的 UTF-8
        // .ps1 当 ANSI，脚本里放中文正则会把匹配本身读坏）。
        let n = self
            .pm
            .as_ref()
            .map(|pm| pm.loaded_plugin_names().len())
            .unwrap_or(0);
        tracing_note(&format!("启动加载插件：{n} 个 plugins_loaded={n}"));
    }

    /// 插件启用/停用：写。
    pub(crate) fn toggle_plugin(&mut self, hwnd: HWND, idx: usize) {
        let Some(row) = self.plugin_rows.get(idx).cloned() else {
            return;
        };
        let want = !row.enabled;
        self.ensure_plugin_manager();
        let res = match self.pm.as_mut() {
            Some(pm) => pm.set_enabled(&row.stem, want),
            None => Err("没有插件管理器".to_string()),
        };
        match res {
            Ok(()) => {
                self.status = Some(format!(
                    "插件 {} 已{}",
                    row.name,
                    if want { "启用" } else { "停用" }
                ));
                tracing_note(self.status.as_deref().unwrap_or(""));
                self.reload_plugins();
            }
            Err(e) => {
                self.status = Some(format!("插件开关失败：{e}"));
                tracing_note(self.status.as_deref().unwrap_or(""));
                // 「配置没写进去」这一档**已经按内存里那一档生效了**（停用会真的把
                // 插件卸下来），不重扫的话行上还写着改之前的状态 —— 而那正是本次修的
                // 那个症状的另一半。
                self.reload_plugins();
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 插件授权：落一份 `grants.json`，并把这一份插件的闸**当场**翻开。
    ///
    /// 与「启用/停用」分家是有意的：那颗按钮改的是"这个插件参不参与"，这一颗改的是
    /// "它能不能用它声明的那几项能力"，而停用不动授权与数据（方案 3.1 那句"停用了数据还在"）。
    /// 落不下去必须说出来：屏上写着「已授权」而文件里没有，下一次启动又回到没授权那一档，
    /// 与 `toggle_plugin` 那条"落不了盘就不许回 Ok"是同一族缺陷。
    pub(crate) fn grant_plugin(&mut self, hwnd: HWND, idx: usize) {
        let Some(row) = self.plugin_rows.get(idx).cloned() else {
            return;
        };
        self.ensure_plugin_manager();
        let res = match self.pm.as_mut() {
            Some(pm) => pm.grant_plugin(&row.stem),
            None => Err("没有插件管理器".to_string()),
        };
        self.status = Some(match res {
            Ok(note) => format!("插件 {}：{note}", row.name),
            Err(e) => format!("插件授权失败：{e}"),
        });
        tracing_note(self.status.as_deref().unwrap_or(""));
        // 重扫一遍清单：这一行的「需要授权」那句要当场改掉，而不是等下一次进这一页
        self.reload_plugins();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 打开某个插件的视图：先让插件重算 get_view，再读缓存。
    /// 选一份插件包并安装。
    ///
    /// 对话框与落盘都在后台线程（与导出那一条同一套）：`rfd` 的同步对话框会自己跑一个
    /// 模态循环，摆到 GUI 线程上会让那扇 DComp 窗停在那儿等它。结果走 `ops` + `WM_OP_DONE`，
    /// 与备份/导出共用同一条回执路 —— 那边会把这一页重扫一遍。
    pub(crate) fn install_plugin_package(&mut self, hwnd: HWND) {
        let hwnd_val = hwnd.0 as isize;
        let ops = Arc::clone(&self.ops);
        let spawned = std::thread::Builder::new()
            .name("plugin-install".into())
            .spawn(move || {
                // 验收钩子：给了路径就不弹框（与 `FOCUSFLOW_EXPORT_PATH` 同一条约定）。
                let picked = match std::env::var("FOCUSFLOW_INSTALL_PLUGIN") {
                    Ok(p) => Some(PathBuf::from(p)),
                    Err(_) => rfd::FileDialog::new()
                        .set_title("安装插件包（.zip）")
                        .add_filter("插件包", &["zip"])
                        .pick_file(),
                };
                let line = match picked {
                    None => "安装已取消（没有选中任何包）".to_string(),
                    Some(path) => install_line(focusflow_core::plugins::install::install(&path)),
                };
                if let Ok(mut q) = ops.lock() {
                    q.push(line);
                }
                let target = HWND(hwnd_val as *mut core::ffi::c_void);
                let _ = unsafe { PostMessageW(Some(target), WM_OP_DONE, WPARAM(0), LPARAM(0)) };
            });
        if let Err(e) = spawned {
            // 线程起不来也要留一句：否则按了按钮什么都没发生，而用户不知道"什么都没发生"。
            self.status = Some(format!("安装没开始：后台线程起不来（{e}）"));
            tracing_note(self.status.as_deref().unwrap_or(""));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    /// 卸载确认框上的一次选择：`purge == true` 才连设置一起删。
    pub(crate) fn finish_uninstall(&mut self, hwnd: HWND, prompt: &UninstallPrompt, purge: bool) {
        let line = uninstall_line(focusflow_core::plugins::install::uninstall(
            &prompt.stem,
            purge,
        ));
        self.plugin_uninstall = None;
        // 那一格没了：详情页不能再停在那儿（它的「返回」还在，但底下那一行已经不存在）。
        self.plugin_detail_open = None;
        self.plugin_detail_source = None;
        self.plugin_detail_installed = false;
        self.status = Some(line.clone());
        // ASCII 尾巴给验收脚本读（与详情/热重载那两句同一条约定）。
        tracing_note(&format!("插件卸载：{line} uninstall_done=1"));
        self.reload_plugins();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 打开一格的详情页。
    ///
    /// **不加载插件**：详情读的是台账与清单，不是 VM 里的视图。所以这一条对停用的、
    /// 加载失败的格子同样成立 —— 恰恰是那两种格子最需要一个"它到底怎么了"的地方。
    pub(crate) fn open_plugin_detail(&mut self, hwnd: HWND, idx: usize) {
        let Some(stem) = self.plugin_rows.get(idx).map(|r| r.stem.clone()) else {
            return;
        };
        // 与视图互斥：屏上只有一张页，命中那一支也只认一个状态。
        self.plugin_open = None;
        self.plugin_detail_open = Some(stem.clone());
        // 读一次安装记录，两个结论一起拿：那一句话，以及"这一格有没有包可卸"。
        let meta = focusflow_core::plugins::install::meta_for(&stem);
        self.plugin_detail_installed = focusflow_core::plugins::install::is_installed(&meta);
        self.plugin_detail_source = Some(focusflow_core::plugins::install::source_line_of(&meta));
        // ASCII 尾巴给验收脚本读：主体是中文，脚本里嵌中文匹配会踩编码坑
        // （与热重载那一句同一条约定）。
        tracing_note(&format!("打开插件详情：{stem} detail_open=1"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub(crate) fn close_plugin_detail(&mut self, hwnd: HWND) {
        if self.plugin_detail_open.take().is_some() {
            tracing_note("关掉插件详情 detail_open=0");
        }
        self.plugin_detail_source = None;
        self.plugin_detail_installed = false;
        self.plugin_uninstall = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 清单里点了一行：已经原生的页面走原生（不装插件、不建 VM），其余照旧。
    pub(crate) fn open_plugin_row(&mut self, hwnd: HWND, name: &str, stem: &str) {
        if let Some(id) = self.panels.id_for_lua_stem(stem) {
            self.open_panel_view(hwnd, id);
        } else {
            self.open_plugin_view(hwnd, name);
        }
    }

    /// 打开一个内置页面：出这一帧的视图，再把"开着哪一页"记成页面 id。
    ///
    /// 与 `open_plugin_view` 的分工：这里不碰 `pm`（没有 `ensure_loaded`、没有 `refresh_view`），
    /// 所以一个已经原生的页面根本不进 Lua 的加载路径。
    pub(crate) fn open_panel_view(&mut self, hwnd: HWND, id: &'static str) {
        self.plugin_detail_open = None;
        self.plugin_detail_source = None;
        self.reset_plugin_view_state();
        self.panel_view = self.panels.get(id).map(|p| (id.to_string(), p.view()));
        self.panel_refreshed_at = std::time::Instant::now();
        self.plugin_open = Some(id.to_string());
        tracing_note(&format!("打开内置页面：{id} view_open=1"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 重算当前打开的内置页面那一帧（自刷节拍与动作之后都走这里）。
    pub(crate) fn refresh_panel_view(&mut self) {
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

    /// 当前打开页面的视图：内置页面优先，其余仍从 Lua 管理器取。
    ///
    /// 画 / 命中 / 点击 / 滚轮四头必须读同一份。各查各的症状 2026-12-14 在真窗口里抓到过：
    /// 打开的是原生页、点击却按「插件视图没了」处理，一点就弹回清单。
    pub(crate) fn open_view(&self) -> Option<(String, focusflow_core::ui_model::PluginView)> {
        if let Some((name, view)) = self.panel_view.as_ref() {
            return Some((name.clone(), view.clone()));
        }
        let name = self.plugin_open.as_ref()?;
        self.pm
            .as_ref()?
            .get_plugin(name)?
            .view
            .as_ref()
            .map(|v| (name.clone(), v.clone()))
    }

    /// 当前打开的是内置页面时，它到点该重算了吗。
    pub(crate) fn panel_view_due(&self) -> bool {
        let Some(id) = self.plugin_open.as_deref().filter(|n| self.panels.has(n)) else {
            return false;
        };
        let Some(ms) = self.panels.refresh_ms(id) else {
            return false;
        };
        self.panel_refreshed_at.elapsed().as_millis() as u64 >= u64::from(ms)
    }

    pub(crate) fn open_plugin_view(&mut self, hwnd: HWND, name: &str) {
        // 视图与详情互斥（见 `open_plugin_detail` 那一句）。
        self.plugin_detail_open = None;
        self.plugin_detail_source = None;
        self.ensure_plugin_manager();
        if let Some(pm) = self.pm.as_mut() {
            // `panel` 那一档是"打开这一页才装"（方案 3.14）：这一句就是那一步。
            // 已经活着的是空操作，所以常驻那一档不会被重复装一遍。
            if let Err(e) = pm.ensure_loaded(name) {
                self.status = Some(format!("插件 {name} 装不起来：{e}"));
                tracing_note(self.status.as_deref().unwrap_or(""));
            }
            if let Err(e) = pm.refresh_view(name) {
                self.status = Some(format!("插件 {name} 的视图取不出来：{e}"));
                tracing_note(self.status.as_deref().unwrap_or(""));
            }
        }
        self.plugin_open = Some(name.to_string());
        self.reset_plugin_view_state();
        // ASCII 尾巴给验收脚本读（与热重载那一句同一条约定）。
        tracing_note(&format!("打开插件视图：{name} view_open=1"));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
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

    /// 下拉选中 / 任何字段回写：交给插件，再让插件重算视图。
    pub(crate) fn set_plugin_field(&mut self, hwnd: HWND, plugin: &str, field: &str, value: &str) {
        if self.panels.has(plugin) {
            if let Some(panel) = self.panels.get(plugin) {
                panel.set_field(field, value);
            }
            if self.plugin_open.as_deref() == Some(plugin) {
                self.refresh_panel_view();
            }
            tracing_note(&format!(
                "内置页面字段已回写：{plugin} / {field} = {value:?}"
            ));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
        let res = match self.pm.as_mut() {
            Some(pm) => pm.plugin_set_field(plugin, field, value),
            None => Err("没有插件管理器".to_string()),
        };
        match res {
            Ok(()) => {
                if let Some(pm) = self.pm.as_mut() {
                    let _ = pm.refresh_view(plugin);
                }
                tracing_note(&format!("插件字段已回写：{plugin} / {field} = {value:?}"));
            }
            Err(e) => {
                self.status = Some(format!("插件字段回写失败：{e}"));
                tracing_note(self.status.as_deref().unwrap_or(""));
            }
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
        let cur: Vec<String> = self.plugin_sel.get(group).cloned().unwrap_or_default();
        let next = apply_row_select(group, &cur, id);
        if next.is_empty() {
            self.plugin_sel.remove(group);
        } else {
            self.plugin_sel.insert(group.to_string(), next);
        }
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
    /// 已经原生的页面在这里改道：动作交给页面自己，视图从 core 重算 —— 不进 Lua。
    pub(crate) fn run_plugin_action(&mut self, hwnd: HWND, name: &str, action: &str) {
        if self.panels.has(name) {
            if let Some(panel) = self.panels.get(name) {
                panel.action(action);
            }
            if self.plugin_open.as_deref() == Some(name) {
                self.refresh_panel_view();
            }
            tracing_note(&format!("内置页面动作：{name} / {action}"));
            self.plugin_sel.clear();
            self.pv_targets_key = None;
            self.pv_hover = None;
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
        let res = match self.pm.as_mut() {
            Some(pm) => pm.plugin_action(name, action),
            None => Err("没有插件管理器".to_string()),
        };
        match res {
            Ok(()) => {
                if let Some(pm) = self.pm.as_mut() {
                    let _ = pm.refresh_view(name);
                }
                tracing_note(&format!("插件动作：{name} / {action}"));
            }
            Err(e) => {
                self.status = Some(format!("插件动作失败：{e}"));
                tracing_note(self.status.as_deref().unwrap_or(""));
            }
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
        self.plugin_sel.clear();
        self.pv_targets.clear();
        self.pv_targets_key = None;
        self.pv_hover = None;
    }
}
