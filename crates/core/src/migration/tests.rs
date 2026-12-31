use super::*;

/// 现有库**问不出在不在**时，覆盖前留档那一步必须停手，不许当成"没有要留档的东西"。
///
/// 旧写法 `if !dst.exists() { return Ok(None); }`：那份库正被别的程序握着（杀软首扫、
/// 同步盘占位、移动盘休眠）时这一问照样回 false ⇒ 调用方拿着"不用留档"直接往下走
/// `fs::copy` ⇒ 当前那份记账/日程库被整份覆盖，一条退路都没留。
#[cfg(windows)]
#[test]
fn an_unanswerable_existing_aux_db_is_not_treated_as_absent() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("import_aux_guard");
    let dst = crate::paths::data_dir().join("accounting.db");
    {
        let conn = Connection::open(&dst).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('old');")
            .unwrap();
    }
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dst)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&dst).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );
    let err = backup_before_overwrite(&dst).expect_err("问不出时不许交回「不用留档」");
    assert!(
        err.to_string().contains("说不出这份现有库在不在"),
        "要说清是哪一问没答上: {err}"
    );
    // 撤掉占用 ⇒ 库还在原位、内容一字没动，这一次才照常留档
    drop(_holder);
    let value: String = Connection::open(&dst)
        .unwrap()
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "old", "被拒绝的那一步绝不能碰原文件");
    assert!(
        backup_before_overwrite(&dst)
            .expect("读得动时照常留档")
            .is_some(),
        "有现有库就该留下一份"
    );
}

/// 标记读不出来 ≠ 没有标记：前者要跳过这一年，后者才允许走"首次导入"。
/// 旧写法把 `SELECT` 的错误 `.ok()` 成 `None`，等于把两道去重闸一起卸掉。
#[test]
fn an_unreadable_marker_is_not_reported_as_no_marker() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("import_marker_unreadable");
    let db = crate::paths::app_dir().join("foreign.db");
    {
        let conn = Connection::open(&db).expect("建一个别的库");
        conn.execute_batch("CREATE TABLE unrelated(x)")
            .expect("建表");
    }
    let err = read_import_marker(&db)
        .err()
        .expect("没有 meta 表时查询失败，不能当成没导过");
    assert!(
        err.to_string().contains("imported_src_size") && err.to_string().contains("翻倍"),
        "要说清是哪一次读取失败、以及为什么不能折成没导过: {err}"
    );

    // 反向腿：meta 表在、这一键真的没有 ⇒ 这才是"没导过"
    {
        let conn = Connection::open(&db).expect("重开");
        conn.execute_batch("CREATE TABLE meta(key TEXT, value TEXT)")
            .expect("建 meta");
    }
    assert!(
        read_import_marker(&db).expect("读得动时不该报错").is_none(),
        "缺这一键就该回答「没有标记」"
    );
}

/// 目标年度库问不出 ⇒ 既不整库覆盖、也不当成空库走合并（这一支原先一份留档都不做）。
#[cfg(windows)]
#[test]
fn an_unanswerable_target_year_db_is_not_copied_over() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("import_year_guard");
    let year = 2025;
    let src_dir = crate::paths::app_dir().join("import_src");
    std::fs::create_dir_all(&src_dir).expect("建源目录");
    std::fs::write(
        src_dir.join(format!("focusflow_{year}.db")),
        "别人的库".as_bytes(),
    )
    .expect("写源库");
    let dst = paths::year_db_path(year);
    std::fs::write(&dst, "我这一年还在用".as_bytes()).expect("写目标年度库");
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dst)
        .expect("占位句柄应能打开");

    let mut summary = ImportSummary::default();
    let err = import_year_db(&src_dir, year, &mut summary)
        .expect_err("问不出时本年度必须跳过，不能整库覆盖");
    assert!(
        err.to_string().contains("说不出 2025 年目标库在不在"),
        "要说清是哪一问没答上: {err}"
    );
    assert!(
        summary.errors.is_empty(),
        "报错仍由调用方记账，这里不重复塞"
    );

    drop(_holder);
    assert_eq!(
        std::fs::read(&dst).expect("现有年度库必须原样留着"),
        "我这一年还在用".as_bytes(),
        "这一支不留档，覆盖一次就再也找不回来"
    );
}

/// 导入把新的一年搬进来之后，**同一拍**就要能看见那一年 —— 不许等 30 秒 TTL 自己到。
///
/// 这条**不是缺陷登记，是接线腿**：负责兑现它的不是导入本身，而是
/// `import_year_db` 两条分支（整库复制那一支与合并那一支）末尾都调的
/// `maintenance::migrate_v2()` —— 失效写在它的尾部（`maintenance.rs` 里那句
/// `queries::invalidate_years_cache()`）。我把这条腿立起来的直接原因很实在：
/// 我先按"导入链路一条失效都没调"下了缺陷判断，只在 `migration.rs` 里 grep 了一次；
/// 结果这条判据在**摘掉我自己加的那句失效**之后照样绿 —— 是间接链早就把它办了。
/// 所以这条钉的是"谁真的在负责"：哪天有人把 `migrate_v2` 从导入里摘出去、或把那句
/// 失效挪走，这里立刻红，而不是留下"回执说了、屏上没改"那半分钟的假账。
///
/// 前置条件是**造**出来的、不是碰巧：先用一次 `available_years()` 把"只有今年"那份
/// 名单灌进缓存（用例全程在 30 秒内跑完），再导入，再问一次。少了第一步，TTL 可能
/// 早就过期、这条腿不修也会绿。
#[test]
fn an_imported_year_is_visible_without_waiting_for_the_ttl() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("import_year_visible");
    let this_year = chrono::Local::now().year();
    let prev = this_year - 1;
    // 旧目录里那一份"上一年"的库：照 schema 建出来并放进行数据，
    // 否则 `available_years()` 会把它当空壳滤掉，判据就红不到 TTL 这一层上。
    let src_dir = crate::paths::app_dir().join("import_src");
    std::fs::create_dir_all(&src_dir).expect("建源目录");
    let src_db = src_dir.join(format!("focusflow_{prev}.db"));
    {
        let conn = crate::db::connection::open_rw(&src_db).expect("造旧库");
        crate::db::connection::ensure_schema(&conn, prev).expect("建旧库结构");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 40, 60)",
            [crate::db::queries::day_key_of_date(
                chrono::NaiveDate::from_ymd_opt(prev, 6, 1).unwrap(),
            )],
        )
        .expect("放一行数据");
    }
    // 当前年也要有一份带数据的库，好让"预热"那一步读出来的是【只含今年】的名单
    {
        let conn =
            crate::db::connection::open_rw(&crate::paths::year_db_path(this_year)).expect("建今年");
        crate::db::connection::ensure_schema(&conn, this_year).expect("建今年结构");
        conn.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (?1, 7, 10)",
            [crate::db::queries::day_key_of_date(
                chrono::Local::now().date_naive(),
            )],
        )
        .expect("今年放一行");
    }
    assert!(
        !crate::paths::year_db_path(prev).exists(),
        "夹具前提：上一年在导入前根本不存在（走的是整库 `fs::copy` 那一支）"
    );
    // 预热：把"只有今年"这份名单灌进 30 秒缓存
    crate::db::queries::invalidate_years_cache();
    let before = crate::db::queries::available_years();
    assert_eq!(
        before,
        vec![this_year],
        "夹具前提：预热读到的必须是【只有今年】，否则这条判据测不到失效"
    );

    let summary = import_legacy_data(&src_dir);
    assert!(
        summary.year_dbs.contains(&prev),
        "导入回执说有上一年，实得 {:?}（错误：{:?}）",
        summary.year_dbs,
        summary.errors
    );

    let after = crate::db::queries::available_years();
    assert!(
        after.contains(&prev),
        "新的一年要在**同一次运行里**立刻可见（现在还在 TTL 里 ⇒ 屏上继续只念 {before:?}），实得 {after:?}"
    );
}

/// 源 `-wal` **问不出在不在**时不许静默跳过：年度库这一支随后要写导入标记，
/// 缺的那段尾巴就永久拿不回来了（与"搬不动"那一支汇成同一个出口）。
#[cfg(windows)]
#[test]
fn an_unanswerable_source_wal_stops_the_year_import() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("import_src_wal");
    let year = 2025;
    let src_dir = _dir.path().join("src_year");
    std::fs::create_dir_all(&src_dir).expect("建源目录");
    let src = src_dir.join(format!("focusflow_{year}.db"));
    std::fs::write(&src, "main").expect("写源主库");
    let src_wal = crate::data_location::with_suffix(&src, "-wal");
    std::fs::write(&src_wal, "tail").expect("写源 WAL");
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src_wal)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&src_wal).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );

    let mut summary = ImportSummary::default();
    let err = import_year_db(&src_dir, year, &mut summary)
        .expect_err("源 WAL 问不出时必须停下，不许照报已导入");
    let text = err.to_string();
    assert!(
        text.contains("WAL") && text.contains("问不出"),
        "要说清缺的是那段尾巴、以及是哪一问没答上: {text}"
    );
    // 半份目标库要回滚掉：留着它，下次导入改走合并分支、读的正是缺尾巴的那份
    assert!(
        !crate::paths::year_db_path(year).exists(),
        "整库复制的半成品必须回滚，否则下次换分支读半份"
    );

    drop(_holder);
    assert_eq!(
        std::fs::read(&src_wal).expect("源 WAL 要原样留在旧目录"),
        "tail".as_bytes(),
        "这一步不该碰源文件"
    );
}

/// 旧目录里那份**主库**问不出时要点头名，不许当成「旧目录里没有这一份」而照报完成。
///
/// 用户随后清掉旧目录，那份番茄钟/日程数据就没了 —— 而 `Path::exists()` 在属性问不出的
/// 那一刻回的就是 false。对照腿钉住"撤掉占用就照常导入"，防修法做成"握着就永远导不了"。
#[cfg(windows)]
#[test]
fn an_unanswerable_aux_source_is_said_out_loud_not_skipped_silently() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("import_aux_src_main");
    let src_dir = _dir.path().join("src_main");
    std::fs::create_dir_all(&src_dir).expect("建源目录");
    let src = src_dir.join("focusflow_pomodoro.db");
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('source');")
            .unwrap();
    }
    let _holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .expect("占位句柄应能打开");
    assert!(
        std::fs::File::open(&src).is_err(),
        "夹具没成立：这个句柄没挡住读，测不到「问不出」那一支"
    );

    let summary = import_legacy_data(&src_dir);
    assert!(
        summary
            .errors
            .iter()
            .any(|e| e.contains("pomodoro") && e.contains("问不出")),
        "被握着的那一份要点头名: {:?}",
        summary.errors
    );
    assert!(
        !summary.copied_aux.iter().any(|a| a.contains("pomodoro")),
        "没搬成就不许算已复制: {:?}",
        summary.copied_aux
    );

    drop(_holder);
    let again = import_legacy_data(&src_dir);
    assert!(
        again.copied_aux.iter().any(|a| a.contains("pomodoro")),
        "撤掉占用后这一份要照常导入，实得 {:?}",
        again
    );
}

/// 接线判据：年度库 sidecar 仍走三态尺子，附属库改走 SQLite 在线备份。
#[test]
fn the_import_chain_asks_its_source_files_with_one_ruler() {
    let text = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &text[..text.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let code = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("probe_open(&from)").count(),
        1,
        "年度库复制仍要显式处理 WAL/SHM 三态"
    );
    assert!(
        code.contains("backup_sqlite_file(&src, &dst)"),
        "附属库覆盖要走在线备份"
    );
    assert!(
        code.contains("backup_sqlite_file(dst, &kept)"),
        "附属库留档要走在线备份"
    );
    for shape in [
        "probe_open(&src)",
        "probe_open(dst)",
        "probe_open(&dst_path)",
    ] {
        assert!(code.contains(shape), "那一问要走共用的尺子，少了 {shape}");
    }
    assert_eq!(
        code.matches("is_confirmed_absent(&e)").count(),
        2,
        "整体复制回滚与在线覆盖回滚的清理都要按错误分类，实得 {}",
        code.matches("is_confirmed_absent(&e)").count()
    );
    for forbidden in [
        "if from.exists()",
        "if !from.exists()",
        "if !src.exists()",
        "if !dst.exists()",
        "if dst.exists()",
        "if half.exists()",
        "if path.exists()",
    ] {
        assert!(
            !code.contains(forbidden),
            "那一问不许退回 exists() 猜：{forbidden}"
        );
    }
}

/// 旧库**读不出来**时不许说成"这库里没记过活跃时长"。
///
/// `table_exists` / `column_exists` 都把"这次查不动"折成 `false`，于是坏页、schema 被截断、
/// 别的连接挡着查询那几轮，全走到"没东西可搬 ⇒ `Ok(0)`"，而调用方随后写标记、报告说的是
/// "活跃时长已并" —— 那一年在旧文件里的那段时长就这么掉了。
#[test]
fn an_unreadable_source_is_not_reported_as_having_no_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("merge_active_unreadable");
    let dst = Connection::open(_dir.path().join("dst.db")).expect("开目标库");
    dst.execute_batch(
        "CREATE TABLE daily_counts(date_key INTEGER PRIMARY KEY, count INTEGER, seconds INTEGER);",
    )
    .expect("建目标表");

    // ① 坏页（头部不是 sqlite 那十六个字节）⇒ 要说"读不出"，不许说"没记过"
    let junk = _dir.path().join("src_junk.db");
    std::fs::write(&junk, "这看着就不是一个 sqlite 库").expect("写坏库");
    let src = Connection::open(&junk).expect("坏库开连接本身该成功，失败在第一次查询");
    let err = merge_active_seconds_from_src(&src, &dst)
        .expect_err("读不出时必须交回错误，不能当成「没有时长」");
    assert!(
        err.to_string()
            .contains("读不出旧库里有没有 active_seconds"),
        "要说清是哪一问没答上: {err}"
    );

    // ② 对照腿：问得出、里面确实没有 ⇒ 仍是 Ok(0)（最早的旧版根本没记时长，该安静）
    let src2 = Connection::open(_dir.path().join("src_none.db")).expect("开一个干净的空库");
    src2.execute_batch("CREATE TABLE t(x);")
        .expect("建一张无关表");
    assert_eq!(
        merge_active_seconds_from_src(&src2, &dst).expect("问得出就没有就是没有"),
        0,
        "确认没有时长与读不出是两件事"
    );
    let total: i64 = dst
        .query_row(
            "SELECT COALESCE(SUM(seconds),0) FROM daily_counts",
            [],
            |r| r.get(0),
        )
        .expect("读目标库");
    assert_eq!(total, 0, "被拒绝的那一步不该写目标库");
}

/// 上面那把换算表不经系统调用就能钉死 —— 四格各有断言，顺序与"读不出优先"都要按住。
#[test]
fn the_active_seconds_lookup_table_has_four_answers_not_two() {
    use crate::db::connection::Presence as P;
    let why = |s: SecondsSource| match s {
        SecondsSource::CannotTell(reason) => reason,
        other => panic!("这一格该交「读不出」，实得 {other:?}"),
    };
    // ① 有独立表：第二问什么都不能改结论（顺序照旧）
    assert_eq!(
        pick_active_seconds_source(P::Yes, P::No),
        SecondsSource::ActiveTable
    );
    assert_eq!(
        pick_active_seconds_source(P::Yes, P::Unreadable("x".into())),
        SecondsSource::ActiveTable,
        "第一问答成「有表」时不该被第二问拖走"
    );
    // ② 没有独立表、有那一列
    assert_eq!(
        pick_active_seconds_source(P::No, P::Yes),
        SecondsSource::DailyColumn
    );
    // ③ 两问都答得上来、两处都确实没有 ⇒ 才是"没东西可搬"
    assert_eq!(
        pick_active_seconds_source(P::No, P::No),
        SecondsSource::Neither
    );
    // ④ 任何一问读不出 ⇒ CannotTell，且点名是哪一问
    assert!(why(pick_active_seconds_source(
        P::Unreadable("坏页".into()),
        P::No
    ))
    .contains("active_seconds"));
    assert!(why(pick_active_seconds_source(
        P::No,
        P::Unreadable("被挡".into())
    ))
    .contains("seconds 那一列"));
    // 第一问读不出时，第二问答什么都不能把它洗成"有/没有"
    assert!(why(pick_active_seconds_source(
        P::Unreadable("坏页".into()),
        P::Yes
    ))
    .contains("active_seconds"));
}

/// key_log 那一问同样分得开「确认没有这张表」与「这次读不出」。
///
/// 旧的 `has.is_err() ⇒ Ok(None)` 把两者并成一件，于是坏库会被上游报成「源库只剩聚合表：
/// 按键明细本来就没有」—— 那一年整段按键数被安静地丢下，而话说得像查过了。
#[test]
fn key_log_fingerprint_separates_no_table_from_cannot_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("kl_probe");
    // ① 问得出、确实没有这张表 ⇒ Ok(None)（本仓年度库的常态，那句"只剩聚合表"是对的）
    let conn = Connection::open(_dir.path().join("clean.db")).expect("开干净库");
    conn.execute_batch("CREATE TABLE daily_counts(date_key INTEGER PRIMARY KEY, count INTEGER);")
        .expect("建聚合表");
    assert_eq!(key_log_fingerprint(&conn).expect("问得出"), None);
    drop(conn);

    // ② 读不出 ⇒ 交回错误，不许折成「没有明细」
    let junk = _dir.path().join("junk.db");
    std::fs::write(&junk, "junk bytes").expect("写坏库");
    let src = Connection::open(&junk).expect("坏库开连接本身成功");
    let err = key_log_fingerprint(&src).expect_err("读不出时不许折成 None");
    assert!(
        err.to_string().contains("读不出旧库里有没有 key_log"),
        "要说清是哪一问没答上: {err}"
    );
}

/// 端到端：坏源库年度那一条要报错、**不许写导入标记**（写了以后重导被指纹一路跳过）。
#[test]
fn a_corrupt_source_year_db_is_skipped_without_writing_the_import_marker() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("merge_corrupt_src");
    let year = 2025;
    let src_dir = _dir.path().join("src_dir");
    std::fs::create_dir_all(&src_dir).expect("建源目录");
    std::fs::write(src_dir.join(format!("focusflow_{year}.db")), "坏掉的旧库").expect("写坏源库");
    {
        let dst = paths::year_db_path(year);
        let conn = connection::open_rw(&dst).expect("建目标年度库");
        connection::ensure_schema(&conn, year).expect("建表");
        drop(conn);
    }

    let mut summary = ImportSummary::default();
    let err = import_year_db(&src_dir, year, &mut summary)
        .expect_err("读不出的那一年必须报错，不能报成「只剩聚合表」");
    assert!(
        err.to_string().contains("读不出"),
        "要说清是哪一问没答上: {err}"
    );
    assert!(
        summary.skipped.is_empty(),
        "不许把读不出说成「本来就没明细」: {:?}",
        summary.skipped
    );
    assert!(
        read_import_marker(&paths::year_db_path(year))
            .expect("目标库读得动")
            .is_none(),
        "标记没写才谈得上下次重导还能补"
    );
}

/// 把**当前**数据目录当成导入源（目录选择器里挑到自己 data/ 上很常见）：
/// 附属库必须原地不动。
///
/// 修之前留档那步 rename 会把"源文件"一起搬走，紧接着的 copy 找不到源而失败 ——
/// 附属库从正名上消失，应用下次打开时建一个空库，表现就是"我的账记数据没了"。
#[test]
fn importing_the_current_data_dir_keeps_aux_dbs_in_place() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("selfimport");
    let data = crate::paths::data_dir();
    let aux = data.join("focusflow_accounting.db");
    std::fs::write(&aux, b"not a real db, but it must survive").unwrap();

    let summary = import_legacy_data(&data);

    assert!(
        aux.is_file(),
        "自导入把附属库从正名上弄丢了：{:?}",
        summary.errors
    );
    assert!(
        !summary.errors.iter().any(|e| e.contains("复制失败")),
        "不该出现源文件已被搬走导致的复制失败：{:?}",
        summary.errors
    );
    assert!(
        summary.skipped.iter().any(|s| s.contains("同一个文件")),
        "应说明为什么跳过：{:?}",
        summary.skipped
    );
    let leftovers: Vec<_> = std::fs::read_dir(&data)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".import-backup-"))
        .collect();
    assert!(leftovers.is_empty(), "不该留下留档文件：{leftovers:?}");
}

/// 同样是自己导自己：年度库若还带着 key_log（旧库或上次聚合失败残留），
/// 不能把同一份明细再聚进已经包含它的 daily_counts，否则当年计数翻倍。
#[test]
fn importing_the_current_data_dir_does_not_reaggregate_its_own_year_db() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("selfimport_year");
    let data = crate::paths::data_dir();
    let year = 2024i32;
    let db = paths::year_db_path(year);
    {
        let c = connection::open_rw(&db).expect("建当前年度库");
        connection::ensure_schema(&c, year).expect("建年度库结构");
        connection::ensure_staging_table(&c).expect("建暂存表");
        c.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) VALUES (20000, 50, 0)",
            [],
        )
        .unwrap();
        for i in 0..5 {
            c.execute(
                "INSERT INTO key_log (key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params![format!("k{i}"), 1_700_000_000i64 + i],
            )
            .unwrap();
        }
    }
    let total = || -> i64 {
        connection::open_ro(&db)
            .unwrap()
            .query_row(
                "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(total(), 50, "夹具：聚合行已经包含这批明细");

    let summary = import_legacy_data(&data);
    assert!(
        summary.errors.is_empty(),
        "自导入不该失败: {:?}",
        summary.errors
    );
    assert!(
        summary
            .skipped
            .iter()
            .any(|s| s.contains(&year.to_string()) && s.contains("同一个文件")),
        "应说明为什么跳过这一年: {:?}",
        summary.skipped
    );
    assert_eq!(total(), 50, "同一份 key_log 不能再聚合一遍（否则计数翻倍）");
}

/// 年度库整体复制时 `-wal` 复制失败**不许被吞掉**。
///
/// 旧写法是 `let _ = std::fs::copy(..)`：主库复制成功、边文件失败（杀软/索引器占住、
/// 磁盘满、同步盘把它换成占位文件），而 `-wal` 里正是**还没 checkpoint 进主库**的那段
/// 新记录。吞掉之后流程照走 —— 报"导入 N 条"、并写下 `imported_src_*` 标记，
/// 而重导会被大小+mtime / 内容指纹比对跳过，那一年最新的一段就永久拿不回来了。
#[test]
fn failed_wal_copy_is_not_reported_as_imported() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_wal_fail");
    let data = crate::paths::data_dir();
    let name = "focusflow_2031.db".to_string();

    // 源：一个真年度库 + 一个带尾巴的 -wal
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(&name);
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL,
                seconds INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO daily_counts (date_key, count, seconds) VALUES (20000, 7, 7);",
        )
        .unwrap();
    }
    std::fs::write(format!("{}-wal", src.display()), b"un-checkpointed tail").unwrap();

    // 目标位置的 -wal 先占成一个目录：往它上面 copy 必失败（不需要真杀软）
    std::fs::create_dir_all(format!("{}-wal", data.join(&name).display())).unwrap();

    let summary = import_legacy_data(&src_dir);

    assert!(
        summary.errors.iter().any(|e| e.contains("WAL")),
        "WAL 复制失败必须报给用户，而不是被吞掉：{:?}",
        summary.errors
    );
    assert!(
        summary.year_dbs.is_empty() && summary.records_by_year.is_empty(),
        "没导成就不该报「导入 N 条」：{:?}",
        summary.records_by_year
    );
    assert!(
        !data.join(&name).exists(),
        "半份主库必须回滚：留着它，下次导入会改走合并分支，\
         而它读的正是缺了那段尾巴的副本"
    );
    let shown = summary.errors.join("\n");
    assert!(
        shown.contains("自动清理没成功"),
        "占位的 -wal 是目录、删不掉，必须按「清理失败」报而不是说可以重试: {shown}"
    );
    assert!(
        shown.contains("手动删掉"),
        "删不掉的残留要告诉用户动手清: {shown}"
    );
    assert!(
        !shown.contains("可以直接重试"),
        "残留还在时不许说可以重试: {shown}"
    );
}

/// 回滚真清干净时（失败原因不占着目标文件名）要明确说可以重试。
///
/// 源侧的 `-wal` 是目录 ⇒ copy 读源就失败，目标侧没有留下任何删不掉的障碍。
#[test]
fn a_clean_rollback_tells_the_user_to_retry() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_rollback_clean");
    let data = crate::paths::data_dir();
    let name = "focusflow_2034.db".to_string();

    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(&name);
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL,
                seconds INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO daily_counts (date_key, count, seconds) VALUES (20000, 1, 1);",
        )
        .unwrap();
    }
    std::fs::create_dir_all(crate::data_location::with_suffix(&src, "-wal")).unwrap();

    let summary = import_legacy_data(&src_dir);
    let shown = summary.errors.join("\n");
    assert!(!data.join(&name).exists(), "半份主库必须回滚: {shown}");
    assert!(
        shown.contains("可以直接重试"),
        "清干净后要明确说可以重试: {shown}"
    );
    assert!(
        !shown.contains("手动删掉"),
        "没有残留，不该让人去删不存在的文件: {shown}"
    );
}

/// 回滚自己失败时不许还说"重试"：半份库留在原地，重试会改走合并分支。
///
/// 删文件失败在真实环境里不可控（杀软握着句柄、只读属性），这里用目录占住
/// 目标名让 `remove_file` 必失败 —— 测的是"删不掉要进残留清单、话要跟着改"，
/// 不是那个 IO 错误本身。
#[test]
fn a_failed_rollback_is_not_reported_as_retryable() {
    let _lock = crate::paths::test_app_dir_lock();
    let app = crate::paths::test_app_dir("mig_rollback_fail");

    let dst = app.path().join("focusflow_2032.db");
    std::fs::create_dir_all(&dst).unwrap();
    let leftover = rollback_fresh_copy(&dst);
    assert!(
        !leftover.is_empty(),
        "删不掉的主库必须进残留清单，不许 `let _ =` 吞掉"
    );
    assert!(
        leftover[0].contains("focusflow_2032.db"),
        "残留要点名让人能删: {leftover:?}"
    );
    let hint = retry_hint(&leftover);
    assert!(
        !hint.contains("可以直接重试"),
        "残留还在时不许说可以重试: {hint}"
    );
    assert!(
        hint.contains("手动删掉"),
        "要说清怎么恢复，而不是只说失败了: {hint}"
    );

    // sidecar 也要按真后缀拼，且同样收进残留清单
    let dst2 = app.path().join("focusflow_2033.db");
    let side = crate::data_location::with_suffix(&dst2, "-wal");
    std::fs::create_dir_all(&side).unwrap();
    let leftover = rollback_fresh_copy(&dst2);
    assert!(
        leftover.iter().any(|s| s.contains("focusflow_2033.db-wal")),
        "sidecar 删不掉也要点名: {leftover:?}"
    );

    let clean = retry_hint(&[]);
    assert!(clean.contains("可以直接重试"));
    assert!(!clean.contains("手动"));
}

/// 接线腿：整库复制那一步失败时也必须回滚半份副本。
///
/// `std::fs::copy` 中途失败会把已写出的那半份留在目标路径上；下一次导入会把它
/// 当"目标库已存在"改走合并分支（读的正是缺尾巴的副本），当前年度还会被程序直接打开。
/// 这条判据钉的是调用形态：不许变回裸 `?`。
#[test]
fn a_failed_fresh_copy_is_rolled_back_not_left_behind() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn import_year_db(")
        .expect("import_year_db 找不到了");
    let end = prod[at..]
        .find("\nfn ")
        .map(|n| n + at)
        .unwrap_or(prod.len());
    let body = &prod[at..end];
    // 摘掉注释行再判：解释"为什么必须回滚"的那几句本来就带着这些词。
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !code.contains("std::fs::copy(&src_path, &dst_path)?;"),
        "整库复制又变回裸 `?`：失败时半份主库会留在年度库路径上"
    );
    assert!(
        code.contains("rollback_fresh_copy(&dst_path)"),
        "整库复制失败必须走回滚（半份副本不许留在原位）"
    );
}

/// **重试不得把那一年累加第二遍**：聚合是 `count = count + excluded` 且没有去重键，
/// 而"这份已经导过了"只记在目标库 `meta` 的 `imported_src_*` 里。
/// 旧顺序（先聚合、后写标记）在两步之间失败时留下的是「已聚合、未标记」——
/// 用户看到"导入失败"点重试，重试读不到标记 ⇒ 同一份明细再聚合一遍 ⇒ 那一年翻倍。
#[test]
fn retry_after_a_failed_marker_does_not_double_count_the_year() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_retry_double");
    let data = crate::paths::data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let name = "focusflow_2026.db".to_string();

    // 源库：完整结构 + 5 条明细
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    {
        let conn = Connection::open(src_dir.join(&name)).unwrap();
        connection::ensure_schema(&conn, 2026).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL);
             INSERT INTO key_log (key_name, timestamp) VALUES
                 ('A', 1770000000), ('B', 1770000001), ('A', 1770000002),
                 ('C', 1770000003), ('A', 1770000004);",
        )
        .unwrap();
    }

    // 目标库先存在（走合并分支），并让**只有标记那几个键**写不下去：
    // 失败点精确落在 record_import_marker 上（现场形状 = 磁盘满 / 库被别的连接占住）
    {
        let conn = connection::open_rw(&data.join(&name)).unwrap();
        connection::ensure_schema(&conn, 2026).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_marker BEFORE INSERT ON meta
                 WHEN NEW.key LIKE 'imported_src_%'
             BEGIN SELECT RAISE(ABORT, 'blocked by test'); END;",
        )
        .unwrap();
    }
    let total_of = || -> i64 {
        let conn = connection::open_ro(&data.join(&name)).unwrap();
        let v = conn
            .query_row(
                "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0);
        drop(conn);
        v
    };

    let first = import_legacy_data(&src_dir);
    assert!(
        first.errors.iter().any(|e| e.contains("导入失败")),
        "标记写不下去必须报错，不能当成功：{:?}",
        first.errors
    );
    let after_first = total_of();
    assert_eq!(after_first, 0, "失败的那一次不该已经把聚合数落进库");
    {
        let conn = connection::open_ro(&data.join(&name)).unwrap();
        let staged: i64 = conn
            .query_row("SELECT COUNT(*) FROM key_log", [], |r| r.get(0))
            .unwrap_or(0);
        assert_eq!(
            staged, 0,
            "标记没写成时，已插入的暂存明细必须一起回滚（否则重启聚合后会翻倍）"
        );
    }

    let second = import_legacy_data(&src_dir);
    assert!(
        second.errors.iter().any(|e| e.contains("导入失败")),
        "重试同样报错：{:?}",
        second.errors
    );
    assert_eq!(
        total_of(),
        after_first,
        "重试把那一年又累加了一遍（{after_first} → {}）",
        total_of()
    );
}

/// 复制分支的同一对顺序也得钉住：它正好在"整库都搬过来了，标记写不写得上去有什么
/// 关系"这个直觉盲区里，而它一样要跑 `migrate_v2` 的累加式聚合。
///
/// 触发形状 = 源库自带一个只挡 `imported_src_*` 的触发器（现场对应 meta 所在页写不
/// 进去：磁盘满、库被另一个连接占住）：复制成功、`ensure_schema` 成功、聚合成功，
/// 唯独标记写不下去。旧顺序此时已把那一年累加进 `daily_counts`，报错后用户重试 ⇒
/// 再累加一遍。注回旧顺序（标记写回聚合之后）红在"失败的那一次不该已经落了聚合数"。
#[test]
fn copy_branch_marker_failure_does_not_double_count_either() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_copy_double");
    let data = crate::paths::data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let name = "focusflow_2027.db".to_string();

    // 源库：完整结构 + 5 条明细 + 触发器（整库复制会把它一起带过去）
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    {
        let conn = Connection::open(src_dir.join(&name)).unwrap();
        connection::ensure_schema(&conn, 2027).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL);
             INSERT INTO key_log (key_name, timestamp) VALUES
                 ('A', 1770000000), ('B', 1770000001), ('A', 1770000002),
                 ('C', 1770000003), ('A', 1770000004);
             CREATE TRIGGER block_marker BEFORE INSERT ON meta
                 WHEN NEW.key LIKE 'imported_src_%'
             BEGIN SELECT RAISE(ABORT, 'blocked by test'); END;",
        )
        .unwrap();
    }
    assert!(
        !data.join(&name).exists(),
        "目标库不存在才会走整体复制这一支"
    );

    let total_of = || -> i64 {
        let Ok(conn) = connection::open_ro(&data.join(&name)) else {
            return 0;
        };
        let v = conn
            .query_row(
                "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0);
        drop(conn);
        v
    };

    let first = import_legacy_data(&src_dir);
    assert!(
        first.errors.iter().any(|e| e.contains("导入失败")),
        "标记写不下去必须报错，不能当成功：{:?}",
        first.errors
    );
    assert!(
        !data.join(&name).exists(),
        "标记失败时副本必须回滚：留着它，重启聚合后重试会把这一年翻倍"
    );
    let after_first = total_of();
    assert_eq!(after_first, 0, "复制分支失败的那一次不该已经落了聚合数");

    let second = import_legacy_data(&src_dir);
    assert!(
        second.errors.iter().any(|e| e.contains("导入失败")),
        "重试同样报错：{:?}",
        second.errors
    );
    assert!(!data.join(&name).exists(), "重试失败后副本仍该回滚");
    assert_eq!(
        total_of(),
        after_first,
        "重试把那一年又累加了一遍（{after_first} → {}）",
        total_of()
    );
}

/// 失败的那次若留下「已暂存、未标记」，重启时启动聚合会把它吃掉；再重试就翻倍。
/// 现在暂存与标记同事务：失败什么都不留，重启后重试仍只算一次。
#[test]
fn a_failed_marker_does_not_double_count_after_a_restart() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_restart_double");
    let data = crate::paths::data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let name = "focusflow_2028.db".to_string();

    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    {
        let conn = Connection::open(src_dir.join(&name)).unwrap();
        connection::ensure_schema(&conn, 2028).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL);
             INSERT INTO key_log (key_name, timestamp) VALUES
                 ('A', 1770000000), ('B', 1770000001), ('A', 1770000002),
                 ('C', 1770000003), ('A', 1770000004);",
        )
        .unwrap();
    }
    {
        let conn = connection::open_rw(&data.join(&name)).unwrap();
        connection::ensure_schema(&conn, 2028).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_marker BEFORE INSERT ON meta
                 WHEN NEW.key LIKE 'imported_src_%'
             BEGIN SELECT RAISE(ABORT, 'blocked by test'); END;",
        )
        .unwrap();
    }
    let total_of = || -> i64 {
        let Ok(conn) = connection::open_ro(&data.join(&name)) else {
            return 0;
        };
        conn.query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
    };

    let first = import_legacy_data(&src_dir);
    assert!(
        first.errors.iter().any(|e| e.contains("导入失败")),
        "标记写不下去必须报错：{:?}",
        first.errors
    );
    assert_eq!(total_of(), 0, "失败的那一次不该落聚合数");

    // 模拟进程退出后的下一次启动：无条件聚合残留明细。
    crate::db::maintenance::migrate_v2();
    assert_eq!(total_of(), 0, "暂存明细必须随失败的标记一起回滚");

    // 解开触发器再重试：只该把这一年算一遍。
    {
        let conn = connection::open_rw(&data.join(&name)).unwrap();
        conn.execute_batch("DROP TRIGGER block_marker;").unwrap();
    }
    let retried = import_legacy_data(&src_dir);
    assert!(
        retried.errors.is_empty(),
        "解开触发后应导入成功：{:?}",
        retried.errors
    );
    assert_eq!(total_of(), 5, "重启后重试把那一年算了两遍（改前会到 10）");
}

/// 真正的跨目录导入仍须照旧覆盖并留档（上一条的守卫不能顺手把正常路径也挡掉）。
#[test]
fn importing_from_another_dir_still_overwrites_and_keeps_backup() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("crossimport");
    let data = crate::paths::data_dir();
    let aux = data.join("focusflow_accounting.db");
    {
        let conn = Connection::open(&aux).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('current');")
            .unwrap();
    }

    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    {
        let conn = Connection::open(src_dir.join("focusflow_accounting.db")).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('legacy');")
            .unwrap();
    }

    let summary = import_legacy_data(&src_dir);

    assert!(
        summary.copied_aux.iter().any(|a| a.contains("accounting")),
        "跨目录导入应照常复制：{:?}",
        summary
    );
    let value: String = Connection::open(&aux)
        .unwrap()
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "legacy");
    let kept: Vec<_> = std::fs::read_dir(&data)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".import-backup-"))
        .collect();
    assert_eq!(kept.len(), 1, "被覆盖的现有库必须留档一份");
}

/// 附属库按目录里的事实发现，不再靠四行硬编码：剪贴板库与插件自建库都要导进来。
///
/// 这条钉的是"新出现的库永远导不进来"那类缺口：剪贴板库（含置顶与图片）
/// 原先不在 `AUX_DBS` 里，导入回执照报「导入完成」。
#[test]
fn clipboard_and_plugin_dbs_are_imported_by_discovery() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("aux_discovery");
    let data = crate::paths::data_dir();
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    for name in ["focusflow_clipboard.db", "focusflow_mytool.db"] {
        let conn = Connection::open(src_dir.join(name)).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('legacy');")
            .unwrap();
    }
    // 不是 `focusflow_<名字>.db` 的形状不进清单（备份与导入同一把尺子）
    std::fs::write(src_dir.join("focusflow_.db"), b"not a sqlite file").unwrap();

    let summary = import_legacy_data(&src_dir);
    assert_eq!(
        summary.copied_aux,
        vec![
            "focusflow_clipboard.db".to_string(),
            "focusflow_mytool.db".to_string()
        ],
        "剪贴板与插件自建库都该被发现并复制: {summary:?}"
    );
    let copied: String = Connection::open(data.join("focusflow_clipboard.db"))
        .unwrap()
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(copied, "legacy", "剪贴板库必须真的被导进来");
}

/// 整库复制成功之后的失败（开库/建表/写标记）必须回滚那份副本。
///
/// 否则下一次导入会因为它"已存在"改走合并分支，读的正是这份打不开的副本；
/// 旧盘带来的只读属性更会让那一年永远导不进来。
#[test]
fn a_copy_that_fails_after_landing_is_rolled_back() {
    use chrono::Datelike;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("bad_year_copy");
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let year = chrono::Local::now().year() - 1;
    std::fs::write(
        src_dir.join(format!("focusflow_{year}.db")),
        b"this is not a sqlite database",
    )
    .unwrap();

    let summary = import_legacy_data(&src_dir);
    assert!(
        summary.errors.iter().any(|e| e.contains("本次导入未完成")),
        "失败回执要按同一套口径说清: {summary:?}"
    );
    assert!(
        !crate::paths::year_db_path(year).exists(),
        "落进去又打不开的副本必须清掉，重试才仍走整体复制"
    );
}

#[cfg(windows)]
#[test]
fn an_open_aux_db_can_be_backed_up_and_overwritten_in_place() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_open_aux");
    let data = crate::paths::data_dir();
    let dst = data.join("focusflow_accounting.db");
    let holder = Connection::open(&dst).unwrap();
    holder
        .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('old');")
        .unwrap();

    let kept = backup_before_overwrite(&dst)
        .expect("后台连接池句柄不该挡住在线留档")
        .expect("现有库必须留下快照");
    let src = _dir.path().join("source.db");
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES ('new');")
            .unwrap();
    }
    backup_sqlite_file(&src, &dst).expect("在线覆盖不该要求 rename 目标");
    let value: String = holder
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "new", "原连接应看到原位覆盖后的新内容");
    let old: String = Connection::open(&kept)
        .unwrap()
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(old, "old", "留档必须保留导入前数据");
}

/// 同一份旧库、内容一行没变、只是 mtime 变了（资源管理器复制一份、云盘
/// 同步、备份还原都是这个形状）→ 再导入一次**不得**把那一年翻倍。
///
/// 大小+mtime 的指纹守卫挡不住这个形状（mtime 变了就照常往下走），而暂存表
/// 在上轮聚合后已经连表丢掉、对导过什么毫无记忆，聚合又是累加式 —— 没有
/// 内容指纹这一刀，整套旧明细会被再聚一遍，统计翻倍且无任何提示。
/// 注掉内容比对（注回旧行为）这条必红。
#[test]
fn reimporting_unchanged_key_log_after_mtime_touch_does_not_double_count() {
    use std::time::Duration;
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("reimport");
    let year = 2024i32;

    // 源库：旧版形状（只有 key_log 明细），100 条落进同一天
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(format!("focusflow_{year}.db"));
    {
        let c = Connection::open(&src).unwrap();
        c.execute_batch(
            "CREATE TABLE key_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL
            );",
        )
        .unwrap();
        for i in 0..100 {
            c.execute(
                "INSERT INTO key_log (key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params![format!("k{}", i % 10), 1_700_000_000i64 + i],
            )
            .unwrap();
        }
    }
    // 目标库：已存在的空年度库 → 走合并路径（而不是整文件复制）
    let dst = paths::year_db_path(year);
    {
        let c = connection::open_rw(&dst).unwrap();
        connection::ensure_schema(&c, year).unwrap();
    }
    let daily_total = || -> i64 {
        connection::open_ro(&dst)
            .unwrap()
            .query_row(
                "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    let first = import_legacy_data(&src_dir);
    assert_eq!(
        first.records_by_year,
        vec![(year, 100)],
        "首次应导入全部 100 条明细"
    );
    assert_eq!(daily_total(), 100);

    // 摸 mtime（往回拨一小时，避开"刚创建"的边界）：大小不变、时间戳变
    let older = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(older)
        .unwrap();

    let again = import_legacy_data(&src_dir);
    assert_eq!(
        again.records_by_year,
        vec![(year, 0)],
        "内容没变就没有任何新明细：{:?}",
        again
    );
    assert_eq!(daily_total(), 100, "重导同内容不得把那一年翻倍");
}

#[test]
fn same_size_and_mtime_with_different_key_log_is_not_skipped() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("reimport_hash_collision");
    let year = 2024i32;
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(format!("focusflow_{year}.db"));
    let timestamp = 1_700_000_000i64;
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch(
            "CREATE TABLE key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL)",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO key_log(key_name, timestamp) VALUES ('A', ?1)",
            [timestamp],
        )
        .unwrap();
    }
    let before = std::fs::metadata(&src).unwrap();
    let dst = paths::year_db_path(year);
    {
        let conn = connection::open_rw(&dst).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
    }

    let first = import_legacy_data(&src_dir);
    assert!(first.errors.is_empty(), "首次导入失败: {:?}", first);
    assert_eq!(first.records_by_year, vec![(year, 1)]);

    {
        let conn = Connection::open(&src).unwrap();
        conn.execute("UPDATE key_log SET key_name = 'B'", [])
            .unwrap();
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(&src)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    let after = std::fs::metadata(&src).unwrap();
    assert_eq!(after.len(), before.len(), "夹具前提：文件大小必须相同");
    let source = Connection::open(&src).unwrap();
    assert_eq!(key_log_fingerprint(&source).unwrap(), Some((1, timestamp)));
    drop(source);

    let second = import_legacy_data(&src_dir);
    assert!(second.errors.is_empty(), "二次导入失败: {:?}", second);
    assert_eq!(
        second.records_by_year,
        vec![(year, 1)],
        "同大小、同秒级 mtime、同 count/max 但明细不同，不能跳过"
    );
    let total: i64 = connection::open_ro(&dst)
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daily_counts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total, 2, "两条不同明细都要落进聚合");
}

/// 同一份 key_log、只有活跃时长变了：二次导入要把新时长按 MAX 并进来，
/// 但绝不能把没变过的明细再聚合一遍（那会把当年按键数整体翻倍）。
#[test]
fn reimporting_only_new_active_seconds_does_not_double_the_key_counts() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("reimport_seconds_only");
    let year = 2024i32;
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(format!("focusflow_{year}.db"));
    {
        let c = Connection::open(&src).unwrap();
        c.execute_batch(
            "CREATE TABLE key_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL
            );
            CREATE TABLE active_seconds (date_key INTEGER PRIMARY KEY, seconds INTEGER NOT NULL);",
        )
        .unwrap();
        for i in 0..5 {
            c.execute(
                "INSERT INTO key_log (key_name, timestamp) VALUES (?1, ?2)",
                rusqlite::params![format!("k{i}"), 1_700_000_000i64 + i],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO active_seconds (date_key, seconds) VALUES (20000, 7)",
            [],
        )
        .unwrap();
    }
    let dst = paths::year_db_path(year);
    {
        let c = connection::open_rw(&dst).unwrap();
        connection::ensure_schema(&c, year).unwrap();
    }
    let totals = || -> (i64, i64) {
        connection::open_ro(&dst)
            .unwrap()
            .query_row(
                "SELECT COALESCE(SUM(count), 0), COALESCE(SUM(seconds), 0) FROM daily_counts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };

    let first = import_legacy_data(&src_dir);
    assert!(first.errors.is_empty(), "首次导入失败: {:?}", first);
    assert_eq!(first.records_by_year, vec![(year, 5)]);
    assert_eq!(totals(), (5, 7), "首次应导入 5 条明细并带上时长 7");

    // 只改活跃时长，key_log 一行没动。
    Connection::open(&src)
        .unwrap()
        .execute(
            "UPDATE active_seconds SET seconds = 9 WHERE date_key = 20000",
            [],
        )
        .unwrap();
    let second = import_legacy_data(&src_dir);
    assert!(second.errors.is_empty(), "二次导入失败: {:?}", second);
    assert_eq!(
        second.records_by_year,
        vec![(year, 0)],
        "明细没变，本次没有新按键记录可导"
    );
    assert_eq!(
        totals(),
        (5, 9),
        "时长应更新为 9，但同一份明细不得再聚合一次（否则 count 变 10）"
    );
}

/// 旧版本写下的导入标记（只有大小+mtime，没有 content_hash）命中「源没变」时，
/// 仍必须先把活跃时长按 MAX 并进来：旧版本那一轮可能还没把时长搬进已有年库。
/// 旧实现先早退再合并，升级后重导同一份源，那段活跃时长永远补不回来。
#[test]
fn a_legacy_marker_skip_still_merges_active_seconds() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("legacy_marker_active_seconds");
    let year = 2023i32;
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(format!("focusflow_{year}.db"));
    {
        let c = Connection::open(&src).unwrap();
        c.execute_batch(
            "CREATE TABLE key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL);
             CREATE TABLE active_seconds (date_key INTEGER PRIMARY KEY, seconds INTEGER NOT NULL);",
        )
        .unwrap();
        c.execute(
            "INSERT INTO key_log (key_name, timestamp) VALUES ('A', 1700000000)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO active_seconds (date_key, seconds) VALUES (20000, 42)",
            [],
        )
        .unwrap();
    }
    let dst = paths::year_db_path(year);
    let meta = std::fs::metadata(&src).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    {
        let c = connection::open_rw(&dst).unwrap();
        connection::ensure_schema(&c, year).unwrap();
        c.execute(
            "INSERT INTO daily_counts (date_key, count, seconds) VALUES (20000, 5, 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_size', ?1)",
            [meta.len().to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('imported_src_mtime', ?1)",
            [mtime.to_string()],
        )
        .unwrap();
    }
    assert!(
        read_import_marker(&dst)
            .unwrap()
            .unwrap()
            .content_hash
            .is_none(),
        "夹具应是一个没有内容哈希的旧版标记"
    );
    let summary = import_legacy_data(&src_dir);
    assert!(summary.errors.is_empty(), "导入报错: {summary:?}");
    assert!(
        summary.skipped.iter().any(|s| s.contains("按兼容口径跳过")),
        "夹具应命中旧标记「大小+mtime 相同」的早退分支，实得 {:?}",
        summary.skipped
    );
    let (count, seconds): (i64, i64) = connection::open_ro(&dst)
        .unwrap()
        .query_row(
            "SELECT count, seconds FROM daily_counts WHERE date_key = 20000",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (count, seconds),
        (5, 42),
        "旧标记跳过只该跳过明细重聚合，仍要把活跃时长按 MAX 并进来"
    );
}

/// 整库复制后旧明细聚合失败（例如时间戳换算不出本地日期）：不能报导入成功并
/// 留下一个带标记的年度库 —— 那样后续每次重导都会被“内容完全相同”挡住，
/// 用户既看到成功又永远拿不到那年的按键数。
#[test]
fn a_failed_aggregation_is_reported_and_the_new_year_db_is_rolled_back() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("import_aggregate_failure");
    let year = 2024i32;
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(format!("focusflow_{year}.db"));
    {
        let c = Connection::open(&src).unwrap();
        c.execute_batch(
            "CREATE TABLE key_log (key_name TEXT NOT NULL, timestamp INTEGER NOT NULL);",
        )
        .unwrap();
        c.execute(
            "INSERT INTO key_log (key_name, timestamp) VALUES ('A', 999999999999999)",
            [],
        )
        .unwrap();
    }
    let summary = import_legacy_data(&src_dir);
    assert!(
        !summary.errors.is_empty(),
        "聚合失败必须作为导入错误报告，实得: {:?}",
        summary
    );
    assert!(
        !paths::year_db_path(year).exists(),
        "失败的新年度库不能留在目标位置（否则重试会改走合并分支且被标记挡住）"
    );
}

/// 回滚那一步：留档的主库与它的 WAL 必须**一起**回位，且每一步的成败都要说实话。
///
fn rollback_fixture(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("ff_mig_rollback_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("临时目录该建得出来");
    let dst = dir.join("focusflow_aux.db");
    let kept = dir.join("focusflow_aux.db.kept-20260101");
    for (path, value) in [(&dst, "half-new"), (&kept, "old")] {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE t(x);").unwrap();
        conn.execute("INSERT INTO t VALUES (?1)", [value]).unwrap();
    }
    (dir, dst, kept)
}

#[test]
fn a_finished_rollback_puts_the_main_db_and_its_wal_back_together() {
    let (dir, dst, kept) = rollback_fixture("ok");
    let mut summary = ImportSummary::default();
    summary.backed_up_aux.push(kept.display().to_string());

    restore_after_failed_copy(&mut summary, &dst, &Some(kept.clone()));

    let value: String = Connection::open(&dst)
        .unwrap()
        .query_row("SELECT x FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "old", "目标要恢复导入前数据");
    assert!(!kept.exists(), "恢复成功后留档副本要清掉");
    assert!(
        summary.backed_up_aux.is_empty(),
        "已经回到正名的那份不该再报成\"给你留了备份\""
    );
    let text = summary.errors.join("\n");
    assert!(text.contains("已回滚"), "实得: {text}");
    assert!(!text.contains("搬不回"), "全搬回来了不该再有抱怨: {text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 主库搬不回去时：留档那一侧**一个字都不许动**，提示也不许说"完整"。
///
/// 这一臂是顺序的探针：旧顺序在这条路上已经先把留档的 `-wal` 搬走了，于是
/// "手工改回原名"会拿到一份没有 WAL 的主库。
#[test]
fn a_failed_rollback_leaves_the_archive_untouched_and_says_so() {
    let (dir, dst, kept) = rollback_fixture("blocked");
    // 让主库那一步 rename 必失败：正名上先放一个**非空目录**挡着
    // （空目录会被当成"搬进去"，这一步就成了成功 —— 夹具要挡的是失败那条路）
    std::fs::remove_file(&dst).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("挡住"), "非空").unwrap();
    let mut summary = ImportSummary::default();
    restore_after_failed_copy(&mut summary, &dst, &Some(kept.clone()));

    assert!(
        kept.exists(),
        "回滚失败时留档必须仍在原地，实得 errors={:?}",
        summary.errors
    );
    let text = summary.errors.join("\n");
    assert!(text.contains("回滚失败"), "实得: {text}");
    assert!(
        !text.contains("完整"),
        "没能证明它完整就不许说「完整」，实得: {text}"
    );
    assert!(
        text.contains(&kept.display().to_string()),
        "回滚失败必须指出留档仍在哪儿，实得: {text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 旧目录列不出来时，回执不许念成「这里没有旧数据」。
///
/// `list_year_dbs` 原先写 `if let Ok(entries) = read_dir(dir)` 里套 `flatten()`：
/// 目录读不动（OneDrive/杀软正握着、ACL 不给列举、移动盘刚休眠、指向一个普通文件）
/// 与"这个旧目录里就是没有年度库"交回同一个空列表，于是界面念「导入完成：0 个年度库」、
/// CLI 打「未发现可导入的数据」并退 0 —— 而用户接下来就按这句话去清旧目录，
/// 每一年的库都在那一句"完成"里没了。附属库那一支当初已经改成走三态 `probe_open`
/// （见上面那段注释），年度库这一半当时漏下了。
#[test]
fn an_unlistable_legacy_dir_is_not_reported_as_having_nothing() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("mig_unlistable");

    // 夹具：指向一个**普通文件**，`read_dir` 必然失败（本机现量是"目录名无效"那一类）
    let not_a_dir = crate::paths::data_dir().join("legacy_is_a_file");
    std::fs::write(&not_a_dir, "这不是目录").unwrap();
    let s = import_legacy_data(&not_a_dir);
    let text = s.errors.join("\n");
    assert!(
        !s.errors.is_empty(),
        "列不出来必须出声：回执不能只说 0 个年度库，实得 {s:?}"
    );
    assert!(
        text.contains("列不出来"),
        "要说清是「旧目录列不出来」，实得: {text}"
    );
    assert!(
        s.year_dbs.is_empty(),
        "夹具前提：这一年都没列出来，年表该是空的"
    );

    // 反向对照：一个真的空目录才算「没有可导入的」——那句话对它才是对的
    let empty_dir = crate::paths::data_dir().join("legacy_is_empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let ok = import_legacy_data(&empty_dir);
    assert!(
        ok.errors.iter().all(|e| !e.contains("列不出来")),
        "空目录不该被说成读不动，实得 {:?}",
        ok.errors
    );
}

/// 两处「列旧目录」都走同一把计错尺子，不许退回 `.flatten()` 静默吞条目错误。
#[test]
fn both_legacy_dir_listers_route_through_the_entry_error_counter() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    for name in ["fn list_year_dbs(", "fn list_aux_dbs("] {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let body = &prod[at..][..prod[at..].find("\n}\n").expect("函数体切不出来") + 3];
        assert!(
            !body.contains(".flatten()"),
            "{name} 又用 flatten 吞掉枚举到一半的条目错误了"
        );
        assert!(
            body.contains("collect_dir_entries("),
            "{name} 没走 collect_dir_entries：条目错误会被静默当成「没有这个文件」"
        );
    }
}

/// 旧版 ensure_schema 对每个年度库都无条件建了 key_log（多为空表）。目标年已存在、
/// 走合并且源库是「聚合计数 + 空 key_log 表」时，必须与「没有 key_log 表」一视同仁：
/// 返回 Ok(0) 并在 summary.skipped 里说明只剩聚合表/旧聚合计数未并，不能静默报导入 0 条。
#[test]
fn an_empty_source_key_log_table_is_reported_like_a_missing_one() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("merge_empty_keylog");
    let year = 2025i32;
    let src_dir = _dir.path().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_path = src_dir.join(format!("focusflow_{year}.db"));
    {
        let conn = Connection::open(&src_path).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        // 旧版 schema 常态：key_log 表存在但 0 行。
        connection::ensure_staging_table(&conn).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) VALUES (20000, 42, 0)",
            [],
        )
        .unwrap();
    }
    {
        let dst = paths::year_db_path(year);
        let conn = connection::open_rw(&dst).unwrap();
        connection::ensure_schema(&conn, year).unwrap();
        conn.execute(
            "INSERT INTO daily_counts(date_key, count, seconds) VALUES (20000, 5, 0)",
            [],
        )
        .unwrap();
    }

    let summary = import_legacy_data(&src_dir);
    assert!(
        summary.errors.is_empty(),
        "空 key_log 不是错误，但必须有 skipped 说明: {:?}",
        summary.errors
    );
    assert!(
        summary
            .skipped
            .iter()
            .any(|s| s.contains(&year.to_string()) && s.contains("只剩聚合表")),
        "源库有空的 key_log 表时必须像没有这张表一样写 skipped，不能静默报 0 条: {:?}",
        summary.skipped
    );
    // 旧聚合计数按既定口径不累加：目标库原有 5 不被 42 覆盖或叠加（这是既有口径，
    // 本条只防止「静默」——上面 skipped 才是回归断言）。
    let after: i64 = connection::open_ro(&paths::year_db_path(year))
        .unwrap()
        .query_row(
            "SELECT count FROM daily_counts WHERE date_key = 20000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after, 5);
}

/// 目标主库不在、旁边却留着旧的 `-wal`：整库复制分支不能把旧 WAL 留在原位配给新库，
/// 也不能在失败回滚时把这份目标原本就有的文件当作「本次产生的副本」删掉。
#[test]
fn a_pre_existing_orphan_wal_is_archived_before_a_fresh_year_copy() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("import_orphan_wal_fresh");
    let data = crate::paths::data_dir();
    let year = 2035;
    let name = format!("focusflow_{year}.db");
    let src_dir = crate::paths::app_dir().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(&name);
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL,
                seconds INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO daily_counts (date_key, count, seconds) VALUES (20000, 7, 7);",
        )
        .unwrap();
    }
    let src_wal = crate::data_location::with_suffix(&src, "-wal");
    assert!(
        !src_wal.exists(),
        "夹具前提：源库没有 -wal，冲突只能来自目标侧残留"
    );

    let dst = data.join(&name);
    assert!(
        !dst.exists(),
        "夹具前提：目标主库不存在，才会走整库复制分支"
    );
    let sentinel = b"orphan-wal-must-survive";
    let old_wal = crate::data_location::with_suffix(&dst, "-wal");
    std::fs::write(&old_wal, sentinel).unwrap();

    let summary = import_legacy_data(&src_dir);
    assert!(
        summary.errors.is_empty(),
        "把旧边车留档之后导入应当成功：{:?}",
        summary.errors
    );
    let active = crate::data_location::with_suffix(&dst, "-wal");
    if let Ok(bytes) = std::fs::read(&active) {
        assert_ne!(
            &bytes,
            &sentinel.to_vec(),
            "旧的 -wal 绝不能留在正名上配给新复制的主库"
        );
    }
    let kept: Vec<String> = std::fs::read_dir(&data)
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let bytes = std::fs::read(e.path()).ok()?;
            (bytes == sentinel).then_some(name)
        })
        .collect();
    assert_eq!(
        kept.len(),
        1,
        "目标原本的 -wal 必须原字节改名留档，实得 {kept:?}；错误：{:?}",
        summary.errors
    );
    assert_eq!(
        summary.archived_orphans.len(),
        1,
        "留档结果要交回回执，用户才知道旧边车去了哪儿: {:?}",
        summary.archived_orphans
    );
    assert!(
        kept[0].contains(".import-orphan-"),
        "留档文件名要能看出是导入时留下的无主边车: {kept:?}"
    );
}

/// 整库复制之后导入失败并回滚时，回滚只许删本次复制出来的主库/边车，
/// 目标原本就有的无主 `-wal` 必须仍在归档文件里，不能被一起删掉。
#[test]
fn a_failed_fresh_copy_does_not_delete_a_pre_existing_orphan_wal() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("import_orphan_wal_rollback");
    let data = crate::paths::data_dir();
    let year = 2036;
    let name = format!("focusflow_{year}.db");
    let src_dir = crate::paths::app_dir().join("old");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join(&name);
    {
        let conn = Connection::open(&src).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_counts (
                date_key INTEGER PRIMARY KEY,
                count INTEGER NOT NULL,
                seconds INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO daily_counts (date_key, count, seconds) VALUES (20000, 3, 3);
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
             CREATE TRIGGER block_marker BEFORE INSERT ON meta
                 WHEN NEW.key LIKE 'imported_src_%'
             BEGIN SELECT RAISE(ABORT, 'blocked by test'); END;",
        )
        .unwrap();
    }
    let dst = data.join(&name);
    assert!(!dst.exists());
    let sentinel = b"orphan-wal-must-survive-failure";
    let old_wal = crate::data_location::with_suffix(&dst, "-wal");
    std::fs::write(&old_wal, sentinel).unwrap();

    let summary = import_legacy_data(&src_dir);
    assert!(
        !summary.errors.is_empty(),
        "夹具必须让导入在写下标记时失败：{summary:?}"
    );
    assert!(summary.year_dbs.is_empty());
    let kept: Vec<String> = std::fs::read_dir(&data)
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let bytes = std::fs::read(e.path()).ok()?;
            (bytes == sentinel).then_some(name)
        })
        .collect();
    assert_eq!(
        kept.len(),
        1,
        "失败回滚把目标原本的 -wal 删了（或没留档）：{kept:?}，错误：{:?}",
        summary.errors
    );
}
