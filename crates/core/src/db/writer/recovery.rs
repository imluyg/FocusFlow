//! 未落库增量的恢复文件：原子快照、回放、兜底副本与 panic 快照。
//! 从 `db/writer/mod.rs` 抽出（O1.2 生产段按域拆，逻辑未改）。

use super::*;

/// 未落库增量恢复文件路径。
pub(super) fn recovery_path() -> std::path::PathBuf {
    paths::data_dir().join("agg_recovery.json")
}

/// 回放之后给恢复文件留的副本名：等首批增量真的落库才删。
pub(super) fn recovery_kept_path() -> std::path::PathBuf {
    paths::data_dir().join("agg_recovery.replayed.json")
}

/// 恢复文件的序列化格式：JSON 对象键必须是字符串，故整数键的 map 一律转成
/// 元组数组（AggDeltas 本身保持 HashMap 以保证热路径效率）。
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct AggDeltasFile {
    pub(super) daily: Vec<(i64, i64)>,
    pub(super) hourly: Vec<((i64, i64), i64)>,
    pub(super) keys: Vec<(i64, Vec<(String, i64)>)>,
    pub(super) active: Vec<(i64, i64)>,
    pub(super) apps: Vec<((i64, String), i64)>,
    pub(super) devices: Vec<((i64, String), i64)>,
    /// 设备 × 键名明细。旧版恢复文件没有该字段 → 用 default 兼容
    #[serde(default)]
    pub(super) device_keys: Vec<((i64, String, String), i64)>,
    pub(super) last_ts: i64,
}

impl From<&AggDeltas> for AggDeltasFile {
    fn from(a: &AggDeltas) -> Self {
        Self {
            daily: a.daily.iter().map(|(k, v)| (*k, *v)).collect(),
            hourly: a.hourly.iter().map(|(k, v)| (*k, *v)).collect(),
            keys: a
                .keys
                .iter()
                .map(|(dk, m)| (*dk, m.iter().map(|(k, v)| (k.clone(), *v)).collect()))
                .collect(),
            active: a.active.iter().map(|(k, v)| (*k, *v)).collect(),
            apps: a.apps.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            devices: a.devices.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            device_keys: a.device_keys.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            last_ts: a.last_ts,
        }
    }
}

impl From<AggDeltasFile> for AggDeltas {
    fn from(f: AggDeltasFile) -> Self {
        Self {
            daily: f.daily.into_iter().collect(),
            hourly: f.hourly.into_iter().collect(),
            keys: f
                .keys
                .into_iter()
                .map(|(dk, m)| (dk, m.into_iter().collect()))
                .collect(),
            active: f.active.into_iter().collect(),
            apps: f.apps.into_iter().collect(),
            devices: f.devices.into_iter().collect(),
            device_keys: f.device_keys.into_iter().collect(),
            // 会话态不透传恢复文件：回放后由采集线程重新填充
            // （设备名称在下一个输入事件时重新登记）
            device_meta: HashMap::new(),
            last_ts: f.last_ts,
            current_app: None,
        }
    }
}

/// 把未落库增量快照写到恢复文件。
/// `take=true` 时同时从内存聚合移除：用于 stop 超时 / panic（进程即将终止），
/// 数据此后只存在于文件中，避免写线程随后恢复后再次落库造成重复计数。
/// `take=false` 只把当前未落库集合重写到文件、增量仍留在内存里等待正常落库
/// （settle 收敛失败批次用；不能取走，否则后续 flush 见 agg 为空而误以为都已落完）。
/// 在途批次只在「结果还没出来」时属于快照；已经有一部分年份落成的，只快照失败部分。
///
/// 全程持有 agg 锁，且**先写盘成功、后从内存取走**：原先是"先取走再写盘"，
/// 写失败只留一行 `tracing::error!` 就 return —— 那批增量既不在库里、也不在
/// 文件里，等于在最需要兜底的时刻（线程已经不收增量了）把数据凭空抹掉。
/// 持锁跨写盘还顺带堵掉了取走与落库之间的竞态：写线程的 `flush_pending`
/// 同样要拿这把锁（它的 SQLite IO 在锁外做），所以在它看来这批增量从未消失过。
pub(super) fn snapshot_recovery(state: &WriterState, take: bool) {
    // try_lock：panic 可能发生在持有 agg 锁的线程，此时放弃快照（进程即将终止）
    let Ok(mut agg) = state.agg.try_lock() else {
        // 这是**唯一的**兜底机制，静默失效等于让人以为有文件在兜着。这里没什么可救的
        // （锁在谁手里都写不了盘），但至少要留下一行能在日志里查到的话。
        tracing::error!(
            "兜底快照拿不到 agg 锁，本次没有写出恢复文件：未落库增量只存在于内存，进程一退就没有了"
        );
        return;
    };
    // 快照范围是 agg ∪ 在途批次：只按 agg 写文件的话，正在落库的那一批
    // （`flush_pending` 已在 agg 锁内取走、SQLite IO 还在锁外跑）会同时不在库里、
    // 不在内存里、也不在兜底文件里 —— 而这恰恰是 stop 超时/panic 最常见的形态。
    let mut merged = agg.clone();
    if !state.in_flight_settled.load(Ordering::Acquire) {
        merged.merge_in(&state.in_flight.lock().unwrap_or_else(|e| e.into_inner()));
    }
    // 第三次：上一份兜底文件"取走"的那一批。`take=true` 会把批次从 agg 挪进
    // `snapshot_taken`，此后它**只剩两处副本**：内存里那一份和盘上那一份。
    // 只按 agg ∪ 在途重写文件的话（panic 钩子在 stop 之后再插一次就是这条，
    // 见 `logger.rs` 的 hook → `panic_recovery_snapshot`），tmp+rename 正好把带着
    // 它的那份文件盖掉 —— 于是那批既不在库里（正因为写不进去才要兜底）、
    // 不在 agg（已被取走）、也不在文件里，进程一退就真的没有了。
    // `settle_after_stop_snapshot` 并回之后这把是空的，所以不会重复计数。
    merged.merge_in(
        &state
            .snapshot_taken
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    if merged.is_empty() {
        return;
    }
    let json = match serde_json::to_string(&AggDeltasFile::from(&merged)) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("恢复文件序列化失败: {e}");
            return;
        }
    };
    // 临时文件 + rename，避免写一半崩溃留下残缺 JSON
    let path = recovery_path();
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new("."))).ok();
    let tmp = path.with_extension("json.tmp");
    let result = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path));
    match result {
        Ok(()) => {
            tracing::warn!(
                "未落库增量已写入恢复文件 {}（下次启动回放）",
                path.display()
            );
            if take {
                let taken = agg.take_for_flush();
                // 留一份：这批既不在库里也没在落库管道里，此刻唯一的副本是那个文件。
                // settle 时要么并回内存（由随后的 flush 或重做的快照接手），要么…
                // 没有要么 —— 不并回来就是"退出即丢"。
                state
                    .snapshot_taken
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .merge_in(&taken);
            }
            // 让写线程知道"文件里此刻有一批结果未定的在途数据"，出结论后必须收敛
            //（见 [`settle_after_stop_snapshot`]），否则成功落库的那批会被重放第二次。
            // `take=false` 的重写同样要保留这个标记：留在内存里的批次真正落库成功后，
            // 由下一次 settle 看到 agg 已空，把盘上那份已经落库的文件中和掉。
            state.stop_snapshot_taken.store(true, Ordering::Relaxed);
        }
        // 写失败就**不**取走：增量仍在内存里，至少不比修前更糟
        Err(e) => tracing::error!("恢复文件写入失败 {}: {e}", path.display()),
    }
}

/// 在途批次出结论之后，把 [`snapshot_recovery`] 留下的恢复文件收敛成"此刻真正未落库的集合"。
///
/// 快照写的是 `agg ∪ 在途`，而那一批随后可能**成功落库** —— 文件继续留在盘上，
/// 下次启动就会把同一批数据再回放一遍（落库是 `count = count + excluded` 的累加式，
/// 没有去重键）。所以只能由"拿到结果的那个人"来收尾：
/// - 落成了 → 内存里也没有未落库的增量了 → 把文件**中和成空增量再删**
///   （只删不行：删不掉是常态，见 [`neutralize_recovery_file`]）；
/// - 最终失败并已回填 → 那批仍在 agg 里 → 留在内存等待下一次落库，并按当前内容
///   重写恢复文件（不 take：取走会让后续 flush 见 agg 为空、把没落库的批次误报成已落完）。
///
/// 没做过快照时（正常周期 flush）第一步就返回，不碰盘。
pub(super) fn settle_after_stop_snapshot(state: &WriterState) {
    if !state.stop_snapshot_taken.swap(false, Ordering::Relaxed) {
        return;
    }
    // 先把"只存在于文件里、从没进过落库管道"的那一批并回内存（锁序 agg → snapshot_taken，
    // 与 snapshot_recovery 那一侧同序）。不并的话下面看到的"agg 已空"并不代表"全部落库了"，
    // 删文件就会把还没落库的这批一起抹掉 —— 退出即永久丢，且日志会写成"已确认落库"。
    {
        let mut agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::mem::take(
            &mut *state
                .snapshot_taken
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if !taken.is_empty() {
            agg.merge_in(&taken);
            // 这批曾经从 agg 取走、只存在于恢复文件里；并回内存后要一直标到它真正
            // 落库，否则备份在 flush 确认后看见的 agg 里会分不清“旧快照”与“新输入”。
            state.snapshot_batch_pending.store(true, Ordering::Release);
        }
    }
    let agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
    if agg.is_empty() {
        drop(agg);
        neutralize_recovery_file();
        return;
    }
    drop(agg);
    tracing::warn!("在途批次最终没落库，未落库增量留在内存等待下一次落库，并重写恢复文件");
    snapshot_recovery(state, false);
}

/// 这批已经确认落库 ⇒ 让恢复文件再也回放不出东西，然后顺手删掉它。
///
/// **顺序刻成"先把内容中和成空增量，再删"，而不是只 `remove_file`。**
/// 这台机器上"删不掉"是常态而不是意外：`maintenance.rs` 有一条按实测钉住的用例
/// `a_readonly_handle_blocks_rename_and_delete_but_not_copy_or_overwrite`（`c0b7a44`）
/// —— 别的进程握着句柄时 `rename` 与 `remove_file` 返回 os error 32，而**就地覆盖写
/// 仍然成功**。原先那一支只删、失败就打一行 error 就返回，于是"这一次没删掉"直接
/// 升级成"每次开机把同一批再加一遍"：落库是 `count = count + excluded` 的纯累加、
/// 没有幂等键，多出来的量永久留在统计里，而且除了那行日志之外再没有任何痕迹。
/// 上层 [`take_recovery`] 改不动这个结局 —— 它在"文件里的数据可能还没落库"那一侧
/// 必须保住副本，能判断"已经落库了"的只有这里。
pub(super) fn neutralize_recovery_file() {
    let path = recovery_path();
    // 先问一次"这个名字上是什么"，三种结局分开。旧写法 `!path.is_file()` 把"属性问不出"
    // 和"同名被非文件占着"都折成"没有要中和的东西"，一句不说就走 —— 而漏做这一次中和的
    // 代价是下次开机把同一批**再加一遍**（落库是 `count = count + excluded` 的纯累加，
    // 没有幂等键）。
    match std::fs::metadata(&path) {
        // 确认没有（快照根本没写出来：写失败时不取走，数据一直在内存里）——这里也不许
        // 顺手建出一个空壳，`neutralizing_leaves_no_file_when_there_was_none_to_begin_with` 钉着。
        Err(e) if crate::data_location::is_confirmed_absent(&e) => return,
        // 问不出：按「可能在」处理，宁可多写一个空壳，不能沉默。
        Err(e) => tracing::warn!(
            "恢复文件（{}）的属性问不出（{e}）：按「可能在」处理，照常中和",
            path.display()
        ),
        Ok(m) if !m.is_file() => {
            tracing::warn!(
                "恢复文件（{}）的名字被非文件占着：这一次中和没做成，若那个位置里还有未落库的\
                 增量，下次启动可能把同一批再加一遍",
                path.display()
            );
            return;
        }
        Ok(_) => {}
    }
    let json = match serde_json::to_string(&AggDeltasFile::from(&AggDeltas::default())) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("恢复文件的空内容序列化失败: {e} —— 下次启动可能把这批再加一遍");
            return;
        }
    };
    if let Err(e) = std::fs::write(&path, json) {
        tracing::error!(
            "恢复文件中和失败 {}: {e} —— 这批已经落过库了，下次启动会把同一批再加一遍。\
             请关掉握着这个文件的程序（杀软实时扫描、同步盘）之后删掉它。",
            path.display()
        );
        return;
    }
    // 删不掉已经不影响正确性了，只是目录里多一个空壳
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::info!("在途批次已确认落库，删除恢复文件 {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(
            "恢复文件已中和成空增量但删不掉 {}: {e}（不影响统计，回放它等于什么都不加）",
            path.display()
        ),
    }
}

/// 今日那两个数**已经在库里的**部分：`Some((活跃次数, 活跃秒数))`。
///
/// `None` 表示"这一问没答上来"（库打不开、聚合表读不出来），它和"库里今天就是 0"
/// 是两件相反的事：拿着 `None` 当 0 重锚，会把内存里本来**正确**的今日基准压成 0，
/// 而那两个缓存之后只往上加 —— 今日整天偏小，「总计」卡片与悬浮窗跟着偏，
/// 且没有任何一行日志说它少算了。调用方拿到 `None` 时必须"保持原样"，不是"按 0 重锚"。
///
/// 这条 SQL 只许有一份：`start()`（启动时的今日基准）、`recompute_today_totals`
/// （先 flush 再读；调用方目前只有原生端「导入旧版库」那一条，见它自己的文档）与
/// [`reanchor_today`]（写线程自己调，不等 flush）算的是同一个量，
/// 两处各写一遍就是本仓那个"一把尺子抄多处、改一漏一"的老形状 —— 而抄的那两份还各自
/// 开一次连接、各折一次 0，于是"一半读不到"会锚出半对半错的今日。
pub(super) fn today_landed_totals(today_dk: i64) -> Option<(i64, i64)> {
    let path = paths::current_year_db_path();
    let conn = match connection::open_ro(&path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("今日库值读不出来：{} 开不起来: {e}", path.display());
            return None;
        }
    };
    let sql = format!(
        "SELECT COALESCE(SUM({count}), 0), COALESCE(SUM({seconds}), 0) \
         FROM daily_counts WHERE date_key = ?1",
        count = queries::POSITIVE_COUNT,
        seconds = queries::POSITIVE_SECONDS
    );
    match conn.query_row(&sql, [today_dk], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    }) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::error!("今日库值读不出来（date_key={today_dk}）: {e}");
            None
        }
    }
}

/// 写线程自己用的"今日"重锚：把三个缓存按 **库里的今日聚合 + 内存里未落库的今日增量**
/// 重算一遍。唯一的触发原因是时钟往回跨过午夜，见 `WriterState::today_reanchor`。
///
/// 与 `DbWriter::recompute_today_totals` 的差别只有一处，但那一处是要命的：
/// **它不发 `Signal::Flush`、也不等回音。** 那个函数开头要 `flush_confirmed(true)`，
/// 而那是"把消息投给写线程、然后阻塞等它回话"的形状（见其实现）—— 由写线程自己调就是
/// 等一个永远不会被处理的请求，白卡满 3 秒还把 flush 判成超时。走到本函数这条路上时
/// 那一步也没有意义：调用点正是写线程本身，且它每 tick 都在同步地跑 `flush_pending`，
/// 没有别人的 flush 在飞，所以"库值 + 内存增量"本来就是一致的瞬间。
///
/// 交出**这一拍做成了没有**（`#[must_use]`）：调用方把 false 排回去重试。原先回 `()`，
/// 而唯一的置位者 `record()` 只在往回跨过午夜那一次点一下旗标 —— 旗标被摘掉又没人补，
/// 日志里那句"下一次能读到时会重新对齐"就成了一句谁也承诺不了的许诺。
#[must_use = "重锚有没有做成要交给调用方排队重试，不许丢弃"]
pub(super) fn reanchor_today(state: &WriterState) -> bool {
    // 读库必须在拿 agg 锁之前：`record()` 的键鼠热路径要同一把锁，而这里的只读打开
    // 可能撞上 busy_timeout（最长 15 秒）。持有 agg 锁去读库，等于让每次按键等 SQLite IO。
    // 同一日期只取一次，日期键与按日基准必须来自同一天。
    let read_day = chrono::Local::now().date_naive();
    let today_dk = queries::day_key_of_date(read_day);
    let today_stamp = day_stamp(read_day);
    let landed = today_landed_totals(today_dk);
    // 拿锁后再立日期键、读内存增量并写基准：与 `recompute_today_totals` 同一顺序，
    // 日期键必须先于两个基准。读库期间 `record()` 可能照旧把基准清零并加了新事件，
    // 所以基准必须用锁内最新的 agg 增量重算，不能用读库前的旧快照覆盖并发新增量。
    let agg = state.agg.lock().unwrap_or_else(|e| e.into_inner());
    // 读库期间跨了日：这一拍已经过期，交给调用方排队重试（它已经置了 reanchor_at）。
    // 放在锁内复核，避免午夜前后的 `record()` 已把日期键推进新一天、又被这里写回旧日。
    if chrono::Local::now().date_naive() != read_day {
        return false;
    }
    state.today_key.store(today_stamp, Ordering::Relaxed);
    let pending_count = agg.daily.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
    let pending_active = agg.active.get(&today_dk).copied().unwrap_or(0).max(0) as u64;
    // 读不出来时**什么都不写**：把 `None` 当 0 用，等于把整天已经落库的活跃数从今日里
    // 抹掉，而这两个缓存之后只往上加 —— 一次瞬时读不动就让今日整天偏小，且没人知道。
    // 保持原样最多让今日多带着上一天的数（日期键已经先立好了，见上面那段），
    // 等下一拍能读时重锚就正过来（排队见 `reanchor_retry_due`）。
    let (count, seconds) = match landed {
        Some(v) => v,
        None => {
            tracing::warn!(
                "跨午夜重锚这一拍没做成：今日库值读不出来，内存基准保持原样（{pending_count} 次增量已含）；\
                 每秒再试一次，读到为止"
            );
            return false;
        }
    };
    state
        .today_count
        .store(count.max(0) as u64 + pending_count, Ordering::Relaxed);
    state
        .today_active
        .store(seconds.max(0) as u64 + pending_active, Ordering::Relaxed);
    drop(agg);
    true
}

/// 没做成的那一拍多久再试一次（见 `reanchor_retry_due`）。
pub(super) const REANCHOR_RETRY_GAP: Duration = Duration::from_secs(1);

/// 没做成的那一拍该怎么排队：`None` = 没有在等的重锚；`Some(t)` = 上一次试的时刻。
///
/// 为什么不每个 tick（≤100 毫秒）都试：那一问是开库 + 查询，读不动的时候 10 次/秒
/// 既打不动源头、又把日志刷成一堵墙（`today_landed_totals` 每次失败都 `error!` 一行）。
/// 为什么不能不试：置位只有一次，跳过的这一拍就是"少报到下次重启"。
pub(super) fn reanchor_retry_due(last_try: Option<Instant>, now: Instant, gap: Duration) -> bool {
    match last_try {
        None => false,
        Some(t) => now.duration_since(t) >= gap,
    }
}

/// 读取恢复文件（启动回放）。
///
/// 返回 `(回放进内存的增量, 要留到首批落库之后再删的副本路径)`。
/// 原来读到就 `remove_file`，而回放的数据要等**首次周期 flush**（默认 10 秒）才进库
/// —— 这 10 秒里再崩一次/断电，那批增量就二次丢失，而且盘上连痕迹都没有。
/// 现在改成改名留一份：改名成功就等于"不会被第二次回放"（下次启动只看
/// `agg_recovery.json`），删除则推迟到写线程确认首批增量真的落库之后。
/// 解析失败同样改名（不再重读重败），但不必等落库 —— 没有数据要保护。
///
/// 三个结局要分开：改名走 ⇒ 第二个字段是副本路径；改不动但删掉了原文件 ⇒ 第二个字段是
/// `None`（根本没有副本可"等资源落库后再删"）；两样都失败 ⇒ **不回放**、文件留在原地。
///
/// 开头那一问也分两支：确认没有这个文件 ⇒ 安静（首次启动本来就没东西要回放）；
/// 文件在而这一刻读不动 ⇒ 同样不回放，但**要出一行**，否则"这批还没拿到"与
/// "本来就没有这批"在日志里长成同一个样子。
pub(super) fn take_recovery() -> (Option<AggDeltas>, Option<std::path::PathBuf>) {
    let path = recovery_path();
    // 「还没这个文件」与「这一刻读不动」是两件事。原先一句
    // `let Ok(text) = read_to_string(&path) else { return (None, None) }` 把它们折成
    // 同一个安静早退：上一轮崩之前攒下的增量其实还躺在盘上（被杀软实时扫描握着、
    // 同步盘占位、移动盘刚唤醒），日志里却一个字没有，与"干净退出、本来就没东西要回放"
    // 一模一样 —— 而用户能做的（关掉握着文件的程序）恰好只能对着前一种形状说。
    // 结论仍然是保守的"不回放"，只是把问不出的那一支说出声。
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if crate::data_location::is_confirmed_absent(&e) => return (None, None),
        Err(e) => {
            tracing::error!(
                "启动回放读不出恢复文件（{}）: {e} —— 这一批不回放，文件留在原地，下次启动会再试。\
                 每次都出这一行，请查握着这个文件的程序（杀软实时扫描、同步盘占位）。",
                path.display()
            );
            return (None, None);
        }
    };
    let kept = recovery_kept_path();
    // Windows 上目标已存在时 rename 会失败（上次崩留下的副本还没到删除时机）→ 先清掉它。
    // 这里覆盖是安全的：那份副本的内容已经在这次的 agg_recovery.json 里被重新算过了
    // —— 上一轮回放进内存的增量如果没落库，进程就不会活着写新的恢复文件；落了库就已在库里。
    let mut kept_exists = std::fs::rename(&path, &kept).is_ok();
    if !kept_exists {
        let _ = std::fs::remove_file(&kept);
        kept_exists = std::fs::rename(&path, &kept).is_ok();
    }
    if !kept_exists {
        // 改名两度失败就退回旧行为：删掉原文件 —— 不能让同一份文件每次启动都重放一遍。
        // 但**连删也删不动**时必须停手：落库是 `count = count + excluded` 的纯累加、没有幂等键，
        // 原文件留在原地还照回放 = 每次开机把同一批再加一遍，多出来的量永久留在统计里，
        // 而这条分支原先一行日志都没有。口径：宁可少这一次历史，也不要无上限的虚高 ——
        // 文件留在原地才有人查得动。
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::error!(
                "恢复文件既改不了名也删不掉（{}）: {e} —— 这批不回放，否则每次启动都把它再加一遍。\
                 请关掉握着这个文件的程序（杀软实时扫描、同步盘）之后再处理它。",
                path.display()
            );
            return (None, None);
        }
    }
    match serde_json::from_str::<AggDeltasFile>(&text) {
        Ok(v) => (Some(v.into()), kept_exists.then_some(kept)),
        Err(e) => {
            // 残片在哪要照着真的结局说：删掉原文件那一支没有残片可留。
            let where_ = if kept_exists {
                format!("残片在 {}", kept.display())
            } else {
                "原文件已清除".to_string()
            };
            tracing::error!("恢复文件解析失败（已丢弃，{where_}）: {e}");
            (None, None)
        }
    }
}

/// 首批增量已落库 → 可以扔掉回放副本了。幂等：没有副本时为空操作。
pub(super) fn drop_recovery_leftover(state: &WriterState) {
    let Ok(mut slot) = state.recovery_leftover.lock() else {
        return;
    };
    let Some(path) = slot.take() else { return };
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::debug!("回放副本已删除 {}", path.display()),
        // 删不掉不影响正确性：下次启动只读 agg_recovery.json，不会重放这个副本
        Err(e) => tracing::warn!("回放副本删除失败 {}: {e}", path.display()),
    }
}

// panic 兜底：panic hook（logger）在进程终止前调用 snapshot，
// 把未落库增量从内存移出并落盘，配合启动回放把异常终止的丢失窗口收到接近零。
pub(super) static PANIC_WRITER: std::sync::Mutex<Option<std::sync::Arc<DbWriter>>> =
    std::sync::Mutex::new(None);

/// 注册全局 writer 引用（Database 创建后调用一次）。
pub fn register_panic_recovery(writer: std::sync::Arc<DbWriter>) {
    if let Ok(mut slot) = PANIC_WRITER.lock() {
        *slot = Some(writer);
    }
}

/// panic hook 调用：对未落库增量做兜底快照。幂等，未注册或无增量时为空操作。
pub fn panic_recovery_snapshot() {
    if let Ok(slot) = PANIC_WRITER.try_lock() {
        if let Some(w) = slot.as_ref() {
            snapshot_recovery(&w.state, true);
        }
    }
}
