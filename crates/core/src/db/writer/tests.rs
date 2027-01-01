use super::*;
use std::sync::atomic::Ordering;

/// 测试用的“今天正午”时间戳。
///
/// 直接用 `now_ts()` 再加偏移的用例，在午夜前几分钟会跨天（2026-12-08 23:58 实测
/// `now+205` 就翻页了）：活跃时长按午夜切两段、今日计数只算今天那一截，断言按今日
/// 聚合必然红。正午离两侧边界都有 12 小时，这些用例就与运行时刻无关了。
fn today_noon_ts() -> i64 {
    queries::day_key_of_ts(queries::now_ts()) * 86_400 - queries::local_utc_offset_seconds()
        + 12 * 3600
}

/// 年份库打不开时，错误里必须留下**原因**而不是光一句"无可用连接"。
///
/// 回归：`ensure_connection` 原先用 `if let Ok(..)` / `.is_ok()` 把 `open_rw` 与
/// `ensure_schema` 的错误整个丢掉，`flush_partition` 只能报"无可用连接"，
/// `flush_pending` 打进日志的就是那五个字 —— 目录里放的是占位文件、路径不存在、
/// 还是库结构建不起来，全都看不出来（B14-1 吞线程失败同族）。
/// 「今日那两个数」这条 SQL 在生产代码里只许出现一次。
///
/// `today_landed_totals` 的注释明写"只许有一份"，而 `start()` 里曾各抄一遍
/// （两条 SQL、两次 `open_ro`、两次 `Local::now()`）：第二半读不到时按键锚住了、
/// 活跃＝0，而这两个缓存之后只往上加 ⇒ 一整天说不清；跨午夜启动时两半读的还不是
/// 同一天。守卫按字面数出现次数——再抄一份（哪怕只是改了空格写法）当场红。
#[test]
fn the_today_totals_sql_has_exactly_one_copy() {
    // 行尾先归一。这台机器 `core.autocrlf=true` ⇒ **干净检出的工作树是 CRLF**，
    // 而下面的针脚跨行（`#[cfg(test)]\nmod tests`）：不归一的话，一份刚检出的树会以
    // "测试模块的起点找不到了"红掉，代码其实好好的。本场就是这么红的 —— 我自己一次
    // `git stash` 往返把文件 checkout 成 CRLF，两条守卫立刻红，**在干净 HEAD 上同样红**
    // （那就是"与改动无关"的现量证据）。
    // O1.2：`today_landed_totals` 等恢复函数已抽到 `recovery.rs`，生产段拼起来扫。
    let mut src = include_str!("mod.rs").replace("\r\n", "\n");
    src.truncate(
        src.find("#[cfg(test)]\nmod tests")
            .expect("测试模块的起点找不到了"),
    );
    src.push_str(&include_str!("recovery.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    for needle in [
        "COALESCE(SUM({count}), 0)",
        "COALESCE(SUM({seconds}), 0)",
        "FROM daily_counts WHERE date_key",
        "count = queries::POSITIVE_COUNT",
        "seconds = queries::POSITIVE_SECONDS",
    ] {
        assert_eq!(
            prod.matches(needle).count(),
            1,
            "「今日那两个数」的片段 {needle:?} 在生产代码里不是恰好一份：{}",
            prod.matches(needle).count()
        );
    }
}

/// `flush_pending` 的结论要交给等回音的人：这批到底全落成了没有。
///
/// 旧形状里写线程收到 `Signal::Flush` 就无条件回话（载荷是 `Sender<()>`），而
/// `flush_pending` 连返回值都没有 ⇒ 某个年度库整个没写进去（库位上是个目录、只读、
/// 被别的连接锁死）时 `flush_confirmed(true)` 照样返回 true，「立即备份」于是对一份
/// **不含这批统计**的备份说"备份完成"，而那半数据只在内存里等下一次重试。
/// 内存里没有增量时也是 true —— "没有要落的东西"与"没落成"必须分得开，
/// 否则每次空 flush 都叫一句假警，真没落成的那次反而被淹掉。
#[test]
fn flush_pending_says_whether_the_batch_landed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_landed");
    let w = start_writer(Duration::from_secs(3600));
    let state = Arc::clone(&w.state);
    let mut conn: Option<Connection> = None;
    let mut conn_year = 0;
    assert!(
        flush_pending(&mut conn, &mut conn_year, &state),
        "内存里没有增量时不该报成没落成"
    );

    // 有增量，而今年的库位上是个目录（同步盘/手工放错的典型形状）⇒ 这一批没落成
    w.record("A", chrono::Local::now().timestamp());
    std::fs::create_dir_all(paths::year_db_path(chrono::Local::now().year())).unwrap();
    let mut conn: Option<Connection> = None;
    let mut conn_year = 0;
    assert!(
        !flush_pending(&mut conn, &mut conn_year, &state),
        "写不进去的那一批必须交回 false，否则备份那侧会被一句绿色「完成」骗过去"
    );
    assert!(
        !state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "没落成的增量要回填内存：这句结论是「还没落」，不是「丢了」"
    );
}

#[test]
fn flush_failure_carries_the_reason_the_year_db_could_not_be_opened() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_conn_cause");

    let year = chrono::Local::now().year();
    let mut pending = AggDeltas::default();
    *pending
        .daily
        .entry(queries::day_key_of_date(chrono::Local::now().date_naive()))
        .or_insert(0) += 7;
    let path = paths::year_db_path(year);

    // ① 库路径上是个目录（同步盘/手工放错的典型形状）→ open_rw 失败
    std::fs::create_dir_all(&path).unwrap();
    let mut conn: Option<Connection> = None;
    let mut conn_year = 0;
    let err = flush_partition(&mut conn, &mut conn_year, year, &pending)
        .unwrap_err()
        .to_string();
    assert!(conn.is_none(), "打不开库时不能留下半拉连接");
    assert!(err.contains("无可用连接"), "保留可定位的那一句: {err}");
    assert!(
        err.contains("失败:") && err.contains(&path.display().to_string()),
        "必须带上打开失败的原因与是哪个库: {err}"
    );

    // ② 同一个位置换成"不是 SQLite 的文件"（占位文件/被截断的库）
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, b"this is not a sqlite database").unwrap();
    let mut conn: Option<Connection> = None;
    let mut conn_year = 0;
    let err = flush_partition(&mut conn, &mut conn_year, year, &pending)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("失败:"),
        "占位文件也要给出原因，不能只报状态: {err}"
    );
    assert_ne!(err, "无可用连接", "不能再退化成那五个字");
}

/// `start` 现在返回 `Result`（写线程起不来 = 启动失败）：用例只关心行为，
/// 统一 expect，失败本身就是测试环境坏了。
fn start_writer(interval: Duration) -> Arc<DbWriter> {
    DbWriter::start(interval).expect("测试里 DB 写线程必须能启动")
}

/// 跨年落库：增量必须写进 date_key 所属年份的库文件。
///
/// 回归：此前统一写「当前年份」的库，跨年夜 23:59 的按键会落进新年度的文件。
/// 后果是按日期查询漏读、而年度归档因目标库已有同 date_key 主键冲突整体回滚。
#[test]
fn flush_writes_each_year_to_its_own_db() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_crossyear");

    let w = start_writer(Duration::from_secs(3600));

    let now = chrono::Local::now();
    let last_year = now.year() - 1;
    let last_year_date = chrono::NaiveDate::from_ymd_opt(last_year, 12, 31).unwrap();
    let dk_last = queries::day_key_of_date(last_year_date);
    let dk_today = queries::day_key_of_date(now.date_naive());

    // 同一批增量里混入上一年的数据（跨年那一刻真实会出现的形态）
    {
        let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.daily.insert(dk_last, 7);
        agg.daily.insert(dk_today, 3);
    }
    w.flush(true);

    assert_eq!(
        crate::db::queries::get_stats_by_date(last_year_date).0,
        7,
        "上一年的增量必须落在上一年份库里"
    );
    assert_eq!(
        crate::db::queries::get_stats_by_date(now.date_naive()).0,
        3,
        "今日增量必须落在当前年份库里"
    );

    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 新落成的年度库必须让读侧的年度清单当场失效。
///
/// `available_years()` 有 30 秒缓存。首次写入（首次安装、元旦跨年）会新建年度库；
/// 不失效的话这段时间「全部 / 近 370 天」读不到它，而「今日」卡片仍是真数。
#[test]
fn flushing_a_fresh_year_db_makes_the_year_list_cache_stale() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_year_cache");
    let now = chrono::Local::now();
    let last_year = now.year() - 1;
    let last_date = chrono::NaiveDate::from_ymd_opt(last_year, 12, 31).unwrap();
    let dk_last = queries::day_key_of_date(last_date);

    // 先建立缓存：此刻上一年的库还不存在
    queries::invalidate_years_cache();
    assert!(
        !queries::available_years().contains(&last_year),
        "缓存建立时还没有这一年"
    );

    let w = start_writer(Duration::from_secs(3600));
    {
        let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.daily.insert(dk_last, 1);
    }
    w.flush(true);
    assert!(
        crate::paths::year_db_path(last_year).exists(),
        "这次落库应新建上一年度库"
    );
    assert!(
        queries::available_years().contains(&last_year),
        "新落成的年度库必须立刻可见，不能等 30 秒缓存过期"
    );

    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 一批增量跨年、只有一年写成功时，成功新建的年度库也必须让清单缓存当场失效。
///
/// 原先 `invalidate_years_cache()` 挂在“全部年份都成功”的分支里：旧年库路径被占、
/// 今年库写成功，读侧却还拿着缓存里的旧年度清单 —— 最多 30 秒内「全部 / 近 370 天」
/// 静默漏掉今年，而「今日」卡片已经是真数。
#[test]
fn a_partial_year_flush_still_invalidates_the_year_list_cache() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_year_cache_partial");
    let now = chrono::Local::now();
    let this_year = now.year();
    let last_year = this_year - 1;
    let last_date = chrono::NaiveDate::from_ymd_opt(last_year, 12, 31).unwrap();
    let dk_last = queries::day_key_of_date(last_date);
    let dk_today = queries::day_key_of_date(now.date_naive());

    // 上一年的库位置先做成同名目录：那一年必然写失败，而今年的库还不存在。
    let blocked = paths::year_db_path(last_year);
    std::fs::create_dir_all(&blocked).expect("把上一年的库位置做成目录");
    queries::invalidate_years_cache();
    assert!(
        !queries::available_years().contains(&this_year),
        "夹具前提：缓存建立时今年还没有库"
    );

    let w = start_writer(Duration::from_secs(3600));
    {
        let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.daily.insert(dk_last, 4);
        agg.daily.insert(dk_today, 3);
    }
    w.flush(true);
    assert!(w.flush_seq() > 0, "夹具前提：今年那一半必须已经落库");
    assert!(
        paths::year_db_path(this_year).is_file(),
        "今年那一半成功时应新建今年度库"
    );
    assert!(
        w.state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .daily
            .get(&dk_last)
            .copied()
            .unwrap_or(0)
            == 4,
        "夹具前提：上一年的失败数据要回填内存"
    );
    assert!(
        queries::available_years().contains(&this_year),
        "有一年失败不能跳过年度清单缓存失效：成功新建的今年库必须立刻可见"
    );

    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}
#[test]
fn record_resets_today_count_on_day_change() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_day");

    let w = start_writer(Duration::from_secs(3600));
    // 模拟"昨天"：today_key 是昨天的日期键、计数停留在昨日值
    w.state
        .today_key
        .store(current_day_key() - 1, Ordering::Relaxed);
    w.state.today_count.store(999, Ordering::Relaxed);

    w.record("A", queries::now_ts());

    assert_eq!(w.state.today_key.load(Ordering::Relaxed), current_day_key());
    assert_eq!(w.state.today_count.load(Ordering::Relaxed), 1);

    w.flush(true);
    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 时钟**往回**跨过午夜 ⇒ 今日计数不能停在"清零"上，写线程要按库里的真值重锚。
///
/// 上面那条测的是往前跨天（真的新的一天，库里还没有那一天的行，清零就是对的）。
/// 这条测的是反方向：向西越过时区界、或 CMOS 掉电之后 NTP 把表拨回来，且正好落在
/// 午夜附近 —— 落到的那个日子**已经有数据**，而 `today_count` / `today_active`
/// 之后只往上加，清零一次就把今天此前记下的量抹掉、一整天补不回来（「今日」卡片与
/// 悬浮窗跟着偏小，而库里的行是对的，所以只有显示面在撒谎）。
///
/// 断言写成"轮询等结果"而不是读那个标志：置位是即时的，但消费它的是写线程的
/// 每个 tick（≤100 ms），两边赛跑时读标志会看到它已经被抹平。
/// 写线程重锚「今日」时必须**先立日期键、再写两个基准**，两处重锚同一条顺序。
///
/// 竞态本身没法在用例里确定性复现（要隔壁 `record()` 刚好落进基准写完、日期键还没
/// 落地的那几毫秒），所以钉语句顺序：基准在前 ⇒ `record()` 看见 `today_key` 还是
/// 昨天/明天就 `store(0)`，整天的「今日」被压成 1 次，而那两个缓存之后只往上加。
/// `recompute_today_totals` 一直是键在前（这条把它当尺子），漏的是写线程自己那一半。
#[test]
fn both_reanchors_set_the_day_key_before_the_baselines() {
    // 行尾归一（理由同 `the_today_totals_sql_has_exactly_one_copy` 里那段）：
    // 下面的 `stop` 是 `"\n}\n"` 与 `"\n    }\n"`，两个都跨行，CRLF 的树上一条都对不上。
    // O1.2：`reanchor_today` 已抽到 `recovery.rs`，生产段拼起来扫。
    let mut src = include_str!("mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("recovery.rs").replace("\r\n", "\n"));
    let prod = &src[..];
    for (head, stop) in [
        ("fn reanchor_today(", "\n}\n"),
        ("pub fn recompute_today_totals(", "\n    }\n"),
    ] {
        let at = prod.find(head).unwrap_or_else(|| panic!("{head} 不见了"));
        let rest = &prod[at..];
        let body = &rest[..rest.find(stop).expect("函数体切不出来")];
        // 注释要先摘掉：本仓的注释会写明隔壁字段名（"record() 看见 today_key…"），
        // 拿原文比位置就会让守卫跟着注释走 —— 注释在前就永远"绿"，等于没钉。
        let code: String = body
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let key_at = code.find("today_key").expect("这一处没写日期键");
        let count_at = code.find("today_count").expect("这一处没写今日基准");
        assert!(
            key_at < count_at,
            "{head} 里日期键必须排在基准之前，否则隔壁线程的 record() 会在两者之间把基准清零"
        );
    }
}

/// 两处重锚读库都必须在拿 `agg` 锁之前：`record()` 的键鼠热路径要同一把锁。
///
/// 时钟回拨或外部写库触发重锚时若库被占住，持锁读库会把采集线程压在 busy_timeout 上
/// （最长 15 秒），直接违背“热路径不等待 SQLite IO”。这里钉住语句顺序，
/// 防止以后又把 `today_landed_totals` 挪回锁内。
#[test]
fn both_reanchors_read_the_database_before_taking_the_input_lock() {
    let mut src = include_str!("mod.rs").replace("\r\n", "\n");
    src.truncate(src.find("#[cfg(test)]").expect("测试模块的起点找不到了"));
    src.push_str(&include_str!("recovery.rs").replace("\r\n", "\n"));
    for (head, stop) in [
        ("fn reanchor_today(", "\n}\n"),
        ("pub fn recompute_today_totals(", "\n    }\n"),
    ] {
        let at = src.find(head).unwrap_or_else(|| panic!("{head} 不见了"));
        let rest = &src[at..];
        let body = &rest[..rest.find(stop).expect("函数体切不出来")];
        let code: String = body
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let read_at = code
            .find("today_landed_totals(")
            .unwrap_or_else(|| panic!("{head} 里没有读库基准"));
        let lock_at = code
            .find("state.agg.lock()")
            .unwrap_or_else(|| panic!("{head} 里没有拿输入锁"));
        assert!(
            read_at < lock_at,
            "{head} 必须先读库再拿 agg 锁；持锁读库会把 record() 热路径卡在 SQLite IO 上"
        );
    }
}

#[test]
fn a_backward_clock_jump_reanchors_today_instead_of_losing_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_backwards_day");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    for i in 0..7 {
        w.record("A", t0 + i);
    }
    w.flush(true);
    assert_eq!(w.today_pending_count(), 0, "夹具前提：这 7 条要已经落库");
    assert_eq!(
        w.state.today_count.load(Ordering::Relaxed),
        7,
        "夹具前提：重锚之前今日基准是 7"
    );

    // 把缓存里的日期键摆到**明天**，再按一次键：真实日期比缓存旧 ⇒ 这一族走的是回拨支
    w.state
        .today_key
        .store(current_day_key() + 1, Ordering::Relaxed);
    w.record("A", queries::now_ts());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got = w.state.today_count.load(Ordering::Relaxed);
    while got != 8 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        got = w.state.today_count.load(Ordering::Relaxed);
    }
    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());

    assert_eq!(
        got, 8,
        "回拨那一次把基准清零之后没人重锚：今天此前那 7 次永久从「今日」里丢了（停在 {got}）"
    );
}

/// 重锚要做成没有，必须交得出来 —— 并且读不动那一拍不许把基准写成 0。
///
/// 原先回 `()`：调用方无从知道要不要补做，那句 warn 只能写成一句许诺。
#[test]
fn reanchor_today_says_whether_it_could_read_the_baseline() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_reanchor_verdict");
    let w = start_writer(Duration::from_secs(3600));
    w.state.today_count.store(42, Ordering::Relaxed);

    // 全新目录里还没有年度库 ⇒ 今日库值这一问没有答案
    assert!(
        !reanchor_today(&w.state),
        "读不动时这一拍要算「没做成」，交给调用方排队重试"
    );
    assert_eq!(
        w.state.today_count.load(Ordering::Relaxed),
        42,
        "读不出来不许把基准压成 0（那两个缓存之后只往上加）"
    );

    w.record("A", queries::now_ts());
    w.flush(true);
    assert!(reanchor_today(&w.state), "库读得开时这一拍要做成");
    assert_eq!(
        w.state.today_count.load(Ordering::Relaxed),
        1,
        "对齐到「库里的今日聚合 + 内存里未落库的增量」"
    );
    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 排队的节奏：没有在等 ⇒ 不问库；刚问过 ⇒ 不立刻再问；满一个间隔 ⇒ 再问一次。
///
/// 为什么要间隔：`today_landed_totals` 每失败一次就打一行 error，而这个 tick 只有
/// ≤100 毫秒 ⇒ 每个 tick 都问就是一堵每秒十行的墙，还把一次瞬时故障念成永久故障。
#[test]
fn the_queued_reanchor_waits_between_tries() {
    let gap = REANCHOR_RETRY_GAP;
    let now = Instant::now();
    assert!(
        !reanchor_retry_due(None, now, gap),
        "没有在等的重锚不该去开库"
    );
    assert!(
        !reanchor_retry_due(Some(now), now, gap),
        "刚试过的这一拍不该立刻再来一次"
    );
    assert!(
        reanchor_retry_due(Some(now - Duration::from_millis(1_200)), now, gap),
        "过了间隔就该再试一次"
    );
    assert!(
        reanchor_retry_due(Some(now - gap), now, gap),
        "整满一个间隔就算到点（不许写成严格大于）"
    );
}

/// 库读不动的那一拍要**补做**，不能让「今日」停在跳表后的 1 等下次重启。
///
/// 夹具形状：把年度库的位置占成目录（此刻写线程还没开过它，没有句柄挡路）⇒ 回拨触发
/// 重锚、这一拍必然读不出来。原先这就是终点：旗标已被 `swap(false)` 摘掉，而唯一的
/// 置位者 `record()` 只在跨过午夜那一次点过 ⇒ 日志里那句"下一次能读到时会重新对齐"
/// 谁都不兑现，今日卡片、悬浮窗与插件的 `today_count` 整天都停在 1。
#[test]
fn an_unreadable_baseline_is_retried_instead_of_awaiting_a_restart() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_reanchor_retry");
    let w = start_writer(Duration::from_secs(3600));
    let db = crate::paths::current_year_db_path();
    std::fs::create_dir_all(&db).expect("把年度库的位置占成目录");

    let t0 = today_noon_ts();
    for i in 0..7 {
        w.record("A", t0 + i);
    }
    w.state
        .today_key
        .store(current_day_key() + 1, Ordering::Relaxed);
    w.record("A", queries::now_ts());

    // 回拨那一次把基准清成了 1，而这一拍读不出库值 ⇒ 补做之前就该一直停在 1
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        w.state.today_count.load(Ordering::Relaxed),
        1,
        "夹具前提：库读不动时不许把基准当成 0 之后又加回去"
    );

    // 撤掉占位、把这 8 条真的落库 ⇒ 从这一刻起库里有了答案，等的是补做那一拍
    std::fs::remove_dir(&db).expect("写线程没碰过这个位置，目录该撤得掉");
    w.flush(true);
    assert_eq!(w.today_pending_count(), 0, "夹具前提：这 8 条要已经落库");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = w.state.today_count.load(Ordering::Relaxed);
    while got != 8 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        got = w.state.today_count.load(Ordering::Relaxed);
    }
    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());

    assert_eq!(
        got, 8,
        "读不动那一拍被丢掉了：今日停在 {got}，要等下次重启才对得上（库里是 8）"
    );
}

/// 写线程那一头要把"没做成"排回去，不许摘了旗标就完事。
///
/// 接线只能由判据拦：行为用例走的是同一份 `reanchor_retry_due`，把循环里的补做那一支
/// 整段删掉，`reanchor_today` 与调度函数各自都还对 ⇒ 只有这条看得出少了一处调用。
#[test]
fn the_writer_loop_queues_the_failed_reanchor_itself() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn writer_loop(")
        .expect("写线程主循环找不到了（判据要跟着改）");
    let body = &prod[at..];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("if reanchor_today(&state) {").count(),
        2,
        "置位那一拍与补做那一拍都要看返回值，实得 {}",
        code.matches("if reanchor_today(&state) {").count()
    );
    assert!(
        code.contains("reanchor_retry_due(reanchor_at, Instant::now(), REANCHOR_RETRY_GAP)"),
        "补做没有接到循环里 ⇒ 那句 warn 又成了没人兑现的许诺"
    );
}

/// record 聚合到内存增量：daily/hourly/keys 正确累加。
#[test]
fn record_aggregates_deltas() {
    let _lock = crate::paths::test_app_dir_lock();
    // 必须有自己的 app_dir：这条用例只断内存聚合，但 stop 的最后一次 flush
    // 会把这 3 条事件照 `current_year_db_path()` 落库 —— 少了这一行，它落的
    // 就是**上一个用例已经删掉**的那个目录，于是那个目录连着 focusflow_YYYY.db
    // 被重新建出来（实测每个全量跑多一个 %TEMP% 残留）。
    let _tmp = crate::paths::test_app_dir("writer_agg");
    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    w.record("A", ts);
    w.record("A", ts);
    w.record("B", ts);
    let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
    let dk = queries::day_key_of_ts(ts);
    assert_eq!(agg.daily.get(&dk), Some(&3));
    assert_eq!(agg.hourly.get(&(dk, queries::hour_of_ts(ts))), Some(&3));
    assert_eq!(agg.keys.get(&dk).and_then(|m| m.get("A")), Some(&2));
    drop(agg);
    w.stop_and_wait();
}

/// 数据代次（O-2）：每条事件 +1；**非空**落库再 +1；空落库一步都不许动。
///
/// 空落库那一条是 O-2 的全部意义：空闲时写线程每 10 秒仍会走一趟空 flush，代次若跟着
/// 它动，快照线程就会每 10 秒重跑那 17 条语句 —— 等于把要省的钱又花了一遍。
#[test]
fn the_data_generation_moves_on_events_and_only_non_empty_flushes() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_data_gen");
    let w = start_writer(Duration::from_secs(3600));
    let g0 = w.data_generation();
    w.record("A", queries::now_ts());
    let g1 = w.data_generation();
    assert_eq!(g1, g0 + 1, "一次按键要让代次往前走一步");
    w.flush(true);
    let g2 = w.data_generation();
    assert!(g2 > g1, "非空落库要再动一次：屏上的图跟着库内容长");
    w.flush(true);
    assert_eq!(
        w.data_generation(),
        g2,
        "空落库不许动代次，否则空闲时每 10 秒白查一遍"
    );
    w.stop_and_wait();
}

/// 活跃时长：与上一事件间隔 ≤ 60 秒累计连续活跃，超间隔或首事件不累计。
#[test]
fn record_tracks_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    // today_active 初始基准来自全局库的 active_seconds 表，
    // 必须用独立目录隔离，否则并行/残留数据会污染断言。
    let _tmp = crate::paths::test_app_dir("writer_active");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    w.record("A", t0);
    w.record("A", t0 + 10); // 间隔 10s：活跃 +10
    w.record("A", t0 + 100); // 间隔 90s > 60s：不累计
    assert_eq!(w.state.today_active.load(Ordering::Relaxed), 10);
    w.record("A", t0 + 102); // 间隔 2s：活跃 +2
    assert_eq!(w.state.today_active.load(Ordering::Relaxed), 12);
    w.stop_and_wait();
}

/// 活跃时长跨过午夜要按午夜切成两段：前一段归前一天，后一段才归今天。
///
/// 从前整段都记在「事件发生那天」头上：零点后第一条事件会把昨天最后几十秒
/// 一起搬进今天（日总时长、应用时长、今日缓存同时偏），昨天的账则少一截。
#[test]
fn active_seconds_spanning_midnight_are_split_between_the_two_days() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_midnight");
    let w = start_writer(Duration::from_secs(3600));
    let today = queries::day_key_of_ts(queries::now_ts());
    let midnight = today * 86_400 - queries::local_utc_offset_seconds();
    w.record("A", midnight - 40);
    w.record("A", midnight + 20); // 间隔 60s：跨午夜 40s + 20s
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(agg.active.get(&(today - 1)), Some(&40), "午前那一段归昨天");
        assert_eq!(agg.active.get(&today), Some(&20), "午后那一段归今天");
    }
    assert_eq!(
        w.state.today_active.load(Ordering::Relaxed),
        20,
        "今日缓存只该收午夜之后那一段"
    );
    w.stop_and_wait();
}

/// 导入/外部写库之后，两个今日缓存都得跟着库走。
///
/// 以前只刷按键数：落库是 `seconds = seconds + excluded.seconds` 的增量式，
/// 所以导入进来的活跃时长不会丢，但内存里的基准还是旧的 —— 界面上
/// 「今日活跃时长」会一直少着一截，直到下次重启才补回来。
#[test]
fn recompute_today_totals_refreshes_both_count_and_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_recompute");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    w.record("A", t0);
    w.record("A", t0 + 10); // 今日活跃 10 秒
    w.flush(true);

    let dk = queries::day_key_of_ts(t0);
    // 模拟"导入把今天的数抬高了"：直接改库
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        conn.execute(
            "UPDATE daily_counts SET count = count + 500, seconds = seconds + 4000 \
             WHERE date_key = ?1",
            [dk],
        )
        .unwrap();
    }
    assert_eq!(w.today_count(), 2, "还没刷：内存仍是旧值（这条前提得成立）");
    assert_eq!(w.today_active_seconds(), 10);

    w.state.today_reanchor.store(true, Ordering::Release);
    assert!(w.recompute_today_totals(), "完整重锚要交回成功");
    assert!(!w.state.today_reanchor.load(Ordering::Acquire));
    assert_eq!(w.today_count(), 502, "按键数跟着库走");
    assert_eq!(w.today_active_seconds(), 4010, "活跃时长也得跟着库走");
    w.stop_and_wait();
}

/// 库被独占、flush 超时（3 秒）时重锚今日基准，绝不能把尚未落库的增量抹掉。
///
/// 修前：只等 3 秒就照抄库值 → 今日按键数从那一刻起整天偏小，
/// 「总计」卡片和悬浮窗跟着偏（`today_count` 之后只会往上加，补不回来）。
#[test]
fn recompute_today_totals_does_not_lose_deltas_that_have_not_landed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_recompute_locked");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    for i in 0..5 {
        w.record("A", t0 + i);
    }
    assert_eq!(w.today_count(), 5, "前提：内存基准含这 5 次");

    // 另开一个连接把库独占住 → 写线程落不了库，flush(true) 必然超时
    let path = paths::current_year_db_path();
    {
        let blocker = connection::open_rw(&path).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        assert!(!w.recompute_today_totals(), "flush 未确认时不能报重锚成功");
        assert!(
            w.state.today_reanchor.load(Ordering::Acquire),
            "失败要进入自动重试队列"
        );
        assert!(
            w.today_count() >= 5,
            "未落库的 5 次必须还在今日里，实际 {}",
            w.today_count()
        );
        blocker.execute_batch("COMMIT;").ok();
    }
    w.stop_and_wait();
    assert!(w.today_count() >= 5, "落库之后今日计数更不能倒退");
}

/// 「库里今天就是 0」与「今天这一问读不出来」必须是两个答案。
///
/// 原先两者都回 `(0, 0)`：三个调用方拿着它重锚今日基准，于是一次瞬时读不动就把
/// 整天已经落库的活跃数抹成 0 —— 而那两个缓存之后只往上加，一整天补不回来，
/// 日志零字。这里用"聚合表读不出来"造那一臂（瞬间失败，不用等 busy_timeout），
/// 并留了反向腿：表回来之后同一个问题要能重新答出 `(0, 0)`。
#[test]
fn landed_today_totals_separates_zero_from_unanswerable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_landed_none");
    let w = start_writer(Duration::from_secs(3600));
    let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
    let year = chrono::Local::now().year();
    // 新目录里 `start_writer` 不会先把年度库的 schema 建起来（它等到第一次写），
    // 而这里要问的是"有这张表、只是今天还没有行" —— 先把表立起来。
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
    }

    // 库是好的，只是今天还没有行 ⇒ 这才是真的 0
    connection::clear_ro_cache();
    assert_eq!(
        today_landed_totals(dk),
        Some((0, 0)),
        "没有今天的行就该答 (0, 0)"
    );

    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        conn.execute_batch("DROP TABLE daily_counts").unwrap();
    }
    connection::clear_ro_cache();
    assert_eq!(
        today_landed_totals(dk),
        None,
        "聚合表读不出来时必须交回 None，而不是「今天就是 0」"
    );

    // 反向腿：表回来之后同一个问题又能答出 (0,0) —— 上面那条不是恒真
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
    }
    connection::clear_ro_cache();
    assert_eq!(today_landed_totals(dk), Some((0, 0)));
    w.stop_and_wait();
}

/// flush 成了、库值读不出来时，重锚今日基准不许把整天压成 0。
///
/// 这条路是设置页「重新统计」与导入之后都会走的：`flush_pending` 见到内存里
/// 没有增量就早退回"落成"（空批次不算失败），于是 `flushed = true`，而这一次
/// 的库值是 `None` —— 旧写法照样 `store(0 + 0)`，今日从这一刻起归零，
/// 之后只会重新累加新按键，整天偏小且没有任何一句日志。
#[test]
fn a_recompute_with_an_unreadable_day_keeps_the_baseline() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_recompute_unreadable");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    for i in 0..5 {
        w.record("A", t0 + i);
    }
    w.flush(true);
    assert_eq!(w.today_count(), 5, "前提：那 5 次已经落库并进基准");
    let before_secs = w.today_active_seconds();

    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        conn.execute_batch("DROP TABLE daily_counts").unwrap();
    }
    connection::clear_ro_cache();

    assert!(!w.recompute_today_totals(), "今日库值读不出来不能报成功");
    assert!(
        w.state.today_reanchor.load(Ordering::Acquire),
        "读失败也要自动重试"
    );
    assert_eq!(
        w.today_count(),
        5,
        "库值读不出来时保持原样，不许把整天锚成 0，实得 {}",
        w.today_count()
    );
    assert_eq!(w.today_active_seconds(), before_secs, "活跃时长同理");

    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, chrono::Local::now().year()).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count) VALUES (?1, 5)",
            [queries::day_key_of_date(chrono::Local::now().date_naive())],
        )
        .unwrap();
    }
    connection::clear_ro_cache();
    assert!(w.state.today_reanchor.swap(false, Ordering::Acquire));
    assert!(reanchor_today(&w.state), "库恢复后写线程补做要成功");
    assert_eq!(w.today_count(), 5, "自动重试后今日基准补齐");
    w.stop_and_wait();
}

/// 恢复文件写盘失败时，增量必须仍留在内存里。
/// 修前是"先从内存取走、再写盘"，写失败只留一行 error 日志就 return
/// → 那批数据既不在库里也不在文件里，凭空消失（而且正是在写线程已经
/// 不收增量的时刻，没有任何补救途径）。
#[test]
fn snapshot_recovery_keeps_deltas_in_memory_when_the_write_fails() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery_writefail");
    let w = start_writer(Duration::from_secs(3600));
    w.record("A", queries::now_ts());
    // 让写盘必失败：临时文件路径上放一个同名目录
    let tmp = recovery_path().with_extension("json.tmp");
    std::fs::create_dir_all(&tmp).unwrap();

    snapshot_recovery(&w.state, true);

    let still_there = w
        .state
        .agg
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .daily
        .values()
        .sum::<i64>();
    assert_eq!(
        still_there, 1,
        "写盘失败时不能把增量从内存取走（修前：已被 take 走，数据凭空消失）"
    );
    std::fs::remove_dir_all(&tmp).ok();
    w.stop_and_wait();
}

/// `stop()` 超时那一刻**正在落库**的那一批也必须进恢复文件，出结论之后又要收敛。
///
/// 症状（退出即丢）：`flush_pending` 在 agg 锁内取走批次、在锁外做 SQLite IO。
/// 年度库被别的连接独占时（退出时的备份、另一个进程、同步盘）这一批会在途很久，
/// 而 `stop()` 只等 3 秒就做兜底快照，快照原来只看 agg —— 那一批既不在库里、
/// 又不在文件里，而"回填内存"那一步要等进程早就退出之后才轮得到。
/// 反向的坑也要按住：那一批后来真的落库了，文件继续留在盘上就是下次启动重放第二遍
/// （落库是 `count = count + excluded` 的累加式，没有去重键）。
#[test]
fn stop_snapshot_covers_the_batch_still_being_written_and_settles_afterwards() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery_inflight");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    for i in 0..3 {
        w.record("A", t0 + i);
    }
    assert_eq!(w.today_count(), 3, "前提：三次都还在内存增量里");

    // 独占年度库：写线程取走批次之后必然停在 BEGIN IMMEDIATE 上（重试要到 15 秒）
    let path = paths::current_year_db_path();
    let blocker = connection::open_rw(&path).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    w.flush(false);
    // 等到批次真的离开 agg（取走与登记在途是同一把锁内做的，看到空就说明已登记）
    for _ in 0..100 {
        let empty = w
            .state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if empty {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    w.stop();
    assert!(w.is_alive(), "前提：写线程还卡在落库里，stop 只能超时");
    let text = std::fs::read_to_string(recovery_path())
        .expect("在途批次必须在恢复文件里（修前：只快照 agg，这批两头落空）");
    let file: AggDeltasFile = serde_json::from_str(&text).unwrap();
    assert_eq!(
        file.daily.iter().map(|(_, n)| n).sum::<i64>(),
        3,
        "文件里该是那三次未落库的按键"
    );

    // 放开独占 → 那一批真的落库 → 文件不能再留着它，否则同一批会被重放第二遍
    blocker.execute_batch("COMMIT;").unwrap();
    drop(blocker);
    w.stop_and_wait();
    assert!(
        !recovery_path().exists(),
        "已确认落库的批次不该继续留在恢复文件里"
    );
    let conn = connection::open_rw(&path).unwrap();
    let landed: i64 = conn
        .query_row("SELECT COALESCE(SUM(count),0) FROM daily_counts", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(landed, 3, "三次按键最终要落在库里");
}

/// 年度库**整天**写不进去（同步盘换成占位、路径被手工做成目录、盘满）+ 用户正常点退出
/// = 原先盘上零痕迹。
///
/// `stop()` 只在"3 秒内线程还没停"那一支才写兜底文件，而 `flush_pending` 失败是把批次
/// **回填进 `agg`**（那句"回填内存，避免数据丢失"）、线程照样干净退出（`alive=false`）。
/// 于是这一天累积在内存里的量随进程消失，而退出日志照打"数据库已关闭"。
#[test]
fn a_clean_stop_still_writes_the_recovery_file_when_the_year_db_is_unwritable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_clean_stop");
    // 周期 flush 拉到 1 小时：这条要盯的正是"最后一次 flush 失败 + 线程干净退出"那一支
    let w = start_writer(Duration::from_secs(3600));
    let db_path = paths::year_db_path(chrono::Local::now().year());
    if std::fs::metadata(&db_path).is_ok() {
        // 启动路径可能已经把库建出来了：换成同名目录才算「永久写不进去」
        std::fs::remove_file(&db_path).expect("删掉刚建好的年度库");
    }
    std::fs::create_dir_all(&db_path).expect("把年度库的位置做成目录");

    let t0 = today_noon_ts();
    for i in 0..11 {
        w.record("A", t0 + i);
    }
    assert_eq!(w.today_pending_count(), 11, "夹具的 11 条要先在内存里");

    w.stop_and_wait();
    assert!(
        !w.is_alive(),
        "线程没在 3 秒内干净退出 —— 那这条测的是超时支，不是本条要照的干净支"
    );
    // 夹具本身也要成立：这批真的一个字节都没进库（flush_seq 只在成功落库时递增）
    assert_eq!(w.flush_seq(), 0, "夹具没生效：居然落库了，这条就照不出兜底");

    let text = std::fs::read_to_string(recovery_path()).unwrap_or_else(|e| {
        panic!("库写不进去而线程又干净退出时，盘上没有兜底文件（{e}）—— 那 11 条随进程消失")
    });
    let saved: AggDeltasFile = serde_json::from_str(&text).expect("恢复文件要能解析");
    let total: i64 = saved.daily.iter().map(|(_, n)| n).sum();
    assert_eq!(
        total, 11,
        "兜底文件里必须是那批未落库的增量：{:?}",
        saved.daily
    );
}

/// 写线程已经停了、末次落库又失败时，备份前的三态读数不能报「本来就没有要等的」。
/// 那批增量只在恢复文件与 snapshot_taken 里；此时报 NoWriter 会让备份回执不告警，
/// 用户以为补出来的那份拷贝含最新数据。
#[test]
fn a_stopped_writer_with_unlanded_deltas_is_not_reported_as_nothing_to_flush() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_stopped_missed");
    let w = start_writer(Duration::from_secs(3600));
    register_panic_recovery(Arc::clone(&w));
    let db_path = paths::year_db_path(chrono::Local::now().year());
    if std::fs::metadata(&db_path).is_ok() {
        std::fs::remove_file(&db_path).expect("删掉刚建好的年度库");
    }
    std::fs::create_dir_all(&db_path).expect("把年度库的位置做成目录");

    let t0 = today_noon_ts();
    for i in 0..7 {
        w.record("A", t0 + i);
    }
    w.stop_and_wait();
    assert!(!w.is_alive(), "前提：线程已退出，批次只能留在恢复里的快照");
    assert_eq!(w.flush_seq(), 0, "夹具没生效：这一批居然落库了");

    assert_eq!(
        flush_for_backup(),
        BatchFlush::Missed,
        "已经停止但还有未落库增量时，备份必须知道自己少了这一批"
    );
    // 全局注册不能让下一条用例接着用到这个已停的写线程。
    if let Ok(mut slot) = super::recovery::PANIC_WRITER.lock() {
        *slot = None;
    }
}

/// 第二次兜底快照必须连第一次取走的那一批一起带上，不许把带着它的那份文件盖掉。
///
/// `snapshot_recovery(take=true)` 会把批次从 agg 挪进 `snapshot_taken`，此后它只剩
/// 内存与盘上两份副本；生产里的第二次快照来自 panic 钩子（`logger.rs` 的 hook，
/// 时机正好在 `stop()` 之后、进程终止之前）。只按 agg ∪ 在途重写文件，就等于用一份
/// **不含它**的文件盖掉原来那份 —— 而库正因为写不进去才需要兜底，那批按键从此无处可寻。
#[test]
fn a_second_snapshot_still_covers_the_batch_the_first_one_took() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_second_snapshot");
    // 周期 flush 拉到 1 小时：这条要盯的是两次快照之间没有别人来并回内存
    let w = start_writer(Duration::from_secs(3600));
    let db_path = paths::year_db_path(chrono::Local::now().year());
    if std::fs::metadata(&db_path).is_ok() {
        std::fs::remove_file(&db_path).expect("删掉刚建好的年度库");
    }
    std::fs::create_dir_all(&db_path).expect("把年度库的位置做成目录");

    let t0 = today_noon_ts();
    for i in 0..7 {
        w.record("A", t0 + i);
    }
    w.stop_and_wait();
    assert!(
        !w.is_alive(),
        "前提：写线程已退出，否则第二次快照之后还会有一次并回内存"
    );
    assert_eq!(w.flush_seq(), 0, "夹具没生效：这 7 条居然落库了");
    let taken: i64 = w
        .state
        .snapshot_taken
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .daily
        .values()
        .sum();
    assert_eq!(
        taken, 7,
        "前提：第一次快照得先把这 7 条取走，它们才只剩内存与文件两份副本"
    );

    // 线程停了之后再进来一次输入，然后走 panic 钩子那一条的形状做第二次快照
    for i in 0..4 {
        w.record("B", t0 + 30 + i);
    }
    snapshot_recovery(&w.state, true);

    let text = std::fs::read_to_string(recovery_path()).expect("第二次快照要留下文件");
    let saved: AggDeltasFile = serde_json::from_str(&text).expect("恢复文件要能解析");
    let total: i64 = saved.daily.iter().map(|(_, n)| n).sum();
    assert_eq!(
        total, 11,
        "文件里得是「第一次取走的 7 条 + 第二次那 4 条」；只盖成第二次那一趟就丢了 7 条：{:?}",
        saved.daily
    );

    let dk_last = queries::day_key_of_date(
        chrono::NaiveDate::from_ymd_opt(chrono::Local::now().year() - 1, 12, 31).unwrap(),
    );
    let dk_today = queries::day_key_of_date(chrono::Local::now().date_naive());
    {
        let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.daily.insert(dk_last, 5);
        agg.daily.insert(dk_today, 6);
    }
    let blocked = paths::year_db_path(chrono::Local::now().year() - 1);
    std::fs::create_dir_all(&blocked).unwrap();
    let current_path = paths::current_year_db_path();
    std::fs::remove_dir(&current_path).expect("撤掉前一段夹具的目录占位");
    let conn = connection::open_rw(&current_path).unwrap();
    connection::ensure_schema(&conn, chrono::Local::now().year()).unwrap();
    let mut conn = Some(conn);
    let mut conn_year = chrono::Local::now().year();
    assert!(!flush_pending(&mut conn, &mut conn_year, &w.state));
    assert_eq!(w.flush_seq(), 1, "前提：本轮今年那 6 次已经落成");
    settle_after_stop_snapshot(&w.state);
    snapshot_recovery(&w.state, true);
    let saved: AggDeltasFile = serde_json::from_str(
        &std::fs::read_to_string(recovery_path()).expect("部分失败后仍要有恢复文件"),
    )
    .unwrap();
    assert_eq!(
        saved.daily.iter().map(|(_, n)| *n).sum::<i64>(),
        16,
        "第一次快照的 11 + 本轮失败的 5；已落成的 6 不能再次进入文件"
    );
}

/// 恢复文件**既改不了名也删不掉**时不许回放（同步盘/杀软握着句柄的真实形态）。
///
/// 落库是 `count = count + excluded` 的纯累加、没有幂等键，所以"原文件留在原地还照回放"
/// = 每次启动把同一批再加一遍，多出来的量永久留在统计里；而原先这条分支一行日志都没有。
/// 口径：宁可少一次历史，也不要无上限的虚高 —— 文件留在原地等人处理。
#[cfg(windows)]
#[test]
fn a_recovery_file_that_cannot_be_cleared_is_not_replayed() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_recovery_locked");

    let path = recovery_path();
    std::fs::create_dir_all(path.parent().unwrap()).expect("建 data 目录");
    let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
    std::fs::write(
        &path,
        format!(
            r#"{{"daily":[[{dk},5]],"hourly":[],"keys":[],"active":[],"apps":[],"devices":[],"device_keys":[],"last_ts":0}}"#
        ),
    )
    .expect("写恢复文件");

    // 只放行"读"这一种共享：改名与删除要的 DELETE 访问会撞共享冲突 —— 杀软实时扫描、
    // 同步盘握句柄就是这个形状。（`File::open` 挡不住：std 默认连 DELETE 一起共享。）
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::remove_file(&path).is_err(),
        "夹具没成立：这个句柄挡不住删除，测不到清不掉那一支"
    );
    assert!(
        std::fs::read_to_string(&path).is_ok(),
        "夹具过头：连读都读不到，走的是第一条早退而不是「清不掉」那一支"
    );

    let (deltas, leftover) = take_recovery();
    assert!(
        deltas.is_none(),
        "原文件还在原地就回放 = 下次启动再把同一批加一遍"
    );
    assert!(
        leftover.is_none(),
        "没有真的留下 kept 副本，就不能登记一个以后要删的路径"
    );
    assert!(path.exists(), "清不掉就留在原地，给人留一个能查的现场");
}

/// 「这一刻读不出恢复文件」要出声，不许与「本来就没有这个文件」共用同一个安静早退。
///
/// 形状：上一轮崩之前攒下的增量还躺在盘上，而这一刻被别的程序独占着（杀软实时扫描、
/// 同步盘握句柄）。旧写法一句 `let Ok(text) = read_to_string(&path) else { return .. }`
/// 连一行日志都不写，与"干净退出、没东西要回放"完全同形 —— 而用户唯一能做的事
/// （松开握着这个文件的程序）恰恰只有前一种形状才说得出该不该做。
/// 结论照旧保守：不回放、文件留在原地；这一场改的只是"问不出要说得出为什么"。
#[cfg(windows)]
#[test]
fn an_unreadable_recovery_file_says_so() {
    use crate::logger::capture_logs;
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_recovery_unreadable");
    let path = recovery_path();
    std::fs::create_dir_all(path.parent().expect("恢复文件该有个目录")).expect("建数据目录");
    std::fs::write(
        &path,
        r#"{"daily":[[1,3]],"hourly":[],"keys":[],"active":[],"apps":[],"devices":[],"device_keys":[],"last_ts":0}"#,
    )
    .expect("写恢复文件");
    // 放行 0 号共享 ⇒ 连读都挡住 ⇒ 走的是"读不动"那一支，不是"没有这个文件"
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("独占句柄应能打开");
    assert!(
        std::fs::read_to_string(&path).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「读不动」那一支"
    );

    let ((deltas, leftover), logs) = capture_logs(take_recovery);
    assert!(deltas.is_none(), "读不动时保守不回放（这条口径不动）");
    assert!(leftover.is_none(), "没真的留下副本就不登记待删路径");
    assert!(
        logs.iter().any(|l| l.contains("读不出恢复文件")),
        "读不动要留下一行，实得 {logs:?}"
    );
    assert!(
        path.exists(),
        "读不动更要留在原地，否则连人能查的现场都没了"
    );

    // 对照腿：位置上空着 ⇒ 同样 None，但必须安静（首次启动本来就没东西要回放）
    drop(_holder);
    std::fs::remove_file(&path).expect("撤掉夹具文件");
    let ((d2, _), logs2) = capture_logs(take_recovery);
    assert!(d2.is_none(), "确认没有这个文件也是 None");
    assert!(
        !logs2.iter().any(|l| l.contains("恢复文件")),
        "「本来就没有」不该出一行，实得 {logs2:?}"
    );
}

/// 一批**已经落库**的增量，碰上"删不掉的恢复文件"：内容必须被中和掉。
///
/// 上面那条管的是 boot 侧（数据可能还没落库 ⇒ 宁可留在原地也不回放）。这条管镜像
/// 的另一半：数据**已经**在库里了，文件继续留着就等于下次启动把同一批再加一遍
/// —— 落库是纯累加、没有幂等键，多出来的量永久留在统计里。旧写法只 `remove_file`
/// 并在失败时打一行 error，也就是把"这次没删掉"升级成"以后每次都虚高"。
///
/// 夹具的句柄要与上面那条分开：这里放行 读+写、只挡住 DELETE（同步盘/编辑器握着
/// 句柄就是这个形状），覆盖写还能活 —— 那正是"中和"这个修法能成立的前提。
/// `share_mode(1)` 那种连写都挡的句柄归上面那条管。
#[cfg(windows)]
#[test]
fn settling_a_landed_batch_neutralizes_a_recovery_file_that_cannot_be_deleted() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_settle_locked");

    let path = recovery_path();
    std::fs::create_dir_all(path.parent().unwrap()).expect("建 data 目录");
    let dk = queries::day_key_of_date(chrono::Local::now().date_naive());
    std::fs::write(
        &path,
        format!(
            r#"{{"daily":[[{dk},5]],"hourly":[[{dk},3]],"keys":[[{dk},[["A",5]]]],"active":[],"apps":[],"devices":[],"device_keys":[],"last_ts":0}}"#
        ),
    )
    .expect("写恢复文件");

    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE，不给 FILE_SHARE_DELETE
        .open(&path)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::remove_file(&path).is_err(),
        "夹具没成立：这个句柄挡不住删除，测不到「清不掉」那一支"
    );
    assert!(
        std::fs::write(&path, "probe").is_ok()
            && std::fs::read_to_string(&path)
                .map(|t| t == "probe")
                .unwrap_or(false),
        "夹具过头：连覆盖写都挡住，那这条测的不是本函数能救的那个场景"
    );
    // 探针刚把内容写坏了，重新播一次
    std::fs::write(
        &path,
        format!(
            r#"{{"daily":[[{dk},5]],"hourly":[[{dk},3]],"keys":[[{dk},[["A",5]]]],"active":[],"apps":[],"devices":[],"device_keys":[],"last_ts":0}}"#
        ),
    )
    .expect("重播恢复文件");

    neutralize_recovery_file();

    assert!(
        path.exists(),
        "删不掉是这条的前提；它要是被删掉了，本条只是碰巧绿的"
    );
    let text = std::fs::read_to_string(&path).expect("中和之后文件仍要可读（它没被删掉）");
    let left: AggDeltasFile =
        serde_json::from_str(&text).expect("留下的必须是个解析得开的空增量文件");
    assert!(
        left.daily.is_empty()
            && left.hourly.is_empty()
            && left.keys.is_empty()
            && left.active.is_empty()
            && left.apps.is_empty()
            && left.devices.is_empty()
            && left.device_keys.is_empty(),
        "文件里还剩 daily={:?} —— 下次启动就把这批再加一遍",
        left.daily
    );
}

/// 没有兜底文件时不许**造**一个出来（快照写失败那一支：数据一直在内存里）。
#[test]
fn neutralizing_leaves_no_file_when_there_was_none_to_begin_with() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_settle_none");
    let path = recovery_path();
    assert!(!path.exists(), "夹具前提：这里本来不该有恢复文件");
    neutralize_recovery_file();
    assert!(
        !path.exists(),
        "没有文件时把「中和」做成了新建一个空文件 —— 那会让下次启动白读一趟"
    );
}

/// 恢复文件的位置被**目录**占着时，"中和没做成"必须点名。
///
/// 旧写法是一句 `!path.is_file() { return }`：那既不是"确认没有"（不能算没做过就没事），
/// 也不是"中和成了"，而现场一个字都不会有。
/// 探针：把这段换回 `!path.is_file()` 早退 ⇒ 本条红在日志断言（一行都不出）。
#[test]
fn a_non_file_in_the_recovery_slot_is_reported() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_settle_dir_slot");
    let path = recovery_path();
    std::fs::create_dir_all(&path).expect("用目录占住恢复文件的位置");

    let ((), logs) = crate::logger::capture_logs(neutralize_recovery_file);
    let text = logs.join("\n");
    assert!(
        text.contains("被非文件占着"),
        "这个名字中和不出去，不许当成「没有要中和的东西」，实得: {text}"
    );
    assert!(path.is_dir(), "不该去动占着位置的目录");
}

/// `stop()` 超时快照**取走**的那一批只存在于文件里：在途批次落成之后，不许因为
/// "agg 空了"就把它连同文件一起删掉。
///
/// 两条批次走的是两条命：`in_flight` 有写线程负责到底，而快照 `take=true` 从 agg
/// 里取走的那批（A）从没进过落库管道 —— 内存里没了、库里没有、只有那个文件。
/// 旧写法的 settle 只看 `agg.is_empty()` 就删文件，判据把"内存空"当成"都落库了"，
/// 于是 A 两头落空、且日志写的是"已确认落库，删除恢复文件"。
#[test]
fn nothing_is_lost_when_the_stop_snapshot_took_deltas_that_never_entered_the_pipeline() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery_took_batch");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    // B：正在落库的一批（被年度库的独占挡在 BEGIN IMMEDIATE 上）
    for i in 0..3 {
        w.record("A", t0 + i);
    }
    let path = paths::current_year_db_path();
    let blocker = connection::open_rw(&path).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    w.flush(false);
    for _ in 0..100 {
        let empty = w
            .state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if empty {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A：快照那一刻还留在 agg 里的一批 —— 它不会被任何人去落库
    for i in 0..2 {
        w.record("B", t0 + 10 + i);
    }

    w.stop();
    assert!(w.is_alive(), "前提：写线程还卡在落库里，stop 只能超时");
    let text = std::fs::read_to_string(recovery_path()).expect("两批都必须在恢复文件里");
    let file: AggDeltasFile = serde_json::from_str(&text).unwrap();
    assert_eq!(
        file.daily.iter().map(|(_, n)| n).sum::<i64>(),
        5,
        "快照要覆盖 在途 + 还在 agg 的，一共五次按键"
    );

    // 放开独占：B 真的落库，settle 随后收尾
    blocker.execute_batch("COMMIT;").unwrap();
    drop(blocker);
    w.stop_and_wait();

    // 唯一的判据：一条都不许"既不在库里、也不在恢复文件里"
    let in_file = match std::fs::read_to_string(recovery_path()) {
        Ok(t) => serde_json::from_str::<AggDeltasFile>(&t)
            .unwrap()
            .daily
            .iter()
            .map(|(_, n)| *n)
            .sum::<i64>(),
        Err(_) => 0,
    };
    let conn = connection::open_rw(&path).unwrap();
    let landed: i64 = conn
        .query_row("SELECT COALESCE(SUM(count),0) FROM daily_counts", [], |r| {
            r.get(0)
        })
        .unwrap();
    drop(conn);
    assert_eq!(
        landed, 5,
        "快照取走的 A 不能只留在恢复文件里：B 落库后应并回内存并在 stop 的末次 flush 真正落库"
    );
    assert_eq!(
        in_file, 0,
        "A 已落库，恢复文件里不能再留着它（否则下次启动重放第二遍）"
    );
}

/// 写线程还活着时，停止/panic 快照取走的批次不在 agg 里；备份前的 flush 只落
/// agg 里那批，回了话也不代表快照里那批已落库，不能报 Landed。
#[test]
fn a_live_writer_with_a_taken_snapshot_is_not_reported_as_landed_by_backup() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_live_snapshot_missed");
    let w = start_writer(Duration::from_secs(3600));
    register_panic_recovery(Arc::clone(&w));
    let t0 = today_noon_ts();
    w.record("A", t0);
    snapshot_recovery(&w.state, true);
    assert!(w.is_alive(), "前提：写线程还活着");
    assert_eq!(
        flush_for_backup(),
        BatchFlush::Missed,
        "快照取走的批次尚未落库，flush 回了话也不能回报 Landed"
    );
    if let Ok(mut slot) = super::recovery::PANIC_WRITER.lock() {
        *slot = None;
    }
    w.stop_and_wait();
}

/// 确认落库之后新来的普通增量不能算成“旧快照没落库”；而并回内存的旧快照批次
/// 要一直算到真正落库为止。
#[test]
fn new_input_after_a_confirmed_flush_is_not_a_missed_snapshot() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_post_flush_input");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();

    w.record("A", t0);
    snapshot_recovery(&w.state, true);
    w.record("B", t0 + 1);
    w.flush(true);
    assert!(
        w.has_unsettled_snapshot(),
        "settle 并回 agg 的旧快照批次在落库前必须继续算未落全"
    );
    assert_eq!(
        w.batch_after_confirmed_flush(),
        BatchFlush::Missed,
        "旧快照批次还在 agg 里，备份确认后仍要报 Missed"
    );

    w.flush(true);
    assert!(
        !w.has_unsettled_snapshot(),
        "旧快照批次真正落库后应清掉未落全标记"
    );
    w.record("C", t0 + 2);
    assert!(
        !w.has_unsettled_snapshot(),
        "flush 确认之后新到的普通增量不是旧快照批次"
    );
    assert_eq!(
        w.batch_after_confirmed_flush(),
        BatchFlush::Landed,
        "用户在备份确认期间继续打字，不能让备份回执误报 Missed"
    );

    w.stop_and_wait();
    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
}

/// 启动回放留下的副本，要等首批增量真的落库才删。
///
/// 修前是"读到即删"，而回放进内存的数据要等首次周期 flush（默认 10 秒）才进库
/// → 这 10 秒内再崩一次就是二次丢失，且盘上连痕迹都没有。
#[test]
fn recovery_copy_survives_until_the_replayed_deltas_land() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery_keep");
    // 造一份恢复文件：先起一个 writer，收到增量后按 stop 超时那条路做快照
    {
        let w = start_writer(Duration::from_secs(3600));
        w.record("A", queries::now_ts());
        w.record("A", queries::now_ts() + 1);
        snapshot_recovery(&w.state, true);
        assert!(recovery_path().exists(), "快照应写出恢复文件");
        w.stop_and_wait();
    }

    // 第二次"启动"：回放。原文件必须被改名带走（不能留在原地等着被重放第二次），
    // 副本先留着 —— 此时数据还没进库。
    let w = start_writer(Duration::from_millis(200));
    assert!(
        !recovery_path().exists(),
        "回放后原恢复文件不能再留在盘上（否则下次重放两次）"
    );
    assert!(
        recovery_kept_path().exists(),
        "回放要把恢复文件改名留成副本，读到就删等于只留 10 秒证据"
    );
    assert!(w.today_count() >= 2, "回放的增量要计入今日基准");

    // 等首批增量落库（interval=200ms）→ 副本此时才该消失
    for _ in 0..50 {
        if !recovery_kept_path().exists() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !recovery_kept_path().exists(),
        "首批增量落库后回放副本必须被删掉，别永久留在 data/ 里"
    );
    w.stop_and_wait();
}

/// 回放副本要等**这一批全部落成**才扔，不能"有一年半载落成了就当没事了"。
///
/// 元旦当晚一份增量常跨两个年份库：新年库写成、旧年库因归档/被占写失败并回填内存，
/// 而原先 `drop_recovery_leftover` 挂在 `wrote_any` 那一支 —— 副本就在这一行被删掉了。
/// 那批旧年数据此刻只剩内存里那一份，进程一退（或当场崩）就两头落空、盘上无痕迹。
#[test]
fn the_replay_copy_waits_for_every_year_in_the_batch_to_land() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_leftover_partial");
    let now = chrono::Local::now();
    let last_year = now.year() - 1;
    let dk_last = queries::day_key_of_date(
        chrono::NaiveDate::from_ymd_opt(last_year, 12, 31).expect("12-31 一定存在"),
    );
    let dk_today = queries::day_key_of_date(now.date_naive());

    // ―― 第一次"启动"：攒一批跨年增量，按 stop 那条路写成恢复文件 ――
    {
        let w = start_writer(Duration::from_secs(3600));
        {
            let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
            agg.daily.insert(dk_last, 4);
            agg.daily.insert(dk_today, 3);
        }
        snapshot_recovery(&w.state, true);
        assert!(recovery_path().exists(), "前提：恢复文件要跨两次启动留着");
        w.stop_and_wait();
    }

    // ―― 第二次"启动"：上一年的库位置做成目录 ⇒ 那一半年份永远写不进去 ――
    let blocked = paths::year_db_path(last_year);
    std::fs::create_dir_all(&blocked).expect("把上一年的库做成同名目录");
    let w = start_writer(Duration::from_secs(3600));
    assert!(
        recovery_kept_path().exists(),
        "前提：回放要留下副本，否则这条用例没有观察量"
    );
    w.flush(true);

    // 前提三件：今年的那半真落库了、上一年的那半真没落、副本因此还得留着
    assert!(
        w.flush_seq() > 0,
        "前提：今年那半要真的落成，否则测的是「全失败」那一支"
    );
    assert!(
        w.state
            .agg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .daily
            .contains_key(&dk_last),
        "前提：上一年那半要确实留在内存里（没落库），副本才有存在的理由"
    );
    assert!(
        recovery_kept_path().exists(),
        "旧年那半还没落库就把回放副本删了 —— 它此刻只剩内存里那一份，进程一退就两头落空"
    );

    // ―― 放开障碍：同一批要能补落，且**只落一次**（副本不是永久垃圾） ――
    std::fs::remove_dir(&blocked).expect("撤掉目录障碍");
    w.flush(true);
    assert!(
        !recovery_kept_path().exists(),
        "全部落成后副本该删掉，别永久留在 data/ 里"
    );
    let conn = connection::open_rw(&blocked).expect("上一年库该被补建出来");
    let landed_last: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM daily_counts WHERE date_key=?1",
            [dk_last],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        landed_last, 4,
        "旧年那半要补落且只落一次，实得 {landed_last}"
    );
    w.stop_and_wait();
}

/// 今日尚未落库的按键增量：统计线程拿它补「近 N 天」那张卡片。
///
/// 两条都得钉住，否则补法会双重计数：**未落库时它就是那批增量**，
/// 而落库之后必须归零（同一批已经进了库里的窗口和）。
#[test]
fn today_pending_count_covers_only_unflushed_deltas() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_pending");
    let w = start_writer(Duration::from_secs(3600));
    assert_eq!(w.today_pending_count(), 0, "开局没有未落库增量");

    let t0 = today_noon_ts();
    for i in 0..6 {
        w.record("A", t0 + i);
    }
    assert_eq!(w.today_pending_count(), 6, "这 6 次还没落库");

    w.flush(true);
    assert_eq!(
        w.today_pending_count(),
        0,
        "落库之后必须归零 —— 否则统计线程把同一批加两遍"
    );

    // 落库管道里那一批（已从 agg 取走、SQLite 还没提交）同样算"尚未落库"。
    // 只读 agg 的旧写法会在每次 flush 期间把这个数掉成 0，而库里还没长出同一批，
    // 统计线程补出来的「近 N 天」就少一截再弹回。
    let taken = {
        w.record("B", t0 + 100);
        let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        agg.take_for_flush()
    };
    *w.state.in_flight.lock().unwrap_or_else(|e| e.into_inner()) = taken;
    w.state.in_flight_settled.store(false, Ordering::Release);
    assert_eq!(
        w.today_pending_count(),
        1,
        "在途批次还没落库，必须仍算作今日增量"
    );
    // 模拟落库成功后的收尾（与 flush_pending 同一形状）：在途作废，读数归零。
    *w.state.in_flight.lock().unwrap_or_else(|e| e.into_inner()) = AggDeltas::default();
    w.state.in_flight_settled.store(true, Ordering::Release);
    assert_eq!(w.today_pending_count(), 0, "在途落成之后不许再算一遍");

    w.stop_and_wait();
}

/// 部分年份落库失败回填 agg 时，在途批次的收尾必须在同一个 agg 临界区里完成：
/// 恢复快照先拿 agg 锁；若先 drop(agg) 再清 in_flight，它会读到「回填后的 agg +
/// 仍在途的整批」，同一批增量在兜底文件里算两遍。
#[test]
fn partial_flush_failure_settles_in_flight_before_releasing_agg() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let start = src
        .find("// 回填内存，避免数据丢失")
        .expect("失败回填分支不见了");
    let end = src[start..]
        .find("\n    false\n}")
        .map(|i| start + i)
        .expect("失败回填分支没收尾");
    let body = &src[start..end];
    let clear = body
        .find("state.in_flight.lock()")
        .expect("回填分支没清在途批次");
    let settled = body
        .find("state.in_flight_settled.store(true")
        .expect("回填分支没置 in_flight_settled");
    let drop_agg = body.find("drop(agg);").expect("回填分支没释放 agg 锁");
    assert!(
        clear < drop_agg && settled < drop_agg,
        "清在途/置 settled 必须在 drop(agg) 之前，否则并发恢复快照会重复计入整批"
    );
}

/// 应用时长归属：间隔秒数在**事件发生时**归给当时的前台应用，
/// 与活跃时长共用门限（≥/≤ 一致），无归属时只记活跃、不记应用。
#[test]
fn record_credits_gap_to_current_app() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_credits");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    let dk = queries::day_key_of_ts(t0);

    w.record("A", t0); // 首事件：无间隔可归
    w.set_current_app(Some("Obsidian.exe"));
    w.record("A", t0 + 10); // 间隔 10s → Obsidian
    w.set_current_app(Some("WorkBuddy.exe"));
    w.record("A", t0 + 30); // 间隔 20s → WorkBuddy
    w.record("A", t0 + 200); // 间隔 170s > 60s：既不活跃也不归属
    w.set_current_app(None);
    w.record("A", t0 + 205); // 间隔 5s：只有活跃，无应用归属

    let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(agg.active.get(&dk), Some(&35), "活跃 = 10 + 20 + 5");
    assert_eq!(agg.apps.get(&(dk, "Obsidian.exe".to_string())), Some(&10));
    assert_eq!(agg.apps.get(&(dk, "WorkBuddy.exe".to_string())), Some(&20));
    assert_eq!(agg.apps.len(), 2, "无归属的 5 秒不应落到任何应用上");
    drop(agg);
    w.stop_and_wait();
}

/// current_app 是会话态：flush 取走增量后必须保留，
/// 否则每次落库（10 秒一次）后的第一个间隔都会丢掉归属。
#[test]
fn current_app_persists_across_flush() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_curapp");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = today_noon_ts();
    let dk = queries::day_key_of_ts(t0);

    w.set_current_app(Some("Obsidian.exe"));
    w.record("A", t0);
    w.record("A", t0 + 5);
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(agg.apps.get(&(dk, "Obsidian.exe".to_string())), Some(&5));
    }
    w.flush(true);
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert!(agg.apps.is_empty(), "flush 应取走应用增量");
        assert_eq!(
            agg.current_app.as_deref(),
            Some("Obsidian.exe"),
            "当前前台应用应跨 flush 保留"
        );
    }
    w.record("A", t0 + 10);
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            agg.apps.get(&(dk, "Obsidian.exe".to_string())),
            Some(&5),
            "flush 后的事件仍应归属到同一应用"
        );
    }
    w.stop_and_wait();
}

/// 设备 × 键名明细：累加、落库，且不污染主统计键名表。
#[test]
fn record_device_key_persists_rows() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devkey");
    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    let dk = queries::day_key_of_ts(ts);
    let dev = "HID#VID_046D&PID_C52B";

    w.record_device(dev, "我的新鼠标 · 046D/C52B", "mouse", ts);
    w.record_device_key(dev, "鼠标左键", ts);
    w.record_device_key(dev, "鼠标左键", ts);
    w.record_device_key(dev, "滚轮上滑", ts);
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            agg.device_keys
                .get(&(dk, dev.to_string(), "鼠标左键".to_string())),
            Some(&2)
        );
        assert!(agg.keys.is_empty(), "设备键名不得进主统计键名表");
    }
    w.flush(true);
    let year = chrono::Local::now().date_naive().year();
    let conn = crate::db::connection::open_ro(&paths::year_db_path(year)).unwrap();
    let read = |key: &str| -> i64 {
        conn.query_row(
            "SELECT k.count FROM device_key_counts k \
               JOIN devices d ON d.id = k.device_id \
             WHERE k.date_key = ?1 AND d.device_key = ?2 AND k.key_name = ?3",
            rusqlite::params![dk, dev, key],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(read("鼠标左键"), 2);
    assert_eq!(read("滚轮上滑"), 1);
    drop(conn);
    w.stop_and_wait();
}

/// 设备维度：record_device 只累加 devices 聚合，不污染主统计；
/// 类型冲突升级 hybrid；登记信息保留在会话态（flush 后仍在）。
#[test]
fn record_device_isolated_from_main_stats() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_device");
    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    let dk = queries::day_key_of_ts(ts);

    w.record("A", ts);
    w.record_device(
        "HID#VID_046D&PID_C52B",
        "我的新鼠标 · 046D/C52B",
        "mouse",
        ts,
    );
    w.record_device(
        "HID#VID_046D&PID_C52B",
        "我的新鼠标 · 046D/C52B",
        "mouse",
        ts,
    );
    // 同一实例产生键盘事件 → hybrid
    w.record_device(
        "HID#VID_046D&PID_C52B",
        "我的新鼠标 · 046D/C52B",
        "keyboard",
        ts,
    );

    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        let dev = "HID#VID_046D&PID_C52B".to_string();
        assert_eq!(agg.devices.get(&(dk, dev.clone())), Some(&3));
        assert_eq!(
            agg.daily.get(&dk),
            Some(&1),
            "record_device 不得计入主统计 daily"
        );
        // 主统计只含显式 record 的那 1 次按键，设备事件不新增键名
        assert_eq!(
            agg.keys.get(&dk).and_then(|m| m.get("A")),
            Some(&1),
            "record_device 不得计入键名排行"
        );
        assert_eq!(agg.keys[&dk].len(), 1, "设备事件不得新增键名");
        assert_eq!(
            agg.device_meta.get(&dev).map(|m| m.kind.as_str()),
            Some("hybrid")
        );
    }
    w.flush(true);
    // flush 后登记信息仍在内存（会话态），计数已取走
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert!(agg.devices.is_empty(), "flush 应取走设备计数");
        assert!(!agg.device_meta.is_empty(), "设备登记应跨 flush 保留");
    }
    w.stop_and_wait();
}

/// 设备维度落库：device_counts 累加 + devices 登记表写入。
#[test]
fn flush_writes_device_tables() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devflush");
    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    let dk = queries::day_key_of_ts(ts);
    let dev = "HID#VID_1234&PID_5678".to_string();

    w.record_device(&dev, "测试鼠标 · 1234/5678", "mouse", ts);
    w.record_device(&dev, "测试鼠标 · 1234/5678", "mouse", ts);
    w.flush(true);

    let conn = connection::open_ro(&paths::current_year_db_path()).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT c.count FROM device_counts c JOIN devices d ON d.id = c.device_id \
             WHERE c.date_key = ?1 AND d.device_key = ?2",
            rusqlite::params![dk, dev],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
    let (id, name, kind): (i64, String, String) = conn
        .query_row(
            "SELECT id, name, kind FROM devices WHERE device_key = ?1",
            [&dev],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(name, "测试鼠标 · 1234/5678");
    assert_eq!(kind, "mouse");
    // 字典化：统计表存 id，且只登记一行（两次事件不重复登记）
    assert!(id > 0, "devices 必须有整数 id");
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM devices WHERE device_key = ?1",
            [&dev],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    w.stop_and_wait();
}

/// 启动预热：库里已登记的设备名/类型应在首个输入事件之前就可用。
///
/// 这消掉了「恢复回放 → 首次 flush」必然缺 device_meta 的空窗
/// （`AggDeltasFile` 不带该字段），也让刚启动到用户第一次动键鼠之间的
/// 那段时间无需依赖占位补登。占位行（name == device_key / 空名）必须被跳过，
/// 否则等于把脏名字读回来固化成「真名」。
#[test]
fn start_preloads_device_meta_from_registry() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_preload");

    let year = chrono::Local::now().year();
    {
        let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        let ins = |key: &str, name: &str, kind: &str| {
            conn.execute(
                "INSERT OR REPLACE INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3)",
                rusqlite::params![key, name, kind],
            )
            .unwrap();
        };
        ins("HID#VID_24AE&PID_1464#a", "我的鼠标 · 24AE/1464", "mouse");
        ins(
            "HID#VID_07D7&PID_EFFF#b",
            "我的键盘 · 07D7/EFFF",
            "keyboard",
        );
        // 占位行：名字就是路径本身（历史补登的产物），不得被预热读回去
        ins(
            r"\\?\HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000",
            r"\\?\HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000",
            "unknown",
        );
        ins("HID#VID_1111&PID_2222#c", "", "mouse");
    }

    let w = start_writer(Duration::from_secs(3600));
    {
        let agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            agg.device_meta
                .get("HID#VID_24AE&PID_1464#a")
                .map(|m| m.name.as_str()),
            Some("我的鼠标 · 24AE/1464"),
            "已登记设备应被预热"
        );
        assert_eq!(
            agg.device_meta
                .get("HID#VID_07D7&PID_EFFF#b")
                .map(|m| m.kind.as_str()),
            Some("keyboard"),
            "设备类型也应一并预热"
        );
        assert!(
            !agg.device_meta
                .contains_key(r"\\?\HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000"),
            "name == device_key 的占位行不得被当成真名读回"
        );
        assert!(
            !agg.device_meta.contains_key("HID#VID_1111&PID_2222#c"),
            "空名登记行不得被预热"
        );
        assert_eq!(agg.device_meta.len(), 2, "只有两条真实登记应进入会话态");
    }
    w.stop_and_wait();
}

/// 缺设备登记时的兜底命名：不能把裸路径写进 devices.name（2026-09-21）。
///
/// 恢复文件回放会把 device_meta 置空（会话态不透传），首次 flush 走 meta=None 分支；
/// 而查询侧只在 name 为空时才回退，所以这里必须写出人话，
/// 否则设备排行会顶出一长串 `\\?\HID#VID_...`，直到该设备下一次真名 flush 为止。
#[test]
fn device_id_in_db_registers_readable_name_without_meta() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devfb");

    let year = chrono::Local::now().year();
    let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
    connection::ensure_schema(&conn, year).unwrap();
    const DEV: &str = r"\\?\HID#VID_046D&PID_C52B&MI_00#8&2c5f&0&0000#{378de44c}";
    const UPSERT: &str = "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3) \
         ON CONFLICT(device_key) DO UPDATE SET name = excluded.name, kind = excluded.kind \
         RETURNING id";

    let mut upsert = conn.prepare(UPSERT).unwrap();
    let id = device_id_in_db(&conn, &mut upsert, DEV, None).unwrap();
    drop(upsert);
    assert!(id > 0, "补登必须拿到整数 id");
    let name: String = conn
        .query_row("SELECT name FROM devices WHERE id = ?1", [id], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "HID 设备 · 046D/C52B", "缺登记时应写回退命名");
    assert_ne!(name, DEV, "绝不能是裸设备实例路径");

    // 设备补齐后（真名随首个真实事件到达）UPSERT 应覆盖成真名且不新开登记行
    let real = DeviceMeta {
        name: "我的新鼠标 · 046D/C52B".to_string(),
        kind: "mouse".to_string(),
    };
    let mut upsert = conn.prepare(UPSERT).unwrap();
    let id2 = device_id_in_db(&conn, &mut upsert, DEV, Some(&real)).unwrap();
    drop(upsert);
    assert_eq!(id2, id, "补名必须命中同一登记行");
    let (name2, kind2): (String, String) = conn
        .query_row("SELECT name, kind FROM devices WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(name2, "我的新鼠标 · 046D/C52B");
    assert_eq!(kind2, "mouse");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1, "同一设备只登记一行");

    drop(conn);
}

/// A 道⑥：批次里只有计数、没有登记信息时，**不许把库里已有的真名降级**成回退名 + unknown。
///
/// 上一场悬着的可达路径在这里钉死了：`devices` 的 UPSERT 是 `name = excluded.name`
/// 的无条件覆盖，而 `preload_device_meta` 的三条早退（表不存在 / `open_ro` 失败 /
/// prepare 失败）全是静默 return —— 当年库被退出备份或同步盘占住的那一次启动，
/// 会话态里就没有任何登记信息，而这批计数照样要落库。旧写法把每一台设备的名字
/// 换成回退名、kind 换成 unknown，界面上设备排行当场退化，日志一个字没有。
#[test]
fn meta_less_round_keeps_an_existing_registration() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devdegrade");
    const UPSERT: &str = "INSERT INTO devices (device_key, name, kind) VALUES (?1, ?2, ?3) \
         ON CONFLICT(device_key) DO UPDATE SET name = excluded.name, kind = excluded.kind \
         RETURNING id";

    let year = chrono::Local::now().year();
    let conn = connection::open_rw(&paths::current_year_db_path()).unwrap();
    connection::ensure_schema(&conn, year).unwrap();
    let real = DeviceMeta {
        name: "罗技键盘 · 062A/4100".to_string(),
        kind: "keyboard".to_string(),
    };

    // 上一轮：真名落进了库
    let mut upsert = conn.prepare(UPSERT).unwrap();
    let id = device_id_in_db(
        &conn,
        &mut upsert,
        "HID#VID_062A&PID_4100#keep",
        Some(&real),
    )
    .unwrap();
    drop(upsert);

    // 这一轮：只有计数、没有登记信息（preload 静默早退的形状）
    let mut upsert = conn.prepare(UPSERT).unwrap();
    let id2 = device_id_in_db(&conn, &mut upsert, "HID#VID_062A&PID_4100#keep", None).unwrap();
    drop(upsert);
    assert_eq!(id2, id, "同一设备仍要命中同一登记行");
    let (name, kind): (String, String) = conn
        .query_row("SELECT name, kind FROM devices WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(name, "罗技键盘 · 062A/4100", "缺登记的一轮不得改写已有真名");
    assert_eq!(kind, "keyboard", "kind 同理，不能被换成 unknown");

    // 反面对照：库里还没有这一行时，占位登记必须补上（漏登记会让查询侧 JOIN 丢行）
    let mut upsert = conn.prepare(UPSERT).unwrap();
    let fresh = device_id_in_db(&conn, &mut upsert, "HID#VID_9999&PID_8888#new", None).unwrap();
    drop(upsert);
    assert!(fresh > 0, "缺登记且库里没有行时仍要补登");
    let (fname, fkind): (String, String) = conn
        .query_row(
            "SELECT name, kind FROM devices WHERE id = ?1",
            [fresh],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(fname, "HID 设备 · 9999/8888", "补登要写人话，不是裸路径");
    assert_eq!(fkind, "unknown");
    drop(conn);
}

/// 预热没做成时必须说出"哪个库、败在哪一步、用户会看到什么"。
///
/// 旧写法四个早退全是静默 return：当年库被同步盘换成占位文件、被另一个进程独占
/// 的那次启动，会话态里没有任何登记信息，界面上设备名先退成占位串，日志一个字没有。
/// 正常的"今年还没有库"仍要安静 —— 那是首启，不是故障。
#[test]
fn a_failed_device_preload_says_which_step_failed() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_preload_fail");
    let path = paths::current_year_db_path();

    let mut agg = AggDeltas::default();
    let ((), logs) = crate::logger::capture_logs(|| preload_device_meta(&mut agg));
    assert!(
        logs.iter().all(|l| !l.contains("设备登记预热")),
        "今年还没有库是正常首启，不该报警: {logs:?}"
    );

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not a sqlite database").unwrap();
    let mut agg = AggDeltas::default();
    let ((), logs) = crate::logger::capture_logs(|| preload_device_meta(&mut agg));
    let shown = logs.join("\n");
    assert!(
        shown.contains("设备登记预热跳过"),
        "打不开必须出声: {shown}"
    );
    assert!(shown.contains("库打不开"), "要说清败在哪一步: {shown}");
    assert!(
        shown.contains(&path.file_name().unwrap().to_string_lossy().into_owned()),
        "要点名哪个库: {shown}"
    );
    assert!(agg.device_meta.is_empty());

    // 库能打开、但表形态不对（旧版 devices 只有两列）⇒ 准备语句这一步失败
    std::fs::remove_file(&path).unwrap();
    {
        let conn = connection::open_rw(&path).unwrap();
        conn.execute_batch("CREATE TABLE devices (device_key TEXT NOT NULL, name TEXT NOT NULL);")
            .unwrap();
    }
    let mut agg = AggDeltas::default();
    let ((), logs) = crate::logger::capture_logs(|| preload_device_meta(&mut agg));
    let shown = logs.join("\n");
    assert!(shown.contains("语句准备不了"), "要说清败在哪一步: {shown}");
    assert!(
        shown.contains("占位名"),
        "要说出用户会看到什么，而不只是失败了: {shown}"
    );

    // 第四臂：**这一次 stat 自己问不出**。原先登记成眼验账（"要 ACL 拒绝才造得出"），
    // 现量推翻了那句：把库位置做成自指 junction，`metadata` 报 os error 1921，
    // 就是这一臂在真实系统调用下的形状（工装 `paths::test_self_loop_junction`）。
    // 旧写法在这里是 `Path::exists()` ⇒ 那次失败读成"今年还没建库"⇒ 整次启动安静退成占位名。
    connection::clear_ro_cache();
    std::fs::remove_file(&path).expect("换夹具前要拿掉那份旧表形态的库（先 clear_ro_cache）");
    if !paths::test_self_loop_junction(&path) {
        eprintln!("这台机器建不出自指 junction，第四臂跳过（不是测过了）");
        return;
    }
    let mut agg = AggDeltas::default();
    let ((), logs) = crate::logger::capture_logs(|| preload_device_meta(&mut agg));
    let shown = logs.join("\n");
    assert!(
        shown.contains("说不出这个库在不在"),
        "stat 问不出那一臂要出声，不许与「今年还没建库」共用同一个安静早退: {shown}"
    );
    assert!(
        shown.contains("占位名"),
        "这一臂也要说出用户会看到什么: {shown}"
    );
    assert!(
        agg.device_meta.is_empty(),
        "问不出时不许带进任何登记基线（那是「没有名字」的另一副面孔）"
    );
}

/// 预热的第一问也必须走那把三态尺子 —— `Path::exists()` 不许再出现在这里。
///
/// `exists()` 把「这一次 stat 自己失败了」读成"今年还没建库"⇒ 整次启动退成占位名而日志
/// 一个字没有，而同一函数下面三处早退各自都要说出原因（上面那条用例盯的就是那三处）。
/// ⚠ 这一支**不再是眼验账**：`a_failed_device_preload_says_which_step_failed` 的第四臂
/// 用自指 junction 拿到真实的 stat 失败（os error 1921）。上一版这里写着"无头造不出
/// （要 ACL 拒绝）"，那条判断被现量推翻 —— 要的不是特权，只是 stat 回来的码不是 2/3。
/// 这条判据仍留着：它守的是"第一问必须问三态那把尺子、且排在开库之前"这个**顺序**，
/// 那是行为用例在"库根本不存在"那种夹具下照不出来的东西。
#[test]
fn the_preload_asks_presence_before_it_opens() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn preload_device_meta(")
        .expect("预热函数找不到了（判据要跟着改）");
    let raw = &prod[at..at + prod[at..].find("\n}").expect("函数体切不出来")];
    let body: String = raw
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !body.contains(".exists()"),
        "又用 exists() 猜在不在 —— stat 失败会被读成「今年没建库」而一声不吭"
    );
    assert!(
        body.contains("queries::year_db_presence(&path)"),
        "这一问要走那把共用的三态尺子"
    );
    assert!(
        body.contains("说不出这个库在不在"),
        "问不出时要交回原因，而不是当成「没有」"
    );
}

/// 表里有坏行时只丢那一行，但必须数出来并带第一条原因。
#[test]
fn device_preload_drops_only_the_unreadable_row() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_preload_badrow");
    let path = paths::current_year_db_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let conn = connection::open_rw(&path).unwrap();
        connection::ensure_schema(&conn, chrono::Local::now().year()).unwrap();
        // name 是 TEXT 列，塞一个 BLOB：好行照读，坏行只影响自己
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES ('k-bad', X'FF', 'keyboard')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (device_key, name, kind) VALUES ('k-good', '真名', 'mouse')",
            [],
        )
        .unwrap();
    }

    let mut agg = AggDeltas::default();
    let ((), logs) = crate::logger::capture_logs(|| preload_device_meta(&mut agg));
    let shown = logs.join("\n");
    assert!(
        shown.contains("1 行读不出来"),
        "坏行要数出来，不能只丢不报: {shown}"
    );
    assert!(
        agg.device_meta.contains_key("k-good"),
        "好行照常载入，坏行不牵连别人"
    );
    assert!(!agg.device_meta.contains_key("k-bad"));
}

/// A 道⑦：开库与建表两步的失败要各说各话，且都必须带上是哪一年的库。
///
/// 上一场只钉住了 `open_rw` 那一半（`ensure_schema` 没有稳定夹具）。现在拆成
/// [`open_year_db`] / [`ensure_year_schema`]，两半分别注入验证。
/// 建表那一半的夹具是「库能打开、写被拒」（`PRAGMA query_only`），
/// 这正是同步盘换成占位文件、只读挂载点这类现场形状。
#[test]
fn year_db_open_and_schema_failures_say_which_half() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_yearhalf");

    // 半 1：年库路径是个目录 → 开库这一步就该失败，措辞是"打开 … 失败"
    let blocked = 1971;
    std::fs::create_dir_all(paths::year_db_path(blocked)).unwrap();
    let why = open_year_db(blocked).unwrap_err();
    assert!(why.starts_with("打开 1971 年库 "), "措辞走样: {why}");
    assert!(why.contains("失败"), "必须带原因: {why}");

    // 半 2：库能打开、建表被拒 → 措辞必须是"初始化 … 结构失败"，
    // 不能含糊成"打不开"，否则排查时把 schema 问题当路径问题找。
    let year = chrono::Local::now().year();
    let conn = open_year_db(year).unwrap();
    conn.execute_batch("PRAGMA query_only = ON;").unwrap();
    let why = ensure_year_schema(&conn, year).unwrap_err();
    assert!(
        why.starts_with(&format!("初始化 {year} 年库结构失败")),
        "建表失败被说成了别的: {why}"
    );
    assert!(why.len() > 20, "原因得真的带上 SQLite 原文: {why}");
    drop(conn);
}

/// 端到端：崩溃恢复回放后的首次落库应当用**真名**补登，而不是占位名。
///
/// 恢复文件故意不带 device_meta，回放后落库只能靠 `preload_device_meta`
/// 把库里的登记表读回来。缺这层时这里写进去的是 `[recovery]*` 前的回退名
/// （"HID 设备 · 24AE/1464"），虽然不再是机器串，但仍丢失了用户看到的设备名。
#[test]
fn recovery_replay_writes_real_device_name() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devname");

    let ts = queries::now_ts();
    let dev = "HID#VID_24AE&PID_1464#e2e".to_string();
    let real_name = "端到端鼠标 · 24AE/1464";
    // B14-2：落库前 device_id_in_db 会把键归一到硬件身份段 ——
    // 登记行按身份键存，查询也得按身份键问
    let dev_in_db = crate::device_alias::hardware_identity_key(&dev);
    let name_in_db = || -> Option<String> {
        connection::open_ro(&paths::current_year_db_path())
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT name FROM devices WHERE device_key=?1",
                    [&dev_in_db],
                    |r| r.get(0),
                )
                .ok()
            })
    };

    // 1. 正常记一次并落库 —— 登记行进入 devices 表（预热的数据来源）
    let w = start_writer(Duration::from_secs(3600));
    w.record_device(&dev, real_name, "mouse", ts);
    w.flush(true);
    assert_eq!(name_in_db().as_deref(), Some(real_name), "首次落库应是真名");

    // 2. 又有两次输入，进程被强杀：这 2 次只存在于恢复文件里
    w.record_device(&dev, real_name, "mouse", ts);
    w.record_device(&dev, real_name, "mouse", ts);
    snapshot_recovery(&w.state, true);
    w.stop_and_wait();

    // 3. 重启回放 + 落库：登记名字必须是真名，不能被回退命名顶掉
    let w2 = start_writer(Duration::from_secs(3600));
    w2.flush(true);
    let deadline = Instant::now() + Duration::from_secs(15);
    while w2.flush_seq() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        name_in_db().as_deref(),
        Some(real_name),
        "恢复回放后的补登应保留原设备名，预热失效时会退化成回退名"
    );
    let cnt: i64 = connection::open_ro(&paths::current_year_db_path())
        .ok()
        .and_then(|conn| {
            conn.query_row(
                "SELECT COALESCE(SUM(c.count),0) FROM device_counts c \
                   JOIN devices d ON d.id = c.device_id \
                  WHERE d.device_key=?1",
                [&dev_in_db],
                |r| r.get(0),
            )
            .ok()
        })
        .unwrap_or(0);
    assert_eq!(cnt, 3, "1 次直接落库 + 2 次回放，不得重复或丢计数");
    w2.stop_and_wait();
}

/// 恢复机制：设备计数随快照落盘并回放，恰好落库一次。
#[test]
fn recovery_replays_device_counts_once() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_devrec");

    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    let dk = queries::day_key_of_ts(ts);
    let dev = "HID#VID_AAAA&PID_BBBB".to_string();
    w.record_device(&dev, "恢复测试键盘 · AAAA/BBBB", "keyboard", ts);
    w.record_device(&dev, "恢复测试键盘 · AAAA/BBBB", "keyboard", ts);
    snapshot_recovery(&w.state, true);
    w.stop_and_wait();

    let db_count = || -> i64 {
        connection::open_ro(&paths::current_year_db_path())
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT COALESCE(SUM(c.count),0) FROM device_counts c \
                       JOIN devices d ON d.id = c.device_id \
                     WHERE c.date_key=?1 AND d.device_key=?2",
                    rusqlite::params![dk, dev],
                    |r| r.get(0),
                )
                .ok()
            })
            .unwrap_or(0)
    };
    let base = db_count();

    let w2 = start_writer(Duration::from_secs(3600));
    w2.flush(true);
    let deadline = Instant::now() + Duration::from_secs(15);
    while w2.flush_seq() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(db_count(), base + 2, "设备计数应恰好回放一次");
    w2.stop_and_wait();
}

/// 跨年批次旧年已落、新年失败后退出，恢复文件只能留下失败年份；重启恰好补落一次。
#[test]
fn partial_year_landing_is_not_replayed_twice() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery_partial_year");
    let now = chrono::Local::now();
    let last_year = now.year() - 1;
    let dk_last = queries::day_key_of_date(
        chrono::NaiveDate::from_ymd_opt(last_year, 12, 31).expect("12-31 一定存在"),
    );
    let dk_today = queries::day_key_of_date(now.date_naive());
    let blocked = paths::year_db_path(last_year);
    std::fs::create_dir_all(&blocked).expect("把上一年的库做成同名目录");
    {
        let w = start_writer(Duration::from_secs(3600));
        {
            let mut agg = w.state.agg.lock().unwrap_or_else(|e| e.into_inner());
            agg.daily.insert(dk_last, 4);
            agg.daily.insert(dk_today, 3);
        }
        w.flush(true);
        assert!(w.flush_seq() > 0, "前提：今年那半已经落库");
        w.stop_and_wait();
    }
    let saved: AggDeltasFile = serde_json::from_str(
        &std::fs::read_to_string(recovery_path()).expect("失败年份必须留下恢复文件"),
    )
    .expect("恢复文件要能解析");
    assert_eq!(
        saved
            .daily
            .iter()
            .map(|(dk, _)| *dk)
            .collect::<std::collections::HashSet<_>>(),
        std::iter::once(dk_last).collect(),
        "已落库的今年那半不许再进恢复文件"
    );
    assert_eq!(
        saved.daily.iter().map(|(_, n)| *n).sum::<i64>(),
        4,
        "恢复文件只保留真正未落库的旧年四次"
    );

    std::fs::remove_dir(&blocked).expect("撤掉旧年库障碍");
    let w = start_writer(Duration::from_secs(3600));
    w.flush(true);
    let last: i64 = connection::open_ro(&blocked)
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM daily_counts WHERE date_key=?1",
            [dk_last],
            |r| r.get(0),
        )
        .unwrap();
    let today: i64 = connection::open_ro(&paths::current_year_db_path())
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(count),0) FROM daily_counts WHERE date_key=?1",
            [dk_today],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((last, today), (4, 3), "失败年份补落一次，成功年份不能重放");
    w.stop_and_wait();
}

/// 恢复机制：快照落盘并从内存移除 → 正常 flush 不再落库 →
/// 重启回放后恰好落库一次且文件被删除（不重复计数）。
#[test]
fn recovery_snapshot_replayed_once() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("recovery");

    let w = start_writer(Duration::from_secs(3600));
    let ts = queries::now_ts();
    w.record("A", ts);
    w.record("A", ts);
    snapshot_recovery(&w.state, true);
    assert!(recovery_path().exists(), "快照应写入恢复文件");
    w.stop_and_wait(); // 内存已空，stop 的最终 flush 不会再写库

    // 并行测试共享全局 app_dir，库中可能有其他测试的数据，
    // 因此全部用相对断言验证"回放数据恰好落库一次"。
    // 库文件可能尚未创建（本测试早于任何 flush 运行）：缺失视为 0。
    let dk = queries::day_key_of_ts(ts);
    let db_count = || -> i64 {
        connection::open_ro(&paths::current_year_db_path())
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT COALESCE(SUM(count),0) FROM daily_counts WHERE date_key=?1",
                    [dk],
                    |r| r.get(0),
                )
                .ok()
            })
            .unwrap_or(0)
    };
    let base = db_count();

    let w2 = start_writer(Duration::from_secs(3600));
    assert!(w2.today_count() >= 2, "回放的今日计数应计入缓存基准");
    assert_eq!(w2.flush_seq(), 0);
    w2.flush(true);
    // flush(true) 只等 3 秒，并行测试短暂占用 DB 写锁时可能提前返回；
    // 数据由写线程异步落库，这里轮询等待（序号递增 = 落库成功）。
    let deadline = Instant::now() + Duration::from_secs(15);
    while w2.flush_seq() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(w2.flush_seq(), 1, "成功落库后序号应递增");
    assert_eq!(db_count(), base + 2, "回放数据应恰好落库一次");
    assert!(!recovery_path().exists(), "恢复文件回放后应删除");
    w2.stop_and_wait();
}

/// 午夜之后、今天还没输入时，显示侧不能把昨天的缓存当成"今日"。
///
/// 写线程只在**下一条事件**上清零（`record`），而统计线程每 500ms 就推一次数、
/// 插件的 `today_count` 也随时可能被调用 —— 少了这条，程序挂过午夜后窗口与悬浮窗
/// 会一直显示昨天的一整天，直到用户碰一下键鼠。
#[test]
fn a_stale_today_cache_reads_as_zero_until_the_first_event() {
    assert_eq!(
        today_cache_for_display(20261019, 20261020, 20_000, 3600),
        (0, 0),
        "跨过午夜、今天还没输入：昨天的一整天不能当成今日"
    );
    assert_eq!(
        today_cache_for_display(20261020, 20261020, 5, 12),
        (5, 12),
        "同一天原样交出缓存"
    );
    // 时钟往回跳时缓存可能是"未来"的日键；它同样不是今天，显示 0，
    // 随后 `record` 会把日键改回当天并置 reanchor。
    assert_eq!(today_cache_for_display(20261021, 20261020, 9, 9), (0, 0));
}

/// 暂停期间的间隔不能算活跃：进入暂停时要清掉"上一次事件时刻"。
///
/// `record` 用 `timestamp - last_ts`（≤ ACTIVE_GAP_SECS）算活跃时长；锚停在
/// 暂停前那一刻的话，恢复后的第一条事件会把整段暂停算进去（还记到暂停前那个
/// 应用头上）。暂停的语义是"这段时间不统计"。
#[test]
fn resetting_the_active_anchor_does_not_count_the_pause_gap() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("writer_pause_anchor");
    let w = start_writer(Duration::from_secs(3600));
    let t0 = 1_700_000_000i64;
    w.record("A", t0);
    w.record("B", t0 + 5);
    assert_eq!(w.today_active_seconds(), 5, "正常间隔计入活跃");
    w.reset_active_anchor();
    w.record("C", t0 + 35); // 不重置的话这里会再加 30 秒
    assert_eq!(
        w.today_active_seconds(),
        5,
        "暂停那段不能算成活跃（锚已清零，恢复后的第一条事件贡献 0）"
    );
    w.stop_and_wait();
}

/// 启动的“今天”只能有一个来源：day_key 与 YYYYMMDD 日期戳必须落在同一天。
///
/// 旧 `start()` 里基准、回放、`today_key` 各读一次 `Local::now()`；跨午夜启动时
/// `today_key` 已是新一天、基准却还是昨天整天，而 `record()` 只在日期戳变化时清零。
#[test]
fn startup_today_keeps_day_key_and_stamp_on_the_same_side_of_midnight() {
    use chrono::{Datelike, TimeZone};
    let before = chrono::Local
        .with_ymd_and_hms(2026, 12, 31, 23, 59, 59)
        .single()
        .expect("合法本地时刻");
    let (dk, stamp) = startup_today(before);
    assert_eq!(stamp, 20_261_231);
    let date = queries::day_key_to_date(dk).expect("日期键必须解得回来");
    assert_eq!(
        (date.year(), date.month(), date.day()),
        (2026, 12, 31),
        "日期戳与 day_key 描述的不是同一天"
    );

    let after = chrono::Local
        .with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
        .single()
        .expect("合法本地时刻");
    let (dk2, stamp2) = startup_today(after);
    assert_eq!(stamp2, 20_270_101);
    let date2 = queries::day_key_to_date(dk2).expect("日期键必须解得回来");
    assert_eq!((date2.year(), date2.month(), date2.day()), (2027, 1, 1));
    assert_ne!(dk, dk2, "跨过午夜后 day_key 必须跟着变");
}
