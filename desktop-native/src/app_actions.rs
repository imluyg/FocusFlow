//! 设置页与托盘里的动作/开关（从 `main.rs` 抽出，逻辑未改）。
//!
//! 设置页底部十颗「执行」的分发（备份/压缩/清理/三份导出/导入/换数据文件夹/清理截图/恢复备份）、自启、
//! 全局热键的开关与重新注册、录入态、看板页开关、采集与暂停、剪贴板开关及其托盘勾。
use crate::*;

impl App {
    /// 设置页底部那十颗「执行」：备份 / 压缩 / 清理 / 三种导出 / 导入 / 换数据文件夹 / 清理截图 / 恢复备份，
    /// 都在后台线程跑。点下去那句"正在…"取自 `ACTIONS` 的第三栏（一颗钮一句，
    /// 借不得别人的话 —— 「正在清理」那句在屏上等同于"我正在删不可撤销的明细"）。
    pub(crate) fn run_action(&mut self, hwnd: HWND, which: usize) {
        if self.busy {
            return;
        }
        // 别的动作一按下就把「清空归类」的待确认撤掉：那颗钮的第二次点击必须是紧接着的。
        if which != CLEAR_CATS_ACTION {
            self.cats_clear_armed = false;
        }
        // 截图清理的预演结果就在这一格里：取走那一刻确认框随之关闭，且清单不会变。
        let shot_plan = if which == SHOT_CLEANUP_ACTION {
            self.shot_cleanup.take()
        } else {
            None
        };
        if which == SHOT_CLEANUP_ACTION && shot_plan.is_none() {
            self.status = Some("截图清理没有预演数据，未执行".to_string());
            return;
        }
        // 恢复的预演结果同一条路子：取走那一刻确认框关闭，清单不再变。
        let restore_plan = if which == RESTORE_ACTION {
            self.restore_confirm.take()
        } else {
            None
        };
        if which == RESTORE_ACTION && restore_plan.is_none() {
            self.status = Some("恢复没有预演数据，未执行".to_string());
            return;
        }
        self.busy = true;
        self.status = Some(action_busy_line(which).to_string());
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        let ops = Arc::clone(&self.ops);
        let hwnd_val = hwnd.0 as isize;
        // 导出要在后台线程里拼文件，先把这一份快照拷出来。
        // 拷的是 `Arc`（抬一下引用计数）：后台线程拿到的是**那一刻**的那一份，
        // 之后 UI 线程整体换掉内层 `Arc` 也不会改到它。
        let snap_data = if which >= 3 {
            self.snap.lock().ok().map(|s| Arc::clone(&s))
        } else {
            None
        };
        // 导入要覆盖记账/日程等附属库，而 Windows 上 rename 会被本进程池里的
        // 连接占住。池是线程局部的：只能在持有它的这条 UI 线程上先放掉，
        // 后台 data-op 线程里再清也够不着这一份。
        if which == 6 {
            focusflow_core::db::connection::clear_aux_cache();
        }
        let spawned = std::thread::Builder::new()
            .name("data-op".into())
            .spawn(move || {
                use focusflow_core::db::maintenance::{
                    backup_database, cleanup_old_data, vacuum_all, vacuum_line, BackupOutcome,
                };
                use focusflow_core::db::writer::BatchFlush;
                let line = match which {
                    0 => {
                        let max = focusflow_core::config::instance().get_int(
                            "database",
                            "max_backups",
                            5,
                        );
                        let out = backup_database(max);
                        // 拷贝前那批增量没等到 ⇒ 这句"备份完成"必须带那半句（屏上唯一的读者）
                        let missed = out.missed_batch();
                        match out {
                            BackupOutcome::Done {
                                count,
                                failed,
                                listing_gaps,
                                ..
                            } => backup_status_line(count, &failed, &listing_gaps, missed),
                            BackupOutcome::Failed { reason } => format!("备份失败：{reason}"),
                            BackupOutcome::NothingToDo => {
                                "没有可备份的库（还没有数据）".to_string()
                            }
                        }
                    }
                    1 => vacuum_line(&vacuum_all()),
                    3..=5 => {
                        let Some(s) = snap_data else {
                            // 快照那份锁读不动（只有别的线程正持着它 panic 过才会这样）。
                            // 这一支从前是一条光秃秃的 `return`：既没往 `ops` 里留一句回执，
                            // 也没投 `WM_OP_DONE`，而界面的 `busy` 只有那条消息会清 ⇒ 三颗
                            // 「执行」从此永远灰着，非重启不活。旁边的早退分支都做两件事，照做。
                            let target = HWND(hwnd_val as *mut core::ffi::c_void);
                            if let Ok(mut q) = ops.lock() {
                                q.push("导出没开始：这一轮的快照读不动".to_string());
                            }
                            let _ = unsafe {
                                PostMessageW(Some(target), WM_OP_DONE, WPARAM(0), LPARAM(0))
                            };
                            return;
                        };
                        let (ext, filter) = match which {
                            3 => ("csv", "CSV"),
                            4 => ("html", "HTML"),
                            _ => ("json", "JSON"),
                        };
                        let path = match std::env::var("FOCUSFLOW_EXPORT_PATH") {
                            // 测试钩子：给定了路径就不弹框；按格式换后缀，三种格式互不覆盖
                            Ok(base) => std::path::PathBuf::from(base).with_extension(ext),
                            Err(_) => {
                                let file = rfd::FileDialog::new()
                                    .set_title("导出统计报告")
                                    .set_file_name(format!(
                                        "focusflow_export_{}.{ext}",
                                        chrono::Local::now().format("%Y%m%d")
                                    ))
                                    .add_filter(filter, &[ext])
                                    .save_file();
                                match file {
                                    Some(p) => p,
                                    None => {
                                        if let Ok(mut q) = ops.lock() {
                                            q.push("已取消".to_string());
                                        }
                                        let target = HWND(hwnd_val as *mut core::ffi::c_void);
                                        let _ = unsafe {
                                            PostMessageW(
                                                Some(target),
                                                WM_OP_DONE,
                                                WPARAM(0),
                                                LPARAM(0),
                                            )
                                        };
                                        return;
                                    }
                                }
                            }
                        };
                        let body = match ext {
                            "csv" => export_csv_text(&s),
                            "html" => export_html_text(&s),
                            _ => export_json_text(&s),
                        };
                        match write_user_text(&path, &body) {
                            Ok(()) => format!("已导出：{}", path.display()),
                            Err(e) => format!("导出失败：{e}"),
                        }
                    }
                    2 => {
                        // 未落库的旧日期增量会在 DELETE 后重新写回历史；先逼出内存批次，
                        // 等不到确认就一条都不删。新事件属于今天，不与这次保留窗口冲突。
                        if focusflow_core::db::writer::flush_for_backup() == BatchFlush::Missed {
                            "清理未执行：写线程仍有未确认落库的增量，请稍后重试".to_string()
                        } else {
                            let r = cleanup_old_data(30);
                            cleanup_status_line(30, &r)
                        }
                    }
                    CLEAR_CATS_ACTION => match focusflow_core::app_categories::clear_all() {
                        Ok(0) => "本来就没有归类".to_string(),
                        Ok(n) => format!("已清空 {n} 条应用归类"),
                        Err(e) => format!("清空应用归类失败：{e:#}"),
                    },
                    6 => {
                        let dir = match std::env::var("FOCUSFLOW_IMPORT_DIR") {
                            // 测试钩子：给了目录就不弹框
                            Ok(p) => std::path::PathBuf::from(p),
                            Err(_) => {
                                let picked = rfd::FileDialog::new()
                                    .set_title(
                                        "选择旧版数据目录（含 focusflow_YYYY.db 的那个 data 目录）",
                                    )
                                    .pick_folder();
                                match picked {
                                    Some(p) => p,
                                    None => {
                                        if let Ok(mut q) = ops.lock() {
                                            q.push("已取消".to_string());
                                        }
                                        let target = HWND(hwnd_val as *mut core::ffi::c_void);
                                        let _ = unsafe {
                                            PostMessageW(
                                                Some(target),
                                                WM_OP_DONE,
                                                WPARAM(0),
                                                LPARAM(0),
                                            )
                                        };
                                        return;
                                    }
                                }
                            }
                        };
                        let s = focusflow_core::migration::import_legacy_data(&dir);
                        // 导入是往库里写行、不产生任何键鼠事件，而屏上「今日」与「今日活跃」
                        // 读的是写线程那份内存缓存（`today_count_for_display` 只认缓存，
                        // 不把库值加回来）⇒ 不重锚就是"回执说了、屏上没改"，
                        // 今日那个数一直到下次重启才对上。
                        // 这句必须待在 data-op 这条后台线程上：它要给写线程投消息并最多等 3 秒，
                        // 挪进窗口过程就是把整扇主窗冻在那 3 秒里。
                        let reanchor_pending = collect::is_started()
                            && !collect::reanchor_today_after_external_write();
                        if collect::is_started() && !reanchor_pending {
                            tracing_note(
                                "导入后今日已按库值重锚（采集开着时屏上那个今日读的是写线程缓存）",
                            );
                        }
                        import_status_line(&s, reanchor_pending)
                    }
                    7 => {
                        let src = focusflow_core::data_location::current_data_home();
                        let dst = match std::env::var("FOCUSFLOW_DATA_HOME_PICK") {
                            // 测试钩子：给了目录就不弹框，验收才能重复跑
                            Ok(p) => std::path::PathBuf::from(p),
                            Err(_) => {
                                let picked = rfd::FileDialog::new()
                                    .set_title("选择新的数据根目录（data/ 与 backup/ 会搬进去）")
                                    .pick_folder();
                                match picked {
                                    Some(p) => p,
                                    None => {
                                        if let Ok(mut q) = ops.lock() {
                                            q.push("已取消".to_string());
                                        }
                                        let target = HWND(hwnd_val as *mut core::ffi::c_void);
                                        let _ = unsafe {
                                            PostMessageW(
                                                Some(target),
                                                WM_OP_DONE,
                                                WPARAM(0),
                                                LPARAM(0),
                                            )
                                        };
                                        return;
                                    }
                                }
                            }
                        };
                        match arrange_data_move(&src, &dst) {
                            Ok(line) => line,
                            Err(e) => format!("没能安排搬迁：{e}"),
                        }
                    }
                    9 => match restore_plan {
                        Some(plan) => match focusflow_core::db::maintenance::write_pending_restore(
                            &plan.stamp,
                        ) {
                            Ok(()) => format!(
                                "已记录：退出并重新打开 FocusFlow 后执行恢复（{} 份库；恢复前会先留快照）",
                                plan.units.len()
                            ),
                            Err(e) => format!("没能安排恢复：{e}"),
                        },
                        None => "恢复没有预演数据，未执行".to_string(),
                    },
                    8 => match shot_plan {
                        Some(plan) => {
                            let report = recycle_files(&plan.targets);
                            let bytes: u64 = report.deleted.iter().map(|(_, len)| *len).sum();
                            shot_recycle_line(report.deleted.len(), bytes, &report.failed)
                        }
                        None => "截图清理没有预演数据，未执行".to_string(),
                    },
                    _ => "未知操作".to_string(),
                };
                if let Ok(mut q) = ops.lock() {
                    q.push(line);
                }
                let target = HWND(hwnd_val as *mut core::ffi::c_void);
                let _ = unsafe { PostMessageW(Some(target), WM_OP_DONE, WPARAM(0), LPARAM(0)) };
            });
        if spawned.is_err() {
            self.busy = false;
            self.status = Some("起不了后台线程".to_string());
        }
    }

    /// 开机自启：改完必须**现读**回来对得上才算成功（与旧。
    pub(crate) fn toggle_autostart(&mut self, hwnd: HWND) {
        let want = !self.snap.lock().map(|s| s.autostart).unwrap_or(false);
        let (ok, msg) = if want {
            focusflow_core::autostart::enable_autostart()
        } else {
            focusflow_core::autostart::disable_autostart()
        };
        if !ok {
            self.status = Some(format!("开机自启没改成：{msg}"));
        } else if focusflow_core::autostart::is_autostart_enabled() != want {
            self.status = Some(
                "开机自启没有生效：调用报了成功，但启动文件夹里对不上（可能被杀软/同步盘持有）"
                    .to_string(),
            );
        } else {
            self.status = Some(format!("开机自启已{}", if want { "打开" } else { "关闭" }));
        }
        tracing_note(self.status.as_deref().unwrap_or(""));
        self.refresh_now();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 让「真正注册的键」重新等于 `[hotkey]` 里那两行：先注销此刻注册着的，
    /// 再按总开关与配置重注册。返回一行给状态栏。
    pub(crate) fn reload_hotkeys(&mut self) -> String {
        unregister_combos(
            self.hotkeys.as_ref(),
            [
                self.hotkey_hk,
                self.snip_hk,
                self.snip_pin_hk,
                self.snip_annotate_hk,
                self.clipboard_hk,
            ],
        );
        self.hotkey_hk = None;
        self.snip_hk = None;
        self.snip_pin_hk = None;
        self.snip_annotate_hk = None;
        self.clipboard_hk = None;
        if !self.hotkeys_on {
            return "全局热键已关闭：五条组合都不注册".to_string();
        }
        // 清单走 `COMBO_KEYS` 那一份（开机那条路读同一枚表），这里不抄第二遍：
        // 抄漏一条的症状是"开关关掉之后还剩一条热键在占键"。
        let clipboard_enabled =
            focusflow_core::config::instance().get_bool("clipboard", "enabled", true);
        let mut slots: [Option<HotKey>; 5] = [None, None, None, None, None];
        let mut parts: Vec<(&'static str, String, Option<String>)> = Vec::new();
        let mut offs: Vec<&'static str> = Vec::new();
        for (i, key) in combo_keys(true, clipboard_enabled).iter().enumerate() {
            if hotkey_is_off(key) {
                offs.push(hotkey_label(key));
                continue;
            }
            let combo = register_combo(self.hotkeys.as_ref(), key);
            parts.push(combo.part(hotkey_label(key)));
            slots[i] = combo.hk;
        }
        self.hotkey_hk = slots[0];
        self.snip_hk = slots[1];
        self.snip_pin_hk = slots[2];
        self.snip_annotate_hk = slots[3];
        self.clipboard_hk = slots[4];
        hotkey_status_line(&parts, &offs)
    }

    /// 全局热键总开关：各条绑定（唤出 / 松手即存 / 并贴图 / 进标注 / 剪贴板）一起注册或一起取消，
    /// 配置键 `hotkey.enabled` 跟着写一份，**启动时也读它**（见 `make_hotkeys` 与
    /// `combo_keys`）⇒ 这一格关掉的，重启之后还是关的；设置页那一行的显示状态取自
    /// "真正注册上的组合"，所以屏上说的与按键实际会发生的是同一件事。
    /// 点击后的目标也从**这一格此刻显示的**注册结果取反：逐条清空/全部被别的程序
    /// 占用时显示「关」，此时点它应当是尝试打开并重注册，不能拿陈旧的内部 bool 反向关掉。
    pub(crate) fn toggle_hotkey(&mut self, hwnd: HWND) {
        let shown_on = hotkeys_registered([
            &self.hotkey_hk,
            &self.snip_hk,
            &self.snip_pin_hk,
            &self.snip_annotate_hk,
            &self.clipboard_hk,
        ]);
        self.hotkeys_on = !shown_on;
        let mut msg = self.reload_hotkeys();
        msg.push_str(&config_write_note(
            "全局热键总开关",
            focusflow_core::config::instance().set_now(
                "hotkey",
                "enabled",
                if self.hotkeys_on { "true" } else { "false" },
            ),
        ));
        tracing_note(&msg);
        self.status = Some(msg);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 低内存渲染：`hardware` ↔ `warp`。写 `[gui] render_device`，并当场把旧目标拆掉 ——
    /// 下一帧 `ensure_target` 按新档重建（§十六：可见 47.9 → 13.9 MB，代价是 CPU）。
    pub(crate) fn toggle_render_device(&mut self, hwnd: HWND) {
        let cfg = focusflow_core::config::instance();
        let cur = cfg.get_or("gui", "render_device", "hardware");
        let next = next_render_device(&cur);
        let note = config_write_note("渲染设备", cfg.set_now("gui", "render_device", next));
        self.drop_target();
        let msg = format!(
            "渲染设备改为 {}{note}",
            if next == "warp" {
                "warp（省内存，走 CPU）"
            } else {
                "hardware（显卡）"
            }
        );
        self.status = Some(msg.clone());
        tracing_note(&msg);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 看板页开关：顶部页签与启动落点都跟着 `[gui] show_board` 走。
    pub(crate) fn toggle_board(&mut self, hwnd: HWND) {
        let next = !self.board_on;
        let note = config_write_note(
            "看板页",
            focusflow_core::config::instance().set_now(
                "gui",
                "show_board",
                if next { "true" } else { "false" },
            ),
        );
        self.board_on = next;
        // 顶栏页签数量 7↔8 会让本页所有键盘格的下标整体挪一格：旧下标指着相邻那一行，
        // 再按一次 Enter 就会去开关别的设置。与 `switch_view` 同口径，改完直接撤焦点。
        self.kbd_focus = None;
        let msg = if next {
            format!("看板页已显示{note}")
        } else {
            format!("看板页已隐藏；启动落在键鼠排行{note}")
        };
        self.status = Some(msg.clone());
        tracing_note(&msg);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 录入态收到的一击：`true` = 这条按键已经被吃掉，别再走正常流程（否则 Esc 会顺手
    /// 把主窗口收进托盘——那是 `WM_KEYDOWN` 原本的去处）。
    ///
    /// 修饰键走 `GetKeyState`（同步态），所以只有**真按键**或 `keybd_event`/`SendInput`
    /// 那种进输入队列的注入能录出带修饰的组合；从别的进程 `PostMessage` 一条
    /// `WM_KEYDOWN` 是录不出 `ctrl+…` 的——写验收腿时别拿它当夹具。
    pub(crate) fn capture_key(&mut self, hwnd: HWND, vk: usize) -> bool {
        let Some(setting_idx) = self.capturing else {
            return false;
        };
        const ESC: usize = 0x1B;
        if vk == ESC {
            self.capturing = None;
            self.status = Some("录入已取消：这条热键没改".to_string());
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        let combo = unsafe {
            combo_from_key(
                vk as u32,
                GetKeyState(0x11) < 0,                          // VK_CONTROL
                GetKeyState(0x12) < 0,                          // VK_MENU
                GetKeyState(0x10) < 0,                          // VK_SHIFT
                GetKeyState(0x5B) < 0 || GetKeyState(0x5C) < 0, // VK_LWIN / VK_RWIN
            )
        };
        let Some(combo) = combo else {
            // 只按了修饰键 ⇒ 继续等；不支持的键 ⇒ 说清为什么没录上。
            if let Some(why) = capture_refusal(vk as u32) {
                self.status = Some(why.to_string());
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return true;
        };
        self.capturing = None;
        let row = self
            .snap
            .lock()
            .ok()
            .and_then(|s| s.settings.get(setting_idx).map(|r| (r.section, r.key)));
        let Some((section, key)) = row else {
            return true;
        };
        // 生成的串先过同一道校验（含"两条撞在一起"那一条）：`key_name` 那张表是手写的，
        // 万一某个名字解析器不认，症状会是"存进去一个注册不上的串"——正是要防的那族。
        if let Some(why) = combo_reject_reason(key, &combo) {
            self.status = Some(format!("热键没有改：{why}"));
            tracing_note(&format!("热键 {key} = {combo:?} 录入被拒：{why}"));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        let note = config_write_note(
            &format!("热键 {key}"),
            focusflow_core::config::instance().set_now(section, key, &combo),
        );
        let msg = self.reload_hotkeys();
        tracing_note(&format!("热键 {key} = {combo:?} 由按下录入写入：{msg}"));
        self.status = Some(format!("{msg}{note}"));
        self.refresh_now();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        true
    }

    /// 开/关采集。开是立即生效的；关的未来是「现在停止计数 + 下次启动不再初始化」——
    /// 写线程/应用采样/设备侧信道是 `Database::init` 起的一次性线程，core 没有对外停止接口
    /// （而且本轮不动 core），所以彻底退出要重启。
    ///
    /// ⚠ 「关掉再打开」以前在同一场里根本回不来：分支判的是 `is_started()`，而
    /// `stop_listening` 不清那个槽 ⇒ 每点一次都只走停用分支。现在按三态走
    /// （`collect::collector_toggle_action`），回来那一条只解暂停、不再起第二个钩子。
    pub(crate) fn toggle_collector(&mut self, hwnd: HWND) {
        let cfg = focusflow_core::config::instance();
        const ON_MSG: &str = "采集已启用：开始记录键鼠（全局，仅本机）";
        let msg = match collect::collector_toggle_action(
            collect::is_listening(),
            collect::is_started(),
        ) {
            collect::CollectorAction::Stop => {
                let note =
                    config_write_note("采集开关", cfg.set_now("collector", "enabled", "false"));
                collect::stop_listening();
                format!("采集已停用：键鼠与设备计数已停，重启后彻底退出{note}")
            }
            collect::CollectorAction::StartFresh => match collect::start(cfg) {
                Ok(()) => {
                    let note =
                        config_write_note("采集开关", cfg.set_now("collector", "enabled", "true"));
                    format!("{ON_MSG}{note}")
                }
                Err(e) => format!("采集没起来：{e}"),
            },
            collect::CollectorAction::Resume => match collect::resume_listening() {
                Ok(()) => {
                    let note =
                        config_write_note("采集开关", cfg.set_now("collector", "enabled", "true"));
                    format!("{ON_MSG}{note}")
                }
                Err(e) => format!("采集没起来：{e}"),
            },
        };
        // 暂停勾选项要跟着新状态走（托盘与设置页共用同一份运行时）。
        self.sync_pause_item();
        tracing_note(&msg);
        self.status = Some(msg);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 暂停/继续采集（运行时开关，不写配置）。
    ///
    /// 采集被「停用」之后不许借这里把计数打开：停用只是不 `start()`，老监听还在跑，
    /// 解暂停就等于重新计数。判断读 `listening`，不读 `started`（后者停用后仍为 true）。
    pub(crate) fn toggle_pause(&mut self, hwnd: HWND) {
        let msg = if !collect::is_listening() {
            "采集没启用，先在上面那一行打开采集".to_string()
        } else {
            match collect::toggle_pause() {
                Some(true) => "采集已暂停：键鼠与设备计数都停了".to_string(),
                Some(false) => "采集已继续".to_string(),
                None => "这一拍没切成：采集状态锁被占住".to_string(),
            }
        };
        self.sync_pause_item();
        tracing_note(&msg);
        self.status = Some(msg);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 托盘里的勾与真实暂停位对齐。
    pub(crate) fn sync_pause_item(&self) {
        if let Some(it) = &self.pause_item {
            it.set_checked(collect::is_paused());
        }
    }

    /// 托盘里的「记录剪贴板」勾与配置同源（不读进程里某个缓存位：这个开关每一条
    /// 复制都要读一次配置，托盘只是它的第二个入口）。
    pub(crate) fn sync_clipboard_item(&self) {
        if let Some(it) = &self.clipboard_item {
            it.set_checked(focusflow_core::config::instance().get_bool(
                "clipboard",
                "enabled",
                true,
            ));
        }
    }

    /// 托盘「记录剪贴板」：写配置、对齐勾、重注册热键（关掉时第 4 条不再占用全局键）。
    pub(crate) fn toggle_clipboard(&mut self, hwnd: HWND) {
        let cfg = focusflow_core::config::instance();
        let now = !cfg.get_bool("clipboard", "enabled", true);
        let note = config_write_note(
            "剪贴板记录",
            cfg.set_now("clipboard", "enabled", if now { "true" } else { "false" }),
        );
        // 暂停采集时后台那一拍会按数据代次/周期/日期复用旧快照，配置改了也不会
        // 重新载入；不在这里当场刷新，设置页会停在旧开关，第一次点它还按旧值取反。
        self.refresh_now();
        self.sync_clipboard_item();
        let hk = self.reload_hotkeys();
        let msg = format!(
            "剪贴板记录已{}；{hk}{note}",
            if now { "开启" } else { "暂停" }
        );
        self.status = Some(msg.clone());
        tracing_note(&msg);
        clipboard_popup::notify_changed();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}
// ===== 截图清理（A2 / F-2）=====

/// 「清理 90 天前截图…」预演出来的一份计划。
///
/// 确认框上的数字与后台真删的清单是**同一份**：从点开确认框到点「确认」之间不再重扫，
/// 所以"预演说了几张"与"真删了几张"不会因为两次扫描之间的变化而对不上。
pub(crate) struct ShotCleanupPlan {
    /// 目录里一共有多少张、占多少字节（确认框第一句读它）。
    pub(crate) total: usize,
    pub(crate) total_bytes: u64,
    /// 这一批要删的张数与字节。
    pub(crate) delete_bytes: u64,
    /// 待删清单（绝对路径），确认后原样交给后台线程。
    pub(crate) targets: Vec<PathBuf>,
}

impl ShotCleanupPlan {
    pub(crate) fn delete_count(&self) -> usize {
        self.targets.len()
    }

    /// 确认框里那一句读数："当前 521 张 · 26.6 MB；将删除 36 张 · 1.1 MB"。
    pub(crate) fn readout(&self) -> String {
        format!(
            "当前 {} 张 · {}；将删除 {} 张 · {}",
            self.total,
            mb_text(self.total_bytes),
            self.delete_count(),
            mb_text(self.delete_bytes)
        )
    }
}

/// 「导入旧数据」的状态行：只有**完全没有错误**才叫「导入完成」；`summary.errors`
/// 非空（旧目录没列全、附属库问不出、年度库合并失败等）一律以「导入未完成」开头并
/// 带上错误条数与原因。错误文案未必含「失败」二字，所以标题本身要进警告口径，不能让
/// 界面用正常灰字展示一条其实没导全的结果。
pub(crate) fn import_status_line(
    summary: &focusflow_core::migration::ImportSummary,
    reanchor_pending: bool,
) -> String {
    let failed = !summary.errors.is_empty();
    let mut line = if failed {
        format!("导入未完成：已导入 {} 个年度库", summary.year_dbs.len())
    } else {
        format!("导入完成：{} 个年度库", summary.year_dbs.len())
    };
    if reanchor_pending {
        line.push_str("；今日读数重锚未完成，将自动重试");
    }
    if !summary.records_by_year.is_empty() {
        let total: i64 = summary.records_by_year.iter().map(|(_, n)| *n).sum();
        line.push_str(&format!("，共 {total} 条"));
    }
    if !summary.copied_aux.is_empty() {
        line.push_str(&format!("；附属库 {} 份", summary.copied_aux.len()));
    }
    if !summary.backed_up_aux.is_empty() {
        // 覆盖前把当前那份改了名：用户要能知道旧账还在、去了哪里。
        line.push_str(&format!(
            "；覆盖前已留档 {} 份",
            summary.backed_up_aux.len()
        ));
    }
    if !summary.archived_orphans.is_empty() {
        line.push_str(&format!(
            "；目标里无主边车已留档 {} 份",
            summary.archived_orphans.len()
        ));
    }
    if !summary.skipped.is_empty() {
        line.push_str(&format!("；跳过 {} 项", summary.skipped.len()));
    }
    if failed {
        line.push_str(&format!(
            "；共 {} 项错误：{}",
            summary.errors.len(),
            summary.errors.join("；")
        ));
    }
    line
}

/// 字节 → `26.6 MB`。截图都在 0.1 MB 以上，一档小数就够读。
pub(crate) fn mb_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// 算一次预演：扫截图目录 → 按 V1 策略（90 天 + 两档保底）挑过期 → 返回待删清单。
/// `Ok(None)` = 没有该删的（界面只更新状态行，不弹确认框）。
pub(crate) fn plan_shot_cleanup() -> std::result::Result<Option<ShotCleanupPlan>, String> {
    let dir = focusflow_core::paths::screenshots_dir();
    let shots = focusflow_core::screenshots::scan(&dir)?;
    let (total, total_bytes) = focusflow_core::screenshots::usage(&shots);
    let expired = focusflow_core::screenshots::select_expired(
        &shots,
        focusflow_core::screenshots::CLEANUP_90_DAYS,
        std::time::SystemTime::now(),
    );
    if expired.is_empty() {
        return Ok(None);
    }
    let targets: Vec<PathBuf> = expired.iter().map(|&i| dir.join(&shots[i].name)).collect();
    let delete_bytes = expired.iter().map(|&i| shots[i].len).sum();
    Ok(Some(ShotCleanupPlan {
        total,
        total_bytes,
        delete_bytes,
        targets,
    }))
}

/// 一次回收站删除的结果：成功那批（文件名 + 字节）与失败那批（文件名 + 原因）。
pub(crate) struct RecycleReport {
    pub(crate) deleted: Vec<(String, u64)>,
    pub(crate) failed: Vec<(String, String)>,
}

/// `SHFileOperationW` 一次批量调用。返回 `(系统代码, 是否被中止)`。
fn shell_recycle(paths: &[PathBuf]) -> (i32, bool) {
    use std::os::windows::ffi::OsStrExt;
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(p.as_os_str().encode_wide());
        from.push(0);
    }
    // 路径表必须**双 NUL 结尾**（最后一项后面再补一个 0）：少一个就会把后面
    // 不属于这张表的内存当路径继续读。
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR::null(),
        // 只走回收站（FOF_ALLOWUNDO）；系统自己的确认框不弹 —— 确认由我们这一层做。
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0) as u16,
        fAnyOperationsAborted: BOOL(0),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    (rc, op.fAnyOperationsAborted.as_bool())
}

/// 系统代码 → 人能读的一句。常见的几种点名，其余保留原码（查起来比"失败"有用）。
fn shell_reason(rc: i32) -> String {
    match rc {
        0 => "系统没有把它移进回收站".to_string(),
        0x75 => "操作被取消".to_string(),
        5 | 0x78 => "没有权限，或被别的程序占着".to_string(),
        0x74 => "不允许删目录".to_string(),
        0x81 => "路径太长".to_string(),
        _ => format!("系统返回 0x{rc:X}"),
    }
}

/// 走回收站删一批文件。**失败后绝不改用 `remove_file` 永久删除** —— 那与"可撤销"
/// 这句承诺相反（回收站不可用就如实报告，让用户决定要不要自己动手）。
///
/// 批量调用只回一个整体代码、说不清是哪一份失败，所以之后**逐条核对**；还在盘上的
/// 那几张再单独问一次，把这个文件自己的代码带回来 —— 状态行要能逐条点名。
pub(crate) fn recycle_files(targets: &[PathBuf]) -> RecycleReport {
    // 先记大小：删掉之后 metadata 就读不到了。
    let sizes: Vec<(String, u64)> = targets
        .iter()
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            (name, len)
        })
        .collect();
    // 后台线程直调 Shell：先按 STA 初始化 COM，调完放掉（失败也不影响删除本身，
    // 只是系统可能在进程级留一份默认初始化）。
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_ok = com.is_ok();
    let (rc_all, aborted) = shell_recycle(targets);
    let mut report = RecycleReport {
        deleted: Vec::new(),
        failed: Vec::new(),
    };
    for (i, path) in targets.iter().enumerate() {
        let (name, len) = (sizes[i].0.clone(), sizes[i].1);
        if !path.exists() {
            report.deleted.push((name, len));
            continue;
        }
        // 批量那一趟没挪走它：单独再问一次，把这一个自己的原因带回来。
        let (rc_one, aborted_one) = shell_recycle(std::slice::from_ref(path));
        if !path.exists() {
            report.deleted.push((name, len));
        } else {
            let why = if rc_one != 0 {
                shell_reason(rc_one)
            } else if aborted_one || aborted {
                "操作被系统中止".to_string()
            } else {
                shell_reason(rc_all)
            };
            report.failed.push((name, why));
        }
    }
    if com_ok {
        unsafe { CoUninitialize() };
    }
    report
}

/// 状态行结论。失败要**逐条点名**（只列前 5 个，剩下的说总数）：静默少删几张
/// 与"清理完成"读起来一模一样，而用户正是拿这句话判断能腾出多少空间。
pub(crate) fn shot_recycle_line(deleted: usize, bytes: u64, failed: &[(String, String)]) -> String {
    let mut line = if deleted == 0 {
        "一张截图都没删成".to_string()
    } else {
        format!("已把 {deleted} 张截图移进回收站，释放 {}", mb_text(bytes))
    };
    if !failed.is_empty() {
        line.push_str(&format!("；{} 张没删成：", failed.len()));
        let shown: Vec<String> = failed
            .iter()
            .take(5)
            .map(|(name, why)| format!("{name}（{why}）"))
            .collect();
        line.push_str(&shown.join("；"));
        if failed.len() > shown.len() {
            line.push_str(&format!("；等共 {} 张", failed.len()));
        }
    } else if deleted > 0 {
        line.push_str("（可撤销）");
    }
    line
}
// ===== 从备份恢复（A3 / F-1）=====

/// 设置页「从备份恢复…」预演出来的一份计划（确认框上念的就是它）。
pub(crate) struct RestorePlan {
    pub(crate) stamp: String,
    pub(crate) units: Vec<String>,
    pub(crate) skipped: usize,
}

impl RestorePlan {
    /// 同组里不恢复的那几份（别名/插件状态）怎么说；没有就空串。
    pub(crate) fn side_note(&self) -> String {
        if self.skipped == 0 {
            String::new()
        } else {
            format!("；另有 {} 份状态文件（别名/插件状态）不恢复", self.skipped)
        }
    }

    /// 确认框里那句「将恢复什么」：2026 / clipboard / accounting。
    pub(crate) fn units_line(&self) -> String {
        format!(
            "将恢复 {} 这组：{}",
            stamp_display(&self.stamp),
            self.units.join(" / ")
        )
    }
}

/// 20261212_121655 → 2026-12-12 12:16:55（认不出就原样交回，不猜）。
pub(crate) fn stamp_display(stamp: &str) -> String {
    let Some((date, time)) = stamp.split_once('_') else {
        return stamp.to_string();
    };
    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if date.len() != 8 || time.len() < 6 || !is_num(date) || !is_num(time) {
        return stamp.to_string();
    }
    format!(
        "{}-{}-{} {}:{}:{}",
        &date[0..4],
        &date[4..6],
        &date[6..8],
        &time[0..2],
        &time[2..4],
        &time[4..6]
    )
}

/// 有待恢复标记时那句话（设置页与首屏共用同一句）。
pub(crate) fn pending_restore_note() -> Option<String> {
    focusflow_core::db::maintenance::pending_restore_stamp().map(|stamp| {
        format!(
            "待恢复：{}（退出并重新打开 FocusFlow 后执行）",
            stamp_display(&stamp)
        )
    })
}

/// 选一份备份 → 按它的时间戳找出整组 → 交回确认框要显示的那份计划。
///
/// 返回 Ok(None) = 用户取消了文件对话框（不写状态行，什么都不做）。
/// 与 CLI 同一条口径：**只认 backup/ 里自己的备份**，从别处拷来的同名文件不许盖库。
pub(crate) fn plan_restore() -> std::result::Result<Option<RestorePlan>, String> {
    let backup = focusflow_core::paths::backup_dir();
    let picked = match std::env::var("FOCUSFLOW_RESTORE_PICK") {
        // 测试钩子：给了路径就不弹框，验收才能重复跑。
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            let file = rfd::FileDialog::new()
                .set_title("选择一份备份（按它的时间戳整组恢复）")
                .set_directory(&backup)
                .add_filter("备份数据库", &["db"])
                .pick_file();
            match file {
                Some(p) => p,
                None => return Ok(None),
            }
        }
    };
    let parent = picked
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("认不出这个路径：{}", picked.display()))?;
    let backup_c = backup.canonicalize().unwrap_or_else(|_| backup.clone());
    let parent_c = parent
        .canonicalize()
        .map_err(|e| format!("读不回来路径 {}（{e}）", parent.display()))?;
    if parent_c != backup_c {
        return Err(format!(
            "{} 不在备份目录 {} 里；只认 backup/ 下自己的备份",
            picked.display(),
            backup.display()
        ));
    }
    let stamp = focusflow_core::db::maintenance::stamp_of_backup_file(&picked)
        .ok_or_else(|| format!("认不出这个备份文件名的时间戳：{}", picked.display()))?;
    let sets = focusflow_core::db::maintenance::list_backup_sets()?;
    let set = sets
        .iter()
        .find(|s| s.stamp == stamp)
        .ok_or_else(|| format!("备份目录里没有时间戳为 {stamp} 的备份组"))?;
    Ok(Some(RestorePlan {
        stamp: set.stamp.clone(),
        units: set.dbs.iter().map(|d| d.unit.clone()).collect(),
        skipped: set.skipped,
    }))
}
