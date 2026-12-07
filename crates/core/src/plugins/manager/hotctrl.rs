//! 热重载线程的启停与重载请求轮询。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 启用热重载：启动检测线程（只扫描文件，不执行 Lua）。
    pub fn enable_hot_reload(&mut self) {
        if self.hot_reload_thread.is_some() {
            return;
        }
        self.stop_event.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop_event);
        let tx = self.reload_tx.clone();
        let dirs = self.plugin_dirs();
        let handle = std::thread::Builder::new()
            .name("plugin-hot-reload".into())
            .spawn(move || hot_reload_loop(dirs, tx, stop))
            .map_err(|e| tracing::error!("启动热重载线程失败: {e}"))
            .ok();
        // spawn 失败时 .ok() 已经是 None，字段本身就该留 None
        self.hot_reload_thread = handle;
        tracing::info!("插件热重载已启用");
    }

    /// 禁用热重载。
    pub fn disable_hot_reload(&mut self) {
        self.stop_event.store(true, Ordering::SeqCst);
        if let Some(handle) = self.hot_reload_thread.take() {
            let _ = handle.join();
        }
        tracing::info!("插件热重载已禁用");
    }

    /// GUI 线程轮询：处理热重载请求。返回本次实际换上来的插件名列表
    /// （文件已被删除的那些，卸载成功后也算 —— 调用方要刷新列表的就是这批）。
    ///
    /// 删除这条在 core 这边原先是**检测到也没人处理**的：`reload_plugin` 按名字找不
    /// 到实例就返回 false，于是"删掉 .lua"要等下次重启才生效，而删除表达的恰恰是
    /// 「别再跑它了」（它的 cleanup 也就一直不执行）。旧桌面端早就按这个口径做了
    /// （那条 `reload_plugin_by_key` 随 WebView 一起删了；原生端到今天还没接这条线）。
    pub fn poll_reload_requests(&mut self) -> Vec<String> {
        let mut reloaded = Vec::new();
        let dirs = self.plugin_dirs();
        while let Ok(name) = self.reload_rx.try_recv() {
            // "文件还在不在"要问这一轮真被扫的那几处：只问内置目录会把用户插件的删除
            // 当成"还在"，只问数据目录则反过来把内置的删除吞掉。
            if !dirs.iter().any(|d| plugin_file_for(d, &name).is_some()) {
                // 加载失败的那一份不在 `plugins` 里（`try_load` 只往 `load_errors` 留档），
                // 于是 `unload_by_stem` 找不到实例、原样返回 false —— 这一格就永远留着。
                // 症状：同名的新文件放进来时，插件页拿上一份的失败当它的（`list_discovered`
                // 的未加载分支直接读 `load_errors`），自检报告也继续把已经不存在的文件
                // 报成「启用但加载失败」。删文件 = 这一份的账一起丢，口径同
                // `unload_plugin` 里那句。
                let had_error = self.load_errors.remove(&name).is_some();
                if self.unload_by_stem(&name) {
                    tracing::info!("插件文件已删除，已卸载: {name}");
                    reloaded.push(name);
                } else if had_error {
                    // 没有活着的实例，但插件页上有这一行（带失败原因）→ 列表也得重扫，
                    // 否则删掉的文件在页上留成一条点不进任何东西的幽灵。
                    tracing::info!("加载失败的插件文件已删除，失败原因一并清掉: {name}");
                    reloaded.push(name);
                }
                continue;
            }
            if self.reload_plugin(&name) {
                reloaded.push(name);
            }
        }
        reloaded
    }
}
