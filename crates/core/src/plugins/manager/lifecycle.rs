//! 插件生命周期：加载/卸载/重载、启动全量加载与查询入口。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 加载单个插件文件。
    ///
    /// `source` 是这一条**出自哪一处目录**，由 [`Self::discover`] 给出、由 [`Self::load_all`]
    /// 一路带到这里：它决定插件看见哪一组宿主 API（3.4）。身份不读脚本自己写的常量，
    /// 所以这里必须由调用方说，不能在函数里猜。
    pub fn load_plugin(&mut self, path: &Path, source: PluginSource) -> Result<String, String> {
        // 状态/授权目录按 stem 分格，而 `p..lua` 的 stem 是 `p.`、Windows 建目录时会把
        // 结尾的点吞成 `p` —— 放进来就等于和 `p.lua` 共用一格。这种名字在盘上很少见
        // （正常新建文件建不出来），但只要加载了一次，隔离就已经破了，所以直接拒绝。
        // 放在最前面：拒绝之前不许执行这份脚本的顶层代码。
        let stem = Self::stem_of(path);
        if !paths::is_safe_state_stem(&stem) {
            return Err(format!(
                "插件文件名 {stem:?} 不能当插件标识（不许带路径分隔、..，结尾不许是点或空格）：\
                 它会在 Windows 上与别的插件落到同一格状态目录，请改名后再启用"
            ));
        }
        // 方案 3.10 那一档：能力版本比宿主还高的这一份，在**执行脚本之前**就拒绝。
        // 取这一眼靠的是纯文本扫描（`scan_meta`，与插件页那一栏同一把尺子），不碰 Lua ——
        // 症状是作者写 `PLUGIN_API = 3` 指望那些新格子，而今天每一格拿到的都是 nil；
        // 与其让它在运行时零散失败，不如在加载这一步就说清"这一份要配更高版本的程序"。
        let scanned = Self::scan_meta(path)?;
        if scanned.api > MAX_SUPPORTED_PLUGIN_API {
            return Err(format!(
                "{} 需要更新版本的 FocusFlow：它声明要 API {}，而这一版只到 API {}",
                scanned.name, scanned.api, MAX_SUPPORTED_PLUGIN_API
            ));
        }
        // `PLUGIN_MIN_APP`：作者声明的最低程序版本。与 API 门槛同一位置 —— 在执行脚本
        // 之前拒绝，插件页那一行才会说清"需要哪个版本、当前是哪个"。
        let min_app = scanned.min_app.trim();
        if !min_app.is_empty() {
            match min_app_satisfied(min_app, paths::product_version()) {
                Some(false) => {
                    return Err(format!(
                        "{} 需要程序版本 {min_app}（当前 {}）：先升级 FocusFlow 再启用这一份",
                        scanned.name,
                        paths::product_version()
                    ));
                }
                Some(true) => {}
                None => tracing::warn!(
                    "插件 {} 的 PLUGIN_MIN_APP={min_app:?} 读不懂（要 1 或 1.2 或 1.2.3），按不限处理",
                    scanned.name
                ),
            }
        }
        let meta = self.read_meta(path)?;
        // 展示名（PLUGIN_NAME）是插件表的键。两个文件声明同一个名字时，原先是
        // 后来者静默覆盖前者：被顶掉的那个既不再接收键事件，也再没有 unload
        // 入口（cleanup 永不执行），而它的 .lua 还在盘上。拿复制模板改插件的人
        // 十有八九是忘了改 PLUGIN_NAME，所以这里明确报错、保留已加载的那个。
        //
        // **判据是源文件，不是展示名**：热重载现在"先加载新版本、成功才退休旧条目"
        // （见 `reload_plugin`），而加载那一下旧条目还在表里挂着 —— 按展示名判重的话，
        // 每个插件的自我重载都会被自己判成撞名，于是"坏不了的插件反而永远重载不动"
        // （上一场就是卡在这一步停手的）。同一个源文件的重复加载不算撞名：
        // 下面 insert 会顶掉它自己那一条，改了名的旧名字另外摘掉。
        let stem = Self::stem_of(path);
        let manifest = &meta.manifest;
        if let Some(clash) = self
            .plugins
            .values()
            .find(|p| p.manifest.name == manifest.name && !is_same_source(&p.file_path, path))
        {
            return Err(format!(
                "PLUGIN_NAME「{}」与已加载插件（文件 {}）重名，请改一个再启用",
                manifest.name,
                Self::stem_of(&clash.file_path)
            ));
        }
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        // 先读文件字节：`content_hash` 吃的就是这一份（方案 3.3 那两个哈希的范围写死了
        // "文件原始字节"，不做换行归一），而下面执行 Lua 用的也是它。
        // 单文件与包走同一条读手：正文用来执行，`hash_bytes` 交给授权那一头算内容哈希
        // （包算的是包字节，单文件算的是文件字节）。
        let (script, hash_bytes) = package::read_script(path)?;

        let lua = Self::create_sandboxed_lua().map_err(|e| e.to_string())?;
        self.apply_lua_limits(&lua);
        // 宿主按文件名记账调度线程的使用者，所以这里传 stem 而不是展示名：
        // 两个插件的 PLUGIN_NAME 相同是常见的手误，展示名当键会串味。
        let api = host::register_host_api(&lua, self.config, Arc::clone(&self.db), &stem)
            .map_err(|e| format!("宿主 API 注册失败: {e}"))?;
        // 用户装的脚本只拿通用能力：内置专属那一组（`pomodoro_*` / `accounting_*` /
        // `scheduler_*` / `edge_*`）从这张表里摘掉，插件取到的是 `nil`（3.4、用例 14）。
        // 摘不摘由**位置**决定，脚本写什么 `PLUGIN_KIND` 都不算 —— 允许自述就等于
        // 谁都能把自己报成内置，权限模型第一天失效（3.1）。
        if source == PluginSource::User {
            let hidden =
                host::hide_builtin_only_api(&api).map_err(|e| format!("宿主 API 收口失败: {e}"))?;
            tracing::debug!(
                "插件 {stem} 按用户插件加载：{} 组内置专属 API 对它不可见",
                hidden.len()
            );
            // 剪贴板 API 要 `PLUGIN_API >= 3`：v1 存量插件走免闸，这一格不能靠闸兜底。
            let clip_hidden = host::hide_clipboard_api(&api, meta.manifest.api)
                .map_err(|e| format!("剪贴板 API 收口失败: {e}"))?;
            if clip_hidden {
                tracing::debug!(
                    "插件 {stem} 声明 API {}，剪贴板 API 需要 API {}，对它不可见",
                    meta.manifest.api,
                    host::CLIPBOARD_MIN_PLUGIN_API
                );
            }
        }
        // 通用那一组再叠一道权限闸（方案 3.7）：未声明/未授权的调用抛 `DENIED:` 那句话，
        // 而**照常加载** —— 拒绝加载的结局是插件页只剩一行错误，用户不知道它要什么权限。
        // 定时与事件先装（`every` / `on` 那几个名字要在收口之后、权限闸之前进表，
        // 闸才会把它们一起包进去）。
        // 每次（重）加载都从**空表**开始：回调函数住在上一份 Lua 里，那份已经跟着旧条目没了，
        // 留着旧句柄就是让排程去查一个再也不存在的回调。
        // **新表先在手里攒着，装载成功之后才发布进名册**（见 `plugin_timers::publish`）：
        // 失败的重载 = 什么都没发生，旧实例还在表里跑，它那一份排程必须原样留着 ——
        // 先 `forget` 再执行脚本的写法会让旧实例的 `every`/`on` 永久哑掉，且无日志。
        // 与调度线程那一份 owner 记账不同 —— 那条刻意不在重载时销（见 `reload_plugin`），
        // 因为线程还在为别的插件跑；这里销的是"这个实例自己的待办清单"，重载语义就是换一份。
        let timer_board = plugin_timers::new_board();
        // 台账保持到候选实例提交：失败时旧实例正在用的那一格不能提前摘掉。
        // 剪贴板事件与 `focusflow.clipboard` 同一道版本闸：v1/v2 的用户插件在 Free 档
        // 根本没有权限闸，光把 `clipboard` 表摘成 nil 挡不住 `on("clipboard")` 这条订阅
        // —— 它收到的载荷就是每次复制的原文，不比主动读弱。
        let allow_clip_events =
            source != PluginSource::User || meta.manifest.api >= host::CLIPBOARD_MIN_PLUGIN_API;
        host::install_timer_api_with_board(&lua, &api, Arc::clone(&timer_board), allow_clip_events)
            .map_err(|e| format!("定时器入口装不上: {e}"))?;
        let declared = meta.manifest.permissions.clone();
        let unknown = permissions::unknown_permissions(&declared);
        if !unknown.is_empty() {
            // 认不得的声明不许"当成没声明"就过去：作者写了 `PLUGIN_PERMISSIONS = {"stor.write"}`
            // 少一个 s，症状是每次调用都被拒而屏上只说"没声明"，看不出是拼错。
            tracing::warn!(
                "插件 {stem} 声明了认不得的权限（{}）：这些项按不生效处理，能用的权限只有 {}",
                unknown.join("、"),
                permissions::KNOWN_PERMISSIONS.join("、")
            );
        }
        let (authorization, mode) =
            Self::authorization_for(source, meta.manifest.api, &declared, &stem, &hash_bytes);
        let gate = Arc::new(permissions::Gate::new(mode, &declared));
        if let permissions::GateMode::Enforce { .. } = gate.mode() {
            let wrapped = host::install_permission_guard(
                &lua,
                &api,
                Arc::clone(&gate),
                &permissions::guarded_api_names(),
                &permissions::store_verb_names(),
                &permissions::clipboard_verb_names(),
            )
            .map_err(|e| format!("权限闸装不上: {e}"))?;
            if wrapped.is_empty() {
                // 一格都没装上 = 闸是空的，而页面上会写着"已授权"这种让人信的话
                tracing::error!(
                    "插件 {stem} 的权限闸没装上任何一格（声明 {declared:?}）：\
                     这一份插件本次按无闸运行，请报告"
                );
            }
        }
        let transaction = LoadTransaction::new(&stem)?;
        lua.load(&script)
            .set_name(&meta.manifest.name)
            .exec()
            .map_err(|e| format!("Lua 执行失败: {e}"))?;

        if meta.has_init {
            let init: mlua::Function = lua.globals().get("init").map_err(|e| e.to_string())?;
            let _: () = init.call(()).map_err(|e| format!("init() 失败: {e}"))?;
        } else if let Err(e) = Self::take_hook(&lua, "init") {
            // has_init 来自 read_meta 里**另一个** Lua 实例，它把「没写」和「写了但不是
            // 函数」捏成同一个 false —— 于是 init = "setup" 的插件加载"成功"、初始化一次
            // 没跑、一个字都不留。前者是正常形态（Ok(None)），只有后者该出声。
            tracing::warn!("插件 {stem} 的 {e}：初始化没有执行");
        }

        // 3.14 那条警告：标了 `always` 却没有任何后台入口的用户插件，多半是抄模板抄来的 ——
        // 它会常驻着什么都不收，白占一份 VM 与一格常驻额度。
        // **只出声，不擅自改档位**：把它折成 `panel` 会让页面上的「常驻」标签与脚本里写的
        // 那两个字对不上，那是另一种"读不出来被念成没有"。后台入口有两种：`record_key`
        // 这个钩子，以及 `init()` 真排下去的定时器/事件（后者要跑完 init 才知道）。
        if source == PluginSource::User && meta.manifest.lifecycle == PluginLifecycle::Always {
            let hooked = lua
                .globals()
                .get::<mlua::Value>("record_key")
                .map(|v| matches!(v, mlua::Value::Function(_)))
                .unwrap_or(false)
                || !timer_board.lock().map(|b| b.is_empty()).unwrap_or(true);
            if !hooked {
                tracing::warn!(
                    "插件 {stem} 声明 PLUGIN_LIFECYCLE = \"always\"，但它既没有 record_key \
                     也没排任何定时器：这一格会常驻着什么都不收（多半是抄模板抄来的）"
                );
            }
        }
        let view = if meta.has_view {
            match Self::read_view(&lua) {
                Ok(v) => Some(v),
                Err(e) => {
                    // 原来这里是 `.ok()`：源码里声明了 get_view、但首次调用就抛错的插件，
                    // 结局是 `loaded = true` + 没有视图 + 一个字都不留 —— 插件页看着健康，
                    // 卡片却永远不出现。同一个失败晚些时候在 `refresh_view` 会返回 `Err`
                    // 摊给用户（超限那一类还会 `mark_plugin_error`），两边不一致。
                    // 仍然只留日志、不改 `loaded`：init() 已经跑过，标成"未加载"会让
                    // 用户以为插件根本没起来（并可能去点"启用"再跑一遍 init）。
                    if is_limit_error(&e) {
                        tracing::error!(
                            "插件 {stem} 的 get_view() 超出指令预算（{e}）：本次取不到视图，\
                             界面上不会出卡片，界面刷新时会再报一次并停用该插件"
                        );
                    } else {
                        tracing::error!(
                            "插件 {stem} 声明了 get_view() 但首次取视图就失败（{e}）：\
                             本次没有视图，界面上不会出卡片"
                        );
                    }
                    None
                }
            }
        } else {
            if let Err(e) = Self::take_hook(&lua, "get_view") {
                tracing::error!("插件 {stem} 的 {e}：本次没有视图，界面上不会出卡片");
            }
            None
        };

        let info = PluginInfo {
            manifest: meta.manifest,
            file_path: path.to_path_buf(),
            file_mtime: mtime,
            loaded: true,
            error: None,
            source,
            authorization,
            gate,
            lua: Some(lua),
            view,
            view_route: RouteBreaker::default(),
            key_route: RouteBreaker::default(),
            event_route: RouteBreaker::default(),
        };

        // 新实例装好了，才让同源的旧版本退休。同名的那条由 insert 顶掉；
        // 但这一版把 PLUGIN_NAME 改了名的话顶不掉，会留下"同一个文件、两份实例"的
        // 僵尸 —— 旧那条既不再收键事件、又没有 unload 入口（cleanup 永不执行），
        // 记在 stem 上的调度线程使用者也就再没人回收。这里刻意**不**跑 cleanup、
        // 也不动 owner 记账：重载语义见 `reload_plugin`。
        let renamed = self
            .plugins
            .iter()
            .find(|(name, p)| {
                name.as_str() != info.manifest.name.as_str() && is_same_source(&p.file_path, path)
            })
            .map(|(name, _)| name.clone());
        if let Some(old) = renamed {
            tracing::info!("插件改名，旧条目退休: {old} -> {}", info.manifest.name);
            self.plugins.remove(&old);
        }

        // 候选脚本与 init() 都跑完了：先提交 store/scheduler 副作用，再发布新实例。
        let name = info.manifest.name.clone();
        transaction.commit();
        plugin_health::forget(&stem);
        plugin_timers::publish(&stem, timer_board);
        self.plugins.insert(name.clone(), info);
        tracing::info!("插件加载成功: {}", self.plugins.len());
        Ok(name)
    }

    /// `load_plugin` 的记账版：成功就清掉这个文件之前的失败原因，失败就留档，
    /// 好让插件页显示"为什么没加载"而不是只有一行未加载。
    pub(super) fn try_load(&mut self, path: &Path, source: PluginSource) -> Result<String, String> {
        let stem = Self::stem_of(path);
        match self.load_plugin(path, source) {
            Ok(name) => {
                self.load_errors.remove(&stem);
                Ok(name)
            }
            Err(e) => {
                // 失败的那次尝试可能已经在调度线程上把这个文件名登记成使用者了 ——
                // `init()` 跑到一半才报错最常见（`focusflow.scheduler_tasks()` 是第一个
                // 会 claim 的宿主 API，插件往往先列任务再在下一行炸）。表里已经没有这个
                // 源文件的条目时，那份登记就成了无主孤儿：唯一的释放入口是插件 Lua 里的
                // `scheduler_shutdown()`，而那个状态已经跟着失败的回滚一起没了 →
                // 本进程的调度线程再也回收不掉（见 `reload_plugin` 的说明）。
                // **有活着的旧实例时一律不销**：那份账属于旧实例，重载失败要"什么都没
                // 发生"，销它等于把定时任务的线程从还在用它的插件脚下拆走。
                if !self
                    .plugins
                    .values()
                    .any(|p| is_same_source(&p.file_path, path))
                {
                    resources::release_all(&stem);
                }
                self.load_errors.insert(stem, e.clone());
                Err(e)
            }
        }
    }

    /// 卸载插件。
    pub fn unload_plugin(&mut self, name: &str) -> bool {
        let cfg = self.config;
        if let Some(mut info) = self.plugins.remove(name) {
            let stem = Self::stem_of(&info.file_path);
            // 卸载 = 这一页不存在了，账本一起丢：留着旧样本的话，重新启用后第一次刷新
            // 就会被上一次留下的"慢"记录降频，而那时插件是全新的实例。
            self.plans.remove(name);
            // 丢掉的是**降频那一份**（上面那行 `plans`），而诊断那一份要留下：耗时读数、
            // 超预算次数与错误历史是给人回看的东西，它与"下一拍该不该降频"不是一个用途。
            // 所以这里落盘后摘格子，下一次问账从文件里读回来。
            //
            // 文件已经没了（用户卸包装时选了「删除设置」、或自己删了插件文件）就**只摘不落**：
            // 那一笔落盘会把刚被清掉的 `plugins/state/<stem>/` 又建回来。
            if info.file_path.exists() {
                plugin_health::forget(&stem);
            } else {
                plugin_health::discard(&stem);
            }
            // 卸载 = 用户不要它了（停用/删除/重启前的一次回收），旧的加载失败原因
            // 不该继续挂在插件页上。
            self.load_errors.remove(&stem);
            if let Some(lua) = &mut info.lua {
                match Self::take_hook(lua, "cleanup") {
                    Ok(Some(cleanup)) => {
                        Self::arm_instruction_budget(lua, cfg);
                        let _: mlua::Result<()> = cleanup.call(());
                    }
                    // 这条卸载路径上归还调度线程的动作**只有** Lua 侧那句
                    // `scheduler_shutdown()`：Rust 侧两处 `release_scheduler` 分别在
                    // `mark_plugin_error` 与加载失败回滚里，都到不了这里。这一句没跑
                    // 就是线程不还、定时任务照旧触发，所以"写了名字但不是函数"必须出声。
                    Err(e) => tracing::warn!("插件 {name} 的 {e}：卸载时没跑 cleanup"),
                    Ok(None) => {}
                }
            }
            info.loaded = false;
            info.lua = None;
            // 兜底归还：这条路径上原本**只有** Lua 侧 `scheduler_shutdown()` 一个出口，
            // 而 `cleanup` 是插件自愿写的（没写是合法形态），于是"用了共享资源却没写
            // cleanup"的整类插件停用之后登记永留 —— 线程为它续命、它登记的定时任务照旧
            // 到点启动程序，而那一刻 Lua 状态已经跟着上面那行没了，本进程再没有第二条归还路。
            // 现在按名册一次叫完（调度线程、番茄钟、定时器都在册）：卸载 = 这个实例占着的
            // 每一份资源都归还，**不依赖插件写 cleanup**（方案 3.6 与 3.11 那两句）。
            // 只摘自己那个 stem：`users` 是集合，插件自己已经归还过也不会有第二次效果。
            let gave = resources::release_all(&stem);
            if !gave.is_empty() {
                let names: Vec<&str> = gave.clone();
                tracing::info!("插件 {name} 卸载时归还：{}", names.join("、"));
            }
            tracing::info!("插件已卸载: {name}");
            true
        } else {
            false
        }
    }

    /// 按文件名（stem）卸载插件，供热重载处理「插件文件被删除」用。
    /// 插件表以展示名（PLUGIN_NAME）为键，所以要先反查。返回是否真卸载了一个。
    pub fn unload_by_stem(&mut self, stem: &str) -> bool {
        let name = self
            .plugins
            .values()
            .find(|p| Self::stem_of(&p.file_path) == stem)
            .map(|p| p.manifest.name.clone());
        match name {
            Some(n) => self.unload_plugin(&n),
            None => false,
        }
    }

    /// 重新加载插件（按文件名或插件名匹配）。
    ///
    /// **先加载新版本，成功之后才让旧条目退休**（退休那一步在 `load_plugin` 里，
    /// 因为改名时新旧展示名不同、光靠 insert 顶不掉）。旧实现是先 `plugins.remove(n)`
    /// 再 `try_load`，那是"把两步中可能失败的那步放在后面"：编辑器/网盘留下一个
    /// 半截的、语法错误的文件时（这类工具最爱这么写），旧实例已经离开表、而它的
    /// `cleanup()` 按设计没跑，新加载又失败 → 插件从 map 里消失、正打开的详情页
    /// 变成「插件未提供视图」，而它记在 `claim_scheduler` 上的 owner 成了无主孤儿
    /// （`host.rs` 里那份 owner 表只有 Lua 侧 `scheduler_shutdown()` 一个释放入口，
    /// 而那个 Lua 状态已经跟着旧条目没了）→ 本进程再也回收不掉，
    /// 除了重启没有别的办法把定时任务线程还回来。
    /// 现在失败路径**一个字都不动**旧实例：重载失败 = 什么都没发生（插件页多一条
    /// 加载失败原因，见 `try_load`），下一次存盘成功再换上来。
    pub fn reload_plugin(&mut self, key: &str) -> bool {
        // 先按文件名（stem）、再按展示名。它原先生产里唯一的调用方是旧桌面端的热重载
        // （`reload_plugin_by_key`，发的是"改了的那个文件名"；那一侧随 WebView 删了，
        // 原生端接上的现在这一侧走的是 `poll_reload_requests` ⇒ 到这里的路径又有了生产调用方），
        // 而表是以展示名为键的 ⇒ 旧顺序先查展示名会在重名时把**另一个**插件顶上来：
        // 文件 `beta.lua` 变更 → key="beta"，若 `alpha.lua` 的 PLUGIN_NAME 正好叫「beta」，
        // 命中的是 alpha：没改过的被重载、改过的继续跑旧代码，而日志写着"插件已热重载: beta"，
        // 用户看到的就是"存盘没生效"。两种键都存在且指向不同文件时留一条 warn。
        let by_stem = self
            .plugins
            .values()
            .find(|p| Self::stem_of(&p.file_path) == key)
            .map(|p| (p.file_path.clone(), p.source));
        let by_display = self
            .plugins
            .get(key)
            .map(|p| (p.file_path.clone(), p.source));
        if let (Some((s, _)), Some((n, _))) = (&by_stem, &by_display) {
            if s != n {
                tracing::warn!(
                    "重载键 {key} 同时是文件 {} 的名字与另一个插件（文件 {}）的展示名：按文件那个重载",
                    s.display(),
                    n.display()
                );
            }
        }
        let found = by_stem.or(by_display);
        match found {
            Some((p, source)) => {
                // 重载刻意**不**跑 cleanup()：这条路径是「存了个文件」触发的
                // （mtime 变化、构建脚本换目录、编辑器先截断再写入），而番茄插件的
                // cleanup 会 `pomodoro_stop()` —— 那段 `save_current()` 只要实际计时
                // ≥1 秒就给 `work_finished += 1`。于是按一次 Ctrl+S 就把用户跑到一半的
                // 番茄钟判成「完成一个」，还是静默的。调度线程同理，拆了要靠重新渲染
                // 定时任务面板才起得回来。
                // 所以这里只把条目换掉：旧 Lua 状态随旧条目一起释放，新的那份经宿主
                // API 复用同一批进程级单例（沙箱里没有 io/coroutine，插件本身持不住
                // 别的资源），owner 记账按 stem 走、两份实例同一个 stem 也就一次登记。
                // 真正的「停用/删文件」仍然走 unload_plugin → cleanup。
                //
                // 来源**跟着已加载的那一条走**（不是重新问一遍 discover）：重载的触发点是 mtime，
                // 那一刻目录可能正读不动，而"读不到清单"不该把沙箱边界一起放掉 ——
                // 用户插件重载一次就拿回 `accounting_*` 是这条路径上唯一可能的越界方式。
                self.try_load(&p, source).is_ok()
            }
            None => {
                // 文件是新的、或上次加载失败后作者修好了：这两种在 `plugins` 里没有实例，
                // 旧实现直接 false ⇒ 运行期装的常驻插件永远要重启才跑。这里按 `load_all`
                // 同一套门兜底：停用的不碰、panel 等面板打开、常驻额度满了报额度。
                if self.disabled_list().iter().any(|s| s.as_str() == key) {
                    return false;
                }
                let found = match self.discover() {
                    Ok(list) => list.into_iter().find(|d| Self::stem_of(&d.path) == key),
                    Err(e) => {
                        tracing::error!(
                            "热重载 {key}：这一轮插件目录读不出来（{e}），本次不加载，下次文件变动再试"
                        );
                        return false;
                    }
                };
                let Some(found) = found else {
                    return false;
                };
                match Self::scan_meta(&found.path) {
                    Ok(manifest) => {
                        if lifecycle_of(found.source, &manifest) == PluginLifecycle::Panel {
                            self.pending
                                .insert(key.to_string(), "面板打开时才加载".to_string());
                            return false;
                        }
                    }
                    Err(e) => tracing::warn!(
                        "插件 {key} 的声明读不出来（{e}）：这一格按常驻那一档尝试加载"
                    ),
                }
                if self.always_count() >= MAX_ALWAYS_PLUGINS {
                    self.pending.insert(
                        key.to_string(),
                        format!(
                            "常驻额度已满（{} 个），待加载：先在插件页停用别的常驻插件",
                            MAX_ALWAYS_PLUGINS
                        ),
                    );
                    return false;
                }
                self.pending.remove(key);
                self.try_load(&found.path, found.source).is_ok()
            }
        }
    }

    /// 加载所有未停用的插件（停用的跳过，其代码完全不执行）。
    ///
    /// 目录读不出来时必须出声并直接收手：这里过去吃的是一个被折成空的 `discover()`，
    /// 于是"5 个插件一个都没加载"与"本来就没装插件"在启动路径上是同一段安静 ——
    /// 插件页要等用户点开才发现全是空的，而那一刻目录可能早已能读了。
    /// 扫一遍插件目录，把没加载过的都试一遍。
    ///
    /// 返回值是「这一轮清单到底拿到没有」：`false` = `discover()` 失败，一个插件都没试。
    /// 调用方那个「已经加载过一遍」的闩只许在 `true` 时抬起 —— 一次读不动（杀软首扫、
    /// 网盘同步、构建脚本换目录）不该把整个会话的加载机会一起关掉：闩抬了之后
    /// 再进插件页也只是重扫清单，屏上永远是「已启用，尚未加载」，而那一刻目录早读得出来了。
    pub fn load_all(&mut self) -> bool {
        let disabled = self.disabled_list();
        let found = match self.discover() {
            Ok(found) => found,
            Err(e) => {
                tracing::error!("{e}：本次一个插件也不加载");
                return false;
            }
        };
        // 这一行是 `source` 今天的读者：清单上有几处来源、各几个，出事时（内置目录没打上包、
        // 数据目录被换走）先看这句比翻目录快。插件页两栏分组（P0 第 8 步）是它的界面版。
        let builtin = found
            .iter()
            .filter(|f| f.source == PluginSource::Builtin)
            .count();
        let user = found
            .iter()
            .filter(|f| f.source == PluginSource::User)
            .count();
        tracing::info!("插件清单：内置 {builtin} 个 · 用户 {user} 个");
        for Discovered { path, source } in found {
            let stem = Self::stem_of(&path);
            if disabled.iter().any(|s| s.as_str() == stem) {
                continue;
            }
            // 按文件名判重：插件展示名（PLUGIN_NAME）与文件名通常不同，
            // 用名字判重会导致每次扫描都重复加载。
            if self
                .plugins
                .values()
                .any(|p| Self::stem_of(&p.file_path) == stem)
            {
                continue;
            }
            // 生命周期先分流（方案 3.14）：`panel` 那一档**不在启动时加载**，
            // 面板打开才装（`ensure_loaded`），关掉面板就卸（`release_panel_plugins`）。
            // 这里读的是文本扫描的那份清单，不 exec 脚本：与插件页同一条路（3.3 那条判据），
            // 而且"没打开过的面板不该在启动时就把它的库建出来、线程拉起来"正是这一档的目的。
            let declared = match Self::scan_meta(&path) {
                Ok(m) => m,
                Err(e) => {
                    // 读不出清单就不分流：按 `always` 那一路交给 `try_load` 去报真正的原因
                    // （清单读不动多半是文件本身坏了，那条错误比"跳过"有用）。
                    tracing::warn!("插件 {stem} 的声明读不出来（{e}）：这一格按常驻那一档尝试加载");
                    self.pending.remove(&stem);
                    let _ = self.try_load(&path, source);
                    continue;
                }
            };
            if lifecycle_of(source, &declared) == PluginLifecycle::Panel {
                self.pending
                    .insert(stem.clone(), "面板打开时才加载".to_string());
                continue;
            }
            // 常驻额度（3.11）：装十个常驻插件就是十份 VM，所以按启用顺序取前 N 个，
            // 其余标「待加载」而不是静丢掉 —— 页面上看得见是谁被挤掉了、为什么。
            if self.always_count() >= MAX_ALWAYS_PLUGINS {
                self.pending.insert(
                    stem.clone(),
                    format!(
                        "常驻额度已满（{} 个），待加载：先在插件页停用别的常驻插件",
                        MAX_ALWAYS_PLUGINS
                    ),
                );
                tracing::warn!(
                    "插件 {stem} 是常驻的，但常驻额度已满（{MAX_ALWAYS_PLUGINS} 个）：本次不加载"
                );
                continue;
            }
            self.pending.remove(&stem);
            let _ = self.try_load(&path, source);
        }
        true
    }

    /// 现在活着几份常驻插件（额度那一格用）。
    fn always_count(&self) -> usize {
        self.plugins
            .values()
            .filter(|p| lifecycle_of(p.source, &p.manifest) == PluginLifecycle::Always)
            .count()
    }

    /// 这一格"故意没加载"的那句话。`None` = 没什么要交代的。
    ///
    /// 顺序是刻意的：额度那句排在前面（那是本轮真把它挡在外面的原因），
    /// 其次才是 `panel` 那一档的"等面板打开"。已加载的什么都不说 ——
    /// 对着一张活着的卡片说"没加载"是这一族缺陷最常见的形状。
    pub(super) fn load_note(
        pending: &HashMap<String, String>,
        stem: &str,
        source: PluginSource,
        manifest: &PluginManifest,
        enabled: bool,
        loaded: bool,
    ) -> Option<String> {
        if loaded {
            return None;
        }
        if let Some(why) = pending.get(stem) {
            return Some(why.clone());
        }
        if enabled && lifecycle_of(source, manifest) == PluginLifecycle::Panel {
            return Some("面板打开时才加载".to_string());
        }
        None
    }

    /// 面板打开时确保这一格活着（方案 3.14 那张表的"面板打开 → 加载"那一行）。
    ///
    /// 为什么它**不受常驻额度限制**：额度是给"没人碰它也要一直活着"的那批准备的预算，
    /// 而用户刚刚点了这一格。挤掉一个已经在跑的常驻插件去腾位置，换来的是
    /// "我打开的面板说我待加载"——那是比超预算更糟的答案。
    ///
    /// 名字两处都认（展示名与文件名）：面板与插件页传的是清单里那一行的名字，
    /// 而清单里两个都可能出现（作者改了 `PLUGIN_NAME` 之后两者就不同）。
    pub fn ensure_loaded(&mut self, name: &str) -> Result<(), String> {
        let alive = self
            .plugins
            .values()
            .any(|p| p.loaded && (p.manifest.name == name || Self::stem_of(&p.file_path) == name));
        if alive {
            return Ok(());
        }
        let mut target: Option<(PathBuf, PluginSource, String)> = None;
        for found in self.discover()? {
            let stem = Self::stem_of(&found.path);
            let display = Self::scan_meta(&found.path)
                .map(|m| m.name)
                .unwrap_or_else(|_| stem.clone());
            if stem == name || display == name {
                target = Some((found.path, found.source, display));
                break;
            }
        }
        let (path, source, display) = match target {
            Some(t) => t,
            None => {
                return Err(format!(
                    "插件「{name}」不在插件目录里：先确认文件还在（列出的两处是 {:?}）",
                    self.plugin_dirs()
                ));
            }
        };
        // 停用是"它不参与"的硬闸：load_all 会跳过停用插件，点行这条入口不许
        // 绕过它把 `always` 插件重新拉起来（面板打开 → 加载 只对启用中的插件成立）。
        let stem = Self::stem_of(&path);
        if self.is_disabled(&stem) {
            return Err(format!("插件「{name}」已停用：先在插件页启用再看它的视图"));
        }
        self.pending.remove(&stem);
        self.try_load(&path, source)?;
        if !self
            .plugins
            .get(&display)
            .map(|p| p.loaded)
            .unwrap_or(false)
        {
            return Err(format!("插件「{name}」加载后没进清单（展示名 {display}）"));
        }
        Ok(())
    }

    /// 关掉某一页：只卸它自己那一格，而且只卸 `panel` 那一档（方案 3.14）。
    ///
    /// 为什么不写成"把所有 panel 档都卸掉"：切换面板时上一页关掉与下一页打开是同一个手势，
    /// 一次叫完会把刚打开的那一页一起卸掉（症状是"点开第二页要等它重新装一次"）。
    /// `always` 的那一档不动 —— 番茄钟的按键统计与日程的到点触发都靠常驻投递，
    /// 随面板卸载就会**断统计**（那正是 3.3 给 `PLUGIN_LIFECYCLE` 写的理由）。
    ///
    /// 交回有没有真的卸掉：常驻那一格点了关闭是什么都没发生，这句要能说出口。
    pub fn release_panel_of(&mut self, name: &str) -> bool {
        let panel = self
            .plugins
            .get(name)
            .map(|p| p.loaded && lifecycle_of(p.source, &p.manifest) == PluginLifecycle::Panel)
            .unwrap_or(false);
        if !panel {
            return false;
        }
        self.unload_plugin(name)
    }

    /// 获取插件列表。
    pub fn get_all_plugins(&self) -> Vec<&PluginInfo> {
        self.plugins.values().collect()
    }

    /// 启动自检用（B15）：加载失败的插件清单（展示名/文件名 + 最后一次错误）。
    ///
    /// 「启用但加载失败」有两个去向：进了 `plugins` 但被标成未加载（`try_load`
    /// 失败的），以及连 parse 都没过、只留在 `load_errors` 的 —— 两处都要收，
    /// 否则自检报告只能看见一半。已加载与已停用的不在此列。
    pub fn load_failures(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for p in self.plugins.values() {
            if !p.loaded {
                if let Some(e) = &p.error {
                    out.push((p.manifest.name.clone(), e.clone()));
                }
            }
        }
        for (file, e) in &self.load_errors {
            out.push((file.clone(), e.clone()));
        }
        out
    }

    /// 获取单个插件。
    pub fn get_plugin(&self, name: &str) -> Option<&PluginInfo> {
        self.plugins.get(name)
    }
}
