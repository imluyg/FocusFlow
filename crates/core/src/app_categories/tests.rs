use super::*;

fn setup(name: &str) -> (crate::paths::TestAppDir, std::path::PathBuf) {
    (crate::paths::test_app_dir(name), file_path())
}

fn seed(path: &std::path::Path, json: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, json).unwrap();
}

/// 三类字面量必须与 JSON 文件、屏上标签三处一致（手改文件的人按这里认词）。
#[test]
fn the_three_categories_round_trip_through_their_file_words() {
    for c in Category::ALL {
        assert_eq!(Category::parse(c.as_str()), Some(c));
        assert!(!c.label().is_empty());
    }
    assert_eq!(Category::parse("PRODUCTIVE"), Some(Category::Productive));
    assert_eq!(
        Category::parse("  distracting "),
        Some(Category::Distracting)
    );
    assert_eq!(Category::parse("专注"), None, "文件里只认英文小写词");
    assert_eq!(Category::parse(""), None);
}

/// 设置/取消/清空都落到同一个 JSON 文件，且重读能看到。
#[test]
fn set_clear_and_clear_all_round_trip() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_roundtrip");
    assert!(load().table.is_empty(), "首启没有文件就是空表");
    assert!(load().note.is_none(), "没有文件不是错误");

    assert_eq!(set("code.exe", Category::Productive).unwrap(), 1);
    assert_eq!(set("chrome.exe", Category::Distracting).unwrap(), 2);
    let t = load().table;
    assert_eq!(t.get("code.exe"), Some(Category::Productive));
    assert_eq!(t.get("chrome.exe"), Some(Category::Distracting));
    assert_eq!(t.get("notepad.exe"), None, "没归类就是 None，不许默认中性");

    // 文件里是英文词，直接手改也能读。
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("productive") && text.contains("distracting"),
        "{text}"
    );

    assert!(clear_app("code.exe").unwrap());
    assert_eq!(load().table.get("code.exe"), None);
    assert!(!clear_app("code.exe").unwrap(), "删不存在的条目不算删到");

    assert_eq!(clear_all().unwrap(), 1);
    assert!(load().table.is_empty());
    assert_eq!(clear_all().unwrap(), 0, "已经空了就不再动盘");
}

/// 一个认不出的归类词只丢那一条：手改文件敲错一个词，不该让其余归类一起消失。
#[test]
fn one_unknown_word_does_not_poison_the_whole_file() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_unknown_word");
    seed(
        &path,
        r#"{"code.exe":"productive","bad.exe":"focus","chat.exe":"distracting"}"#,
    );
    let loaded = load();
    assert!(loaded.note.is_none(), "坏一条不是整份损坏");
    assert_eq!(loaded.table.len(), 2);
    assert_eq!(loaded.table.get("code.exe"), Some(Category::Productive));
    assert_eq!(loaded.table.get("chat.exe"), Some(Category::Distracting));
    assert_eq!(loaded.table.get("bad.exe"), None);
}

/// 手改写错的分类词只影响该条：下一次给别的应用归类、取消归类或清空全部时，
/// 不能把这一行从文件里静默删掉（用户还得靠它发现拼写错误）。
#[test]
fn an_unrecognized_category_survives_unrelated_writes() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_unknown_keep");
    seed(
        &path,
        r#"{"code.exe":"productive","bad.exe":"focus","chat.exe":"distracting"}"#,
    );
    set("code.exe", Category::Neutral).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("bad.exe") && text.contains("focus"),
        "一次无关的归类写回把认不出的那一行删掉了: {text}"
    );
    let loaded = load();
    assert_eq!(loaded.table.len(), 2);
    assert!(
        loaded.note.is_none(),
        "坏一条不该报成整份损坏: {:?}",
        loaded.note
    );

    // 明确给这个应用一个归类：覆盖原来的错词，只留一份。
    set("bad.exe", Category::Productive).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("focus"), "明确归类后不该还留着错词: {text}");
    assert_eq!(load().table.get("bad.exe"), Some(Category::Productive));

    // 手改再塞一条错词，clear_app 明确取消它：这一行该被删掉，且算确有删除。
    let inject = |extra: (&str, &str)| {
        let mut raw: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        raw.insert(extra.0.into(), serde_json::json!(extra.1));
        std::fs::write(&path, serde_json::to_string(&raw).unwrap()).unwrap();
    };
    inject(("typo.exe", "focus"));
    assert!(clear_app("typo.exe").unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("typo.exe"),
        "取消归类后不该还留着这一行: {text}"
    );
    // 清空全部会把认不出的原词也一起清掉。
    inject(("typo.exe", "focus"));
    clear_all().unwrap();
    let after: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(after.is_empty(), "清空全部后文件应只剩空表: {after:?}");
}

/// 坏文件原文已成功留档后点「清空全部归类」：文件应换成合法空表，
/// 而不是什么都不写、之后就继续报损坏。
#[test]
fn clear_all_heals_a_corrupt_file_whose_text_was_archived() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_corrupt_clear_all");
    seed(&path, "{not json at all");
    assert!(load().note.is_some());
    assert_eq!(clear_all().unwrap(), 0);
    let after = std::fs::read_to_string(&path).unwrap();
    let parsed: Result<BTreeMap<String, String>, _> = serde_json::from_str(&after);
    assert!(
        parsed.is_ok_and(|m| m.is_empty()),
        "清空全部之后坏文件应被合法空表替换: {after}"
    );
    assert!(
        load().note.is_none(),
        "修好后不该还报文件损坏: {:?}",
        load().note
    );
    assert_eq!(
        std::fs::read_to_string(path.with_extension("json.bad")).unwrap(),
        "{not json at all",
        "原文仍留在 .json.bad 里"
    );
}
/// 损坏的文件：原文另存 `.json.bad`、这一轮空表 + 一条可见提示；下一次写入能从空表开始。
#[test]
fn a_corrupt_file_is_kept_as_bad_and_reported() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_corrupt");
    seed(&path, "{not json at all");
    let loaded = load();
    assert!(loaded.table.is_empty());
    assert!(
        loaded.note.as_deref().is_some_and(|n| n.contains("损坏")),
        "损坏必须在屏上说出来: {:?}",
        loaded.note
    );
    let bad = path.with_extension("json.bad");
    assert_eq!(std::fs::read_to_string(&bad).unwrap(), "{not json at all");
    // 坏文件之后仍能正常归类（语义与别名表一致）。
    assert_eq!(set("code.exe", Category::Neutral).unwrap(), 1);
    assert_eq!(load().table.get("code.exe"), Some(Category::Neutral));
}

/// 手改 JSON 时编辑器加了 UTF-8 BOM 不是损坏：必须照常读出，且下一次写入不能丢别的条目。
#[test]
fn a_utf8_bom_from_manual_editing_is_not_corruption() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_bom");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(br#"{"code.exe":"productive","chat.exe":"distracting"}"#);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let loaded = load();
    assert!(
        loaded.note.is_none(),
        "带 UTF-8 BOM 的合法 JSON 不能被报成损坏: {:?}",
        loaded.note
    );
    assert_eq!(loaded.table.get("code.exe"), Some(Category::Productive));
    assert_eq!(loaded.table.get("chat.exe"), Some(Category::Distracting));

    set("code.exe", Category::Neutral).unwrap();
    let t = load().table;
    assert_eq!(t.get("code.exe"), Some(Category::Neutral));
    assert_eq!(
        t.get("chat.exe"),
        Some(Category::Distracting),
        "一次归类写回不能把同文件里其余条目抹掉"
    );
}

/// 读不出来的文件（这里用"路径是目录"造出来）不许被一次归类写回抹掉。
#[test]
fn an_unreadable_file_refuses_the_write() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_unreadable");
    std::fs::create_dir_all(&path).unwrap();
    let loaded = load();
    assert!(loaded.table.is_empty());
    assert!(loaded.note.is_some(), "读不出来也要有提示");
    let err = set("code.exe", Category::Productive).expect_err("读不出时必须拒绝写回");
    assert!(err.to_string().contains("取消本次改动"), "{err}");
}

/// 空白应用名直接拒绝：它不可能出现在应用排行里，写进去只会是一条永远匹配不上的脏数据。
#[test]
fn blank_app_names_are_refused() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, _path) = setup("appcats_blank");
    assert!(set("   ", Category::Neutral).is_err());
    assert!(clear_app("").is_err());
}

/// 三桶 + 未归类必须正好等于应用总时长；未归类不许折进"中性"。
#[test]
fn the_split_adds_up_and_keeps_unclassified_apart() {
    let mut t = Table::default();
    t.map.insert("code.exe".into(), Category::Productive);
    t.map.insert("chrome.exe".into(), Category::Distracting);
    t.map.insert("slack.exe".into(), Category::Neutral);
    let apps = vec![
        ("code.exe".to_string(), 3600),
        ("chrome.exe".to_string(), 1200),
        ("slack.exe".to_string(), 600),
        ("unknown.exe".to_string(), 300),
        ("zero.exe".to_string(), 0),
    ];
    let s = split(&apps, &t, 3);
    assert_eq!(s.total_secs, 5700, "含未归类");
    assert_eq!(s.by_category, [3600, 600, 1200]);
    assert_eq!(s.unclassified, 300);
    assert!(s.adds_up(), "三类 + 未归类 = 总数");
    assert_eq!(s.top[0], vec![("code.exe".to_string(), 3600)]);
    assert_eq!(s.top_unclassified, vec![("unknown.exe".to_string(), 300)]);
}

/// 同一类里按秒数降序、同秒按名字升序；Top 只留前 N 个。
#[test]
fn the_split_sorts_and_truncates_each_bucket() {
    let mut t = Table::default();
    for app in ["a.exe", "b.exe", "c.exe"] {
        t.map.insert(app.into(), Category::Productive);
    }
    let apps = vec![
        ("b.exe".to_string(), 100),
        ("a.exe".to_string(), 100),
        ("c.exe".to_string(), 900),
    ];
    let s = split(&apps, &t, 2);
    assert_eq!(
        s.top[0],
        vec![("c.exe".to_string(), 900), ("a.exe".to_string(), 100)],
        "秒数降序、同秒名字升序，且只留两个"
    );
    assert_eq!(s.by_category[0], 1100);
}

/// 一个都没归类：三桶全 0、全部进未归类（分析页据此说"尚未分类"）。
#[test]
fn without_any_category_everything_is_unclassified() {
    let apps = vec![("code.exe".to_string(), 60)];
    let s = split(&apps, &Table::default(), 5);
    assert_eq!(s.by_category, [0, 0, 0]);
    assert_eq!(s.unclassified, 60);
    assert_eq!(s.total_secs, 60);
    assert!(s.adds_up());
}

/// 负数时长按 0 计：坏数据不许让两个桶的合计超过总数。
#[test]
fn negative_seconds_do_not_break_the_sum() {
    let mut t = Table::default();
    t.map.insert("bad.exe".into(), Category::Productive);
    let apps = vec![("bad.exe".to_string(), -50), ("x.exe".to_string(), 10)];
    let s = split(&apps, &t, 3);
    assert_eq!(s.total_secs, 10);
    assert_eq!(s.unclassified, 10);
    assert!(s.adds_up());
}

/// 坏文件另存 `.json.bad` 失败时：不许谎称已留档，更不许下一次归类把唯一一份原文覆盖掉。
///
/// 夹具用「同名目录占住 .bad」造出另存必失败：原文件是损坏 JSON，而 `.bad` 写不进去。
/// 旧实现把另存失败只记一条 error 日志，`load()` 仍固定说「已把原文另存为 .bad」；
/// 随后任意一次 `set()` 把坏原文整份原子替换掉 —— 用户再也拿不回可手工修复的原文。
#[test]
fn a_bad_file_that_cannot_be_archived_is_not_overwritten_or_called_saved() {
    let _lock = crate::paths::test_app_dir_lock();
    let (_tmp, path) = setup("appcats_bad_archive_fails");
    let corrupt = "{ broken and not valid json";
    seed(&path, corrupt);
    let bad = path.with_extension("json.bad");
    std::fs::create_dir_all(&bad).unwrap(); // 占住 .bad：std::fs::write 必失败

    let loaded = load();
    assert!(loaded.table.is_empty(), "坏文件仍按空表显示");
    let note = loaded.note.unwrap_or_default();
    assert!(
        note.contains("失败"),
        "另存失败要在提示里说出来，不能只说文件损坏: {note}"
    );
    assert!(
        !note.contains("已把原文另存为"),
        "另存失败时不许谎称已把原文留档: {note}"
    );

    // 三种整表写回都必须拒绝：原文只剩这一份，写回一次就永久丢失。
    let e_set = set("code.exe", Category::Neutral).expect_err("另存失败时 set 不许覆盖原文");
    assert!(
        e_set.to_string().contains("取消本次改动"),
        "错误要说清改动被取消及原因: {e_set}"
    );
    let e_clear = clear_app("code.exe").expect_err("另存失败时 clear_app 不许覆盖原文");
    assert!(e_clear.to_string().contains("取消本次改动"), "{e_clear}");
    let e_all = clear_all().expect_err("另存失败时 clear_all 不许覆盖原文");
    assert!(e_all.to_string().contains("取消本次改动"), "{e_all}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        corrupt,
        "坏文件原文被整表写回抹掉了"
    );

    // 反向腿：让 .bad 可写之后，同一条路要能照旧自愈（原文归档、新归类写回）。
    std::fs::remove_dir(&bad).unwrap();
    let loaded = load();
    assert!(
        loaded
            .note
            .as_deref()
            .is_some_and(|n| n.contains("已把原文另存为")),
        "归档成功后提示要回到已留档口径: {:?}",
        loaded.note
    );
    assert_eq!(std::fs::read_to_string(&bad).unwrap(), corrupt);
    assert_eq!(set("code.exe", Category::Neutral).unwrap(), 1);
    assert_eq!(load().table.get("code.exe"), Some(Category::Neutral));
}
