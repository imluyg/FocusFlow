//! 渲染域（从 `main.rs` 抽出，逻辑未改）。
//!
//! `App` 的创建、渲染目标与画笔的生命周期、一帧的 `draw`，以及画布动词 `P`、
//! GDI 字号小工具 `pt_to_px`/`make_ui_font`（画什么由 `screen`/`ui`/`floating` 决定）。
use crate::*;

impl App {
    pub(crate) fn new(hwnd: HWND, mica: bool) -> windows::core::Result<Self> {
        // 配置单例：读 `config.ini`（没有就落一份默认值）。原型只用来定位数据目录。
        let cfg = focusflow_core::config::instance();
        // 「更改数据文件夹」是上一回按下的：标记留在 `[paths] data_migrate_from`，
        // 由**这个**进程在启动早期兑现 —— 早于采集与任何读库，否则旧进程还会往旧目录
        // 落增量，搬过去就少一截。搬不成时 core 会把数据根钉回旧目录并留一条启动说明。
        let moved = focusflow_core::data_location::run_pending_migration();
        let move_notice = focusflow_core::data_location::take_startup_notice();
        if let Some(r) = &moved {
            tracing_note(&r.summary_line());
        }
        if let Some(n) = &move_notice {
            tracing_note(&format!("数据目录迁移：{}：{}", n.step, n.detail));
        }
        // 文件日志不能绑在采集上：采集关掉时热键/托盘/截图/插件失败仍然要有一份现场。
        // 这一步放在数据目录迁移之后，日志才会落在最终的数据根；`collect::start` 里的
        // 同名调用是幂等的（它重复装 panic hook 也只是换成同一套）。
        focusflow_core::logger::init_logging();
        focusflow_core::logger::install_panic_hook();
        focusflow_core::logger::set_panic_notifier(Some(show_panic_notice));
        // 上一回在设置页点过「从备份恢复…」：标记在这里兑现。位置刻意放在 collect::start
        // 之前 —— 那时写线程还没起来、库还没人开，整组替换是安全的；失败也要落日志并上首屏
        // （恢复是破坏性操作，不能只在 logs/ 里说一句话）。
        let restore_report = focusflow_core::db::maintenance::run_pending_restore();
        let restore_note = restore_report.as_ref().map(|r| match &r.error {
            Some(why) => format!("备份恢复失败：{why}"),
            None => format!(
                "已从备份恢复 {} 份库（跳过 {} 份状态文件）；恢复前快照：{}；剪贴板原图与截图不在备份里",
                r.restored.len(),
                r.skipped.len(),
                match &r.snapshot {
                    Some(warning) => format!("有洞（{warning}）"),
                    None => "已完成".to_string(),
                }
            ),
        });
        if let Some(note) = &restore_note {
            tracing_note(note);
        }
        // 采集按 `[collector] enabled`（默认开）：它一起来就是全局键鼠钩子。
        // 打开时这里先起采集，再读第一份快照 —— 这样「今日」从第一帧
        // 就带着未落库增量（否则首帧会少一截）。
        if collect::enabled_in_config(cfg) {
            match collect::start(cfg) {
                Ok(()) => tracing_note("采集已启用（[collector] enabled = true）"),
                Err(e) => tracing_note(&format!("采集没起来：{e}")),
            }
        } else {
            tracing_note("采集未启用（[collector] enabled = false，可在设置页开启）");
        }
        // 「自动压缩（天）」此前只有设置项，`maybe_auto_vacuum` 在生产里零调用，
        // 开关写多少都不会 VACUUM。按设置页的承诺（重启后生效）在启动时跑一次；
        // 可能压很久，放到后台线程，且不挂在 core 的 `Database::init` 上 ——
        // 那会让每条 core 用例都多起一条线程去碰临时库。
        let auto_vacuum_days = cfg.get_int("database", "auto_vacuum_days", 7);
        if auto_vacuum_days > 0 {
            if let Err(e) = std::thread::Builder::new()
                .name("auto-vacuum".into())
                .spawn(move || focusflow_core::db::maintenance::maybe_auto_vacuum(auto_vacuum_days))
            {
                tracing_note(&format!("自动压缩线程没起来（本次不压缩）：{e}"));
            }
        }
        let db = focusflow_core::db::Database::init_readonly();
        let period = Arc::new(AtomicI64::new(-1));
        // 快照代数：`refresh_now` 每写一次新快照就 +1。后台载入回来的旧结果带的是
        // 载入前的代数，对不上就整份作废 —— 只比对 period 挡不住"同一周期内新旧覆盖"。
        let snap_gen = Arc::new(AtomicU64::new(0));
        let first = data::load(-1);
        publish_floating(&first);
        let snap = Arc::new(Mutex::new(Arc::new(first)));

        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fmt = build_formats(&dwrite)?;

            let (tray, pause_item, clipboard_item) = make_tray(&snap);
            let HotkeysAtBoot {
                manager: hotkeys,
                toggle: hotkey_hk,
                snip: snip_hk,
                pin: snip_pin_hk,
                annotate: snip_annotate_hk,
                clipboard: clipboard_hk,
                warning: hotkey_warning,
            } = make_hotkeys();

            // 启动时这条状态行只放一句话，按"要紧的先说"排（见 `boot_notice`）。
            // 这两条降级原先只有一行日志，而它们的症状恰好都是"程序看着正常、数字/热键不对"：
            // 配置整份没读出来 ⇒ 本次跑的全是默认值（含默认关掉的热键）；
            // 配置的数据目录用不了 ⇒ 本次在一个新建的空库里记账，真历史在原地没人用。
            // 这两句直接写在参数上、不先落局部变量：接线守卫钉的就是"调用形态"，
            // 换成变量名之后它就看不见这两句是从哪儿来的了。
            let legacy_running = if collect::is_started() && collect::legacy_running() {
                Some(
                    "注意：检测到旧版 FocusFlow.exe 在跑，两处采集会让数字翻倍；建议只留一个"
                        .to_string(),
                )
            } else {
                None
            };
            let moved_note = moved.as_ref().map(|r| {
                format!(
                    "数据目录已搬到 {}（{} 个文件 / 旧目录剩 {} 项）",
                    r.to.display(),
                    r.summary.copied,
                    r.leftover_in_source
                )
            });
            let boot_status = boot_notice(
                restore_note,
                move_notice
                    .as_ref()
                    .map(|n| format!("注意：{}（{}）", n.detail, n.step)),
                cfg.corrupt_note(),
                focusflow_core::paths::data_home_fallback_notice(),
                legacy_running,
                moved_note,
                hotkey_warning,
                // 文件日志那一层没建成 ⇒ 屏上必须说出来：`logs/` 是本仓每个故障的默认
                // 下一步，而这一层一旦没装上，本进程一辈子都不会往里写（core 里那一格
                // 存的就是这件事，之前全仓零读点 —— 注释写着"由启动报告带出来"，那个
                // 读点随旧前端一起删了，只剩 `eprintln!`，而桌面端没有控制台）。
                focusflow_core::logger::file_log_failure(),
            );

            // 悬浮窗：独立线程 + 独立分层窗口，主窗口收起时也常驻。
            // 起不来只记一句 —— 主界面不该因为"小卡片起不来"而失败。
            if focusflow_core::config::instance().get_bool("floating", "enabled", true) {
                match floating::spawn(hwnd) {
                    Ok(()) => {
                        floating::set_visible(true);
                        tracing_note("悬浮窗已启动");
                    }
                    Err(e) => tracing_note(&format!("悬浮窗启动失败：{e}")),
                }
            } else {
                tracing_note("悬浮窗未启动（[floating] enabled = false）");
            }

            // 原生 EDIT 的字体与底色：EDIT 不认 D2D 主题，只能单独喂。
            let ui_font = make_ui_font(GetDpiForWindow(hwnd) as f32);
            // EDIT 的字体与颜色：EDIT 不认 D2D 主题，只能单独喂。
            // 颜色取当前主题的那一档（主题在设置页里一改，`ensure_brushes` 会重建这把刷子）。
            let boot_tokens = tokens_for(&theme_name());
            let boot_pal = boot_tokens.pick(true);
            let (bg_r, bg_g, bg_b) = boot_pal.edit_bg;
            let (fg_r, fg_g, fg_b) = boot_pal.edit_fg;
            let edit_bg_color = COLORREF(rgb_ref(bg_r, bg_g, bg_b));
            let edit_fg = COLORREF(rgb_ref(fg_r, fg_g, fg_b));
            let edit_bg = CreateSolidBrush(edit_bg_color);

            let s = Arc::clone(&snap);
            let p = Arc::clone(&period);
            let gen = Arc::clone(&snap_gen);
            let hwnd_val = hwnd.0 as isize;
            std::thread::Builder::new()
                .name("snapshot".into())
                .spawn(move || {
                    let mut idle = false;
                    // 上一次真拍是什么时候：被催醒的那一拍按 `POKE_MIN_GAP_MS` 节流就靠它。
                    let mut last_query = std::time::Instant::now();
                    // 键鼠空闲钟：阶梯放慢与"回来当场拍"都读它。
                    let mut input = InputWatch::new();
                    let mut logged_tier = 0u64;
                    // 上一份真查出来的快照对应哪个"世界"（O-2）。三项指纹全等时这一拍
                    // 直接沿用，不跑那 17 条语句；见下面复用判断那一段。
                    let mut last_snap_key: Option<data::SnapshotKey> = None;
                    loop {
                        // `HWND` 不是 `Send`（里面是裸指针），所以线程只带 `hwnd_val`，
                        // 每一拍就地包一个句柄出来问可见性。
                        let hwnd = HWND(hwnd_val as *mut core::ffi::c_void);
                        // 最快档与退避开关每一拍重新问一次配置（设置页那一行写着"改完立即生效"，
                        // 读死在启动时就成了一句许愿）；周期分档见 `snapshot_tick_ms`。
                        let active_secs = snapshot_sleep_secs(
                            focusflow_core::config::instance().get_int(
                                "gui",
                                "active_refresh_interval",
                                DEFAULT_SNAPSHOT_SECS as i64,
                            ),
                        );
                        let backoff = focusflow_core::config::instance()
                            .get_bool("gui", "idle_backoff", true);
                        let period_now = p.load(std::sync::atomic::Ordering::Relaxed);
                        let mut r = watching_now(hwnd);
                        if r == Readers::None {
                            // 没人看 ⇒ 整批聚合查询一拍都不跑，只按小片睡等有人回来。
                            if !idle {
                                // 只在**跨过边界**那一次出声：这条既是给他看的"程序没在空转"，
                                // 也是验收腿唯一的观察量（每拍都写就成了刷屏）。
                                tracing_note(
                                    "快照线程 idle=on：没有读者（窗口隐藏/最小化且卡片未显示），暂停查询",
                                );
                            }
                            idle = true;
                            // 小片地睡：唤窗那一下会催这一位，于是"点开窗口到第一帧新数"
                            // 从最坏 250ms 压到最坏一片 50ms；没人催还是每 250ms 问一次。
                            sleep_or_poke(IDLE_WAKE_MS);
                            continue;
                        }
                        if idle {
                            // 刚有人看：当场查一次。让他先看到上一次留下的旧数，正是这次
                            // 要修的那个症状换了个方向回来。
                            tracing_note("快照线程 idle=off：有读者了，当场查一次并恢复按拍刷新");
                            idle = false;
                        } else {
                            // 等到这一拍该刷新：期间按键鼠空闲档重算间隔；有人按键/唤窗就提前醒。
                            // 被催醒**不等于**立刻再拍：离上一次真拍不足 `POKE_MIN_GAP_MS`
                            // 就只补睡剩下的那一段，于是打字高峰合成 4 拍/秒，而不是每键
                            // 10 条语句。用户从 30 秒档回来时，`wait_for_refresh` 会因为
                            // "距上次查询已经超过最快档"当场放行，不会把旧的长档睡完。
                            if wait_for_refresh(
                                last_query,
                                active_secs,
                                period_now,
                                backoff,
                                &mut input,
                                &mut logged_tier,
                            ) {
                                let left = poke_backlog_ms(
                                    last_query.elapsed().as_millis() as u64,
                                    POKE_MIN_GAP_MS,
                                );
                                if left > 0 {
                                    std::thread::sleep(Duration::from_millis(left));
                                }
                            }
                            r = watching_now(hwnd);
                            if r == Readers::None {
                                // 睡这一拍期间窗口又被藏起来了：整批查询省掉。
                                continue;
                            }
                        }
                        // 只有卡片一个读者 ⇒ 只问它那一问（现量 0.4 ms／2 条，而面板那一拍
                        // 今日 6.3 ms／10 条、总计 49.5 ms／17 条）。共享快照里只就地补写
                        // 卡片之外还有人读的那两格（托盘 tooltip 的退路、验收状态行、
                        // 启动那次 make_tray），其余一律不动 —— 那是面板现身那一拍的账，
                        // 而唤窗那一下会 `poke_snapshot()`，所以下一拍当场就是整批。
                        if r == Readers::Card {
                            let gen_at_load = gen.load(std::sync::atomic::Ordering::Relaxed);
                            let thin = data::load_card_only();
                            last_query = std::time::Instant::now();
                            if gen.load(std::sync::atomic::Ordering::Relaxed) != gen_at_load {
                                continue;
                            }
                            publish_floating(&thin);
                            floating::refresh();
                            if let Ok(mut g) = s.lock() {
                                if gen.load(std::sync::atomic::Ordering::Relaxed) == gen_at_load {
                                    // 就地补两格：`make_mut` 只在画图那一头恰好也握着一份时
                                    // 才真拷贝（那一头一帧就放掉），平常是零成本。
                                    let g = Arc::make_mut(&mut *g);
                                    g.today = thin.today;
                                    g.today_app_seconds = thin.today_app_seconds;
                                }
                            }
                            continue;
                        }
                        // 周期要**在这一刻**重读：`set_period` 会在 UI 线程上 `refresh_now()`
                        // 先把新周期的数据画出来，而这一拍如果还用等待前抓到的旧周期，
                        // 查询完就会把旧周期的快照盖回面板。`period_now` 只用于选等待间隔。
                        //
                        // 只"重读"挡不住全程：`data::load` 本身要 6–50 ms，用户恰好在这段里
                        // 点了药丸时，这一份旧周期的账会在 `set_period` 画完新数据**之后**
                        // 落回面板 —— 药丸高亮读的是原子 period、数字读的是快照，屏幕上就是
                        // 「选了近 30 天、数字还是 7 天」，直到下一拍才自愈。载入回来后先对一次
                        // 原子值，变了就整份作废（新周期那份已经由 `refresh_now` 画上了）。
                        // 空转复用（O-2）：没人按键/落库、周期没换、没跨零点 ⇒ 这一拍的世界
                        // 与上一份快照完全相同（总计档一拍 17 条语句，空闲时全白跑）。
                        // 采集没开（只读）时没有写线程代次，这条捷径必须关掉：别人往库里写
                        // 的数据没有代次可看，复用会把屏上冻在旧值上。
                        let key_now = data::SnapshotKey::now(
                            collect::data_generation(),
                            p.load(std::sync::atomic::Ordering::Relaxed),
                        );
                        if collect::is_started()
                            && data::can_reuse_snapshot(last_snap_key, key_now)
                        {
                            // 不查库、也不推卡片：这一拍的世界与前一份快照同一份。
                            // 但配置刷新不能跟着省：暂停/空闲时没有新输入，下一拍若永远
                            // 复用，设置页改的 `[listener] *`（以及外部改的 config.ini）
                            // 就永远不会被 listener 重新读到。
                            collect::refresh_config();
                            // 仍然推进节流钟，否则下一片的"距上次查询"会把这一拍算进去。
                            last_query = std::time::Instant::now();
                            continue;
                        }
                        let gen_at_load = gen.load(std::sync::atomic::Ordering::Relaxed);
                        let period_at_load = p.load(std::sync::atomic::Ordering::Relaxed);
                        let next = data::load(period_at_load);
                        last_query = std::time::Instant::now();
                        // 周期变了或期间 refresh_now 落过新快照 ⇒ 整份作废（那份已经画上去了）。
                        let still_current = snapshot_is_current(
                            period_at_load,
                            p.load(std::sync::atomic::Ordering::Relaxed),
                            gen_at_load,
                            gen.load(std::sync::atomic::Ordering::Relaxed),
                        );
                        if !still_current {
                            continue;
                        }
                        // 悬浮窗读的是这几格，先推过去再让主界面拿新快照。
                        publish_floating(&next);
                        // 推完要**催**一下：主界面这一拍是靠下面那条 `WM_REFRESH` 立刻重画的，
                        // 而卡片只有一个每秒自走的 `SetTimer` —— 不催就是"直接看的那个反而最慢"，
                        // 数字平均要多等半秒到一秒（`set_visible` 当年为同样的理由投这条消息）。
                        floating::refresh();
                        // 检查与写入放在同一把锁里：`set_period` 也在这把锁下写快照，
                        // 且先存周期再落快照 —— 这里若看见周期已经变了就整份不写，
                        // 不会出现"旧快照后写、把新周期盖掉"的次序。
                        let mut stored = false;
                        if let Ok(mut g) = s.lock() {
                            if snapshot_is_current(
                                period_at_load,
                                p.load(std::sync::atomic::Ordering::Relaxed),
                                gen_at_load,
                                gen.load(std::sync::atomic::Ordering::Relaxed),
                            ) {
                                *g = Arc::new(next);
                                stored = true;
                            }
                        }
                        if stored {
                            // 指纹在**查库之前**取：查库那 6–50 ms 里进来的按键不在这份快照里，
                            // 必须让下一拍看见代次变化、不能把旧账当成"世界没变"。
                            last_snap_key = Some(key_now);
                            let _ =
                                PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
                        }
                    }
                })
                .ok();

            let (clip_rx, clip_watcher) = match focusflow_core::clipboard::init_db() {
                Ok(()) => match focusflow_core::clipboard::start() {
                    Ok((watcher, rx)) => (Some(rx), Some(watcher)),
                    Err(e) => {
                        tracing_note(&format!("剪贴板监听没起来：{e}"));
                        (None, None)
                    }
                },
                Err(e) => {
                    tracing_note(&format!("剪贴板库打不开：{e}"));
                    // 库打不开 ⇒ 监听也不会起：屏上要说出来，不能只在日志里。
                    focusflow_core::clipboard::report_watcher_fault(format!("剪贴板库打不开：{e}"));
                    (None, None)
                }
            };

            // 内置页面的注册表只建一份：它同时是「应用启动」这一步 —— 调度线程在这里
            // 无条件拉起，**不能**等用户点开「定时任务」页（旧版是插件加载时 get_view()
            // 顺带把线程拉起来的；原生化之后只剩页面里的 ensure_owner()，于是重启后没打开
            // 那一页 ⇒ 每日/一次性/间隔任务一次都不触发）。`--hidden` 也走这条：这一段在
            // App::new 里无条件执行，与窗口显不显示无关。
            focusflow_core::panels::scheduler::start_at_app_boot();
            let panels = focusflow_core::panels::Registry::builtin();
            let panel_entries = panels.entries_with_order(&panel_order_cfg());
            let board_on = board_on_cfg();
            Ok(Self {
                d2d,
                dwrite,
                target: None,
                br: None,
                br_pick: None,
                tokens: None,
                fmt,
                snap,
                settings_items_cache: RefCell::new(None),
                tray,
                hotkeys,
                hotkeys_on: hotkeys_on_after_boot([
                    &hotkey_hk,
                    &snip_hk,
                    &snip_pin_hk,
                    &snip_annotate_hk,
                    &clipboard_hk,
                ]),
                hotkey_hk,
                snip_hk,
                snip_pin_hk,
                snip_annotate_hk,
                clipboard_hk,
                clip_rx,
                clip_watcher,
                clip_ingest_last: None,
                mica,
                glass: false,
                idle: InputWatch::new(),
                last_trim: None,
                resizing: false,
                in_size_move: false,
                size_at_enter: (0.0, 0.0),
                was_maximized: false,
                _db: db,
                view: if board_on { V_BOARD } else { V_KEYS },
                board_on,
                atab: 0,
                rank_tab: 0,
                rank_filter: 0,
                scroll: 0,
                period,
                snap_gen,
                detail: None,
                heat_hover: None,
                chart_hover: None,
                status: boot_status,
                busy: false,
                search: String::new(),
                settings_cat: 0,
                search_edit: None,
                search_edit_host: None,
                search_focused: false,
                clip_page: clipboard_page::ClipPage::new(),
                clip_search_edit: None,
                clip_search_host: None,
                clip_search_focused: false,
                clip_data_gen: clipboard_popup::data_generation(),
                ops: Arc::new(Mutex::new(Vec::new())),
                plugin_open: None,
                // 注册表只建一份：原先这里建两次（第一份取完 entries 就丢），将来面板
                // 构造函数一旦有副作用就会被调两遍。与下面那句启动钩子同一个理由 ——
                // 「构造内置页面」就是「启动」这一步，不该两份。
                panel_entries,
                panels,
                panel_was: None,
                panel_view: None,
                panel_refreshed_at: std::time::Instant::now(),
                cleanup_confirm: false,
                shot_cleanup: None,
                cat_menu: None,
                cats_clear_armed: false,
                restore_confirm: None,
                pv_scroll: 0,
                pv_select: None,
                pv_modal: None,
                pv_modal_scroll: 0,
                plugin_sel: HashMap::new(),
                pv_targets: Vec::new(),
                pv_targets_key: None,
                pv_hot: Vec::new(),
                pv_hover: None,
                scroll_drag: None,
                kbd_focus: None,
                ptr: (0.0, 0.0),
                hover_since: std::time::Instant::now(),
                tooltip_ready: false,
                tooltip_text: None,
                hover: None,
                ctl: None,
                sel: None,
                edit: None,
                edit_host: None,
                edit_cell: None,
                date_pick: None,
                edit_target: None,
                edit_row: None,
                capturing: None,
                ui_font,
                edit_bg,
                edit_border: HBRUSH::default(),
                edit_fg,
                edit_bg_color,
                pause_item,
                clipboard_item,
                last_cpm: -1,
                tray_tip: None,
            })
        }
    }

    /// 目标不存在就建（先试合成路径，失败退。
    pub(crate) fn ensure_target(&mut self, hwnd: HWND) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
        let dpi = if dpi <= 0.0 { 96.0 } else { dpi };

        if let Some(t) = &mut self.target {
            t.resize(dpi, w, h);
            return;
        }

        // 无条件先试合成路径：即便 Mica 不可用（Win10 / 远程桌面 / 关掉透明效果），
        // 不透明的合成目标也照样画；而只有这条路在隐藏时能把 GPU 分配真还回去 ——
        // `Hwnd` 目标放掉后驱动不还，面板开一次就多留几十 MB（见 docs/memory-baseline.md
        // §十一）。合成建不起来（老系统/驱动拒绝）才退 `Hwnd`。
        //
        // 设备档位：`[gui] render_device`，默认 hardware；warp 是给"宁可用 CPU 换内存"的
        // 机器留的（见 `Target::comp_driver_type` 与 §十六 的现量）。
        let render_device =
            focusflow_core::config::instance().get_or("gui", "render_device", "hardware");
        let created = Target::new_comp_for_device(hwnd, dpi, w, h, &render_device);
        let (t, comp_ok) = match created {
            Some(t) => (Some(t), true),
            None => (Target::new_hwnd(&self.d2d, hwnd, dpi, w, h), false),
        };
        let Some(t) = t else {
            tracing_note("渲染目标创建失败（合成与 Hwnd 两条路都起不来）");
            return;
        };
        self.glass = self.mica && comp_ok;
        // 画笔等下一帧按主题建（`ensure_brushes`）：主题名与玻璃档都在那里对账。
        self.br = None;
        self.br_pick = None;
        tracing_note(&format!(
            "渲染目标就绪：{}，glass={}",
            if comp_ok { "DComp" } else { "Hwnd" },
            self.glass
        ));
        self.target = Some(t);
    }

    /// 画笔按当前主题建；主题或玻璃档变了就重建一次（设置页里改主题当下生效）。
    pub(crate) fn ensure_brushes(&mut self, name: &str) {
        let stale = self.br.is_none()
            || self
                .br_pick
                .as_ref()
                .map(|(n, g)| n != name || *g != self.glass)
                .unwrap_or(true);
        if !stale {
            return;
        }
        let Some(t) = self.target.as_ref() else {
            return;
        };
        let tokens = tokens_for(name);
        let pal = tokens.pick(self.glass);
        match Brushes::new(&t.rt, pal) {
            Ok(br) => {
                self.br = Some(br);
                self.br_pick = Some((name.to_string(), self.glass));
                self.tokens = Some(tokens);
                // EDIT 的底色/文字色跟着同一套令牌走：它不吃 D2D，只能重建 GDI 刷子。
                let (bg_r, bg_g, bg_b) = pal.edit_bg;
                let (fg_r, fg_g, fg_b) = pal.edit_fg;
                if !self.edit_bg.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(self.edit_bg.0));
                    }
                }
                if !self.edit_border.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(self.edit_border.0));
                    }
                }
                self.edit_bg_color = COLORREF(rgb_ref(bg_r, bg_g, bg_b));
                self.edit_fg = COLORREF(rgb_ref(fg_r, fg_g, fg_b));
                self.edit_bg = unsafe { CreateSolidBrush(self.edit_bg_color) };
                let a = pal.accent;
                self.edit_border = unsafe {
                    CreateSolidBrush(COLORREF(rgb_ref(
                        (a.r * 255.0).round() as u8,
                        (a.g * 255.0).round() as u8,
                        (a.b * 255.0).round() as u8,
                    )))
                };
            }
            Err(e) => tracing_note(&format!("画刷创建失败：{e}")),
        }
    }

    pub(crate) fn drop_target(&mut self) {
        // 先把设备的引用留一份：目标拆掉之后让驱动 `Trim` 一次，把这次设备没还干净的
        // 分配交回（现量：硬件档每次收/开面板涨约 0.3 MB，WARP 档不涨，见 §十七）。
        let dxgi = self.target.as_ref().and_then(|t| t.dxgi_device());
        self.target = None;
        self.br = None;
        self.br_pick = None;
        self.tokens = None;
        self.glass = false;
        // 目标已经拆掉，再让驱动把这一刻"没人用"的分配交回来。延迟 1 秒再 Trim 实测
        // 与立刻 Trim 同级（§十七：10 轮 14.8 对 14.2），不值得为它多挂一个定时器。
        if let Some(dxgi) = dxgi {
            unsafe { dxgi.Trim() };
        }
    }

    /// 首帧预建的合成目标这会儿才等到 Mica：把玻璃档打开，让下一帧按玻璃重画。
    ///
    /// 只有目标真是合成那条路才算数：`Hwnd` 目标没有 alpha 通道，开了玻璃只会画出一块黑。
    /// 返回 true 表示档位变了、需要重画一帧，调用方负责 `InvalidateRect`。
    pub(crate) fn glass_ready_after_first_show(&mut self) -> bool {
        if !self.mica {
            return false;
        }
        let comp = self.target.as_ref().is_some_and(|t| t.is_comp());
        if !comp {
            return false;
        }
        self.glass = true;
        // 画刷与令牌是按不透明档建的：换档必须重建，否则下一帧还拿旧色。
        self.br = None;
        self.br_pick = None;
        self.tokens = None;
        true
    }

    pub(crate) fn draw(&mut self, hwnd: HWND) {
        // 最小化期间不建目标：`WM_SIZE` 刚把它放下，这里再建就等于白放 —— 而 Windows
        // 仍会把 `WM_PAINT` 送到最小化的窗口（2026-12-12 现量：放掉后立刻又见一行
        // "渲染目标就绪"）。还原那一拍由 `WM_SIZE` 先建好再交表面。
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return;
        }
        // 剪贴板页被 unload 过（收托盘/最小化）：先重查再画，否则会画出一张"还没有记录"
        // 的假空列表。放在这里而不是某一条消息里 —— 收托盘唤回、最小化还原、DPI 重建
        // 最后都会走到 draw，一处兜住三条路。
        if self.view == V_CLIPBOARD && self.clip_page.needs_reload() {
            self.reload_clip_page(hwnd, crate::clip_list::ReloadIntent::ResetTop);
        }
        self.ensure_target(hwnd);
        // 配置每帧问一次：设置页里改主题必须**当下**生效，不能靠"下次重建时才发现"。
        // 贵的那一半（`tokens_for` 现算两套 `Theme`）已经跟着画刷缓存起来了。
        let name = theme_name();
        self.ensure_brushes(&name);
        let Some(tokens) = self.tokens.as_ref() else {
            return;
        };
        let pal = tokens.pick(self.glass);
        let Some(t) = self.target.as_ref() else {
            return;
        };
        let Some(br) = self.br.as_ref() else { return };
        // 只抬引用计数，不再逐帧深拷贝那几百个 `String`（这一份一帧里要读几十次）。
        let snap = self
            .snap
            .lock()
            .map(|s| Arc::clone(&s))
            .unwrap_or_else(|_| Arc::new(Snapshot::default()));

        let size = unsafe { t.rt.GetSize() };
        // 页面底就是主题里的 `--page-bottom`：玻璃档带 alpha，让 Mica 的壁纸透出来。
        // 拖拽缩放时临时把它变不透明：DWM 的背板不跟尺寸走，半透明页会露出旧背板的
        // 边界（屏上像"页面只铺到旧窗口右边"）。卡片本来就画在页面之上，所以只改这一处，
        // 主题、字色、卡片透明度都不动。
        let mut clear = pal.page;
        if self.resizing {
            clear.a = 1.0;
        }
        unsafe {
            t.rt.BeginDraw();
            t.rt.Clear(Some(&clear));
        }
        {
            let p = P {
                rt: &t.rt,
                br,
                fmt: &self.fmt,
                pal,
                dw: &self.dwrite,
            };
            let kbd_rect = self.kbd_focus.and_then(|i| {
                self.kbd_items(size.width, size.height)
                    .get(i)
                    .map(|it| it.rect)
            });
            // 弹层把整页压住时不出 tooltip：否则会浮在对话框上面。
            let tooltip_on = self.tooltip_ready
                && self.detail.is_none()
                && !self.cleanup_confirm
                && self.shot_cleanup.is_none()
                && self.restore_confirm.is_none()
                && self.pv_modal.is_none()
                && self.pv_select.is_none();
            let vs = ViewState {
                view: self.view,
                board_on: self.board_on,
                atab: self.atab,
                rank_tab: self.rank_tab,
                rank_filter: self.rank_filter,
                scroll: self.scroll,
                period: self.period.load(std::sync::atomic::Ordering::Relaxed),
                hover: self.hover,
                ctl: self.ctl,
                pv_hover: self.pv_hover,
                kbd_focus: kbd_rect,
                ptr: self.ptr,
                tooltip: tooltip_on,
                sel: self.sel,
                editing: self.edit_row,
                capturing: self.capturing,
                heat_hover: self.heat_hover,
                chart_hover: self.chart_hover,
                // 各条绑定此刻**真的**注册着哪几条（顺序同 `COMBO_KEYS`）：设置页那几行
                // 右边那句"没注册上"读的就是它。只报总开关会把"被别的程序占了"和
                // "他自己清空了"都糊成"开"。
                hotkey_live: [
                    self.hotkey_hk.is_some(),
                    self.snip_hk.is_some(),
                    self.snip_pin_hk.is_some(),
                    self.snip_annotate_hk.is_some(),
                    self.clipboard_hk.is_some(),
                ],
                hotkey_on: hotkeys_registered([
                    &self.hotkey_hk,
                    &self.snip_hk,
                    &self.snip_pin_hk,
                    &self.snip_annotate_hk,
                    &self.clipboard_hk,
                ]),
                floating_on: floating::is_visible(),
                pin_count: PINS.lock().map(|v| v.len()).unwrap_or(0),
                dark: tokens.dark,
                zoomed: unsafe { IsZoomed(hwnd) }.as_bool(),
                search_focused: self.search_focused,
                clip_search_focused: self.clip_search_focused,
                collector_on: collect::is_listening(),
                collector_paused: collect::is_paused(),
                cpm: collect::cpm(),
                settings_cat: self.settings_cat,
            };
            // 内置页面在这一头出图（`panel_view` 只在打开的是某一页时才有值）。
            // 交三格：稳定 id（下拉/弹窗归属按它认）、展示标题（标题条用）、视图本体。
            // 从前只交标题进去，`PvSelect.plugin` 存的是 id，两边对不上 ⇒ 下拉菜单画不出来。
            let pv = self.panel_view.as_ref().map(|(id, view)| {
                // 标题条上用的是页面的**标题**，不是注册表里的 id（pomodoro 那种内部键）；
                // 交 id 进去会画成「pomodoro · 番茄工作法」。
                let title = self.panels.title_of(id).unwrap_or(id.as_str());
                (id.as_str(), title, view)
            });
            // 刷新之后内容可能变短，旧偏移会把整页推到可见区上面：画出来是一张空卡片，
            // 要再滚一下滚轮才回来。每帧按当前内容夹一次，命中那一侧读的也是这个值。
            let pv_scroll = match pv {
                Some((_, _, view)) => clamp_plugin_scroll(
                    self.pv_scroll,
                    plugin_content_height(view, plugin_scroll_area(size.width, size.height)),
                    plugin_scroll_visible(size.height),
                ),
                None => self.pv_scroll,
            };
            // 弹窗内嵌控件也一样：刷新后内容变短时把旧滚动偏移夹回合法范围。
            let pv_modal_scroll = match (&pv, self.pv_modal.as_deref()) {
                (Some((_, _, view)), local) => match find_modal(view, local) {
                    Some(m) => {
                        let g = modal_geom(&m, size.width, size.height);
                        self.pv_modal_scroll
                            .clamp(0, g.widgets_scroll_max.floor() as i32)
                    }
                    None => 0,
                },
                _ => self.pv_modal_scroll,
            };
            // 画的时候顺手记下"指针压着哪个被截断的格子"：提示框与右键复制同源。
            let mut tip: Option<(String, D2D_RECT_F)> = None;
            draw_screen(
                &p,
                size.width,
                size.height,
                &snap,
                &self.clip_page,
                vs,
                self.detail.as_ref(),
                self.status.as_deref(),
                self.busy,
                &self.search,
                &self.panel_entries,
                self.cleanup_confirm,
                self.shot_cleanup.as_ref(),
                self.restore_confirm.as_ref(),
                pv,
                pv_scroll,
                self.pv_select.as_ref(),
                self.pv_modal.as_deref(),
                pv_modal_scroll,
                &self.plugin_sel,
                &mut tip,
                self.cat_menu.as_ref(),
            );
            self.tooltip_text = tip.map(|(text, _)| text);
            self.pv_scroll = pv_scroll;
            self.pv_modal_scroll = pv_modal_scroll;
        }
        let ok = unsafe { t.rt.EndDraw(None, None).is_ok() } && t.present();
        if !ok {
            self.drop_target();
        }
    }

    pub(crate) fn scale(&self, hwnd: HWND) -> f32 {
        let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
        if dpi <= 0.0 {
            1.0
        } else {
            dpi / 96.0
        }
    }

    /// 客户区尺寸，换算。
    pub(crate) fn client_dip(&self, hwnd: HWND) -> (f32, f32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let s = self.scale(hwnd);
        (
            (rc.right - rc.left) as f32 / s,
            (rc.bottom - rc.top) as f32 / s,
        )
    }
}

/// 画布：把 Direct2D 的调用收成几个能读的动词。
pub(crate) struct P<'a> {
    pub(crate) rt: &'a ID2D1RenderTarget,
    pub(crate) br: &'a Brushes,
    pub(crate) fmt: &'a Formats,
    /// 当前主题的原始颜色：图表柱/键盘热力板要按强度现调 alpha，日历热力图取 `heat` 的
    /// 五档实色 —— 画笔里都没有这些现成的。
    pub(crate) pal: &'a Theme,
    /// 量文字宽度用（页签下划线跟着文字走，见 `measure_text`）。
    pub(crate) dw: &'a IDWriteFactory,
}

impl P<'_> {
    pub(crate) fn fill(&self, r: D2D_RECT_F, b: &ID2D1SolidColorBrush) {
        unsafe {
            self.rt.FillRectangle(&r, b);
        }
    }

    /// 现调一支笔（图表柱、键盘热力板按强度改 alpha；日历热力图取五档实色）。
    /// 建失败就当这一块不画，不 panic。
    ///
    /// 同一个颜色只建一次：热力板一帧要 96 支、小时图 24 支，而它们跨帧是同一批颜色 ——
    /// 缓存放在 `Brushes` 里（跟着渲染目标与主题一起生灭），这里只查表。
    pub(crate) fn brush(&self, c: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
        let key = [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()];
        if let Some(hit) = self.br.tint.borrow().iter().find(|(k, _)| *k == key) {
            return Some(hit.1.clone());
        }
        let made = unsafe { self.rt.CreateSolidColorBrush(&c, None).ok()? };
        let mut cache = self.br.tint.borrow_mut();
        if cache.len() >= TINT_CACHE_MAX {
            cache.clear();
        }
        cache.push((key, made.clone()));
        Some(made)
    }

    pub(crate) fn round(
        &self,
        r: D2D_RECT_F,
        radius: f32,
        fill: &ID2D1SolidColorBrush,
        border: Option<&ID2D1SolidColorBrush>,
    ) {
        // 四档圆角是"观感档位"，不是"像素值"：8px 的圆点上 R_CONTROL 会变成方块套圆角，
        // 所以按短边的一半夹一刀 —— 小元素自动变成胶囊/圆点，调用点不用再单独挑档。
        let radius = radius
            .min((r.right - r.left).min(r.bottom - r.top) / 2.0)
            .max(0.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&rr, fill);
            if let Some(bd) = border {
                self.rt.DrawRoundedRectangle(&rr, bd, 1.0, None);
            }
        }
    }

    /// 只描边不填充：多选里"键盘当前在哪一行"要压在勾选底色之上，不能被填充盖住。
    pub(crate) fn outline(&self, r: D2D_RECT_F, radius: f32, b: &ID2D1SolidColorBrush, width: f32) {
        let radius = radius
            .min((r.right - r.left).min(r.bottom - r.top) / 2.0)
            .max(0.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, b, width, None);
        }
    }

    pub(crate) fn line(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        b: &ID2D1SolidColorBrush,
        w: f32,
    ) {
        unsafe {
            self.rt.DrawLine(
                Vector2 { X: x0, Y: y0 },
                Vector2 { X: x1, Y: y1 },
                b,
                w,
                None,
            );
        }
    }

    /// 卡片落影：按 [`SHADOW_RINGS`] 从外到内叠 6 圈，每圈半径跟着外扩量一起长，
    /// 这样四角仍是同心弧、不会露出直角。
    ///
    /// **半透明卡片下面不画阴影**：玻璃档卡片 alpha < 1，阴影会从卡片里透出来，
    /// 整张卡看着像蒙了一层灰。深色主题 `shadow.a == 0`，同样不画。
    pub(crate) fn shadow(&self, r: D2D_RECT_F, radius: f32, strong: bool, dy: f32) {
        if self.pal.card.a < 0.99 || self.pal.shadow.a <= 0.0 {
            return;
        }
        let brushes = if strong {
            &self.br.shadow_strong
        } else {
            &self.br.shadow
        };
        for (i, (spread, _)) in SHADOW_RINGS.iter().enumerate().rev() {
            let Some(b) = brushes.get(i) else { continue };
            let rr = rect(
                r.left - spread,
                r.top - spread + dy,
                (r.right - r.left) + spread * 2.0,
                (r.bottom - r.top) + spread * 2.0,
            );
            self.round(rr, radius + spread, b, None);
        }
    }

    /// 卡片顶边那条 1px 高光：深色/玻璃档没有阴影，靠它把卡片从页面里"抬"起来。
    pub(crate) fn top_highlight(&self, r: D2D_RECT_F, radius: f32) {
        if self.pal.highlight.a <= 0.0 {
            return;
        }
        self.line(
            r.left + radius,
            r.top + 0.5,
            r.right - radius,
            r.top + 0.5,
            &self.br.highlight,
            1.0,
        );
    }

    /// 普通卡片：落影 + 卡底色 + 1px 边框 + 顶部高光。
    pub(crate) fn card(&self, r: D2D_RECT_F, radius: f32) {
        self.shadow(r, radius, false, 1.5);
        self.round(r, radius, &self.br.card, Some(&self.br.border));
        self.top_highlight(r, radius);
    }

    /// 浮层（弹窗 / 下拉）：阴影更重、底色用**不透明**的 `modal` —— 玻璃档拿半透明
    /// `card` 当弹窗底，下面的表格字会透上来。
    pub(crate) fn overlay_card(&self, r: D2D_RECT_F, radius: f32) {
        self.shadow(r, radius, true, 6.0);
        self.round(r, radius, &self.br.modal, Some(&self.br.border));
        self.top_highlight(r, radius);
    }

    /// 某串文字在给定档位下的宽度（DIP）。`P::text` 走的是 DrawText，拿不到度量，
    /// 所以单独建一次 layout —— 答案按（档位, 文本）记着，见 [`measure_text_cached`]。
    pub(crate) fn measure(&self, s: &str, f: &IDWriteTextFormat) -> Option<f32> {
        measure_text_cached(self.dw, s, f)
    }

    /// `s` 在 `f` 那一档下**装不装得下** `rect_w` —— 用左起副本量出来的真实宽度判。
    ///
    /// 为什么不能直接 `measure`：右对齐与居中那两档量回来是 **0**（`measure_format` 那段
    /// 记着这个坑），拿 0 去比"装不装得下"永远是"装得下"。热力板的键帽标签用的正是居中档，
    /// 第一版就是栽在这里 —— 判据恒真，一个字都没少画。
    pub(crate) fn fits(&self, s: &str, f: &IDWriteTextFormat, rect_w: f32) -> bool {
        measure_format(self.dw, f)
            .and_then(|m| measure_text_cached(self.dw, s, &m))
            .is_some_and(|w| w <= rect_w)
    }

    /// 把 `text` 夹到 `rect_w` 这一格真能画下的长度，量的是画它的那档字体 `f` 本身。
    /// 判据与退回档见 [`clip_to_cell`]。
    pub(crate) fn clip(&self, text: &str, f: &IDWriteTextFormat, rect_w: f32) -> String {
        clip_to_cell(self.dw, text, f, rect_w)
    }

    /// 折线下面的淡色面积：一条 2px 线孤零零挂在网格上，图卡看着就是个空框。
    /// 建几何失败就跳过（与 `P::brush` 同一策略：画不出就不画，不 panic）。
    pub(crate) fn area(&self, pts: &[Vector2], plot: D2D_RECT_F) {
        if pts.len() < 2 {
            return;
        }
        let Ok(factory) = (unsafe { self.rt.GetFactory() }) else {
            return;
        };
        let Ok(path) = (unsafe { factory.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { path.Open() }) else {
            return;
        };
        let last = pts[pts.len() - 1];
        unsafe {
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
            for pt in &pts[1..] {
                sink.AddLine(*pt);
            }
            sink.AddLine(Vector2 {
                X: last.X,
                Y: plot.bottom,
            });
            sink.AddLine(Vector2 {
                X: pts[0].X,
                Y: plot.bottom,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
        }
        if let Some(b) = self.brush(with_alpha(self.pal.accent, 0.10)) {
            unsafe {
                self.rt.FillGeometry(&path, &b, None);
            }
        }
    }

    pub(crate) fn text(
        &self,
        s: &str,
        r: D2D_RECT_F,
        f: &IDWriteTextFormat,
        b: &ID2D1SolidColorBrush,
    ) {
        with_utf16(s, |u| unsafe {
            self.rt.DrawText(
                u,
                f,
                &r,
                b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        })
    }
}

// ===== 小工具 =====

/// 原生控件那一套字号是 DIP；`CreateFontW` 要物理像素，且负值才是字符高度。
/// 14 DIP 在 96/120/144/192 下分别是 14/18/21/28。
pub(crate) fn pt_to_px(pt: f32, dpi: f32) -> i32 {
    let dpi = if dpi <= 0.0 { 96.0 } else { dpi };
    -(pt * dpi / 96.0).round() as i32
}

/// 主窗口那一把 EDIT 字体（设置搜索 / 剪贴板搜索 / 行内改名 / 日期选择器共用）。
///
/// 只建一次是不够的：D2D 的字号由渲染目标按新 DPI 自动换算，GDI 这一把不会。
/// `WM_DPICHANGED` 里用同一个入口重建，三处 EDIT 重发 `WM_SETFONT`。
pub(crate) fn make_ui_font(dpi: f32) -> HFONT {
    unsafe {
        CreateFontW(
            // 与设置页正文同一档（`SETTINGS_TEXT_PT`）：框里敲的字要和框外念的字一样大。
            pt_to_px(SETTINGS_TEXT_PT, dpi),
            0,
            0,
            0,
            // 与 D2D 那一套同一个基准字重（`UI_WEIGHT`）：框里敲进去的字不该比框外的细一档。
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            // 和 D2D 那几档同一个开头（见 `text_format`）：原来这里直接写雅黑，
            // 搜索框与值框里敲进去的数字、拉丁字母比框外的同档字粗一号。
            w!("Segoe UI"),
        )
    }
}
