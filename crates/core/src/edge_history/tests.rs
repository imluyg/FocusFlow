use super::*;

/// 用例侧读缓存计数：`Err` 一律算用例失败，不许悄悄当"没有"。
///
/// 这一场起「问不出来」是第三种独立结局，既有那些"该读到某个数"的用例如果退回
/// 折成 `None` 的写法，就必须红在这里而不是绿着往下走。
fn saved(day: NaiveDate) -> Option<i64> {
    saved_count_on(day).expect("这一问本该答得出来")
}

/// 把"Edge 的库"指向夹具文件，析构时还原（panic 时也不会留给下一个用例）。
struct EdgeFixture;
impl Drop for EdgeFixture {
    fn drop(&mut self) {
        *EDGE_PATH_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// 临时副本路径的夹具：析构时还原（panic 时也不会留给下一个用例）。
struct TempCopyFixture;
impl Drop for TempCopyFixture {
    fn drop(&mut self) {
        *TEMP_COPY_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// 造一份 Edge 形状的 History 库（列名对齐 Chrome 的 `urls` 表）。
fn write_edge_fixture(tag: &str, last_visit_times: &[i64]) -> EdgeFixture {
    let path = paths::data_dir().join(format!("{tag}_edge_history.db"));
    std::fs::create_dir_all(path.parent().unwrap()).ok();
    let conn = Connection::open(&path).expect("夹具库应能创建");
    conn.execute_batch(
        "CREATE TABLE urls (
            id INTEGER PRIMARY KEY,
            url TEXT NOT NULL,
            title TEXT,
            visit_count INTEGER,
            last_visit_time INTEGER NOT NULL
        );",
    )
    .unwrap();
    for t in last_visit_times {
        conn.execute(
            "INSERT INTO urls (url, title, visit_count, last_visit_time) VALUES (?1,'t',1,?2)",
            rusqlite::params![format!("https://example.com/{t}"), t],
        )
        .unwrap();
    }
    drop(conn);
    *EDGE_PATH_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
    EdgeFixture
}

/// 某天 `[00:00, 次日 00:00)` 起点的 Chrome 微秒值。
fn chrome_start_of(day: NaiveDate) -> i64 {
    chrome_day_range(day).unwrap().0
}

/// Chrome 纪元换算的独立校验：不借用模块自己的 `chrome_day_range`，直接对
/// 一个手算的常量。夹具是拿同一个函数造的，只有这条能证明纪元没歪。
///
/// 1601-01-01→1970-01-01 是 134774 天 = 11_644_473_600 秒；
/// 2020-01-01T00:00:00Z 的 Unix 秒 1_577_836_800 → 微秒 13_222_310_400_000_000。
#[test]
fn chrome_epoch_matches_a_hand_computed_instant() {
    let dt = Utc
        .timestamp_opt(1_577_836_800, 0)
        .single()
        .expect("合法 Unix 秒")
        .with_timezone(&Local);
    assert_eq!(datetime_to_chrome(&dt), 13_222_310_400_000_000);
}

/// 一天的窗口上界是**次日零点**而非"本日 + 24 小时"：零点整那条属于下一天。
#[test]
fn snapshot_counts_use_half_open_local_days() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_half_open");
    let today = Local::now().date_naive();
    let y = today - chrono::Days::new(1);
    let hour = 3_600 * 1_000_000;
    let rows = [
        chrome_start_of(y),            // y 的零点：属于 y
        chrome_start_of(y) + hour,     // y 的上午：属于 y
        chrome_start_of(today),        // 今天的零点：不该算进 y
        chrome_start_of(today) + hour, // 今天
    ];
    let _fx = write_edge_fixture("halfopen", &rows);
    let conn = Connection::open(edge_history_path()).unwrap();
    let got = counts_on_snapshot(&conn, &[y, today]).unwrap();
    assert_eq!(got, vec![(y, 2), (today, 2)], "零点整那条必须落到下一天");
}

/// 快照的 sidecar：`-wal` 搬不成必须报错，`-shm` 拿不到无所谓。
#[test]
fn snapshot_copy_requires_the_wal_but_not_the_shm() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_copy_sidecar");
    let src = app.path().join("History");
    std::fs::write(&src, b"main").unwrap();
    std::fs::write(crate::data_location::with_suffix(&src, "-wal"), b"wal").unwrap();

    let temp = app.path().join("snap_ok.db");
    try_snapshot_copy(&src, &temp).expect("主库与 WAL 都在时应复制成功");
    assert!(temp.exists());
    assert!(
        crate::data_location::with_suffix(&temp, "-wal").exists(),
        "WAL 必须一起搬走"
    );
    remove_temp_copy(&temp);
    assert!(
        !temp.exists() && !crate::data_location::with_suffix(&temp, "-wal").exists(),
        "清理必须把 sidecar 一起带走"
    );

    // 目标 -wal 被占成目录 ⇒ 这份副本不完整，调用方不许拿去查
    let temp = app.path().join("snap_bad.db");
    let bad_wal = crate::data_location::with_suffix(&temp, "-wal");
    std::fs::create_dir_all(&bad_wal).unwrap();
    let err = try_snapshot_copy(&src, &temp).expect_err("-wal 复制失败不能当成功");
    assert!(err.contains("-wal"), "要说是哪一步败了: {err}");
    remove_temp_copy(&temp);
    let _ = std::fs::remove_dir_all(&bad_wal);

    // -shm 只是索引，SQLite 会照 WAL 重建 ⇒ 失败不影响整份快照
    let src2 = app.path().join("History2");
    std::fs::write(&src2, b"main").unwrap();
    std::fs::create_dir_all(crate::data_location::with_suffix(&src2, "-shm")).unwrap();
    let temp2 = app.path().join("snap_shm.db");
    try_snapshot_copy(&src2, &temp2).expect("-shm 失败不该毁掉整份快照");
    assert!(temp2.exists());
    remove_temp_copy(&temp2);
}

/// 本地缓存那一问也必须是三态：「说不出在不在」不许被读成"从没刷过"。
///
/// 这个函数自己的注释就写着"不能靠文件在不在判"，而它第一句用的正是 `exists()`。
/// 界面后果：峰值显示 "—"、趋势图空白，读起来与"这个功能上线后一次都没刷过"一模一样，
/// 而真实原因是那次 stat 失败了 —— 插件因此不会去刷新，用户也等不到自愈。
#[test]
fn the_edge_cache_read_does_not_guess_from_file_existence() {
    let _lock = crate::paths::test_app_dir_lock();
    // 对照组：缓存库真的还不存在 ⇒ 空表（不是错误），这条不许被矫枉过正改掉
    let app = crate::paths::test_app_dir("edge_cache_absent_ok");
    let got = get_edge_history_counts(30).expect("没有缓存库是真答案，不是读不出来");
    assert!(got.is_empty(), "全新那一份就该回空表，实得 {got:?}");
    assert!(
        !edge_db_path().exists(),
        "夹具前提：这一路不该把缓存库创建出来: {}",
        edge_db_path().display()
    );
    drop(app);

    let src = include_str!("mod.rs").replace("\r\n", "\n");
    // ⚠ 本文件的**生产代码里就有 `#[cfg(test)]`**（测试夹具那几处），
    // 所以不能按第一次出现切：那会把整段生产代码切成第 20 行之前那一小截。
    let prod = &src[..src
        .find("\n#[cfg(test)]\nmod tests;")
        .expect("测试模块的起点找不到了")];
    // 先摘注释行：这些说明文字里本来就写着 `exists()` 与"文件在不在"
    let body = |head: &str| -> String {
        let at = prod.find(head).expect("这个函数找不到了（判据要跟着改）");
        let raw = &prod[at..at + prod[at..].find("\n}").expect("函数体切不出来")];
        raw.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    // 三条读路径共用一份尺子，谁都不许再自己 `match std::fs::metadata`
    for head in [
        "pub fn get_edge_history_counts(",
        "fn saved_count_on(",
        "pub fn get_edge_history_saved_total(",
    ] {
        let b = body(head);
        assert!(
            !b.contains(".exists()"),
            "又用 exists() 猜在不在 —— 第三种结局会被读成「从没刷过」: {head}"
        );
        assert!(
            b.contains("local_cache_present()?"),
            "这一问必须走那把共用的三态尺子: {head}"
        );
    }
    assert_eq!(
        prod.matches("local_cache_present()?").count(),
        3,
        "这一问在读侧该恰好三处"
    );
    let ruler = body("fn local_cache_present(");
    assert!(
        ruler.contains("is_confirmed_absent(&e)"),
        "「确认没有」的判据不许在文件里各写一遍"
    );
    assert!(
        ruler.contains("说不出本地 Edge 缓存库在不在"),
        "说不出那一支要交 Err，让面板说得出为什么"
    );
    // 顺序也是判据的一半：`open_local()` 会建目录、`Connection::open` 会建库文件
    let total_body = body("pub fn get_edge_history_saved_total(");
    assert!(
        total_body.find("local_cache_present()?").unwrap()
            < total_body.find("open_local()").unwrap(),
        "先开库再问在不在 ⇒ 挂件每渲染一次就凭空建出一个空缓存库"
    );
}

/// 明文副本删不掉时必须点名，而且"本来就没有"不许被报成"有一份清不掉"。
///
/// 这条链自己的注释（`SweepReport` 那段）立的规矩是"删不动与没得删必须分开说"，
/// 当时只落了**启动清扫**那半边；正常路径每轮兜底都走这里，原先是三处 `let _ =`。
/// 而 `cleanup_stale_copies_once` 一个进程只跑一次、门槛又是一小时 ⇒ 此刻删不动的
/// 这份明文浏览记录，在本次运行里没有任何机制会再碰它 —— 日志还一个字没有。
#[test]
fn an_undeletable_plaintext_copy_is_named_not_swallowed() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_temp_stuck");
    let temp = app.path().join("snap_stuck.db");
    let side = crate::data_location::with_suffix(&temp, "-wal");
    std::fs::write(&temp, b"plaintext browsing history").unwrap();
    std::fs::write(&side, b"wal").unwrap();

    // 正向腿：返回值不是摆设 —— 两份都删得动时清单是空的，且 sidecar 一起带走
    let stuck = remove_temp_copy(&temp);
    assert!(stuck.is_empty(), "两份都该删动，实得 {stuck:?}");
    assert!(
        !temp.exists() && !side.exists(),
        "清理必须把 sidecar 一起带走"
    );

    // 文件已经不在了 ⇒ 那是"没得删"，不许报成"有一份清不掉"（假警）
    let stuck = remove_temp_copy(&temp);
    assert!(stuck.is_empty(), "NotFound 不是删不动: {stuck:?}");

    // 真删不动：只放行读的句柄握着它（std 默认连 FILE_SHARE_DELETE 也共享 ⇒
    // 必须显式 share_mode(1)，那才是杀软实时扫描/另一个实例握着它的形态）
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::write(&temp, b"plaintext browsing history").unwrap();
        let blocker = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&temp)
            .expect("夹具：只放行读的句柄要能开起来");
        let (stuck, logs) = crate::logger::capture_logs(|| discard_temp_copy(&temp));
        assert_eq!(stuck.len(), 1, "主文件删不动要点名一份，实得 {stuck:?}");
        assert!(
            stuck[0].contains(&temp.display().to_string()),
            "要说清是哪一份留在临时目录里: {stuck:?}"
        );
        assert!(
            logs.iter()
                .any(|l| l.contains("删不掉") && l.contains("明文")),
            "收尾这一步也要出声，否则这份隐私留到下次启动都没人知道: {logs:?}"
        );
        drop(blocker);
    }
}

/// 启动清扫那一支（旧版数据目录里的副本）也要走同一把"删不动要说"的尺子。
///
/// `cleanup_stale_copies_once` 一个进程只跑一次：裸 `remove_file` 吞掉的失败，
/// 在本次运行里再没有任何出口。这条钉的是"别回到 `let _ =`"。
#[test]
fn the_legacy_copy_cleanup_uses_the_reporting_remover() {
    // O1.2：清扫函数已抽到 `temp_copy.rs`（该文件没有测试模块，整份都是生产段）。
    let src = include_str!("temp_copy.rs").replace("\r\n", "\n");
    let prod = &src[..];
    let start = prod
        .find("fn cleanup_stale_copies_once")
        .expect("cleanup_stale_copies_once 不见了");
    let body = &prod[start..];
    assert!(
        body.contains("remove_temp_copy(&legacy)"),
        "旧版副本的删除必须走带回报的 remove_temp_copy，否则删不动就无声无息"
    );
    assert!(
        !body.contains("remove_file(&legacy)"),
        "裸 remove_file 会把「删不动」折成「没这回事」"
    );
}

/// 缺 WAL 的副本不许拿去查：补档历史日会把偏小的数永久写进本地缓存。
///
/// 夹具：第一次查询返回 `None` 强制走复制兜底；源侧放一个 `-wal`，目标 `-wal`
/// 用目录占住让复制必失败。旧写法吞掉失败后照查主库（2 行）⇒ 返回 `Some(2)`；
/// 现在必须返回 `None`（这一轮没拿到可信快照，下一轮再试）。
#[test]
fn a_snapshot_without_its_wal_is_not_used() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_no_wal_snapshot");
    let _fx = write_edge_fixture("no_wal", &[1, 2]);
    let src = edge_history_path();
    std::fs::write(crate::data_location::with_suffix(&src, "-wal"), b"tail").unwrap();

    let temp = app.path().join("snap.db");
    let bad_wal = crate::data_location::with_suffix(&temp, "-wal");
    std::fs::create_dir_all(&bad_wal).unwrap();
    *TEMP_COPY_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(temp.clone());
    let _copy = TempCopyFixture;

    let first = std::cell::Cell::new(true);
    let got = with_edge_snapshot(|conn| {
        if first.replace(false) {
            return None;
        }
        conn.query_row("SELECT COUNT(*) FROM urls", [], |r| r.get::<_, i64>(0))
            .ok()
    });
    assert!(
        matches!(got, Snapshot::Unreadable(_)),
        "缺 WAL 的副本被拿去查了；补档历史日会把数永久写小。实得 {got:?}"
    );
    let _ = std::fs::remove_dir_all(&bad_wal);
}

/// 相邻两天的区间必须严丝合缝地拼起来：既不重叠也不留空洞。
///
/// 注：这条不变量在 UTC+8（本机）拿新旧实现都验不出差别 —— 旧实现是
/// "本日零点 + 24 小时"，只有真实日长不等于 24 小时的那天（有夏令时的地区）
/// 才会错开。写成断言是为了让它在有 DST 的机器上真的把关，而不是装成已复现。
#[test]
fn day_windows_tile_exactly() {
    let today = Local::now().date_naive();
    for offset in 0..400 {
        let d = today - chrono::Days::new(offset);
        let Some(next) = d.succ_opt() else { continue };
        let (_, end) = chrome_day_range(d).unwrap();
        let (next_start, _) = chrome_day_range(next).unwrap();
        assert_eq!(end, next_start, "{d} 的右端点应等于次日的左端点");
        let (start, _) = chrome_day_range(d).unwrap();
        assert!(start < end, "{d} 的窗口不该为空或反向");
    }
}

/// **一轮刷新只走一份快照**：今日数、总数、以及 29 天补档全部在同一次
/// `with_edge_snapshot` 里查完，且在函数返回时就已写进本地库。
///
/// 旧实现是 `spawn` 一个游离线程、对每个缺失日各调一次 `query_edge_history_count`，
/// 也就是最坏 30 轮"300ms busy 等待 + 3 份 ≤100MB 整文件复制"，还不受
/// `REFRESH_SLOT` 跟踪。把这条注回旧形状，本用例的 `== 1` 立刻变 `== 2`。
#[test]
fn one_refresh_backfills_every_missing_day_in_a_single_snapshot() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_backfill");
    let today = Local::now().date_naive();
    let y = today - chrono::Days::new(1);
    let two = today - chrono::Days::new(2);
    // 本地库只有 `two` 这一天 → 补档还剩 29 天（今天由主路写）
    save_edge_history_count(two, 7).unwrap();
    let rows = [
        chrome_start_of(today),
        chrome_start_of(today) + 500_000,
        chrome_start_of(y) + 3_000_000,
        chrome_start_of(two) + 3_000_000,
    ];
    let _fx = write_edge_fixture("backfill", &rows);

    SNAPSHOT_ROUNDS.store(0, std::sync::atomic::Ordering::Relaxed);
    let (res, today_count, total) = update_today_edge_history();
    let rounds = SNAPSHOT_ROUNDS.load(std::sync::atomic::Ordering::Relaxed);

    assert!(res.is_ok(), "夹具可读，刷新不该失败");
    assert_eq!((today_count, total), (2, 4));
    assert_eq!(rounds, 1, "今日数+总数+29 天补档必须共用一轮快照");
    // 同步补齐：函数返回时就该已经落库，不是"回头某个时刻出现"
    assert_eq!(saved(y), Some(1), "缺失日应在本次调用内补齐");
    assert_eq!(saved(today), Some(2));
    assert_eq!(
        saved(two),
        Some(7),
        "这一行是刚刚写下的（`updated_at` 已在该日之后）→ 已盖完，不该重查"
    );
    // 再刷新一次：没有缺失日了就完全不必再动补档查询
    assert!(update_today_edge_history().0.is_ok());
    assert_eq!(
        SNAPSHOT_ROUNDS.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "补齐过后第二次刷新仍是一轮快照"
    );
}

/// 读到了数、一条也没落库时，本轮刷新不许报成功。
///
/// 旧形状：ok 位只由**读侧**那一趟查询决定，`save_edge_history_count` /
/// `save_edge_history_meta` 里的失败全被吞（`Err(_) => return`、`let _ =`）。
/// 于是本地缓存库打不开时（被第二个实例锁住、同步盘占用、`data_dir` 不可写）
/// `refresh_state()` 仍是 `ok`，插件却按 `get_edge_history_saved_*` 读到 None、
/// 把「今日记录数 / 总记录数」画成 "—" —— "刷新成功、数据为空"与"真的没数据"
/// 在界面上长成同一个样子（B15 同族）。
/// 注回旧写法（ok 位不看落盘结果）时，前两条断言里红在 `assert!(!ok)`。
/// 第三条是另一场改的口径：那个夹具把缓存库的位置占成了目录，读侧现在要交回
/// 「问不出来＋原因」，不再冒充"今天没刷过"。
#[test]
fn a_refresh_that_cannot_persist_does_not_report_ok() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_unwritable");
    // 用目录占住本地缓存库的位置：`Connection::open` 必失败，一条也写不进去
    std::fs::create_dir_all(edge_db_path()).unwrap();
    let today = Local::now().date_naive();
    let _fx = write_edge_fixture("unwritable", &[chrome_start_of(today)]);

    let (res, today_count, total) = update_today_edge_history();
    assert_eq!(
        (today_count, total),
        (1, 1),
        "Edge 库可读，数值该照原样交回调用方（别降级成 0）"
    );
    assert_eq!(
        res,
        Err(RefreshFail::Write),
        "Edge 读到了、一条也没落库：本轮该算「写不进」，不是「读不到」——\
         挂件照后一句提示就会让用户去关 Edge"
    );
    assert!(
        get_edge_history_saved_today().is_err(),
        "缓存库的位置被目录占住 ⇒ 这一问问不出来，不许折成「今天没刷过」"
    );

    // 界面读的是状态位：那一轮既不该留在 ok，也不该被说成"Edge 读不到"
    reset_slot();
    let gen = claim_round(std::time::Instant::now()).expect("空槽位该能占用");
    finish_round(gen, res);
    assert_eq!(
        refresh_state(),
        "write_fail",
        "没落库的那一轮不该把界面留在 ok，也不该混进「Edge 被占用」"
    );
}

/// 直接按指定 `updated_at` 写一行本地缓存。
/// `save_edge_history_count` 只会写"此刻"，而这几条用例要模拟的正是
/// "这一行是当天还没过完时写下的"，只能绕过它自己插。
fn seed_saved_row(day: NaiveDate, count: i64, updated_at: i64) {
    let conn = open_local().expect("本地缓存库应能打开");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS edge_history (
            date TEXT PRIMARY KEY,
            count INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO edge_history (date, count, updated_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![day.format("%Y-%m-%d").to_string(), count, updated_at],
    )
    .unwrap();
}

/// 昨天那一行是"昨天还没过完"时留下的 → 它只盖到当天最后一次刷新，
/// 剩下的几个小时永久丢失。旧判据只问"有没有行"，于是那一天**永远**不再重查：
/// 早上刷一次，那一天的趋势值就永远停在半天。
///
/// 两个方向都要钉住：
/// ① 还没盖完的日子要重查（`y`：2 → 3，深夜那条被捞回来）；
/// ② 已经盖完的日子不许重查（`d2`：存着 42、真实只有 1，重查会把它打回 1）。
/// 注回旧判据（行存在即完整）会红在 ①。
#[test]
fn a_day_saved_before_it_ended_is_requeried_once() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_stale_day");
    let today = Local::now().date_naive();
    let y = today - chrono::Days::new(1);
    let d2 = today - chrono::Days::new(2);
    let hour = 3_600 * 1_000_000; // Chrome 时间戳是微秒
    let _fx = write_edge_fixture(
        "staleday",
        &[
            chrome_start_of(y) + 8 * hour, // 上午两条：旧行已经算进去了
            chrome_start_of(y) + 9 * hour,
            chrome_start_of(y) + 23 * hour, // 深夜这条：旧行没算到
            chrome_start_of(d2) + 12 * hour,
            chrome_start_of(today) + hour,
        ],
    );
    let y_end = local_midnight(y.succ_opt().unwrap()).unwrap().timestamp();
    // 昨天：当天 23:00 写的 → 该日还没盖完
    seed_saved_row(y, 2, y_end - 3_600);
    // 前天：昨天凌晨写的 → 已经盖完（真实值只有 1，重查就会把 42 打回去）
    seed_saved_row(d2, 42, y_end + 3_600);

    let (res, today_count, total) = update_today_edge_history();
    assert!(res.is_ok(), "夹具可读，刷新不该失败");
    assert_eq!((today_count, total), (1, 5));
    assert_eq!(saved(y), Some(3), "深夜那条必须被捞回来");
    assert_eq!(saved(d2), Some(42), "已盖完的日子不该被重查改写");

    // 重查过一次就算盖完了：下一轮不该再回头动它
    assert!(update_today_edge_history().0.is_ok());
    assert_eq!(saved(y), Some(3), "每个历史日只该被重查一次");
    assert_eq!(saved(d2), Some(42));
}

/// `sqlite_master` 的取行：读过但没有那一行才是「没这张表」；行读不出来是另一个答案。
///
/// 旧写法 `.flatten().next().is_some()` 把坏行折成 `false`，与函数自己的文档
/// （`Err` = 这份库读不动）相反：补档判据会因此把每一天都当成"库里没有"，
/// 界面看着一直在刷新，而日志里一个字都没有。
#[test]
fn an_undecodable_table_list_row_is_not_absence() {
    let hit: Vec<rusqlite::Result<i64>> = vec![Ok(1)];
    assert!(table_presence_from_rows(hit.into_iter()).unwrap());

    let empty: Vec<rusqlite::Result<i64>> = Vec::new();
    assert!(
        !table_presence_from_rows(empty.into_iter()).unwrap(),
        "读过、没有这一行 ⇒ 才是「没这张表」"
    );

    let bad: Vec<rusqlite::Result<i64>> = vec![Err(rusqlite::Error::InvalidQuery)];
    let why =
        table_presence_from_rows(bad.into_iter()).expect_err("坏行必须交 Err，不能折成「没有表」");
    assert!(why.contains("读取表清单失败"), "{why}");
}

/// 崩溃/被杀留在 `%TEMP%` 的副本是**明文浏览记录**，必须能被扫掉；
/// 但正在使用的副本只有几秒大，绝不能被误删。
#[test]
fn stale_temp_copies_are_swept_but_recent_ones_survive() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_sweep");
    // 扫自己的临时子目录：不碰系统 %TEMP%，也不会留东西
    let dir = app.path().join("sweep");
    std::fs::create_dir_all(&dir).unwrap();
    let mk = |name: &str, age: std::time::Duration| {
        let p = dir.join(name);
        std::fs::write(&p, b"plaintext browsing history").unwrap();
        let old = std::time::SystemTime::now() - age;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("为了改 mtime 需要写权限")
            .set_modified(old)
            .expect("set_modified 应可用（Rust 1.75+）");
        p
    };
    let stale_db = mk(
        "focusflow_edge_11111_222222.db",
        std::time::Duration::from_secs(7200),
    );
    let stale_wal = mk(
        "focusflow_edge_11111_222222.db-wal",
        std::time::Duration::from_secs(7200),
    );
    let fresh = mk(
        "focusflow_edge_99999_000000.db",
        std::time::Duration::from_secs(5),
    );
    // 同名不同前缀的文件不该被牵连
    let other = mk("focusflow_other_1.db", std::time::Duration::from_secs(7200));

    let removed = sweep_stale_temp_copies_in(&dir, STALE_TEMP_COPY_AGE);
    assert_eq!(removed.removed, 2, "只该删掉那两份超龄的 Edge 副本");
    assert!(
        removed.stuck.is_empty() && removed.unreadable.is_none() && removed.entry_gaps.is_empty(),
        "这条走的是最顺的那一支，另外几种结局不该同时出现: {removed:?}"
    );
    assert!(
        !stale_db.exists() && !stale_wal.exists(),
        "超龄副本要真删掉"
    );
    assert!(fresh.exists(), "几秒大的副本可能正被另一个实例用着");
    assert!(other.exists(), "前缀不匹配的文件不该被动");
}

/// 「目录读不出来」「里面没得清」「有一份清不动」三件事不许共用一个 0。
///
/// 这条清扫管的是异常退出留在临时目录的**明文浏览记录**：原先只回一个 `usize`
/// 且调用方只在 `> 0` 时说话，于是"读不动/删不动"这两种真结局与"本来就没有"
/// 同形，那份隐私数据可以一直留着而日志一个字都没有。
#[test]
fn the_sweep_tells_an_unreadable_dir_apart_from_an_undeletable_copy() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_sweep_kinds");

    // ① 目录读不出来：把这个位置做成**普通文件**（read_dir 对文件必然报错）
    let blocked = app.path().join("blocked");
    std::fs::write(&blocked, b"x").unwrap();
    let r = sweep_stale_temp_copies_in(&blocked, STALE_TEMP_COPY_AGE);
    assert_eq!(r.removed, 0, "读不出来时不该声称清掉了什么");
    assert!(
        r.unreadable.is_some(),
        "「目录读不出来」必须单独交出去，不许折成「里面没有超龄副本」: {r:?}"
    );
    assert!(
        r.stuck.is_empty(),
        "连目录都没读到，谈不上某一份删不动: {r:?}"
    );

    // ② 超龄却删不动：用一个只放行读的句柄握着它。std 默认连 FILE_SHARE_DELETE
    //    也共享了 ⇒ 必须显式 share_mode(1)，那才是杀软实时扫描/另一个实例握着它的形态。
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = app.path().join("sweep2");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("focusflow_edge_55555_666666.db");
        std::fs::write(&p, b"plaintext browsing history").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
            .unwrap();
        let blocker = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&p)
            .expect("夹具：只放行读的句柄要能开起来");
        let r = sweep_stale_temp_copies_in(&dir, STALE_TEMP_COPY_AGE);
        assert_eq!(r.removed, 0, "夹具前提：这一份删不动");
        assert_eq!(
            r.stuck.len(),
            1,
            "「有一份清不动」要点名到那一份，不能静默地报 0: {r:?}"
        );
        assert!(
            r.unreadable.is_none(),
            "目录是读得到的，两种原因不许混着说: {r:?}"
        );
        drop(blocker);
    }
}

/// 把槽位置成「有一轮在 `start` 这一时刻进入 RUNNING」，返回那一轮的世代号。
/// 每次改槽位都推进世代号，这样上一轮遗留的后台线程（`plugins_test` 真的会
/// 点一次 refresh）也就没法反过来改写测试中的状态。
///
/// 时刻一律"从此刻往前起算、再往后加"，不做 `Instant::now() - 3 分钟`：
/// `Instant` 是单调时钟（Windows 上是开机以来的计数），刚开机的机器上往回减会下溢。
fn fake_running_round(start: std::time::Instant) -> u64 {
    let mut slot = lock_slot();
    slot.state = ST_RUNNING;
    slot.started_at = Some(start);
    slot.gen += 1;
    slot.gen
}

fn reset_slot() {
    let mut slot = lock_slot();
    slot.state = ST_IDLE;
    slot.started_at = None;
    slot.gen += 1;
}

/// 卡死判定的时长只能由**两个单调时刻相减**得出，墙上时钟不参与。
///
/// 旧实现取 `Utc::now().timestamp_millis()`：对表/休眠回来同步时钟时，前跳会把一
/// 个**正在正常跑**的轮次算成"已经跑了 2 分钟"而去接管 → 两个线程各复制一份
/// 100MB；后跳则让 `now - started` 饱和成 0，按钮卡在「正在后台读取」几小时。
/// 这条把四个边界钉死：差 1 毫秒不算、恰好到阈值算、`now` 早于本轮起点（回拨在
/// 旧表示里造出的形状）不算也不下溢、没有起点不算。
/// 想退回墙上时钟 —— `is_wedged` 收的是 `Instant`，改回去就编译不过去。
#[test]
fn wedge_verdict_is_pure_monotonic_elapsed() {
    let _lock = crate::paths::test_app_dir_lock();
    let base = std::time::Instant::now();
    let slot = RefreshSlot {
        state: ST_RUNNING,
        gen: 7,
        started_at: Some(base),
    };
    assert!(
        !is_wedged(
            &slot,
            base + RUNNING_STALE - std::time::Duration::from_millis(1)
        ),
        "差 1 毫秒到阈值仍算正常在跑"
    );
    assert!(is_wedged(&slot, base + RUNNING_STALE), "恰好到阈值才算卡死");
    assert!(!is_wedged(&slot, base), "刚起头就查，不该算卡死");
    let rolled_back = RefreshSlot {
        state: ST_RUNNING,
        gen: 7,
        // 本轮起点"在未来"：正是时钟后跳时旧实现看到的形状
        started_at: Some(base + std::time::Duration::from_secs(3600)),
    };
    assert!(
        !is_wedged(&rolled_back, base),
        "拿到的 now 比本轮起点还早时该饱和成 0，既不下溢也不误判成卡死"
    );
    assert!(
        !is_wedged(
            &RefreshSlot {
                state: ST_RUNNING,
                gen: 7,
                started_at: None,
            },
            base + RUNNING_STALE * 2
        ),
        "没有起点就没有'拖过头'的依据"
    );
}

/// 线程卡死（例如回不来地卡在 `fs::copy`）后，刷新按钮不该死到重启为止。
#[test]
fn wedged_refresh_self_heals_so_the_button_stays_usable() {
    let _lock = crate::paths::test_app_dir_lock();
    let base = std::time::Instant::now();
    fake_running_round(base);
    assert_eq!(
        refresh_state_at(base + RUNNING_STALE + std::time::Duration::from_secs(60)),
        "fail",
        "越过阈值的 running 必须自愈，否则面板永远显示「正在后台读取」"
    );
    assert!(
        claim_round(base + RUNNING_STALE + std::time::Duration::from_secs(61)).is_some(),
        "自愈之后下一次点击要真能启动新一轮"
    );
    reset_slot();
}

/// 阈值内是"正常在跑"，不能拒绝第二次点击之外的接管，也不能放行第二轮并发。
#[test]
fn live_round_is_not_stolen_but_a_wedged_one_is() {
    let _lock = crate::paths::test_app_dir_lock();
    let base = std::time::Instant::now();
    fake_running_round(base);
    assert_eq!(
        refresh_state_at(base + std::time::Duration::from_secs(1)),
        "running",
        "才跑 1 秒不该被判成卡死"
    );
    assert!(
        claim_round(base + std::time::Duration::from_secs(2)).is_none(),
        "上一轮还在正常跑时再起一轮 = 两个线程各复制 100MB"
    );

    fake_running_round(base);
    assert!(
        claim_round(base + RUNNING_STALE + std::time::Duration::from_millis(1)).is_some(),
        "超过阈值就该接管，而不是到重启前都点不动"
    );
    reset_slot();
}

/// 线程根本没起来（OS 线程配额、内存不足）时：结局必须是 `ThreadFailed(原因)` 而不是
/// `Busy`（没有任何轮次在跑），槽位必须回滚为 idle，紧接着再点一次还能再进入 claim。
/// 真去把线程配额耗光不现实，所以把「起线程」这一步替换成必然失败的闭包。
#[test]
fn a_thread_that_cannot_start_releases_the_slot_and_is_not_busy() {
    let _lock = crate::paths::test_app_dir_lock();
    reset_slot();
    let base = std::time::Instant::now();
    let out = spawn_update_with(base, |_job| {
        Err(std::io::Error::other("cannot create thread"))
    });
    assert_eq!(
        out,
        RefreshStart::ThreadFailed("cannot create thread".to_string()),
        "起线程失败要和「上一轮还在跑」分开报"
    );
    assert_eq!(
        refresh_state_at(base),
        "idle",
        "线程没起来要回滚槽位，不能留在 running 让用户永远等一个不存在的轮次"
    );
    assert!(
        claim_round(base).is_some(),
        "回滚后紧接着再点一次必须能占到位"
    );
    reset_slot();

    // 反向腿：真有一轮在正常跑时，再点一次必须仍是 Busy（不排队、不放大复制开销）。
    fake_running_round(base);
    let busy = spawn_update_with(base + std::time::Duration::from_secs(1), |_job| Ok(()));
    assert_eq!(busy, RefreshStart::Busy);
    assert_eq!(
        refresh_state_at(base + std::time::Duration::from_secs(1)),
        "running"
    );
    reset_slot();
}

/// 被接管的那一轮之后就算真的回来，也不许改写新一轮的状态。
#[test]
fn superseded_round_cannot_write_back_its_result() {
    let _lock = crate::paths::test_app_dir_lock();
    let base = std::time::Instant::now();
    let zombie = fake_running_round(base);
    let live = claim_round(base + RUNNING_STALE + std::time::Duration::from_millis(1))
        .expect("接管应成功");
    assert_ne!(zombie, live);
    finish_round(zombie, Ok(()));
    assert_eq!(
        refresh_state_at(base + RUNNING_STALE + std::time::Duration::from_secs(1)),
        "running",
        "僵尸线程回来不该把新一轮标成已完成"
    );
    finish_round(live, Ok(()));
    assert_eq!(refresh_state_at(base + RUNNING_STALE * 2), "ok");
    reset_slot();
}

/// 两种失败在状态通道上必须是两个值。
///
/// 挂件那句提示完全按这个串分：折成一个 `fail` 时，"Edge 读到了但本程序的
/// `data/` 写不进"会被说成"Edge 被占用，请稍后重试" —— 用户于是反复去关 Edge，
/// 而真正要处理的是目录权限/同步盘占位。Rust 侧日志本来就分得开，
/// 丢在 API 边界上等于没分。
#[test]
fn the_two_edge_failures_are_told_apart_in_the_state_channel() {
    let _lock = crate::paths::test_app_dir_lock();
    let base = std::time::Instant::now();

    let gen = claim_round(base).expect("这一轮该被接下");
    finish_round(gen, Err(RefreshFail::Read));
    assert_eq!(
        refresh_state_at(base),
        "fail",
        "Edge 读不到才是那句「请稍后重试」"
    );
    reset_slot();

    let gen = claim_round(base).expect("这一轮该被接下");
    finish_round(gen, Err(RefreshFail::Write));
    assert_eq!(
        refresh_state_at(base),
        "write_fail",
        "读到了但没落库得是另一个值，否则挂件给的建议是错的"
    );
    reset_slot();
}

/// 页面契约：四种状态各说一句，少一条的症状只是"面板上什么都不说"。
///
/// P5 之后这句话的落点是 panels/edge.rs（原先在随包 .lua 里）。顺带钉住
/// `write_fail` 那一支不许叫用户去关 Edge，`no_source` 也不许复用 `fail` 的话术。
#[test]
fn the_bundled_widget_has_a_line_for_each_failing_state() {
    let src = include_str!("../panels/edge.rs").replace("\r\n", "\n");
    for state in ["running", "fail", "write_fail", "no_source"] {
        let needle = format!("\"{state}\" => Some(");
        assert!(
            src.contains(&needle),
            "页面没有处理 `edge_refresh_state` 交出的 {state}：{needle}"
        );
    }
    let at = src
        .find("\"write_fail\" => Some(")
        .expect("上面已经确认有了");
    let rest = &src[at..];
    let chunk = &rest[..rest.find("\"fail\" =>").unwrap_or(rest.len())];
    assert!(
        !chunk.contains("Edge 后台进程"),
        "写不进自己缓存那一支不该叫用户去关 Edge：{chunk}"
    );
    assert!(
        chunk.contains("写不进去"),
        "要把问题指到本程序的统计目录上：{chunk}"
    );

    // no_source 那一支不许复用 fail 的话术：路径是写死的 User Data\Default，
    // 没装 Edge / 别的 Profile / 便携版都会走到这里，而"关掉 Edge 再试"对它们没用。
    let ns_at = src
        .find("\"no_source\" => Some(")
        .expect("页面没有 no_source 这一支");
    let ns_rest = &src[ns_at..];
    let ns_chunk = &ns_rest[..ns_rest.find("};").expect("这一支没有收尾")];
    assert!(
        !ns_chunk.contains("请稍后重试") && !ns_chunk.contains("Edge 后台进程"),
        "没找到库那一支不该叫用户去关 Edge、再试一次: {ns_chunk}"
    );
    assert!(
        ns_chunk.contains("Profile"),
        "要说清这是路径／Profile 的事: {ns_chunk}"
    );
}

/// 「没找到 Edge 的历史库」与「找到了但读不动」必须是两种结局。
///
/// 原先 `with_edge_snapshot` 回 `Option`：那条 `if !path.exists() { return None }`
/// 连一行日志都不写，而调用方把两种 None 并成一句「被占用或不可读…请稍后重试」。
/// 于是没装 Edge、用的是 `Profile 1`、或便携版把数据放在别处的机器上，
/// 用户被反复支去关浏览器，日志里却始终一个字没有。
#[test]
fn a_missing_edge_history_is_not_reported_as_a_locked_one() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_no_source");

    // —— 确认没有 ⇒ Absent，且要点名路径、出声 ——
    let missing = paths::data_dir().join("this_edge_history_is_not_there.db");
    *EDGE_PATH_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(missing.clone());
    let _fx = EdgeFixture;
    let (outcome, logs) = crate::logger::capture_logs(|| {
        with_edge_snapshot(|conn| {
            conn.query_row("SELECT COUNT(*) FROM urls", [], |r| r.get::<_, i64>(0))
                .ok()
        })
    });
    let Snapshot::Absent(shown) = outcome else {
        panic!("文件本来不存在必须归 Absent，实得 {outcome:?}");
    };
    assert!(
        shown.contains("this_edge_history_is_not_there"),
        "要说清去找哪个路径没找到: {shown}"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("没找到") && !l.contains("占用")),
        "这一条要出声，而且不许顺口说成被占用: {logs:?}"
    );

    // 面板拿到的状态也得分开：挂件那句"去关 Edge"来自 fail
    let (res, today, total) = update_today_edge_history();
    assert_eq!(
        res,
        Err(RefreshFail::NoSource),
        "没找到库不是 Read 失败，挂件那句建议对它是错的"
    );
    assert_eq!((today, total), (0, 0), "什么都没读到时就该交回 0");
    // 状态串是挂件唯一能分开的东西：`update_today_edge_history` 自己不动槽位
    // （那是线程收尾时 `finish_round` 的事），所以这一条要按同样的顺序走一遍。
    let gen = fake_running_round(std::time::Instant::now());
    finish_round(gen, res);
    assert_eq!(
        refresh_state(),
        "no_source",
        "没找到库要和\"被占用\"分成两个状态串，否则挂件那句还是同一句话"
    );

    // 对照腿：Edge 库真在、能读 ⇒ 仍走 Value（别把这条修成见谁都报 no_source）
    let _fx2 = write_edge_fixture("present", &[chrome_start_of(Local::now().date_naive())]);
    let got = with_edge_snapshot(|conn| {
        conn.query_row("SELECT COUNT(*) FROM urls", [], |r| r.get::<_, i64>(0))
            .ok()
    });
    assert!(
        matches!(got, Snapshot::Value(1)),
        "读得到时必须照常交回数值，实得 {got:?}"
    );
}

/// 「今日记录数」按日期查表。
///
/// 老实现读 meta 里那个"上次刷新时算作今天"的值：应用通宵开着时它不会跨零点
/// 更新，第二天早上就会把昨天的数当成今天显示。
#[test]
fn saved_today_is_date_keyed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_saved");
    let today = Local::now().date_naive();
    let yesterday = today - chrono::Days::new(1);

    assert_eq!(
        get_edge_history_saved_today().unwrap(),
        None,
        "从未刷新过不该有值"
    );
    assert!(
        !edge_db_path().exists(),
        "只是问一句「今天刷过没有」，不该把缓存库创建出来: {}",
        edge_db_path().display()
    );
    assert_eq!(
        get_edge_history_saved_total().unwrap(),
        None,
        "总数同一口径：确认没刷过是 `Ok(None)`，不是「问不出来」"
    );
    assert!(
        !edge_db_path().exists(),
        "总数那条原先连「在不在」都不问就 `open_local()` —— 挂件每渲染一次就凭空\
         建出一个空缓存库: {}",
        edge_db_path().display()
    );
    save_edge_history_count(yesterday, 111).unwrap();
    assert_eq!(
        get_edge_history_saved_today().unwrap(),
        None,
        "昨天的计数不该被当成今天"
    );
    save_edge_history_count(today, 42).unwrap();
    assert_eq!(get_edge_history_saved_today().unwrap(), Some(42));
    save_edge_history_meta("total", 900).unwrap();
    assert_eq!(get_edge_history_saved_total().unwrap(), Some(900));
}

/// 「缓存库此刻读不出来」与「这个功能还没刷过」是两种结局。
///
/// 旧形状把三种失败全折成同一个 `None`：`edge_db_path().exists()`（stat 自己失败读成
/// "没有"）、`open_local().ok()?`（库打不开读成"没刷过"）、`query_row(..).ok()`
/// （这一行查不动读成"没刷过"）。宿主再 `unwrap_or(0)`，挂件那句
/// `today and tostring(today) or "—"` ⇒ "你的缓存库读不动"被说成"你从没用过这个功能"。
/// 前者的下一步是让统计目录可写，后者的下一步是点「刷新数据」。
/// 「还没建这张表」仍归 `Ok(None)`（还没建 ≠ 坏了），与 `CategoryType` 同一把尺子。
#[test]
fn the_saved_number_channels_answer_in_three_states() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_saved_states");
    let today = Local::now().date_naive();
    // 把缓存库的位置占成目录：`metadata` 答"有"，`Connection::open` 必失败
    std::fs::create_dir_all(edge_db_path()).unwrap();

    let e = get_edge_history_saved_today().expect_err("位置被占住时不许回 Ok(None)");
    assert!(
        e.contains("打开本地 Edge 缓存库失败"),
        "要说清是哪一步问不出来: {e}"
    );
    assert!(
        get_edge_history_saved_total().is_err(),
        "总数那一条同理：打不开就是打不开"
    );

    // 撤掉占位 ⇒ 确认没有这个库，必须是 `Ok(None)`（别矫枉过正成见谁都报错）
    std::fs::remove_dir(edge_db_path()).unwrap();
    assert_eq!(
        get_edge_history_saved_today().unwrap(),
        None,
        "真没刷过时不许说「读不出来」"
    );
    assert_eq!(get_edge_history_saved_total().unwrap(), None);

    // 库建出来了但还没有 `edge_history` 这张表 = 还没刷过，不是读不动
    Connection::open(edge_db_path()).unwrap();
    assert_eq!(
        get_edge_history_saved_today().unwrap(),
        None,
        "还没这张表 ⇒ 确认没刷过"
    );
    // 有 `edge_history`、还没有 meta 那一格：总数也该是"没刷过"
    save_edge_history_count(today, 7).unwrap();
    assert_eq!(saved(today), Some(7));
    assert_eq!(
        get_edge_history_saved_total().unwrap(),
        None,
        "还没有 meta 这张表 = 总数没存过，不该报「读不出来」"
    );
}

/// 缓存里 total 那格写的不是数字时要点名，不许再折成"没刷过"。
///
/// 旧形状是 `.ok().and_then(|v| v.parse().ok())`：库里明明有一格、内容是坏的，
/// 也被读成"没这一格" ⇒ 挂件画 "—"。而这与"从没刷过"下一步相反 ——
/// 那种形状要清掉/重建本地缓存，点刷新只是白等。
#[test]
fn a_broken_total_cell_is_named_not_quietly_absent() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("edge_total_garbage");
    let today = Local::now().date_naive();
    save_edge_history_count(today, 1).unwrap();
    {
        // 脏值不走生产入口（生产只会写数字）：形状是上一版程序留下的或手工改过的库
        let conn = Connection::open(edge_db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('total', 'abc')",
            [],
        )
        .unwrap();
    }
    let e = get_edge_history_saved_total().expect_err("坏的那一格不能被读成「没刷过」");
    assert!(
        e.contains("不是数字") && e.contains("abc"),
        "要点名是哪一格写坏了: {e}"
    );
    // 对照腿：同一格写回数字 ⇒ 正常读出（别修成见谁都报错）
    save_edge_history_meta("total", 5).unwrap();
    assert_eq!(get_edge_history_saved_total().unwrap(), Some(5));
}

/// 「近 30 天」必须真的给满 30 天：库里没有的日子补 0。
///
/// 旧实现把 SQLite 里恰好存在的那几行原样交给面板 —— 标题写「近 30 天」、表格里
/// 只躺两三行，而且"这天没记录"和"这天没刷过"在界面上长得一模一样。
/// 另一头也不能编造：一次都没刷新过时必须是**空表**，否则插件会把"没刷过"
/// 显示成一整列 0（那正是这一场要连带修掉的"峰值恒 0"）。
#[test]
fn trend_zero_fills_missing_days_but_never_invents_history() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_zero_fill");
    let today = Local::now().date_naive();

    assert!(
        get_edge_history_counts(30).unwrap().is_empty(),
        "一次都没刷新过时不该编出一张 30 天的表"
    );

    // 窗口之外的另一头：晚于今天的行。写法用的是产品自己的入口 —— 真实成因就是
    // "刷新发生在那一刻的『今天』"（本机时钟先往前调过、随后调回来；或把 `data/`
    // 从时钟超前的机器上复制过来），测试改不了系统时钟，只能把那种行按同一条路径插进去。
    // 只夹下界时它会把"窗口内没行 = 从没刷过"这个哨兵顶开，面板就从 "—"
    // 变成一整列 0、峰值显示 0。
    save_edge_history_count(today + chrono::Days::new(5), 33).unwrap();
    assert_eq!(
        get_edge_history_counts(30),
        Ok(Vec::new()),
        "库里只有晚于今天的那一行时，仍然必须判成「这个窗口没刷过」"
    );

    save_edge_history_count(today, 7).unwrap();
    save_edge_history_count(today - chrono::Days::new(3), 4).unwrap();
    // 窗口之外的老日子：存在库里，但不该挤进这张 30 天的表
    save_edge_history_count(today - chrono::Days::new(400), 999).unwrap();

    let counts = get_edge_history_counts(30).unwrap();
    assert_eq!(counts.len(), 30, "标题写近 30 天就得给满 30 行");
    assert!(
        !counts.iter().any(|(_, c)| *c == 999),
        "400 天前那行不该被算进近 30 天"
    );
    assert!(
        !counts.iter().any(|(_, c)| *c == 33),
        "晚于今天那行不该挤进这张表，也不该改变任何一天的值"
    );
    let fmt = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
    assert_eq!(counts[0].0, fmt(today - chrono::Days::new(29)));
    assert_eq!(counts[29], (fmt(today), 7), "今天那行用存进去的值");
    assert_eq!(
        counts[26],
        (fmt(today - chrono::Days::new(3)), 4),
        "3 天前那行用存进去的值"
    );
    assert_eq!(
        counts.iter().filter(|(_, c)| *c == 0).count(),
        28,
        "缺的日子一律补 0"
    );
    for w in counts.windows(2) {
        let prev = NaiveDate::parse_from_str(&w[0].0, "%Y-%m-%d").expect("日期格式");
        let next = NaiveDate::parse_from_str(&w[1].0, "%Y-%m-%d").expect("日期格式");
        assert_eq!(
            next,
            prev.succ_opt().unwrap(),
            "必须逐日连续且升序：{:?}",
            w.iter().map(|e| e.0.as_str()).collect::<Vec<_>>()
        );
    }
}

/// A④ 之一（§十五 第 17 条）：本地缓存读不动与"一次都没刷过"必须是两种结果。
///
/// 旧写法两处 `return Vec::new()`（打开失败、查询失败）与"库里没有行"都回同一张
/// 空表，于是面板上的 "—" 有两种含义，与上一场修掉的"落盘失败仍报刷新成功"同族。
#[test]
fn unreadable_cache_is_not_reported_as_never_refreshed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_trend_readfail");

    // 读得到、库里就是没有行 —— 这才是"从没刷过"
    assert_eq!(
        get_edge_history_counts(30),
        Ok(Vec::new()),
        "一次都没刷新过应当是 Ok(空表)"
    );

    // 读不动：把本地缓存库的路径占成目录，open 必失败
    std::fs::create_dir_all(edge_db_path()).expect("占位目录应能建出来");
    let problem = get_edge_history_counts(30).expect_err("读不出内容不该被说成「没刷过」");
    assert!(
        problem.contains("打开本地缓存库失败"),
        "错误要说清是哪一步读不动: {problem}"
    );
}

/// 一行本身读不出（被外部改成别的类型）也不能当成"这天是 0 / 没刷过"：
/// 那会把"缓存坏了"重新折成一张正常的历史表。改前 `.flatten()` 会悄悄丢掉这一行。
#[test]
fn a_row_with_an_unreadable_value_is_not_zero_filled() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_bad_row");
    let today = Local::now().date_naive();
    save_edge_history_count(today, 7).unwrap();
    {
        let conn = Connection::open(edge_db_path()).expect("缓存库应能打开");
        conn.execute(
            "UPDATE edge_history SET count='not-a-number' WHERE date=?1",
            [today.format("%Y-%m-%d").to_string()],
        )
        .expect("SQLite 允许把文本落进 INTEGER 列");
    }
    let got = get_edge_history_counts(30);
    assert!(
        got.is_err(),
        "这一行读不出可信数值就必须报读不动，不能补成 0: {got:?}"
    );
}

/// 补档判据同理：读不出的 `updated_at` 不能被当成"这天还没刷过"，
/// 否则那一天会在每一轮刷新里被反复重补，而界面上看不出任何异常。
#[test]
fn a_row_with_an_unreadable_stamp_is_not_a_pending_day() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_bad_stamp");
    let today = Local::now().date_naive();
    save_edge_history_count(today, 7).unwrap();
    {
        let conn = Connection::open(edge_db_path()).expect("缓存库应能打开");
        conn.execute(
            "UPDATE edge_history SET updated_at='not-a-number' WHERE date=?1",
            [today.format("%Y-%m-%d").to_string()],
        )
        .expect("SQLite 允许把文本落进 INTEGER 列");
    }
    assert!(
        saved_rows_since(today - chrono::Days::new(29)).is_err(),
        "读不出补档判据时要报读不动，别把这一天重新挑出来补档"
    );
}

/// A④ 之二（§十五 第 18 条）：补档判据读不动时跳过本轮，而不是把整窗判成陈旧。
#[test]
fn unreadable_backfill_probe_skips_the_round_instead_of_refilling_every_day() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_stale_probe");
    let today = Local::now().date_naive();

    // 对照腿（改动前后都必须绿）：读得到但没有行时，29 个历史日全该补档
    assert_eq!(
        stale_days_before(today, 30).len(),
        29,
        "从没刷过时，窗口里每个历史日都该被挑出来补档"
    );

    // 读不动：把本地缓存库的路径占成目录，open 必失败。先删掉对照腿里
    // `open_local()` 已经创建出来的那个空库文件，否则同名占位建不出来。
    crate::db::connection::clear_aux_cache();
    std::fs::remove_file(edge_db_path()).ok();
    std::fs::create_dir_all(edge_db_path()).expect("占位目录应能建出来");
    assert!(
        stale_days_before(today, 30).is_empty(),
        "判据读不出来时本轮不该补档 —— 那要留给下一轮"
    );
}

/// 大小这道护栏只认问得出的数：**问不出大小按超大处理**，不折成 0 字节。
#[test]
fn an_unanswerable_size_skips_the_copy() {
    assert!(
        copy_should_skip(None).is_some(),
        "这道护栏防的就是复制超大库卡顿；问不出大小的那一刻最没把握，不能去做它禁止的事"
    );
    assert!(
        copy_should_skip(Some(EDGE_COPY_MAX_BYTES)).is_none(),
        "等于上限不算超"
    );
    assert!(copy_should_skip(Some(EDGE_COPY_MAX_BYTES + 1)).is_some());
    assert!(copy_should_skip(Some(0)).is_none(), "真的空文件不必跳");
    // 两句要念的话各自点名自己的原因，不许拿一句顶另一句
    let too_big = copy_should_skip(Some(300 * 1024 * 1024)).expect("300MB 该跳");
    assert!(
        too_big.contains("过大") && too_big.contains("300MB"),
        "该念出具体大小: {too_big}"
    );
    let unknown = copy_should_skip(None).expect("问不出也该跳");
    assert!(
        unknown.contains("问不出"),
        "原因要念的是问不出大小: {unknown}"
    );
}

/// 接线守卫：复制兜底那一支必须把"问不出"交给上面那把尺子，而不是自己折成 0。
///
/// 切片按本文件既有约定：切在 `mod tests {` 之前并先摘掉注释行 —— 我的 needle 就写在
/// 这个测试模里，不摘干净的话守卫会被自己那串字面量命中（永远绿）。
#[test]
fn the_copy_branch_asks_the_guard_instead_of_guessing_zero() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src
        .find("\n#[cfg(test)]\nmod tests;")
        .expect("测试模块的起点找不到了")];
    let flat: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("letsize=std::fs::metadata(&path).map(|m|m.len()).ok();"),
        "大小那一读又折回 unwrap_or(0) 了"
    );
    assert!(
        flat.contains("ifletSome(why)=copy_should_skip(size)"),
        "复制兜底那一支不再问这道护栏"
    );
    assert!(
        !flat.contains("size>EDGE_COPY_MAX_BYTES"),
        "旧的比较形状（把问不出当 0 字节那一条）回来了"
    );
}

/// `-wal` 的「在不在」必须是三态：stat 报错不许折成「没有」。
///
/// 修前 `try_snapshot_copy` 用 `Path::exists()` 判 sidecar —— 它对任何 stat 错误都回
/// false，于是缺 WAL 的副本照样被拿去查，偏小的历史日计数写进缓存后不再重查（永久少算）。
/// 同文件 `copy_should_skip` 已经把「问不出来 ≠ 小/没有」立成纪律，这里补上另一半。
#[test]
fn a_sidecar_that_cannot_be_stated_is_not_treated_as_absent() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("edge_sidecar_state");
    let missing = app.path().join("History-wal");
    assert_eq!(sidecar_state(&missing), Sidecar::Absent, "真的没有＝Absent");
    std::fs::write(&missing, b"wal").unwrap();
    assert_eq!(sidecar_state(&missing), Sidecar::Present, "在＝Present");
    // 文件名里带 Windows 非法字符：stat 会报错，而且不是 NotFound（不是「没有」）
    let uncallable = app.path().join("bad*name-wal");
    match sidecar_state(&uncallable) {
        Sidecar::Unreadable(why) => assert!(!why.is_empty(), "要带着原因"),
        other => panic!("stat 报错必须单独成一态，实得 {other:?}"),
    }
}

/// 本地缓存库是辅助库、在备份/导入范围内，`count`/`total` 都没有非负约束：
/// 手改、坏导入留下的负计数不许原样进趋势表，也不许把「今日 / 总记录数」
/// 显示成负数；峰值也按钳成 0 后的行来算。
#[test]
fn negative_cached_counts_read_as_zero_instead_of_being_shown() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("edge_negative_rows");
    let today = Local::now().date_naive();
    let yesterday = today - chrono::Days::new(1);
    let two_days_ago = today - chrono::Days::new(2);
    save_edge_history_count(today, 7).unwrap();
    save_edge_history_count(yesterday, 5).unwrap();
    // 写入口本身也不收负数（即便将来有调用方传进来）
    save_edge_history_count(two_days_ago, -50).unwrap();
    save_edge_history_meta("total", 5).unwrap();
    {
        let conn = Connection::open(edge_db_path()).expect("缓存库应能打开");
        conn.execute(
            "UPDATE edge_history SET count=-4 WHERE date=?1",
            [today.format("%Y-%m-%d").to_string()],
        )
        .unwrap();
        conn.execute(
            "UPDATE edge_history SET count=-9 WHERE date=?1",
            [yesterday.format("%Y-%m-%d").to_string()],
        )
        .unwrap();
        conn.execute("UPDATE meta SET value='-12' WHERE key='total'", [])
            .unwrap();
    }

    assert_eq!(
        get_edge_history_saved_today().unwrap(),
        Some(0),
        "负的今日计数只当 0，不许显示成 -4"
    );
    assert_eq!(
        get_edge_history_saved_total().unwrap(),
        Some(0),
        "负的总记录数只当 0，不许显示成 -12"
    );
    let counts = get_edge_history_counts(30).unwrap();
    assert_eq!(counts.len(), 30);
    assert!(
        counts.iter().all(|(_, c)| *c >= 0),
        "负计数行不许原样进趋势表: {counts:?}"
    );
    let fmt = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
    assert_eq!(counts[29], (fmt(today), 0));
    assert_eq!(counts[28], (fmt(yesterday), 0));
    assert_eq!(counts[27], (fmt(two_days_ago), 0), "写入口也要把负数钳成 0");
}
