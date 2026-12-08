use super::*;
use crate::plugins::plugin_refresh::SAMPLE_WINDOW;

fn us(n: u64) -> Duration {
    Duration::from_micros(n)
}

/// 四类钩子、四个预算，都要与方案那张表一字不差；漏一档的症状是"那一类永远不慢"。
#[test]
fn the_four_hook_kinds_each_carry_the_documented_budget() {
    assert_eq!(HookKind::ALL.len(), 4);
    assert_eq!(HookKind::View.budget_us(), 2_000);
    assert_eq!(HookKind::Action.budget_us(), 5_000);
    assert_eq!(HookKind::KeyEvent.budget_us(), 200);
    assert_eq!(HookKind::Event.budget_us(), 2_000);
    // 关键字要能往返（落盘写的是它，读回来认的也是它）
    for kind in HookKind::ALL {
        assert_eq!(HookKind::from_keyword(kind.keyword()), Some(kind));
    }
    assert_eq!(HookKind::from_keyword("teleport"), None);
}

/// 预算是**按档**比的，不是全表共用那一个 5 ms：同一次 3 ms 在视图那一档是超、
/// 在动作那一档是不超。这条是"只测 get_view 会漏掉最要命的一类"的另一半。
#[test]
fn a_three_millisecond_call_is_slow_for_the_view_but_not_for_the_action() {
    let mut health = Health::default();
    assert!(
        health.record(HookKind::View, us(3_000)),
        "3 ms 比视图那 2 ms 的预算大，必须算超"
    );
    assert!(
        !health.record(HookKind::Action, us(3_000)),
        "3 ms 在动作那一档（5 ms）里不该算超"
    );
    assert!(
        health.record(HookKind::KeyEvent, us(3_000)),
        "3 ms 对按键批次（0.2 ms）是 15 倍，那一档最凶"
    );
    assert_eq!(
        health.samples(HookKind::View).map(|s| s.over_budget()),
        Some(1)
    );
    assert_eq!(
        health.samples(HookKind::Action).map(|s| s.over_budget()),
        Some(0),
        "共用一个阈值的话，这一格也会数成 1"
    );
}

/// 窗口滚掉最旧那一条时，它欠下的"超预算"账要一起滚掉（慢会自动解除那条的同一理由）。
#[test]
fn the_over_budget_count_leaves_with_the_window() {
    let mut samples = Samples::default();
    // 先塞满一窗全是超预算的
    for _ in 0..SAMPLE_WINDOW {
        samples.record(us(9_000), 2_000);
    }
    assert_eq!(samples.over_budget(), SAMPLE_WINDOW);
    // 再挤进同样多条都很快：旧的必须被顶出去
    for _ in 0..SAMPLE_WINDOW {
        samples.record(us(100), 2_000);
    }
    assert_eq!(samples.len(), SAMPLE_WINDOW, "窗口本身不该越长越大");
    assert_eq!(
        samples.over_budget(),
        0,
        "样本早滚掉了，超预算那一格还压着账 —— 这一档就永远解不除了"
    );
    assert_eq!(
        samples.calls(),
        (SAMPLE_WINDOW * 2) as u64,
        "总次数不该被窗口挤掉"
    );
}

/// 重启之后 `over_budget` 必须还能随窗口滚掉。
///
/// 只落 last / p95 时，超预算那几次若不在窗口尾巴上，读回来的两个样本都不超预算，
/// 计数却原样搬回来 ⇒ 之后每一轮顶出去的都是快样本，这个数永远减不掉：
/// 最后 20 次全快，页面上仍写着"超预算 2 次"。落整窗样本是这条的修法。
#[test]
fn a_restored_window_lets_the_over_budget_count_roll_off() {
    let mut health = Health::default();
    health.record(HookKind::View, us(9_000));
    health.record(HookKind::View, us(9_000));
    for _ in 0..(SAMPLE_WINDOW - 2) {
        health.record(HookKind::View, us(100));
    }
    let doc = health.to_doc();
    assert_eq!(doc.hook(HookKind::View).map(|h| h.over_budget), Some(2));
    let mut restored = Health::from_doc(&doc);
    assert_eq!(
        restored.samples(HookKind::View).map(|s| s.over_budget()),
        Some(2),
        "读回来时那两次超预算还在窗口里"
    );
    for _ in 0..SAMPLE_WINDOW {
        restored.record(HookKind::View, us(100));
    }
    assert_eq!(
        restored.samples(HookKind::View).map(|s| s.over_budget()),
        Some(0),
        "窗口已经全是快样本，计数却减不掉 ⇒ 页面上的「超预算」永远是个旧数"
    );
}

/// p95 取的是排好序后 95% 那一个位置，不是最大值也不是平均值。
#[test]
fn the_p95_reads_the_ninety_fifth_percentile_of_the_window() {
    let mut samples = Samples::default();
    for i in 1..=20_u64 {
        samples.record(us(i * 100), 2_000);
    }
    // 100..2000 µs 二十条：95% 位置（(20-1)*0.95 = 18.05 → 18）是第 19 条 = 1900
    assert_eq!(samples.p95_us(), Some(1_900));
    assert_eq!(samples.last_us(), Some(2_000), "最近一次该是最后进去那一条");
}

/// 错误历史有界、留最新的、中文原因不被切在半截。
#[test]
fn the_error_history_keeps_the_newest_and_cuts_on_char_bounds() {
    let mut health = Health::default();
    for i in 0..(ERROR_HISTORY + 5) {
        health.note_error("07:00", &format!("第 {i} 条原因"));
    }
    let errs = health.errors();
    assert_eq!(errs.len(), ERROR_HISTORY, "历史该封顶");
    assert!(
        errs.last().unwrap().msg.contains("第 24 条"),
        "留的必须最新那几条"
    );
    assert!(
        !errs.first().unwrap().msg.contains("第 0 条"),
        "最旧的该被挤掉"
    );

    let long = "错".repeat(ERROR_MSG_MAX_CHARS + 50);
    let mut h2 = Health::default();
    h2.note_error("07:00", &long);
    let kept = h2.errors()[0].msg.chars().count();
    assert_eq!(
        kept,
        ERROR_MSG_MAX_CHARS + 1,
        "截断要停在字符上并留一个省略号（按字节切会在多字节中间断掉）"
    );
}

/// 落盘再读回来：计数、原因、四类读数都不该清零 —— 这条就是"重启清零"那个缺陷的验收。
#[test]
fn the_ledger_survives_a_restart_through_the_file() {
    // 程序目录是进程全局的：本仓的每一份用例都先拿这把锁，否则隔壁那条把
    // app_dir 换走了，这一条写进去的文件就"存在但看不见"（并行跑时红的是这一条）。
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("health_roundtrip");
    let stem = "health_case";
    let mut health = Health::default();
    health.record(HookKind::View, us(3_000));
    health.record(HookKind::KeyEvent, us(400));
    health.note_error("07:31", "视图跑不出来：脚本第 3 行没有那个格子");
    health.note_throttle();
    health.note_stop();

    let doc = health.to_doc();
    // 四类一律写出来，没跑过的那一档也要在场
    assert_eq!(doc.hooks.len(), HookKind::ALL.len());
    assert_eq!(doc.hook(HookKind::Action).map(|h| h.calls), Some(0));
    assert_eq!(doc.hook(HookKind::View).map(|h| h.over_budget), Some(1));

    write(stem, &doc).expect("台账该落得下去");
    assert!(
        health_file(stem).expect("夹具 stem 安全").exists(),
        "说了写成功却没文件"
    );
    let back = read(stem)
        .expect("读回来这一步不该失败")
        .expect("刚落盘不该读成没有");
    assert_eq!(back, doc, "落盘再读回来必须与写出去的那一份逐字相等");
    let restored = Health::from_doc(&back);
    assert_eq!(restored.throttle_flips(), 1);
    assert_eq!(restored.stops(), 1);
    assert_eq!(restored.errors().len(), 1, "错误历史不该随重启清零");
    assert_eq!(
        restored.samples(HookKind::View).map(|s| s.over_budget()),
        Some(1)
    );
    // 台账那一格不能碰到授权文件（同一个目录里躺着 grants.json）
    assert!(
        !crate::paths::plugin_state_path(stem)
            .join("grants.json")
            .exists(),
        "health 那一格写到了别人的文件上"
    );
    drop(dir);
}

/// 「没这份文件」与「有文件但读不出」是两种结局，不许都折成"没有记录"。
#[test]
fn absent_is_not_the_same_as_unreadable() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("health_absent");
    let stem = "health_missing";
    assert!(
        read(stem).expect("没文件不该报错").is_none(),
        "新插件本来就没有这一格，那不是一个错"
    );
    let path = health_file("health_broken").expect("夹具 stem 安全");
    std::fs::create_dir_all(path.parent().unwrap()).expect("状态目录");
    std::fs::write(&path, "不是 JSON").expect("写坏夹具");
    let err = read("health_broken").expect_err("坏文件要说成坏文件");
    assert!(err.contains("不是合法"), "读不出的那句要念出文件：{err}");
    // 版本号不认识的那一份也不猜
    std::fs::write(
        &path,
        r#"{"version":99,"hooks":[],"errors":[],"throttle_flips":0,"stops":0}"#,
    )
    .expect("写版本夹具");
    let err = read("health_broken").expect_err("更高的一档格式不该当本档读");
    assert!(err.contains("格式版本"), "认不得的版本要念出版本号：{err}");
}

/// 台账读不出来时，页面那一行与详情页都要说"读不出来"，不许折成"没有记录"。
///
/// 采集那一路必须继续（`board_for` 从空的一格开始记），但"读不出来"与"没有"是
/// 本仓分开治过好几轮的两件事。成功落一次盘之后盘上是可读的一份，那句要自己收回去。
#[test]
fn an_unreadable_ledger_is_not_reported_as_no_records() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("health_unreadable_page");
    let stem = "health_unreadable_page_case";
    let path = health_file(stem).expect("夹具 stem 安全");
    std::fs::create_dir_all(path.parent().unwrap()).expect("状态目录");
    std::fs::write(&path, "不是 JSON").expect("写坏夹具");

    let said = summary_for(stem).expect("读不出来要说出来，不能当没有");
    assert!(said.contains("台账读不出来"), "{said}");
    let detail = detail_for(stem);
    assert!(
        detail.errors.iter().any(|e| e.contains("台账读不出来")),
        "详情页的错误历史也要说出读不出来：{:?}",
        detail.errors
    );
    assert!(detail.has_errors);
    assert!(
        detail.note.contains("台账读不出来") && detail.has_trouble,
        "顶上那句不许写成「没有失败/停用/降频的记录」：{}",
        detail.note
    );

    flush(stem).expect("落盘应当成功");
    assert_eq!(
        summary_for(stem),
        None,
        "盘已经换成可读的一份、这一跑又没有记录 ⇒ 那句要收回"
    );
    assert!(
        read(stem).expect("读回来不该失败").is_some(),
        "落盘之后盘上必须留着一份可读的台账"
    );
}

/// 页面那一行只在有话可说时才要这一句：`summary_for` 对空账回 `None`。
///
/// `None` 与空串不是一回事 —— 页面拿 `None` 是"这一格别画"，拿空串会画出一个孤零零的分隔点。
/// 两档（跑过一次 / 只留了一条错误历史）都要算"有话"，因为它们走的是同一份判据。
/// 重启之后「最近一次」还是最近那一次，不是 p95。
///
/// 这一份夹具是**老文件**（没有 `recent_us`）：只剩 last / p95 两个读数时，重建若把
/// last 放在倒数的位置，`last_us()` 就读到 p95 —— 详情页那一格会念成"最近 7.8 ms"，
/// 而真正最后一次是 7.1 ms。这条腿盯的正是"读回来那两个数还认得出谁是谁"。
#[test]
fn the_last_reading_survives_a_restart_as_the_last_reading() {
    let doc = HealthDoc {
        version: HEALTH_DOC_VERSION,
        hooks: vec![HookDoc {
            kind: HookKind::View.keyword().to_string(),
            calls: 12,
            last_us: 7_100,
            p95_us: 7_800,
            over_budget: 3,
            recent_us: Vec::new(),
        }],
        errors: Vec::new(),
        throttle_flips: 0,
        stops: 0,
    };
    let back = Health::from_doc(&doc).to_doc();
    let view = back
        .hooks
        .iter()
        .find(|h| h.kind == HookKind::View.keyword())
        .expect("四类都写出来才有这一格");
    assert_eq!(view.last_us, 7_100, "「最近」不许读成 p95");
    assert_eq!(view.p95_us, 7_800, "p95 那一格也不能被 last 顶掉");
    assert_eq!(
        Health::from_doc(&doc)
            .samples(HookKind::View)
            .map(|s| s.over_budget()),
        Some(2),
        "老文件只剩两个样本：计数要夹到这两个里真超预算的次数，别留一个减不掉的 3"
    );
}

#[test]
fn summary_for_is_quiet_only_when_there_is_nothing_to_say() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("health_quiet");
    assert_eq!(
        summary_for("quiet_case"),
        None,
        "全新的格子什么都没跑过，不该有话"
    );
    let board = board_for("quiet_case");
    board
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(HookKind::View, Duration::from_micros(3_000));
    let said = summary_for("quiet_case").expect("跑过一次就该有话");
    assert!(
        said.contains("视图重建") && said.contains("超预算 1 次"),
        "{said}"
    );

    assert_eq!(summary_for("error_only"), None);
    board_for("error_only")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note_error("07:00", "只留了一条原因");
    assert!(
        summary_for("error_only")
            .expect("有历史就该有话")
            .contains("失败记录 1 条"),
        "只有错误历史的那一种被当成\"没话可说\" ⇒ 判据与页面各写了一份空判据"
    );
}

/// 汇总那句有上界，而且被夹时留下的是"要动它的那半句"。
///
/// 这一页全是 `NO_WRAP`，动态文本没有上界就会画到窗口外（本仓改过同源的两处）。
/// 段的先后按"下一步要不要动它"排：失败条数与停用/降频在前，各档 p95 读数在后。
#[test]
fn the_summary_line_is_bounded_and_keeps_the_actionable_half() {
    let mut health = Health::default();
    for kind in HookKind::ALL {
        // 每一档都超预算，四段读数拼起来一定越过界
        health.record(kind, Duration::from_micros(kind.budget_us() + 10));
    }
    health.note_throttle();
    health.note_stop();
    health.note_error("2026-11-04 07:31:09", "一条很长的原因");
    let line = summary_line(&health.to_doc());
    let chars = line.chars().count();
    assert!(
        chars <= SUMMARY_MAX_CHARS,
        "汇总那句没有上界（{chars} 个字符 > {SUMMARY_MAX_CHARS}）：{line}"
    );
    assert!(
        chars == SUMMARY_MAX_CHARS && line.ends_with('…'),
        "内容多到越界时该停在界上并留省略号，而不是让 DrawText 夹：{line}"
    );
    assert!(
        line.starts_with("失败记录 1 条"),
        "被夹的时候留下的该是\"要动它的那半句\"：{line}"
    );
    assert!(
        !line.contains("一条很长的原因"),
        "原因正文不进这一行（它属于详情页的错误历史那一栏）：{line}"
    );
}

/// 页面念的那一句：空台账要说"还没有记录"，而不是空串（空串在屏上与"没接上"分不开）。
#[test]
fn the_summary_line_says_something_for_every_state() {
    let mut health = Health::default();
    assert_eq!(summary_line(&health.to_doc()), "这一格还没有记录");
    health.record(HookKind::KeyEvent, us(900));
    health.note_throttle();
    health.note_error("08:00", "按键批次超限");
    let line = summary_line(&health.to_doc());
    assert!(
        line.contains("按键批次") && line.contains("p95") && line.contains("降频 1 次"),
        "四类读数与降频次数都要在句子里：{line}"
    );
    assert!(
        line.contains("按键批次") && line.contains("超预算 1 次"),
        "超预算那一格要说出口：{line}"
    );
    assert!(
        line.contains("失败记录 1 条"),
        "有过几条失败要报出来（原因正文在详情页那一栏）：{line}"
    );
}

/// 台账路径与 store / grants 用同一把 `is_safe_state_stem` 尺子：越界名字既不落盘
/// 也不读取，更不许在 `state/` 外面建目录。旧实现直接 join，`../config` 这类名字
/// 能写到别家格子里，而另外两个兄弟早就拒了。
#[test]
fn health_ledger_refuses_an_unsafe_stem_before_touching_disk() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("health_unsafe_stem");
    let base = crate::paths::plugins_state_dir();
    let doc = HealthDoc {
        version: HEALTH_DOC_VERSION,
        hooks: Vec::new(),
        errors: Vec::new(),
        throttle_flips: 0,
        stops: 0,
    };
    for stem in ["../escape", "a/b", "a\\b", "C:evil", "..", ""] {
        let err = write(stem, &doc).expect_err("越界名字不许落盘");
        assert!(err.contains("越界"), "{stem:?} 的错误没点名越界: {err}");
        assert!(read(stem).is_err(), "{stem:?} 的读取也不许放行");
    }
    let leftovers = std::fs::read_dir(&base).map(|it| it.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "越界名字在 state/ 里留下了条目");
}
