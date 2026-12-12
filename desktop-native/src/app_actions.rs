//! 设置页与托盘里的动作/开关（从 `main.rs` 抽出，逻辑未改）。
//!
//! 设置页底部八颗「执行」的分发（备份/压缩/清理/三份导出/导入/换数据文件夹）、自启、
//! 全局热键的开关与重新注册、录入态、看板页开关、采集与暂停、剪贴板开关及其托盘勾。
use crate::*;

impl App {
    /// 设置页底部那八颗「执行」：备份 / 压缩 / 清理 / 三种导出 / 导入 / 换数据文件夹，
    /// 都在后台线程跑。点下去那句"正在…"取自 `ACTIONS` 的第三栏（一颗钮一句，
    /// 借不得别人的话 —— 「正在清理」那句在屏上等同于"我正在删不可撤销的明细"）。
    pub(crate) fn run_action(&mut self, hwnd: HWND, which: usize) {
        if self.busy {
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
                        let mut line = format!("导入完成：{} 个年度库", s.year_dbs.len());
                        if reanchor_pending {
                            line.push_str("；今日读数重锚未完成，将自动重试");
                        }
                        if !s.records_by_year.is_empty() {
                            let total: i64 = s.records_by_year.iter().map(|(_, n)| *n).sum();
                            line.push_str(&format!("，共 {total} 条"));
                        }
                        if !s.copied_aux.is_empty() {
                            line.push_str(&format!("；附属库 {} 份", s.copied_aux.len()));
                        }
                        if !s.backed_up_aux.is_empty() {
                            // 覆盖前把当前那份改了名：用户要能知道旧账还在、去了哪里，
                            // 否则"导入完成"看起来就像旧数据被换掉了。
                            line.push_str(&format!("；覆盖前已留档 {} 份", s.backed_up_aux.len()));
                        }
                        if !s.skipped.is_empty() {
                            line.push_str(&format!("；跳过 {} 项", s.skipped.len()));
                        }
                        if !s.errors.is_empty() {
                            line.push_str(&format!("；错误：{}", s.errors.join("；")));
                        }
                        line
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
    pub(crate) fn toggle_hotkey(&mut self, hwnd: HWND) {
        self.hotkeys_on = !self.hotkeys_on;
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
