//! 热重载检测：扫描插件目录的 mtime、攒出重载请求。
//! 从 `manager/mod.rs` 抽出（O1.2 生产段按域拆），逻辑未改。

use super::*;

/// 判断两个路径指向的是不是**同一个源文件**。
///
/// 撞名闸改成按源文件判重（见 `load_plugin`）之后，这一步的准头直接决定"重载"和
/// "撞名"分不分得开：判成同一个文件 → 放行（那是自我重载，旧条目随后退休）；
/// 判成两个文件 → 拒。所以先按原样比，再 `canonicalize` 比一次（同一个文件可能以
/// 相对/绝对、大小写不同的写法传进来），都拿不到就保守地当成**两个**文件 ——
/// 宁可多拒一次撞名，也不能把"两个插件抢一个名字"放过去。
pub(super) fn is_same_source(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 判断 Lua 错误是否由资源限制触发（指令数超限 / 内存超限）。
/// 此类错误说明插件已不可信，应停用插件而非继续复用其 Lua 环境。
pub(super) fn is_limit_error(e: &mlua::Error) -> bool {
    matches!(e, mlua::Error::MemoryError(_)) || e.to_string().contains("指令数上限")
}

/// 热重载检测循环：扫描插件目录 mtime，变更时发送重载请求。
/// 不执行 Lua（Lua 非 Send，只能在 GUI 线程）。
///
/// 三条保护是照旧桌面端那份热重载（`start_hot_reload`，已随 WebView 删掉）补的 ——
/// 那三条都是那边先踩过、写过注释才定下来的：
/// 1. 目录整体没读出来时**既不比对、也不清基线**（见 [`scan_plugin_mtimes`]）；
/// 2. **文件消失**也要发请求（见 [`reload_requests`]），否则删掉的插件要重启才停；
/// 3. 0 字节的 `.lua` 本轮不算变更（编辑器"先截断再写入"的一瞬间，见
///    [`scan_plugin_mtimes`]）—— 空的 .lua 会被 Lua 当成空块、一句错都不报，
///    插件就此变成没有函数的空壳。
///
/// 热重载检测线程：每 2 秒把这一轮被扫的**每一处**目录各扫一遍，变更名发到通道里。
///
/// 基线与"是否已配平"必须**按目录各存一份**：首轮只建基线不发事件，否则每次启动都把全部
/// 插件当新文件重载一遍。共用一份 primed 的话，第二处目录会在第一处配平后被当成
/// "全都是新的"，一开程序就把所有插件重载一次。
pub(super) fn hot_reload_loop(dirs: Vec<PathBuf>, tx: mpsc::Sender<String>, stop: Arc<AtomicBool>) {
    let mut state: Vec<(PathBuf, HashMap<String, Option<SystemTime>>, bool)> = dirs
        .into_iter()
        .map(|dir| (dir, HashMap::new(), false))
        .collect();
    while !stop.load(Ordering::SeqCst) {
        for (dir, last_mtime, primed) in state.iter_mut() {
            let (names, unreadable) = hot_reload_round(dir, last_mtime, primed);
            for name in names {
                tracing::info!("热重载检测到变更: {name}");
                let _ = tx.send(name);
            }
            // 读不出来这件事每 2 秒会重来一次，而它是盘上的稳定状态：照实每轮说一次，
            // 一天能刷出四万条，把真正要看的那几条埋掉。所以走全仓那一把「同一件事只说一次」
            // 的尺子，并且**按目录各记一格** —— 用常数当键，内置那一格读不动就会把数据目录
            // 那一格的公告一起吃掉（症状：只有一处目录坏了，日志里却永远只提另一处）。
            if let Some(why) = unreadable {
                if notice_once(&format!("watch-unreadable:{}", dir.display())) {
                    tracing::error!(
                        "热重载扫描读不到插件目录（{}），本轮不判定任何变更 —— 这不是「没有插件」: {why}",
                        dir.display()
                    );
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(2000));
    }
}

/// 一轮扫描的全部判定（线程里除了 sleep 就只剩这一句，判定本身全在这里 —— 这样
/// 上面那三条保护才测得动，不用去起真线程、也不用等 2 秒一周期的 tick）。
/// 交回「这一轮该发出去的重载请求」与「这一轮目录读不出来的原因」（`None` = 读得动），
/// 出声与否留给调用方定（线程要按目录去重，判定函数不该替它决定）。
/// `last` / `primed` 是跨轮状态。
pub(super) fn hot_reload_round(
    dir: &Path,
    last: &mut HashMap<String, Option<SystemTime>>,
    primed: &mut bool,
) -> (Vec<String>, Option<String>) {
    // 读不出来：基线与 `primed` 一个字都不动，下一轮再说（也不发任何"文件消失"）。
    let seen = match scan_plugin_mtimes(dir, last) {
        Ok(seen) => seen,
        Err(why) => return (Vec::new(), Some(why)),
    };
    let requests = reload_requests(last, &seen, *primed);
    *last = seen;
    *primed = true;
    (requests, None)
}

/// 扫一次插件目录，得到「文件名 → mtime」快照；**`Err` 表示目录没读出来**
/// （`plugins` 被建成同名文件、整份放在断线的网盘上、构建脚本正在替换目录……）。
/// 这条区分必须传出去：把"没读到"当"目录空了"参与比对，每个插件都会被判成
/// 「文件已删除」而全部卸载；把基线清空，则下一轮成功读取会把所有文件当成新变更，
/// 白重载一整轮。
///
/// 这里不出声：一轮扫描每秒被调到两次，去重是线程那一层的事（见 [`hot_reload_loop`]），
/// 判定函数只负责把原因原样交回去。
///
/// `last` 只用来给 0 字节的文件沿用上一轮指纹（本轮既不算新增也不算消失）。
pub(super) fn scan_plugin_mtimes(
    dir: &Path,
    last: &HashMap<String, Option<SystemTime>>,
) -> Result<HashMap<String, Option<SystemTime>>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return Err(e.to_string()),
    };
    // 枚举到一半的条目错误同样算"这一问没答上来"：漏掉的那个名字会与基线做差，
    // 被判成"文件已删除"而卸载插件 —— 正是上面文档里那条不许发生的形状。
    let (entries, unreadable, first_err) = crate::db::maintenance::collect_dir_entries(entries);
    if unreadable > 0 {
        return Err(format!(
            "{} 里有 {unreadable} 个条目列不出来（第一个原因：{}）",
            dir.display(),
            first_err.unwrap_or_else(|| "(没带上原因)".to_string())
        ));
    }
    let mut seen: HashMap<String, Option<SystemTime>> = HashMap::new();
    for entry in entries {
        let p = entry.path();
        if !p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "lua" || e.eq_ignore_ascii_case("zip"))
        {
            continue;
        }
        let Some(name) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let meta = match std::fs::metadata(&p) {
            Ok(m) => m,
            Err(_) => {
                // 这一条的状态问不出来 ≠ 它被删了。漏进 `seen` 的名字会与基线做差、
                // 被判成删除而卸载插件；沿用上一轮指纹（没有基线就记 `None`，
                // 顶多触发一次重载，不会卸载）。
                let prev = last.get(name).copied().unwrap_or(None);
                seen.insert(name.to_string(), prev);
                continue;
            }
        };
        if meta.len() == 0 {
            // 0 字节 = 还没写完的那一瞬间：沿用上一轮指纹（没有就不记），
            // 否则删除检测会把它误判成"文件消失"，而插件页会拿到一个空壳。
            if let Some(prev) = last.get(name) {
                seen.insert(name.to_string(), *prev);
            }
            continue;
        }
        seen.insert(name.to_string(), meta.modified().ok());
    }
    Ok(seen)
}

/// 两轮快照之间该发哪些重载请求：mtime 变了、出现了新文件、**文件消失了**。
/// 只遍历 `seen` 会漏掉最后一种 —— 而删掉文件表达的意思恰恰是「别再跑它了」。
/// `primed == false`（首轮）什么都不发。返回排序后的稳定顺序，便于日志与测试对账。
pub(super) fn reload_requests(
    last: &HashMap<String, Option<SystemTime>>,
    seen: &HashMap<String, Option<SystemTime>>,
    primed: bool,
) -> Vec<String> {
    if !primed {
        return Vec::new();
    }
    let mut out: Vec<String> = seen
        .iter()
        .filter(|(name, mtime)| last.get(*name) != Some(mtime))
        .map(|(name, _)| name.clone())
        .collect();
    for name in last.keys() {
        if !seen.contains_key(name) {
            out.push(name.clone());
        }
    }
    out.sort();
    out
}
