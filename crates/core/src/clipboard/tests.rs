use super::*;
// 孤儿清扫搬进 sweep 后不再经父模块的 use 露出来：测试直接按子模块路径取。
use super::sweep::sweep_orphan_images;
// 这两个是 cfg(test) 专用、只给用例用的入口，不参与父模块的 re-export。
use super::guard::{note_capture_ok, reset_clear_sequence_for_test};

fn row(id: i64, byte_len: i64, pinned: bool, copied_at: i64) -> TrimRow {
    TrimRow {
        id,
        byte_len,
        pinned,
        copied_at,
    }
}

#[test]
fn privacy_formats_with_zero_flag_block_capture() {
    assert!(privacy_verdict(PrivacyFlags::default()));
    assert!(!privacy_verdict(PrivacyFlags {
        exclude_monitor: true,
        ..Default::default()
    }));
    assert!(!privacy_verdict(PrivacyFlags {
        history_flag: Some(0),
        ..Default::default()
    }));
    assert!(privacy_verdict(PrivacyFlags {
        history_flag: Some(1),
        ..Default::default()
    }));
    assert!(!privacy_verdict(PrivacyFlags {
        cloud_flag: Some(0),
        ..Default::default()
    }));
}

/// 排除名单不能只认已知来源：剪贴板 owner 为 NULL（或进程名解析失败）时来源为空，
/// 旧写法 `source.is_empty() || ...` 直接放行，密码管理器用无 owner 的方式复制口令
/// 就会绕过默认排除名单入库。来源未知时按当前前台进程补一道闸；前台也读不到时
/// 不因读不到就丢用户正常的复制。
#[test]
fn excluded_source_is_blocked_even_when_the_clipboard_owner_is_unknown() {
    let exclude = vec!["keepassxc.exe".to_string(), "bitwarden.exe".to_string()];
    // 来源已知：按来源名判（大小写不敏感，与 app_stats 同一把尺子）。
    assert!(!capture_source_allowed("KeePassXC.exe", None, &exclude));
    assert!(capture_source_allowed(
        "notepad.exe",
        Some("KeePassXC.exe"),
        &exclude
    ));
    // 来源未知：用复制当下的前台进程做第二道闸。
    assert!(!capture_source_allowed("", Some("KeePassXC.exe"), &exclude));
    assert!(!capture_source_allowed(
        "  ",
        Some("Bitwarden.exe"),
        &exclude
    ));
    assert!(capture_source_allowed("", Some("Notepad.exe"), &exclude));
    // 连前台都问不出来：无法判定，照旧放行（与旧行为一致，不误伤正常复制）。
    assert!(capture_source_allowed("", None, &exclude));
    // 排除名单为空：没有可排除的对象，来源未知照常收录。
    assert!(capture_source_allowed("", None, &[]));
}

/// 同一个搜索框筛历史与收藏：两页必须同一套分词与 AND 口径。
#[test]
fn the_snippet_filter_speaks_the_same_query_language_as_history() {
    // 两个词分别落在名称与正文里：历史那一路能命中，收藏也不许只认整句。
    assert!(snippet_matches("微信 支付", "微信", "扫码支付成功"));
    assert!(
        !snippet_matches("微信 支付", "微信", "扫码成功"),
        "缺一个词就不算命中"
    );
    assert!(
        snippet_matches("  微信   支付  ", "微信", "支付"),
        "空白分词"
    );
    assert!(snippet_matches("", "任意", "任意"), "空筛选放行");
    assert!(
        snippet_matches("微信", "", "微信支付"),
        "名称空着也能按正文命中"
    );
    // 前缀与历史同一套：text: 落在正文，img:/file:/app: 在收藏里无从命中。
    assert!(snippet_matches("text:支付", "", "微信支付"));
    assert!(!snippet_matches("img:支付", "", "微信支付"));
    assert!(!snippet_matches("file:支付", "", "微信支付"));
    assert!(!snippet_matches("app:微信", "微信", "支付"));
    assert!(
        snippet_matches("app:", "微信", "支付"),
        "空前缀词不构成条件"
    );
    // 大小写：与 SQL 的 lower() 同口径（ASCII 不敏感）。
    assert!(snippet_matches("CHROME", "chrome", ""));
}

#[test]
fn text_verdict_rejects_blank_and_oversize() {
    assert_eq!(text_verdict("  \n\t ", 10), TextVerdict::Empty);
    assert_eq!(text_verdict("hello", 5), TextVerdict::Ok);
    assert_eq!(text_verdict("hello!", 5), TextVerdict::TooLarge);
}

#[test]
fn the_unicode_precheck_works_in_units() {
    // 字节上限 6 ⇒ 单元预检上限 8（结尾 NUL 两个余量）。
    assert_eq!(text_precheck_units(6), 8);
    assert_eq!(text_precheck_units(usize::MAX), usize::MAX, "加法要饱和");
    assert_eq!(
        text_read_verdict(0, 6),
        TextReadVerdict::Empty,
        "空全局内存（连 NUL 都没有）"
    );
    assert_eq!(
        text_read_verdict(1, 6),
        TextReadVerdict::Ok,
        "只有一个 NUL 的空串：读出来之后按空文本继续尝试图片/文件"
    );
    assert_eq!(
        text_read_verdict(3, 6),
        TextReadVerdict::Ok,
        "CJK「中文」= 2 个单元 + NUL"
    );
    assert_eq!(
        text_read_verdict(8, 6),
        TextReadVerdict::Ok,
        "恰好等于预检上限"
    );
    assert_eq!(
        text_read_verdict(9, 6),
        TextReadVerdict::TooLarge,
        "多一个单元就整条跳过"
    );
}

#[test]
fn the_oversize_fixture_dib_is_decodable() {
    // 验收脚本里「超长文本 + DIB」那份夹具的图片一半必须真的解得出来：否则
    // 「没有多出图片」那条断言就分不出「守卫生效」和「图片本来就是坏的」。
    let mut dib = vec![0u8; 56];
    dib[0..4].copy_from_slice(&40i32.to_le_bytes()); // biSize
    dib[4..8].copy_from_slice(&2i32.to_le_bytes()); // biWidth
    dib[8..12].copy_from_slice(&2i32.to_le_bytes()); // biHeight
    dib[12..14].copy_from_slice(&1i16.to_le_bytes()); // biPlanes
    dib[14..16].copy_from_slice(&24i16.to_le_bytes()); // biBitCount
    dib[20..24].copy_from_slice(&16i32.to_le_bytes()); // biSizeImage
    for b in dib.iter_mut().skip(40) {
        *b = 0x80;
    }
    let (rgba, w, h) = dib_to_rgba(&dib).expect("夹具里的 DIB 必须解得出来");
    assert_eq!((w, h), (2, 2));
    assert_eq!(rgba.len(), 16);
}

#[test]
fn trim_keeps_pinned_and_applies_three_budgets() {
    let now = 1_000_000_000_000i64;
    let day = 86_400_000i64;

    // 条数：五条未固定、三条配额 ⇒ 最旧两条删。
    let five: Vec<TrimRow> = (1..=5)
        .map(|i| row(i, 10, false, now - (i - 1) * day))
        .collect();
    assert_eq!(trim_plan(&five, 0, 3, 0, now), vec![4, 5]);

    // 天数：90 天前那条删；固定项即便 90 天前也留下。
    let ages = vec![
        row(1, 10, false, now),
        row(2, 10, false, now - 90 * day),
        row(3, 10, true, now - 90 * day),
    ];
    assert_eq!(trim_plan(&ages, 30, 0, 0, now), vec![2]);

    // 字节：25 字节预算、每条 10 ⇒ 只有最新两条（20）装得下，其余从旧到新删。
    assert_eq!(trim_plan(&five, 0, 0, 25, now), vec![3, 4, 5]);

    // 固定项不占未固定的条数/字节配额。
    let mixed = vec![
        row(1, 10, true, now),
        row(2, 10, true, now - day),
        row(3, 10, false, now - 2 * day),
        row(4, 10, false, now - 3 * day),
    ];
    assert_eq!(trim_plan(&mixed, 0, 1, 0, now), vec![4]);
    assert_eq!(trim_plan(&mixed, 0, 0, 10, now), vec![4]);
}

/// 字节预算按"最新优先的前缀"：一条放不下就停，更旧的（哪怕更小）也要删。
/// 旧写法会删掉较新的大件、保留更旧的小件 —— 方向正好反了。
#[test]
fn trim_byte_budget_stops_at_the_first_that_does_not_fit() {
    let now = 1_000_000_000_000i64;
    let day = 86_400_000i64;
    // 新→旧：80、60、10；预算 100 ⇒ 只有最新那条 80 收得下，其余从旧到新全删。
    let rows = vec![
        row(1, 80, false, now),
        row(2, 60, false, now - day),
        row(3, 10, false, now - 2 * day),
    ];
    assert_eq!(
        trim_plan(&rows, 0, 0, 100, now),
        vec![2, 3],
        "放不下 60 之后不能再回去捡更旧的 10（那样就是删新留旧）"
    );

    // 反向腿：装得下就别误删。80 + 10 = 90 ≤ 100 ⇒ 一条都不删。
    let fits = vec![row(1, 80, false, now), row(2, 10, false, now - day)];
    assert!(trim_plan(&fits, 0, 0, 100, now).is_empty());

    // 固定项不占预算、也不触发"停手"：最新的固定大件只跳过它，后面照常按预算收。
    let pinned = vec![
        row(1, 500, true, now),
        row(2, 80, false, now - day),
        row(3, 10, false, now - 2 * day),
    ];
    assert!(trim_plan(&pinned, 0, 0, 100, now).is_empty());
}

#[test]
fn trim_zero_means_unlimited() {
    let now = 1_000_000_000_000i64;
    let rows = vec![row(1, 999_999, false, 0), row(2, 999_999, false, 0)];
    assert!(trim_plan(&rows, 0, 0, 0, now).is_empty());
}

#[test]
fn collapse_whitespace_joins_lines_and_drops_blanks() {
    let got = Transform::CollapseWhitespace
        .apply("  a\t b \n\n c\n")
        .unwrap();
    assert_eq!(got, "a b\nc");
}

#[test]
fn strip_tracking_keeps_other_params_and_fragment() {
    let got = Transform::StripTracking
        .apply("https://e.com/p?a=1&utm_source=x&fbclid=y&b=2#frag")
        .unwrap();
    assert_eq!(got, "https://e.com/p?a=1&b=2#frag");
    assert_eq!(
        Transform::StripTracking
            .apply("https://e.com/p?utm_source=x")
            .unwrap(),
        "https://e.com/p"
    );
    assert_eq!(
        Transform::StripTracking.apply("没有问号的文本").unwrap(),
        "没有问号的文本"
    );
    assert_eq!(
        Transform::StripTracking
            .apply("https://e.com/p?utm_source=x&UTM_Medium=y")
            .unwrap(),
        "https://e.com/p",
        "键名大小写不敏感"
    );
    // `#` 在 `?` 前面：这个问号属于 fragment（哈希路由的查询段），不是 HTTP
    // 查询串。当成查询拆掉，剪贴板里的链接就会丢掉页面自己的路由参数。
    assert_eq!(
        Transform::StripTracking
            .apply("https://e.com/#/route?utm_source=x&a=1")
            .unwrap(),
        "https://e.com/#/route?utm_source=x&a=1",
        "哈希路由里的问号不是查询串，原样保留"
    );
}

#[test]
fn strip_tracking_keeps_text_after_the_url_and_other_lines() {
    // 查询串到空白为止：URL 后面的字不是参数，不能被吞掉。
    let got = Transform::StripTracking
        .apply("看这个 https://e.com/p?utm_source=x&a=1 挺好\n第二行 https://f.com/?fbclid=y 收到")
        .unwrap();
    assert_eq!(
        got,
        "看这个 https://e.com/p?a=1 挺好\n第二行 https://f.com/ 收到"
    );
    assert_eq!(
        Transform::StripTracking
            .apply("https://e.com/?utm_source=x#frag 后面")
            .unwrap(),
        "https://e.com/#frag 后面",
        "fragment 与其后的字都要留下"
    );
    assert_eq!(
        Transform::StripTracking
            .apply("https://e.com/?utm_source=x 后面")
            .unwrap(),
        "https://e.com/ 后面",
        "URL 后面的字不是查询参数"
    );
}

/// 追踪参数不该把紧贴它后面的正文/括号一起吞掉：`utm_source=x看看` 的正文是 `看看`，
/// `[https://...?utm_source=x]` 的右括号也不是查询串的一部分。旧实现把 `?` 到词尾
/// 整段当查询串重建，于是这一段人话随参数一起消失。
#[test]
fn strip_tracking_keeps_prose_and_brackets_glued_to_the_url() {
    for (input, expect) in [
        ("[https://e.com/p?utm_source=x]", "[https://e.com/p]"),
        (
            "打开https://e.com/p?utm_source=x看看",
            "打开https://e.com/p看看",
        ),
        (
            "https://e.com/p?utm_source=x（推荐）",
            "https://e.com/p（推荐）",
        ),
        ("https://e.com/p?a=1&utm_source=x]", "https://e.com/p?a=1]"),
        // 只有追踪参数、带尾随 `&`：不能留下一个孤零零的 `?`/`&`。
        ("https://e.com/p?utm_source=x&", "https://e.com/p"),
        ("https://e.com/p?a=1&utm_source=x&", "https://e.com/p?a=1"),
        // 没有 `=` 的追踪键名后面紧贴正文：键名本身只可能是 ASCII，尾巴是正文。
        (
            "打开https://e.com/p?utm_source看看",
            "打开https://e.com/p看看",
        ),
        (
            "https://e.com/p?a=1&utm_medium开心",
            "https://e.com/p?a=1开心",
        ),
        // 没有追踪参数的普通 URL 原样不动（哪怕带着尾随 `&`）。
        ("https://e.com/p?a=1&", "https://e.com/p?a=1&"),
    ] {
        assert_eq!(
            Transform::StripTracking.apply(input).unwrap(),
            expect,
            "{input}"
        );
    }
}

#[test]
fn pretty_json_reports_invalid_input() {
    let got = Transform::PrettyJson.apply("{\"a\":1}").unwrap();
    assert!(got.contains("\n  \"a\": 1"));
    assert!(Transform::PrettyJson.apply("不是 json").is_err());
}

#[test]
fn pretty_json_keeps_key_order() {
    // 美化只该动空白，不该把对象的键按字母重排（默认 serde_json 会）。
    let got = Transform::PrettyJson
        .apply("{\"z\":1,\"a\":{\"y\":2,\"b\":3}}")
        .unwrap();
    let z = got.find("\"z\"").expect("z");
    let a = got.find("\"a\"").expect("a");
    let y = got.find("\"y\"").expect("y");
    let b = got.find("\"b\"").expect("b");
    assert!(z < a, "外层键顺序变了：{got}");
    assert!(y < b, "内层键顺序变了：{got}");
}

#[test]
fn pretty_json_keeps_integers_wider_than_u64() {
    // Value 默认把装不下的整数转成 f64，美化后数字会被悄悄改掉。
    let got = Transform::PrettyJson
        .apply("{\"id\":123456789012345678901234567890}")
        .unwrap();
    assert!(got.contains("123456789012345678901234567890"), "{got}");
}

#[test]
fn case_transforms_are_unicode_aware() {
    assert_eq!(Transform::Upper.apply("abc 中文").unwrap(), "ABC 中文");
    assert_eq!(Transform::Lower.apply("ABC 中文").unwrap(), "abc 中文");
}

#[test]
fn snippet_name_is_first_non_empty_line_and_bounded() {
    assert_eq!(derive_snippet_name("\n  第一行  \n第二行"), "第一行");
    let long = "字".repeat(60);
    let name = derive_snippet_name(&long);
    assert_eq!(name.chars().count(), 41);
    assert!(name.ends_with('…'));
    assert_eq!(derive_snippet_name("   "), "收藏");
}

#[test]
fn self_sequence_matches_only_the_recorded_value() {
    note_self_sequence(0xDEAD_BEEF);
    assert!(is_self_sequence(0xDEAD_BEEF));
    assert!(!is_self_sequence(0xDEAD_BEE0));
    assert!(!is_self_sequence(0), "0 是未知，不当作自己");
}

#[test]
fn day_key_has_calendar_shape() {
    let key = day_key(1_700_000_000_000);
    assert_eq!(key.len(), 10);
    assert_eq!(&key[4..5], "-");
    assert_eq!(&key[7..8], "-");
}

#[test]
fn pause_is_session_only_and_expires() {
    pause_for(3600);
    assert!(is_paused(), "暂停一小时之内应当算暂停");
    assert!(pause_until_ms() > now_ms());
    super::guard::PAUSED_UNTIL_MS.store(0, std::sync::atomic::Ordering::Release);
    assert!(!is_paused(), "清掉之后立刻恢复记录");
    assert_eq!(pause_until_ms(), 0);
    // 「恢复记录」那条出口：暂停之后再点它，必须立刻回到未暂停。
    pause_for(3600);
    assert!(is_paused());
    resume_now();
    assert!(!is_paused(), "恢复记录不能等截止时间到");
    assert_eq!(pause_until_ms(), 0);
}

#[test]
fn watcher_fault_is_reported_and_cleared() {
    // 全局 watching 状态：与其它碰它的用例串行，否则并发跑会互相清掉。
    let _lock = crate::paths::test_app_dir_lock();
    clear_watcher_fault();
    assert_eq!(watcher_fault(), None);
    report_watcher_fault("剪贴板监听线程 5 秒内没有报到");
    assert!(watcher_fault().is_some_and(|s| s.contains("5 秒内没有报到")));
    clear_watcher_fault();
    assert_eq!(watcher_fault(), None, "监听正常之后故障要说没就没");
}

#[test]
fn capture_notice_lives_for_sixty_seconds_and_success_clears_it() {
    let _lock = crate::paths::test_app_dir_lock();
    note_capture_ok();
    assert_eq!(capture_notice(now_ms()), None, "没出过问题就没有提示");

    note_capture_issue("剪贴板被别的程序占用");
    assert_eq!(
        capture_notice(now_ms()).as_deref(),
        Some("剪贴板被别的程序占用")
    );
    assert_eq!(
        capture_notice(now_ms() + 59_000).as_deref(),
        Some("剪贴板被别的程序占用"),
        "60 秒内还看得见"
    );
    assert_eq!(
        capture_notice(now_ms() + 120_000),
        None,
        "过了 60 秒不再顶页脚"
    );

    note_capture_issue("复制的内容太长");
    note_capture_ok();
    assert_eq!(capture_notice(now_ms()), None, "成功收录一次就清掉上一条");
}

#[cfg(windows)]
#[test]
fn captured_ingest_failure_is_visible_and_success_clears_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_ingest_notice");
    init_db().unwrap();
    reset_clear_sequence_for_test();
    note_capture_ok();
    let conn = open().unwrap();
    conn.execute_batch("CREATE TRIGGER reject_ingest BEFORE INSERT ON clipboard_items BEGIN SELECT RAISE(ABORT, 'fixture-ingest-denied'); END;").unwrap();
    let captured = Captured::Text {
        text: "notice fixture".to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: win::clipboard_sequence(),
    };
    assert!(captured
        .ingest()
        .unwrap_err()
        .contains("fixture-ingest-denied"));
    assert!(
        list_recent(10).unwrap().is_empty(),
        "数据库应真正拒绝这条写入"
    );
    assert!(
        capture_notice(now_ms()).is_some_and(|s| s.contains("fixture-ingest-denied")),
        "入库失败必须有可见原因"
    );
    conn.execute_batch("DROP TRIGGER reject_ingest;").unwrap();
    assert!(matches!(
        captured.ingest().unwrap(),
        IngestOutcome::Stored { .. }
    ));
    assert_eq!(list_recent(10).unwrap().len(), 1);
    assert_eq!(capture_notice(now_ms()), None);
}

/// 同一剪贴板序号的重复发布/重试第二份不能重复记账；失败过的序号仍能由重试成功入库。
#[cfg(windows)]
#[test]
fn one_clipboard_sequence_is_counted_at_most_once() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_seq_once");
    init_db().unwrap();
    reset_clear_sequence_for_test();
    let make = |text: &str, sequence: u32| Captured::Text {
        text: text.to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: sequence,
    };

    let first = make("重复发布的内容", 0x5E00_0001);
    assert!(matches!(
        first.ingest().unwrap(),
        IngestOutcome::Stored { dedup: false, .. }
    ));
    let duplicate = make("重复发布的内容", 0x5E00_0001);
    assert_eq!(
        duplicate.ingest().unwrap(),
        IngestOutcome::Skipped(SkipReason::Duplicate),
        "同一个剪贴板序号再次交来（重复发布或后台重试）必须跳过"
    );
    assert_eq!(stats(7).unwrap().today, 1, "一次复制次数只记一次");
    assert_eq!(list_recent(10).unwrap().len(), 1);

    let recopy = make("重复发布的内容", 0x5E00_0002);
    assert!(
        matches!(
            recopy.ingest().unwrap(),
            IngestOutcome::Stored { dedup: true, .. }
        ),
        "用户主动又复制一次同一段文本，序号变了：仍要算新的一次"
    );
    assert_eq!(stats(7).unwrap().today, 2);
}

#[cfg(windows)]
#[test]
fn clearing_history_discards_items_captured_before_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_clear_generation");
    init_db().unwrap();
    reset_clear_sequence_for_test();
    let sequence_before_clear = win::clipboard_sequence();
    let old = Captured::Text {
        text: "copied before clear".to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: sequence_before_clear,
    };
    assert_eq!(clear_unpinned().unwrap(), 0);
    assert!(matches!(
        old.ingest().unwrap(),
        IngestOutcome::Skipped(SkipReason::Cleared)
    ));
    assert!(list_recent(10).unwrap().is_empty(), "清空前的旧件不能复活");

    let delayed = Captured::Text {
        text: "read after clear".to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: sequence_before_clear,
    };
    assert!(
        matches!(
            delayed.ingest().unwrap(),
            IngestOutcome::Skipped(SkipReason::Cleared)
        ),
        "监听消息在清空后才处理时，旧剪贴板序号仍必须被丢弃"
    );

    let fresh = Captured::Text {
        text: "copied after clear".to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: sequence_before_clear.wrapping_add(1),
    };
    assert!(matches!(
        fresh.ingest().unwrap(),
        IngestOutcome::Stored { .. }
    ));
    assert_eq!(list_recent(10).unwrap().len(), 1, "清空后的新件仍要入库");
}

/// 清空窗口的判据：只按"采集起点 vs 清空界"与"读到的序号"两条，且各自只管一件事。
#[test]
fn only_captures_started_before_the_clear_or_reading_old_sequence_are_dropped() {
    // 起点在界之前 ⇒ 旧件（哪怕解码/落盘跨过了整次清空）
    assert!(capture_is_cleared(5, 10, 100, 50));
    // 清空进行中才开始、读到的序号更新 ⇒ 就是原先把"代次相等"误杀的那一类，必须放行
    assert!(!capture_is_cleared(11, 10, 51, 50));
    // 起点晚但读到的仍是清空时那个序号 ⇒ 旧内容被监听消息迟到重读，按旧件丢
    assert!(capture_is_cleared(11, 10, 50, 50));
    // 从没清空过（界与序号都为 0）⇒ 一律放行
    assert!(!capture_is_cleared(11, 10, 50, 0));
    // 序号读不出来（0）是未知，不是"不晚于清空序号"：起点在界之后必须放行。
    assert!(!capture_is_cleared(11, 10, 0, 0));
    assert!(!capture_is_cleared(11, 10, 0, 50));
    // 清空那一刻序号也没读到时，起点界仍是唯一的判据。
    assert!(!capture_is_cleared(11, 10, 51, 0));
    assert!(capture_is_cleared(5, 10, 0, 50));
}

/// 清空的两枚标记必须先取剪贴板序号、再领采集起点界：反过来的话，两步之间发生的
/// 新复制会把自己的序号记成清空屏障，随后被 sequence <= cleared_sequence 误丢。
#[test]
fn clear_marks_snapshot_the_clipboard_sequence_before_the_capture_boundary() {
    use std::cell::RefCell;
    let seen = RefCell::new(Vec::new());
    let (sequence, boundary) = super::clear_marks(
        || {
            seen.borrow_mut().push("sequence");
            50
        },
        || {
            seen.borrow_mut().push("mark");
            10
        },
    );
    assert_eq!((sequence, boundary), (50, 10));
    assert_eq!(
        *seen.borrow(),
        vec!["sequence", "mark"],
        "顺序反了就有新复制被误杀"
    );
    // 顺序对了之后：屏障序号是 50，两步之间新复制的序号 51 晚于界 10 ⇒ 必须留下。
    assert!(!capture_is_cleared(11, boundary, 51, sequence));
}

#[cfg(windows)]
#[test]
fn a_failed_clear_does_not_discard_queued_items() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_clear_generation_failed");
    init_db().unwrap();
    reset_clear_sequence_for_test();
    assert!(matches!(
        ingest("seed", "fixture", now_ms()).unwrap(),
        IngestOutcome::Stored { .. }
    ));
    let queued = Captured::Text {
        text: "still valid".to_string(),
        source_app: "fixture.exe".to_string(),
        copied_at_ms: now_ms(),
        capture_order: next_capture_order(),
        capture_start: capture_start_mark(),
        clipboard_sequence: win::clipboard_sequence(),
    };
    let conn = open().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_clear BEFORE DELETE ON clipboard_items BEGIN SELECT RAISE(ABORT, 'fixture-clear-denied'); END;",
    )
    .unwrap();
    assert!(clear_unpinned().is_err(), "夹具前提：清空必须失败");
    conn.execute_batch("DROP TRIGGER reject_clear;").unwrap();
    assert_eq!(
        super::guard::CLEARED_CAPTURE_START.load(std::sync::atomic::Ordering::Acquire),
        0,
        "失败的清空不许落界：否则队列里那些清空前的旧件会被一起丢掉"
    );
    assert!(matches!(
        queued.ingest().unwrap(),
        IngestOutcome::Stored { .. }
    ));
    assert_eq!(list_recent(10).unwrap().len(), 2);
}

#[cfg(windows)]
#[test]
fn queued_ingest_cannot_replace_a_newer_capture_issue() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_notice_order");
    init_db().unwrap();
    reset_clear_sequence_for_test();
    let mut next_seq = 50u32;
    let mut make = |text: &str| {
        let sequence = next_seq;
        next_seq += 1;
        Captured::Text {
            text: text.to_string(),
            source_app: "fixture.exe".to_string(),
            copied_at_ms: now_ms(),
            capture_order: next_capture_order(),
            capture_start: capture_start_mark(),
            clipboard_sequence: sequence,
        }
    };
    let old_success = make("queued success");
    let old_failure = make("queued failure");
    note_capture_issue("new capture failed");
    assert!(matches!(
        old_success.ingest().unwrap(),
        IngestOutcome::Stored { .. }
    ));
    assert_eq!(
        capture_notice(now_ms()).as_deref(),
        Some("new capture failed")
    );
    let conn = open().unwrap();
    conn.execute_batch("CREATE TRIGGER reject_ingest BEFORE INSERT ON clipboard_items BEGIN SELECT RAISE(ABORT, 'older-ingest-denied'); END;").unwrap();
    assert!(old_failure
        .ingest()
        .unwrap_err()
        .contains("older-ingest-denied"));
    assert_eq!(
        capture_notice(now_ms()).as_deref(),
        Some("new capture failed")
    );
    conn.execute_batch("DROP TRIGGER reject_ingest;").unwrap();
    let newest = make("newest success");
    assert!(matches!(
        newest.ingest().unwrap(),
        IngestOutcome::Stored { .. }
    ));
    assert_eq!(capture_notice(now_ms()), None);
}

#[test]
fn repeated_busy_errors_do_not_flood_the_log() {
    assert!(should_log(None, 1_000, 30_000), "第一次要记");
    assert!(!should_log(Some(1_000), 30_999, 30_000));
    assert!(should_log(Some(1_000), 31_000, 30_000));
    assert!(should_log(Some(1_000), 1_000, 0), "窗口取 0 时永远记");
}

#[cfg(windows)]
#[test]
fn watcher_is_running_tracks_the_thread() {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let join = std::thread::spawn(move || {
        let _ = rx.recv();
    });
    let mut watcher = super::win::Watcher::from_join_for_test(join);
    assert!(watcher.is_running(), "线程还在等消息");
    let _ = tx.send(());
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!watcher.is_running(), "线程结束之后要说没在跑");
    watcher.shutdown();
}

#[test]
fn ingest_refuses_an_oversize_text_without_truncating() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_ingest_oversize");
    init_db().unwrap();
    let text = "x".repeat(DEFAULT_MAX_TEXT_BYTES + 1);
    assert_eq!(
        ingest(&text, "", now_ms()).unwrap(),
        IngestOutcome::Skipped(SkipReason::TooLarge),
        "超上限整条跳过，不截断保存"
    );
}

/// 同一毫秒复制的两笔要按 id 兜底成"后入库的在前"。
///
/// `copied_at` 只有毫秒精度，程序化连续写两次剪贴板能撞进同一毫秒；没有 id 兜底时
/// 并列先后由查询实现决定，插件问「最近一条文本」可能拿到较早那条，裁剪在预算边界
/// 上也可能先保住旧的。
#[test]
fn items_copied_in_the_same_millisecond_keep_the_later_one_first() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_tie_order");
    init_db().unwrap();
    // 用当下时刻：裁剪按 30 天保留，写一个固定旧时刻会让两条都被裁掉。
    let t = now_ms();
    ingest("same-ms-older", "fixture", t).unwrap();
    ingest("same-ms-newer", "fixture", t).unwrap();
    let items = list_recent(10).unwrap();
    assert_eq!(
        items[0].content, "same-ms-newer",
        "同一毫秒：后入库的排前面"
    );
    assert_eq!(items[1].content, "same-ms-older");
    assert_eq!(
        latest_text(1024).unwrap().as_deref(),
        Some("same-ms-newer"),
        "同一毫秒里插件该拿到后入库那条，而不是由实现挑"
    );
}

// ---- v1.2：图片 / 文件 ----

fn dib_header(w: i32, h: i32, bpp: u16, compression: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&bpp.to_le_bytes());
    out.extend_from_slice(&compression.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

#[test]
fn dib_24bpp_bottom_up_flips_rows_and_swaps_channels() {
    let mut dib = dib_header(2, 2, 24, 0);
    // bottom-up：先存最下面一行（蓝、白），再存上面一行（红、绿），每行补 2 字节对齐。
    dib.extend_from_slice(&[0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0x00]);
    dib.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00]);
    let (rgba, w, h) = dib_to_rgba(&dib).unwrap();
    assert_eq!((w, h), (2, 2));
    assert_eq!(
        rgba,
        vec![
            255, 0, 0, 255, // 红
            0, 255, 0, 255, // 绿
            0, 0, 255, 255, // 蓝
            255, 255, 255, 255, // 白
        ]
    );
}

#[test]
fn dib_24bpp_top_down_keeps_rows_as_written() {
    let mut dib = dib_header(2, -2, 24, 0);
    dib.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00]);
    dib.extend_from_slice(&[0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0x00]);
    let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
    assert_eq!(&rgba[0..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
}

#[test]
fn dib_32bpp_all_zero_alpha_is_treated_opaque() {
    let mut dib = dib_header(1, 1, 32, 0);
    dib.extend_from_slice(&[0x10, 0x20, 0x30, 0x00]);
    let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
    assert_eq!(rgba, vec![0x30, 0x20, 0x10, 255]);
}

#[test]
fn dib_bitfields_masks_map_channels() {
    let mut dib = dib_header(1, 1, 32, 3);
    dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
    dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
    dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
                                                          // 小端 32 位：低字节是 B。
    dib.extend_from_slice(&[0x10, 0x20, 0x30, 0x00]);
    let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
    assert_eq!(rgba, vec![0x30, 0x20, 0x10, 255]);
}

/// 三个掩码的 32bpp DIB：GlobalSize 给的缓冲区尾部常有零填充余量（4/8/12… 字节）。
/// 旧实现用 `len >= 掩码后 4 字节 + 像素` 判断第四掩码，余量一够就把像素前 4 字节读成
/// alpha 掩码、像素起点后移 4 字节，整张图错位。余量多少都不能影响解码结果。
#[test]
fn dib_bitfields_three_masks_ignore_trailing_buffer_padding() {
    for pad in [4usize, 8, 12, 16] {
        let mut dib = dib_header(1, 1, 32, 3);
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        dib.extend_from_slice(&[0x10, 0x20, 0x30, 0x00]);
        dib.extend(vec![0u8; pad]);
        let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
        assert_eq!(
            rgba,
            vec![0x30, 0x20, 0x10, 255],
            "尾部补 {pad} 字节余量不该被当成 alpha 掩码"
        );
    }
    // 对照：真的带第四掩码（非标准但真实存在）仍要保留 alpha。
    let mut with_alpha = dib_header(1, 1, 32, 3);
    with_alpha.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
    with_alpha.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
    with_alpha.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
    with_alpha.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
    with_alpha.extend_from_slice(&[0x10, 0x20, 0x30, 0x80]);
    let (rgba, _, _) = dib_to_rgba(&with_alpha).unwrap();
    assert_eq!(rgba, vec![0x30, 0x20, 0x10, 0x80]);
}

/// 三个掩码 + GlobalSize 尾部 4 字节零余量，第一颗像素碰巧是不透明纯黑时，
/// 它的四字节（0xFF000000）满足「位连续、与 RGB 掩码不重叠」的 alpha 掩码判据。
/// 旧判定会把它当成第四把掩码，像素起点后移一格，整张图错位。
#[test]
fn dib_bitfields_three_masks_do_not_mistake_an_opaque_black_pixel_for_alpha() {
    let mut dib = dib_header(2, 1, 32, 3);
    dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
    dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
    dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
    // 左像素：BGRA = [00,00,00,FF]（不透明纯黑，u32 = 0xFF000000，正好长得像 alpha 掩码）。
    // 右像素换成别的颜色：错位一格时输出与期望明显不同。
    dib.extend_from_slice(&[0x00, 0x00, 0x00, 0xFF]);
    dib.extend_from_slice(&[0x10, 0x20, 0x30, 0xFF]);
    dib.extend(vec![0u8; 4]);
    let (rgba, w, h) = dib_to_rgba(&dib).expect("三掩码 DIB 要解得出来");
    assert_eq!((w, h), (2, 1));
    assert_eq!(
        rgba,
        vec![0x00, 0x00, 0x00, 255, 0x30, 0x20, 0x10, 255],
        "尾部余量不该被读成 alpha 掩码：第一颗像素保持不透明纯黑，第二颗像素不挪位"
    );
}

#[test]
fn dib_bitfields_alpha_mask_preserves_transparent_pixels() {
    for header_size in [40u32, 108] {
        for alpha in [0u8, 128] {
            let mut dib = dib_header(1, 1, 32, 3);
            dib[0..4].copy_from_slice(&header_size.to_le_bytes());
            dib.resize(
                if header_size > 40 {
                    header_size as usize
                } else {
                    56
                },
                0,
            );
            dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
            dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
            dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
            dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
            dib.extend_from_slice(&[0x10, 0x20, 0x30, alpha]);
            let (rgba, _, _) = dib_to_rgba(&dib).unwrap();
            assert_eq!(rgba, vec![0x30, 0x20, 0x10, alpha]);
        }
    }
}

#[test]
fn wide_bitfield_masks_do_not_overflow() {
    // 坏 DIB 可以把整 32 位当通道掩码；u32 里乘 255 会溢出。这里只要求不 panic、
    // 结果落在 0..=255。
    assert_eq!(channel8(0xFFFF_FFFF, 0xFFFF_FFFF), 255);
    assert_eq!(channel8(0x8000_0000, 0xFFFF_FFFF), 128);
    assert_eq!(channel8(0x0000_0000, 0xFFFF_FFFF), 0);
}

#[test]
fn dib_rejects_compressed_truncated_and_odd_depths() {
    let mut rle = dib_header(2, 2, 8, 1);
    rle.extend_from_slice(&[0, 0]);
    assert!(dib_to_rgba(&rle).is_err(), "RLE 不支持");

    let short = dib_header(4, 4, 24, 0);
    assert!(dib_to_rgba(&short).is_err(), "缺像素数据");

    let dib16 = dib_header(1, 1, 16, 0);
    assert!(dib_to_rgba(&dib16).is_err(), "16 bpp 不支持");
}

#[test]
fn decode_png_loose_accepts_rgb_without_alpha() {
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 2, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
    }
    let (rgba, w, h) = decode_png_rgba_loose(&png).unwrap();
    assert_eq!((w, h), (2, 1));
    assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
}

#[test]
fn thumb_is_bounded_and_averages_source_blocks() {
    // 4×2：左两列 100、右两列 200 ⇒ 缩到 2×1 后应是 100 / 200。
    let mut rgba = Vec::new();
    for _y in 0..2 {
        for x in 0..4 {
            let v = if x < 2 { 100 } else { 200 };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let (thumb, w, h) = make_thumb(&rgba, 4, 2, 2).unwrap();
    assert_eq!((w, h), (2, 1));
    assert_eq!(thumb, vec![100, 100, 100, 255, 200, 200, 200, 255]);

    let (same, w, h) = make_thumb(&rgba, 4, 2, 160).unwrap();
    assert_eq!((w, h), (4, 2), "小图不放大");
    assert_eq!(same, rgba);
}

#[test]
fn image_hash_depends_on_dimensions_and_pixels() {
    let a = image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1);
    let b = image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 1, 2);
    let c = image_hash(&[8, 7, 6, 5, 4, 3, 2, 1], 2, 1);
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_eq!(a, image_hash(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1));
}

fn hdrop(paths: &[&str], wide: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&(if wide { 1i32 } else { 0i32 }).to_le_bytes());
    for p in paths {
        if wide {
            for u in p.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            out.extend_from_slice(p.as_bytes());
            out.push(0);
        }
    }
    if wide {
        out.extend_from_slice(&0u16.to_le_bytes());
    } else {
        out.push(0);
    }
    out
}

/// 手工给 ANSI（`fWide=0`）路径的原始字节：测试按系统代码页解码，不假定本机是哪个 ACP。
fn hdrop_raw_ansi(paths: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    for p in paths {
        out.extend_from_slice(p);
        out.push(0);
    }
    out.push(0);
    out
}

/// ANSI `CF_HDROP` 的非 ASCII 路径必须按系统 ANSI 代码页解码；
/// 旧实现按 UTF-8 解，中文 Windows（CP936）下 GBK 字节全变成 U+FFFD。
#[cfg(windows)]
#[test]
fn parse_hdrop_decodes_ansi_paths_with_the_system_code_page() {
    use windows::Win32::Globalization::{
        MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
    };
    // GBK 的「报表」：在 CP936 上是合法 ANSI 路径，但不是合法 UTF-8。
    let raw: &[u8] = b"C:\\\xB1\xA8\xB1\xED.xlsx";
    let expected = unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let need = MultiByteToWideChar(CP_ACP, flags, raw, None);
        assert!(need > 0, "系统代码页应能解这段 ANSI 字节");
        let mut buf = vec![0u16; need as usize];
        let got = MultiByteToWideChar(CP_ACP, flags, raw, Some(&mut buf));
        buf.truncate(got as usize);
        String::from_utf16_lossy(&buf)
    };
    let parsed = parse_hdrop(&hdrop_raw_ansi(&[raw]));
    assert_eq!(parsed, vec![expected.clone()]);
    if !expected.contains('\u{FFFD}') {
        assert!(
            !parsed[0].contains('\u{FFFD}'),
            "ANSI 路径被当成 UTF-8 解出替换符：{:?}",
            parsed
        );
        assert_ne!(
            parsed[0],
            String::from_utf8_lossy(raw).to_string(),
            "ANSI 分支仍走 UTF-8 有损解码"
        );
    }
}

#[test]
fn parse_hdrop_reads_wide_and_ansi_lists() {
    assert_eq!(
        parse_hdrop(&hdrop(&["C:\\a.txt", "D:\\b.txt"], true)),
        vec!["C:\\a.txt".to_string(), "D:\\b.txt".to_string()]
    );
    assert_eq!(
        parse_hdrop(&hdrop(&["C:\\a.txt"], false)),
        vec!["C:\\a.txt".to_string()]
    );
    assert!(parse_hdrop(&[]).is_empty());
    assert!(parse_hdrop(&[0u8; 8]).is_empty());
}

#[test]
fn files_verdict_dedups_and_enforces_limits() {
    let got = files_verdict(
        &[
            "C:\\a.txt".to_string(),
            "c:\\A.TXT".to_string(),
            "  ".to_string(),
            "D:\\b.txt".to_string(),
        ],
        MAX_FILES_PER_ITEM,
    );
    assert_eq!(
        got,
        FilesVerdict::Ok(vec!["C:\\a.txt".to_string(), "D:\\b.txt".to_string()]),
        "空串与非 Windows 大小写不敏感的重复项都该去掉"
    );
    assert_eq!(files_verdict(&[], MAX_FILES_PER_ITEM), FilesVerdict::Empty);
    assert_eq!(
        files_verdict(&["a".into(), "b".into()], 1),
        FilesVerdict::TooMany
    );

    // 超长路径不能静默丢掉：混在正常路径里要整条拒绝，全部超限也不能折成 Empty。
    let prefix = "C:\\";
    let at_limit = format!("{prefix}{}", "a".repeat(MAX_FILE_PATH_CHARS - prefix.len()));
    assert_eq!(at_limit.chars().count(), MAX_FILE_PATH_CHARS);
    assert!(
        matches!(
            files_verdict(&[at_limit], MAX_FILES_PER_ITEM),
            FilesVerdict::Ok(v) if v.len() == 1
        ),
        "恰好到上限的路径仍应正常收录"
    );
    let too_long = format!(
        "{prefix}{}",
        "a".repeat(MAX_FILE_PATH_CHARS + 1 - prefix.len())
    );
    assert_eq!(too_long.chars().count(), MAX_FILE_PATH_CHARS + 1);
    assert_eq!(
        files_verdict(&[too_long.clone(), "D:\\b.txt".into()], MAX_FILES_PER_ITEM),
        FilesVerdict::TooLong,
        "混着超长路径时不能把它悄悄删掉、只留下其它文件"
    );
    assert_eq!(
        files_verdict(&[too_long], MAX_FILES_PER_ITEM),
        FilesVerdict::TooLong,
        "全部超限时不能变成 Empty 被静默跳过"
    );
}

#[test]
fn files_label_names_three_and_elides_the_rest() {
    let two = files_label(&["C:\\a.png".into(), "D:\\b.txt".into()]);
    assert_eq!(two, "2 个文件：a.png, b.txt");
    let four = files_label(&[
        "C:\\a.png".into(),
        "D:\\b.txt".into(),
        "E:\\c.pdf".into(),
        "F:\\d.doc".into(),
    ]);
    assert_eq!(four, "4 个文件：a.png, b.txt, c.pdf …");
}

#[test]
fn image_rows_store_thumb_and_delete_removes_files() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_img");
    init_db().unwrap();

    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let stored = store_image(&rgba, 2, 2).unwrap();
    assert!(stored.png_path.exists(), "原图应落盘");
    let thumb = stored.thumb_path.clone().expect("缩略图应生成");
    assert!(thumb.exists());

    let IngestOutcome::Stored { id, dedup } = ingest_image(&stored, "paint.exe", now_ms()).unwrap()
    else {
        panic!("图片应当入库");
    };
    assert!(!dedup);
    let item = get(id).unwrap().unwrap();
    assert_eq!(item.kind, ClipKind::Image);
    assert_eq!((item.width, item.height), (2, 2));
    assert_eq!(item.content, "图片 2 × 2");
    assert_eq!(item.byte_len, stored.png_bytes as i64);

    // 同一张图再入库：只置顶不新增。
    let again = ingest_image(&stored, "paint.exe", now_ms() + 1).unwrap();
    assert!(matches!(again, IngestOutcome::Stored { dedup: true, .. }));

    delete(id).unwrap();
    assert!(!stored.png_path.exists(), "删行时原图应一起删掉");
    assert!(!thumb.exists(), "删行时缩略图应一起删掉");
}

/// 同一张图再次复制走去重分支时，旧行如果缺缩略图、或图片路径还指着旧数据根，
/// 新一次的落盘结果必须把这两个字段补回来；只更新时间/来源会让新缩略图变成孤儿，
/// 行里永远看不到缩略图（或继续指向已经不存在的旧图）。
#[test]
fn dedup_image_ingest_repairs_missing_thumb_and_stale_image_path() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_img_dedup_repair");
    init_db().unwrap();

    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let stored = store_image(&rgba, 2, 2).unwrap();
    let thumb = stored.thumb_path.clone().expect("缩略图应生成");
    let old_path = _dir
        .path()
        .join("old-root")
        .join("clipboard")
        .join("images")
        .join(format!("{}.png", stored.hash));
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO clipboard_items(content, hash, source_app, copied_at, pinned, \
             byte_len, kind, image_path, thumb_path, file_paths, width, height) \
             VALUES ('图片 2 × 2', ?1, 'paint.exe', ?2, 0, 3, 'image', ?3, '', '', 2, 2)",
            rusqlite::params![
                stored.hash,
                now_ms() - 10_000,
                old_path.to_string_lossy().to_string()
            ],
        )
        .unwrap();
    }

    let IngestOutcome::Stored { id, dedup } = ingest_image(&stored, "paint.exe", now_ms()).unwrap()
    else {
        panic!("同一张图应当走去重入库");
    };
    assert!(dedup, "同 hash 的旧图片行应当命中去做重分支");
    let item = get(id).unwrap().unwrap();
    assert_eq!(
        item.image_path.as_deref(),
        Some(stored.png_path.to_string_lossy().as_ref()),
        "去重入库要把指向旧数据根的图片路径修回当前落盘路径"
    );
    assert_eq!(
        item.thumb_path.as_deref(),
        Some(thumb.to_string_lossy().as_ref()),
        "旧行缩略图为空时，去重入库要把这次生成的缩略图补回行里"
    );
}

/// 同一张图再次复制时 `store_image` 复用已有文件；若旧行随后被删、清理方把文件删掉，
/// 已在队列里的新采集件入库时必须把文件补回来，否则新行指向不存在的图片。
#[test]
fn a_reused_image_is_rewritten_when_the_old_reference_cleanup_removed_it() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_img_reused_race");
    init_db().unwrap();

    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let first = store_image(&rgba, 2, 2).unwrap();
    let IngestOutcome::Stored { id, .. } = ingest_image(&first, "paint.exe", now_ms()).unwrap()
    else {
        panic!("第一张图片应当入库");
    };

    // 监听线程又采到同一张图：文件已存在，复用同一个 hash 路径，尚未入库。
    let reused = store_image(&rgba, 2, 2).unwrap();
    assert_eq!(reused.png_path, first.png_path);
    let thumb = reused.thumb_path.clone().expect("缩略图应生成");

    // 在它轮到入库之前，用户删掉了旧的那一条：清理方查不到引用，把文件删了。
    delete(id).unwrap();
    assert!(!reused.png_path.exists());
    assert!(!thumb.exists());

    let IngestOutcome::Stored { id: new_id, .. } =
        ingest_image(&reused, "paint.exe", now_ms() + 1).unwrap()
    else {
        panic!("新采集的同一张图应当入库");
    };
    assert!(
        reused.png_path.exists() && thumb.exists(),
        "入库前要把被旧行清理删掉的原图与缩略图补回来"
    );
    let item = get(new_id).unwrap().unwrap();
    let expected = reused.png_path.to_string_lossy().to_string();
    assert_eq!(item.image_path.as_deref(), Some(expected.as_str()));
    assert!(std::path::Path::new(item.image_path.as_deref().unwrap()).is_file());
}

#[test]
fn orphan_sweep_keeps_images_when_the_reference_list_cannot_be_read() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_sweep_unreadable");
    init_db().unwrap();

    let dir = images_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("still-referenced.png");
    std::fs::write(&path, b"png").unwrap();
    // 十分钟内的文件本来就不会被清；把时间推到一小时前才能触发这条路径。
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();

    // 让引用清单一问就失败：读不出来 ≠ 没有引用。
    let conn = open().unwrap();
    conn.execute("DROP TABLE clipboard_items", []).unwrap();
    sweep_orphan_images(&conn);

    assert!(
        path.exists(),
        "引用表读不出来时，不许把仍可能被引用的图片当孤儿删掉"
    );
}

/// 文件修改时间落在未来（系统时钟被回拨）不是「过期」：它可能刚写了几秒，
/// 与截图清理同一口径按新文件保留，不能被当成了十分钟前的孤儿删掉。
#[test]
fn orphan_sweep_keeps_images_with_a_future_modified_time() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_sweep_future_mtime");
    init_db().unwrap();

    let dir = images_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("just-written.png");
    std::fs::write(&path, b"png").unwrap();
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(future)
        .unwrap();

    let conn = open().unwrap();
    sweep_orphan_images(&conn);

    assert!(
        path.exists(),
        "修改时间在未来的文件要按刚写入保护，不能因 elapsed() 报错就被当过期删掉"
    );
}

/// 图片解码/落盘可能很慢，而复制时刻一旦等到发送前才取，比它晚复制的文本先入队后，
/// 慢图片反而会带着更晚的时间戳排到前面。复制时刻必须在读剪贴板之前先固定下来。
#[test]
fn capture_timestamp_is_taken_before_decode_and_store() {
    let src = include_str!("win.rs").replace("\r\n", "\n");
    let body_start = src
        .find("fn capture_opened(")
        .expect("win.rs 里找不到 capture_opened");
    let body = &src[body_start..];
    let end = body.find("\n}\n").expect("capture_opened 函数体切不出来");
    let body = &body[..end];
    let stamp = body
        .find("let captured_at_ms = now_ms();")
        .expect("capture_opened 没有在读剪贴板前取复制时刻");
    let read = body
        .find("let read = unsafe { read_locked() };")
        .expect("capture_opened 里找不到 read_locked");
    assert!(
        stamp < read,
        "复制时刻必须在读锁/解码之前取，不能在读完之后才用 now_ms() 补记"
    );
    assert_eq!(
        body.matches("copied_at_ms: captured_at_ms").count(),
        3,
        "文本/图片/文件三路都要用同一个读前时刻"
    );
    assert!(
        !body.contains("copied_at_ms: now_ms()"),
        "发送时不能再重新取 now_ms()：慢图片会盖过期间复制的更新条目"
    );
}

/// 数据目录换过之后，行里的旧绝对路径要按 hash 改到当前目录，否则先清扫会把新根下
/// 这些图片删掉（改前：路径原样保留，且文件被当孤儿删除）。
#[test]
fn stale_image_paths_are_repaired_before_the_sweep() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_img_repair");
    init_db().unwrap();

    let hash = "a".repeat(64);
    let dir = images_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{hash}.png"));
    std::fs::write(&path, b"png").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let stale = _dir
        .path()
        .join("old-root")
        .join("clipboard")
        .join("images")
        .join(format!("{hash}.png"))
        .to_string_lossy()
        .to_string();
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO clipboard_items(content, hash, source_app, copied_at, pinned, \
             byte_len, kind, image_path, thumb_path, file_paths, width, height) \
             VALUES ('图片 2 × 2', ?1, 'paint.exe', ?2, 0, 3, 'image', ?3, '', '', 2, 2)",
            rusqlite::params![hash, now_ms(), stale],
        )
        .unwrap();
    }

    init_db().unwrap();

    let stored: String = open()
        .unwrap()
        .query_row(
            "SELECT image_path FROM clipboard_items WHERE hash=?1",
            [&hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored,
        path.to_string_lossy(),
        "陈旧绝对路径应按 hash 改到当前数据目录"
    );
    assert!(path.exists(), "路径修好之后，清扫不许再把这张图当孤儿删掉");
}

#[test]
fn files_row_shows_label_and_copy_round_trips_paths() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_files");
    init_db().unwrap();
    let IngestOutcome::Stored { id, .. } = ingest_files(
        &["C:\\gone-a.txt".into(), "C:\\gone-b.txt".into()],
        "explorer.exe",
        now_ms(),
    )
    .unwrap() else {
        panic!("文件条目应当入库");
    };
    let item = get(id).unwrap().unwrap();
    assert_eq!(item.kind, ClipKind::File);
    assert_eq!(item.file_paths.len(), 2);
    assert_eq!(item.content, "2 个文件：gone-a.txt, gone-b.txt");
    // 两个路径都不存在：复制应退成文本（这里只验证退路被选中，不碰真实剪贴板）。
    let split = split_paths(&item.file_paths);
    assert!(split.alive.is_empty());
    assert_eq!(split.absent.len(), 2, "确认没有的只有这两条");
    assert!(split.unreadable.is_empty(), "C:\\ 下不存在 ≠ 问不出来");

    let too_long = format!("C:\\{}", "a".repeat(MAX_FILE_PATH_CHARS));
    assert_eq!(
        ingest_files(&[too_long], "explorer.exe", now_ms()).unwrap(),
        IngestOutcome::Skipped(SkipReason::TooLarge),
        "直接入库时超长路径也不许退成 Empty 静默跳过"
    );
}

/// 三态判据：`Ok` 是在、`NotFound` 是确认没有、其余错误是「问不出来」。
///
/// 这条钉的是本仓那一族缺陷的根：`Path::exists()` 把后两种合成一种。
#[test]
fn a_stat_failure_is_not_reported_as_a_vanished_file() {
    let present = std::fs::metadata(std::env::current_exe().unwrap());
    assert_eq!(classify_path(present), PathState::Alive);
    assert_eq!(
        classify_path(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
        PathState::Absent
    );
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::Other,
    ] {
        assert_eq!(
            classify_path(Err(std::io::Error::from(kind))),
            PathState::Unreadable,
            "{kind:?} 不是「没有」：折成 Absent 就是念假话"
        );
    }
}

/// 回执要把「确认没了」与「问不出来」分开说。
#[test]
fn the_file_copy_message_separates_missing_from_unreadable() {
    assert_eq!(file_paste_message(2, 0, 0), "已复制 2 个文件");
    assert_eq!(
        file_paste_message(0, 2, 0),
        "2 个文件已不存在，已把路径作为文本复制"
    );
    let unreadable_only = file_paste_message(0, 0, 2);
    assert!(unreadable_only.contains("问不出来"), "{unreadable_only}");
    assert!(
        !unreadable_only.contains("不存在"),
        "问不出来不许念成不存在: {unreadable_only}"
    );
    let mixed = file_paste_message(0, 1, 2);
    assert!(
        mixed.contains("1 个文件已不存在") && mixed.contains("2 个路径问不出来"),
        "{mixed}"
    );
    let partial = file_paste_message(3, 1, 1);
    assert!(partial.contains("已复制 3 个文件"), "{partial}");
    assert!(
        partial.contains("1 个已不存在") && partial.contains("1 个路径问不出来"),
        "{partial}"
    );
}

#[test]
fn identical_bytes_in_text_and_file_rows_do_not_dedup_across_types() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_kind_dedup");
    init_db().unwrap();

    for paths in [
        vec!["C:\\same.txt".to_string()],
        vec!["D:\\same.txt".to_string(), "E:\\same.png".to_string()],
    ] {
        let json = serde_json::to_string(&paths).unwrap();
        let IngestOutcome::Stored {
            id: file_id,
            dedup: file_dedup,
        } = ingest_files(&paths, "explorer.exe", now_ms()).unwrap()
        else {
            panic!("文件件应入库");
        };
        let IngestOutcome::Stored {
            id: text_id,
            dedup: text_dedup,
        } = ingest(&json, "notepad.exe", now_ms()).unwrap()
        else {
            panic!("同字节的文本件也应入库");
        };
        assert!(!file_dedup && !text_dedup, "跨类型不能去重");
        assert_ne!(file_id, text_id, "文本与文件必须是两行");
        assert_eq!(get(file_id).unwrap().unwrap().kind, ClipKind::File);
        assert_eq!(get(text_id).unwrap().unwrap().kind, ClipKind::Text);
        assert!(matches!(
            ingest_files(&paths, "explorer.exe", now_ms()).unwrap(),
            IngestOutcome::Stored { id, dedup: true } if id == file_id
        ));
        assert!(matches!(
            ingest(&json, "notepad.exe", now_ms()).unwrap(),
            IngestOutcome::Stored { id, dedup: true } if id == text_id
        ));
    }
}

/// 空路径清单只可能来自坏记录：不许写一段空文本进剪贴板，还回一句「已把路径作为文本复制」。
/// 这条分支在碰剪贴板之前就返回，所以用例不需要真的打开剪贴板。
#[test]
fn a_file_row_without_paths_fails_instead_of_claiming_an_empty_copy() {
    let e = copy_parts(ClipKind::File, "0 个文件", None, &[])
        .expect_err("没有路径的文件记录不能算复制成功");
    assert!(e.contains("路径"), "要说清缺的是路径: {e}");
    assert!(
        !e.contains("已把路径作为文本复制"),
        "不能替一次空写入念成功: {e}"
    );
}

#[test]
fn trim_deletes_files_of_rows_it_drops() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_trim_img");
    init_db().unwrap();
    crate::config::instance()
        .set("clipboard", "max_items", "1")
        .unwrap();

    let older = store_image(&[255, 0, 0, 255], 1, 1).unwrap();
    let IngestOutcome::Stored { id: old_id, .. } =
        ingest_image(&older, "paint.exe", now_ms() - 10_000).unwrap()
    else {
        panic!("第一张应当入库");
    };
    assert!(older.png_path.exists());

    // 第二条入库时 trim 只留一条：旧的那一行与它的文件都该消失。
    let newer = store_image(&[0, 255, 0, 255], 1, 1).unwrap();
    ingest_image(&newer, "paint.exe", now_ms()).unwrap();
    assert!(get(old_id).unwrap().is_none(), "超出条数的那一行应被裁掉");
    assert!(!older.png_path.exists(), "被裁掉那一行的原图应一起删掉");
    if let Some(thumb) = &older.thumb_path {
        assert!(!thumb.exists(), "被裁掉那一行的缩略图应一起删掉");
    }
    assert!(newer.png_path.exists(), "留下的那一行不该被误删");

    crate::config::instance()
        .set("clipboard", "max_items", "500")
        .unwrap();
}

/// 条目已提交之后裁剪失败，不许把这次收录说成「入库失败」。
///
/// 裁剪只是"按预算瘦身"；它失败（库被写锁、磁盘出错）时用户复制的东西其实已经
/// 在历史里，面板却会念「剪贴板入库失败」。夹具用一条拒删触发器把 DELETE 按住，
/// 让失败发生在提交之后——正是生产里那句假话的现场。
#[test]
fn a_failed_trim_does_not_turn_a_stored_item_into_an_ingest_failure() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_trim_fail_notice");
    init_db().unwrap();
    let cfg = crate::config::instance();
    cfg.set("clipboard", "max_items", "1").unwrap();

    let IngestOutcome::Stored { id: first_id, .. } =
        ingest("第一条", "explorer.exe", now_ms()).unwrap()
    else {
        panic!("第一条应当入库");
    };
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER refuse_trim BEFORE DELETE ON clipboard_items
             BEGIN SELECT RAISE(ABORT, 'trim blocked'); END;",
        )
        .unwrap();
    }

    let second = ingest("第二条", "explorer.exe", now_ms() + 1);
    assert!(
        matches!(second, Ok(IngestOutcome::Stored { .. })),
        "条目已经落库，裁剪失败不能反过来说入库失败: {second:?}"
    );
    assert!(
        get(first_id).unwrap().is_some(),
        "裁剪失败时旧条目当然还在（这是超预算，不是丢数据）"
    );

    {
        let conn = open().unwrap();
        conn.execute_batch("DROP TRIGGER refuse_trim;").unwrap();
    }
    cfg.set("clipboard", "max_items", "500").unwrap();
}

/// 统计那三句里「近一年复制」的口径：`clipboard_daily` 台账只保留一年，不许写成
/// 「累计」。台账一直涨不会有人清理，但一年前的计数确实被 `trim` 删掉 —— 屏上若
/// 念「累计」，用满一年后那个数就会停涨甚至变小。
#[test]
fn the_total_copies_line_names_the_one_year_ledger_not_a_lifetime_total() {
    assert_eq!(TOTAL_COPIES_LABEL, "近一年复制");
    assert!(!TOTAL_COPIES_LABEL.contains("累计"));

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_ledger_year");
    init_db().unwrap();
    let old = now_ms() - 400 * 86_400_000;
    ingest("四百天前的一次复制", "explorer.exe", old).unwrap();
    assert_eq!(
        stats(7).unwrap().total_copies,
        0,
        "台账只保留一年：那句若写「累计」，这里就是它说的谎"
    );
}

/// clipboard_daily 没有非负约束：手改/坏导入留下的负数行不能抵小今日/窗口/近一年统计，
/// 也不能自己占住来源榜（与 app_usage、device_counts 的钳零口径一致）。
#[test]
fn negative_ledger_rows_do_not_cancel_valid_copy_counts() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_negative_ledger");
    init_db().unwrap();
    ingest("今天的一次复制", "explorer.exe", now_ms()).unwrap();
    let today = chrono::Local::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    {
        let conn = open().unwrap();
        conn.execute(
            "INSERT INTO clipboard_daily(day, source_app, count) VALUES (?1, 'good.exe', 3)",
            [&today],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO clipboard_daily(day, source_app, count) VALUES (?1, 'bad.exe', -9)",
            [&today],
        )
        .unwrap();
    }
    let s = stats(7).unwrap();
    assert_eq!(s.today, 4, "今日 = 1 + 3，负数行按 0: {s:?}");
    assert_eq!(s.window_count, 4);
    assert_eq!(s.total_copies, 4);
    assert_eq!(
        s.per_app,
        vec![("good.exe".to_string(), 3), ("explorer.exe".to_string(), 1)],
        "只有负数行的来源不能进榜，有效来源也不该被抵小"
    );
}

/// 未来日期的台账行（墙钟曾在错误的年份上待过一阵）不许算进任何「最近 N 天」。
///
/// `day >= since` 对未来行永远成立；没有上界时它们会永久撑大窗口，直到那个日期
/// 真的到来——「最近 7 天」变成「最近 7 天 + 明天的错误记录」，来源榜也一样。
#[test]
fn future_dated_ledger_rows_do_not_inflate_the_recent_windows() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_future_ledger");
    init_db().unwrap();
    let now = now_ms();
    ingest("今天的一次复制", "explorer.exe", now).unwrap();
    ingest("未来的一次复制", "paint.exe", now + 400 * 86_400_000).unwrap();

    let s = stats(7).unwrap();
    assert_eq!(s.window_count, 1, "明天以后的计数不属于最近 7 天");
    assert_eq!(s.total_copies, 1, "也不属于近一年");
    assert_eq!(
        s.per_app,
        vec![("explorer.exe".to_string(), 1)],
        "来源（最近 7 天）同样不许把未来那一行算进 paint.exe"
    );
}

#[test]
fn migration_adds_v12_columns_to_old_table() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("clip_migrate");
    {
        let conn = open().unwrap();
        conn.execute_batch(
            "CREATE TABLE clipboard_items (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                content    TEXT    NOT NULL,
                hash       TEXT    NOT NULL,
                source_app TEXT    NOT NULL DEFAULT '',
                copied_at  INTEGER NOT NULL,
                pinned     INTEGER NOT NULL DEFAULT 0,
                byte_len   INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX idx_clip_hash ON clipboard_items(hash);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO clipboard_items(content, hash, source_app, copied_at, pinned, byte_len)
             VALUES ('旧文本', 'h1', '', 1, 0, 9)",
            [],
        )
        .unwrap();
    }
    init_db().unwrap();
    let conn = open().unwrap();
    let old_index: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_clip_hash'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let kind_index: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_clip_hash_kind'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_index, 0, "旧的全局 hash 唯一索引必须撤掉");
    assert_eq!(kind_index, 1, "新索引必须按类型 + hash 唯一");
    conn.execute(
        "INSERT INTO clipboard_items(content, hash, kind, copied_at, byte_len)
         VALUES ('同哈希文件', 'h1', 'file', 2, 1)",
        [],
    )
    .unwrap();
    assert_eq!(get(2).unwrap().unwrap().kind, ClipKind::File);
    let item = get(1).unwrap().unwrap();
    assert_eq!(item.kind, ClipKind::Text);
    assert!(item.image_path.is_none());
    assert!(item.file_paths.is_empty());
    assert_eq!((item.width, item.height), (0, 0));
    // 再跑一遍：补列幂等，不该报 duplicate column。
    init_db().unwrap();
}

/// 「最近 N 天」必须按**日历日**往回数：拿固定 24h 的毫秒去减，跨夏令时会差一天。
///
/// 修前 `stats()` 算的是 `day_key(now_ms - (N-1)*86_400_000)`：在 DST 切换那一周，
/// 7 天窗口会变成 6 个或 8 个日期 —— 而它旁边的注释正写着"与 db::queries 的
/// today-(n-1) 口径对齐"。这条把口径钉在日期上，与机器时区无关。
#[test]
fn the_window_start_counts_calendar_days_not_24h_blocks() {
    let d = |y: i32, m: u32, day: u32| chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap();
    assert_eq!(
        window_since_day(d(2026, 3, 9), 1),
        "2026-03-09",
        "N=1 就是今天"
    );
    assert_eq!(
        window_since_day(d(2026, 3, 9), 7),
        "2026-03-03",
        "含今天共 7 天"
    );
    assert_eq!(window_since_day(d(2026, 1, 1), 7), "2025-12-26", "跨年");
    assert_eq!(window_since_day(d(2028, 3, 1), 2), "2028-02-29", "闰日");
    // 非法天数按 1 天算：不 panic、不越界（调用点已经夹过，这里再钉一层）
    assert_eq!(window_since_day(d(2026, 3, 9), 0), "2026-03-09");
    assert_eq!(window_since_day(d(2026, 3, 9), -5), "2026-03-09");
}

/// 后台重试的预算与判定：3×500 ms 用完才放弃，中途成功/暂停立刻停。
///
/// 这三条钉的是「会不会提示」与「试几次」—— O-3 的产品口径就在这两处：重试成功要补录
/// （不该弹"丢了"），采集被关掉/暂停要安静停下（不该在关掉功能之后还提示）。
#[test]
fn the_clipboard_retry_plan_spends_its_budget_once() {
    let mut waits = Vec::new();
    let (outcome, tries) = run_retry_plan(&mut || CaptureAttempt::Busy, &mut |ms| waits.push(ms));
    assert_eq!(outcome, RetryOutcome::GaveUp);
    assert_eq!(tries, 3, "三次都失败才放弃");
    assert_eq!(waits, CAPTURE_RETRY_DELAYS_MS.to_vec());
    assert!(
        waits.iter().sum::<u64>() <= 1_500,
        "后台重试总预算不许超过 1.5 秒（评审的验收口径）"
    );
}

#[test]
fn a_successful_retry_stops_before_the_rest_of_the_budget() {
    let mut script = [
        CaptureAttempt::Busy,
        CaptureAttempt::Opened,
        CaptureAttempt::Busy,
    ]
    .into_iter();
    let mut waits = 0usize;
    let (outcome, tries) = run_retry_plan(&mut || script.next().unwrap(), &mut |_| waits += 1);
    assert_eq!(outcome, RetryOutcome::Opened, "成功之后不该再报丢");
    assert_eq!(tries, 2);
    assert_eq!(waits, 2, "第二条就拿到了，第三段预算不该再等");
}

#[test]
fn pausing_capture_stops_the_retries_without_a_notice() {
    let mut script = [CaptureAttempt::Busy, CaptureAttempt::Aborted].into_iter();
    let (outcome, tries) = run_retry_plan(&mut || script.next().unwrap(), &mut |_| {});
    assert_eq!(
        outcome,
        RetryOutcome::Aborted,
        "暂停是安静停下，不是「丢了」"
    );
    assert_eq!(tries, 2, "暂停之后不再花剩下的预算");
}

/// 接线守卫：监听线程不许再自己睡满整段重试预算，失败必须入队交给后台。
#[test]
fn the_watcher_no_longer_blocks_its_message_loop_on_the_retry_budget() {
    let src = include_str!("win.rs").replace("\r\n", "\n");
    let at = src.find("fn capture_once()").expect("监听入口不见了");
    let body = &src[at..at + src[at..].find("\n}").expect("capture_once 没收敛")];
    assert!(
        !body.contains("OpenClipboard"),
        "监听线程又自己开剪贴板：失败时会在消息循环里睡完整段预算"
    );
    assert!(body.contains("queue_retry"), "失败那一支没入队");
    assert!(
        src.contains("super::run_retry_plan("),
        "后台重试没走统一步长（3×500 ms），预算会漂"
    );
}
