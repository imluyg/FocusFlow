use super::*;

/// 串行锁 + 隔离目录，`f` 的返回值照旧透出。
///
/// 目录改由 `TestAppDir` 的 Drop 回收：原来收尾那行手写 `remove_dir_all(..).ok()`
/// 在只读连接池还握着句柄时会静默失败，每跑一次就在 %TEMP% 留一份库。
fn with_temp_dir<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir(&format!("alias_{name}"));
    invalidate_cache();
    let out = f();
    invalidate_cache();
    out
}

/// 型号回退被判成"歧义"那一刻要出声 —— 它是这条链路上唯一会让别名**失效**的降级，
/// 而原因躺在用户可以直接手改的文件里两行。
///
/// 精确层的冲突有 warn（`from_map` 里"保留…忽略…"那条），型号层这一半过去是静默的：
/// 同一型号+接口下出现两个**不同**别名，该回退键被标成 `None`，此后换过 USB 口的设备
/// 从此退回自动名。用户看到的症状是"我明明起过名字，怎么不认了"，日志一个字没有；
/// 而跨形态漂移（`#` 三段式与反斜杠那一种）正是手改/半迁移最常见的形状。
///
/// 反向腿钉住两种**不该**喊的：两个别名相同（同型号两台起同一个名字，回退照用），
/// 以及精确层落败的那一条（它压根不参与展示，拿它判歧义会白打掉一个好端端的回退）。
#[test]
fn a_model_fallback_lost_to_ambiguity_says_so() {
    // 一个既不在这两条精确键里、又同型号同接口的新实例路径：只有回退能认它。
    let fresh = r"HID\VID_24AE&PID_1464&MI_00\x&y&z";
    let shape_a = r"HID#VID_24AE&PID_1464&MI_00#7&1a2b&0&0000";
    let shape_b = r"HID\VID_24AE&PID_1464&MI_00\a&b&c";

    let mut map = BTreeMap::new();
    map.insert(shape_a.to_string(), "办公鼠标".to_string());
    map.insert(shape_b.to_string(), "家里鼠标".to_string());
    let (table, logs) = crate::logger::capture_logs(|| AliasTable::from_map(&map));

    assert!(
        table.resolve(fresh).is_none(),
        "夹具前提：这一型号已经判歧义，回退不该再给出名字"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("歧义") && l.contains("24AE")),
        "回退被打掉必须点名是哪个型号键，否则这一刻只有用户在猜，实得日志：{logs:?}"
    );

    // 反向腿①：两条别名一模一样 ⇒ 回退照用，且不许喊。
    let mut same = BTreeMap::new();
    same.insert(shape_a.to_string(), "办公鼠标".to_string());
    same.insert(shape_b.to_string(), "办公鼠标".to_string());
    let (table, logs) = crate::logger::capture_logs(|| AliasTable::from_map(&same));
    assert_eq!(
        table.resolve(fresh),
        Some("办公鼠标"),
        "同型号同接口起同一个名字，正是回退该顶上的场合"
    );
    assert!(
        !logs.iter().any(|l| l.contains("歧义")),
        "没有分歧就不许报歧义，实得日志：{logs:?}"
    );

    // 反向腿②：精确层落败的那一条不参与展示，不该被拉来判歧义（原有口径，别弱化）。
    let mut loser = BTreeMap::new();
    loser.insert(shape_a.to_string(), "办公鼠标".to_string());
    loser.insert(
        r"HID#VID_24AE&PID_1464&MI_00#7&1a2b&0&0001".to_string(),
        "别的名字".to_string(),
    );
    let (table, _logs) = crate::logger::capture_logs(|| AliasTable::from_map(&loser));
    assert_eq!(
        table.resolve(fresh),
        Some("办公鼠标"),
        "同一个身份键的另一种写法被忽略之后，剩下那条仍然要能用回退顶上"
    );
}

/// 三态换算表钉死：只有 `NotFound` 算"确认没有"，其余一律是"问不出"。
#[test]
fn the_stamp_classification_is_a_closed_table() {
    let t = std::time::UNIX_EPOCH;
    assert_eq!(classify_stamp(Ok(t)), Stamp::Known(t));
    assert_eq!(
        classify_stamp(Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "没有",
        ))),
        Stamp::Absent,
        "确认没有才是 Absent"
    );
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::Other,
        std::io::ErrorKind::ConnectionRefused,
    ] {
        assert_eq!(
            classify_stamp(Err(std::io::Error::new(kind, "问不出"))),
            Stamp::Unknown,
            "{kind:?} 这类失败不许被读成「这个文件没有」"
        );
    }
    // 本机实测：Windows 那两个真会撞上的码 —— 32「文件被另一个进程占用」(杀软/同步盘握着)
    // 与 5「拒绝访问」—— 都不落在 `NotFound`，所以都归"问不出"，而不是"没有这个文件"。
    for raw in [32, 5] {
        let e = std::io::Error::from_raw_os_error(raw);
        assert!(
            !crate::data_location::is_confirmed_absent(&e),
            "os error {raw} 该是「问不出」，实得 kind={:?}",
            e.kind()
        );
        assert_eq!(
            classify_stamp(Err(std::io::Error::from_raw_os_error(raw))),
            Stamp::Unknown,
            "os error {raw} 要落进 Unknown 那一格"
        );
    }
    assert!(
        !stamp_is_comparable(&Stamp::Unknown),
        "问不出不能拿来声称没变化"
    );
    assert!(stamp_is_comparable(&Stamp::Absent));
    assert!(stamp_is_comparable(&Stamp::Known(t)));
}

/// 「这一刻问不出时间」永远不算命中 —— 旧写法的两份 `None` 相等就是在这里翻的车。
#[test]
fn an_unanswerable_mtime_never_counts_as_unchanged() {
    with_temp_dir("stamp", || {
        let path = alias_path();
        let mut map = BTreeMap::new();
        map.insert(
            "HID#VID_1111&PID_2222".to_string(),
            "缓存里的名字".to_string(),
        );
        let table = AliasTable::from_map(&map);
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);

        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Stamp::Known(t), table.clone(), path.clone()));
        assert!(
            cached_table(&path, Stamp::Known(t)).is_some(),
            "时间没变该命中（这是缓存的本分）"
        );
        assert!(
            cached_table(&path, Stamp::Known(t + std::time::Duration::from_secs(1))).is_none(),
            "时间变了该重读"
        );
        assert!(
            cached_table(&path, Stamp::Absent).is_none(),
            "文件不见了该重读"
        );
        assert!(
            cached_table(&path, Stamp::Unknown).is_none(),
            "问不出时间时不许拿旧表当「没变化」"
        );

        // 缓存本身是"问不出"那一拍存进去的（旧写法的 `None`）：此后每次都问不出，也不许命中
        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Stamp::Unknown, table.clone(), path.clone()));
        assert!(
            cached_table(&path, Stamp::Unknown).is_none(),
            "两份「问不出」相等不等于文件没变"
        );
    });
}

/// 首启时还没有别名文件，之后**外部**写进去的别名（手改、从备份恢复）不该等重启。
///
/// 旧写法：首启 `file_mtime` 交回 `None`，把空表连同 `None` 存进缓存；此后只要 stat
/// 一直问不出（网络盘/同步盘占位），两份 `None` 相等 ⇒ 永远命中那份空表，
/// 界面上一直是"这个用户没有任何别名"。
#[test]
fn an_external_write_after_an_absent_start_is_picked_up() {
    with_temp_dir("external", || {
        let key = "HID#VID_3344&PID_5566&MI_00#7&2";
        assert!(table().is_empty(), "夹具前提：还没有别名");
        assert!(!alias_path().exists(), "夹具前提：这个文件确实不存在");

        // 不经 `set()` 写入 ⇒ 不会顺手清缓存，这正是"从备份恢复/记事本手改"的形状
        std::fs::create_dir_all(alias_path().parent().unwrap()).unwrap();
        std::fs::write(alias_path(), format!("{{\"{key}\":\"外部起的名字\"}}")).unwrap();

        assert_eq!(
            table().exact_alias(key),
            Some("外部起的名字"),
            "文件一出现（时间问得到）就必须重读，而不是等重启"
        );
    });
}

/// 接线判据：时间问不出的那一拍不许落缓存。
///
/// 纯函数各自都对，但把 `Unknown` 存进缓存就等于把"两份 None 相等"这个坑重新挖回来，
/// 而这条只有钉调用点才看得见。
#[test]
fn the_unanswerable_stamp_is_never_cached() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("pub fn table(")
        .expect("table() 找不到了（判据要跟着改）");
    let raw = &prod[at..at + prod[at..].find("\n}").expect("函数体切不出来")];
    let body: String = raw
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        body.matches("*cache = Some(").count(),
        1,
        "写缓存只该有一处"
    );
    assert!(
        body.contains("if stamp_is_comparable(&stamp) {"),
        "写缓存要被「这一问问不问得出」挡住"
    );
    assert!(
        body.contains("cached_table(&path, stamp_of(&path))")
            && body.contains("cached_table(&path, stamp)"),
        "两次命中判断都得走那把三态尺子"
    );
    assert!(!body.contains("file_mtime"), "旧的 Option 尺子不许回来");
}

/// 设置 → 精确命中 → 删除 → 落回自动名。
#[test]
fn set_resolve_clear_roundtrip() {
    with_temp_dir("rt", || {
        let key = "HID#VID_24AE&PID_1464&MI_00#7&1f126e19&0&0000";
        assert!(table().is_empty());
        assert!(table().resolve(key).is_none());

        set(key, "新鼠标").unwrap();
        assert_eq!(table().resolve(key), Some("新鼠标"));
        assert_eq!(table().exact_alias(key), Some("新鼠标"));
        // 文件确实落盘且可读
        let text = std::fs::read_to_string(alias_path()).unwrap();
        assert!(text.contains("新鼠标"), "别名应写入 JSON: {text}");

        clear(key).unwrap();
        assert!(table().resolve(key).is_none());
    });
}

/// 重载（读文件 + 写缓存）必须在写锁之内，且锁要在两者之前拿到。
///
/// 竞态窗口没法在用例里确定性复现（要读侧正好落在"文件读完、缓存未存"、
/// 而写侧已经 rename 并清掉缓存的那一瞬，还得新旧 mtime 相同），所以钉顺序：
/// 锁一旦被挪到读文件之后，这份旧表就可能带着旧 mtime 存回缓存，之后一直命中。
#[test]
fn table_reload_is_serialized_with_writers() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod.find("pub fn table(").expect("table 不见了");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n}\n").expect("函数体切不出来")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let lock_at = code.find("WRITE_LOCK.lock()").expect("重载没有拿写锁");
    let read_at = code.find("try_read_map").expect("没有读文件");
    let store_at = code.find("*cache = Some").expect("没有写缓存");
    assert!(
        lock_at < read_at,
        "读文件必须发生在拿到写锁之后，否则可能把写侧刚作废的旧表存回缓存"
    );
    assert!(
        lock_at < store_at,
        "写缓存必须发生在拿到写锁之后，否则旧表会带着旧 mtime 留在缓存里"
    );
    assert_eq!(
        code.matches("WRITE_LOCK.lock()").count(),
        1,
        "table() 只该在重载这一处拿写锁"
    );
}

/// 型号回退：实例路径变了（换 USB 口），同型号的别名仍生效。
#[test]
fn model_fallback_matches_replugged_port() {
    with_temp_dir("model", || {
        let old_key = "HID#VID_046D&PID_C52B&MI_00#7&OLDPORT&0&0000";
        let new_key = "HID#VID_046D&PID_C52B&MI_00#7&NEWPORT&0&0000";
        set(old_key, "新鼠标").unwrap();
        assert_eq!(table().resolve(old_key), Some("新鼠标"));
        assert_eq!(
            table().resolve(new_key),
            Some("新鼠标"),
            "同型号换端口后别名应命中"
        );
        // 换口后的路径与旧路径是**同一台设备**（同一身份段），所以在 new_key 上
        // 再起名就是改这台设备的名字，不是"另开一条精确别名压过回退"。
        // B14-2 之前这两条是两个键、可以并存两个名字；现在文件里只该留一条。
        set(new_key, "第二只 G304").unwrap();
        assert_eq!(table().resolve(new_key), Some("第二只 G304"));
        assert_eq!(
            table().resolve(old_key),
            Some("第二只 G304"),
            "同一台设备只有一个名字"
        );
        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        assert_eq!(after.len(), 1, "两种键形态该收拢成一条: {text}");
        assert!(
            after.contains_key("VID_046D&PID_C52B&MI_00"),
            "留下的那条必须是身份键: {text}"
        );
    });
}

/// 二合一接收器：同一型号的键盘面与鼠标面不共用一个型号回退键。
///
/// 旧实现的回退键只有 `VID/PID`，所以给键盘面起名"办公键盘"之后，鼠标面换
/// 一个 USB 口（精确匹配落空 → 走到回退）就顶着同一个名字显示。
#[test]
fn composite_device_interfaces_do_not_share_the_model_key() {
    with_temp_dir("composite", || {
        let kb = "HID#VID_24AE&PID_1464&MI_00#7&1111&0&0000";
        let mouse = "HID#VID_24AE&PID_1464&MI_01#7&2222&0&0001";
        set(kb, "办公键盘").unwrap();
        assert_eq!(table().resolve(kb), Some("办公键盘"));
        let mouse_replugged = "HID#VID_24AE&PID_1464&MI_01#7&9999&0&0001";
        assert_eq!(
            table().resolve(mouse_replugged),
            None,
            "另一个接口的设备不该被型号回退带进键盘的名字"
        );
        // 同接口换端口照常回退命中（这才是型号回退存在的理由）
        assert_eq!(
            table().resolve("HID#VID_24AE&PID_1464&MI_00#7&8888&0&0000"),
            Some("办公键盘"),
            "同一接口换端口仍应回退命中"
        );
        // 鼠标面自己起了名字之后，两面各自独立
        set(mouse, "游戏鼠标").unwrap();
        assert_eq!(table().resolve(mouse_replugged), Some("游戏鼠标"));
        assert_eq!(table().resolve(kb), Some("办公键盘"));
    });
}

/// 蓝牙 HID 用 `&Colxx` 分集合，与 USB 的 `&MI_xx` 同等对待。
#[test]
fn bluetooth_collection_tags_split_the_model_key() {
    with_temp_dir("btcol", || {
        let c1 = r"HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&0107d7_PID&efff_REV&0120_d46d51083b12&Col01#9&aaaa&0&0001";
        assert_eq!(interface_tag(c1).as_deref(), Some("COL01"));
        assert_eq!(interface_tag("HID#VID_1234&PID_5678#x"), None);
        set(c1, "键盘集合").unwrap();
        let c2 = c1.replace("&Col01", "&Col02");
        assert_eq!(table().resolve(c1), Some("键盘集合"));
        assert_eq!(table().resolve(&c2), None, "另一个集合不该命中");
    });
}

/// 同型号多个不同别名 → 视为歧义，不参与型号回退（避免张冠李戴）。
///
/// 三个键必须是**三台不同设备**才谈得上歧义：B14-2 之后 `#A/#B/#C` 那种
/// 「同身份换个实例号」已经被有意并成一台（见 `hardware_identity_key` 的硬取舍），
/// 拿它们造歧义造不出来 —— 三次 `set` 落在同一个身份键上，最后一次说话。
/// 这里用两个真会分身的身份形态：一个带 `&MI_00`、一个在同型号上再挂个 `&Col01`，
/// 两者的型号回退键都是 `046D/C52B#MI_00`（`interface_tag` 先认 `&MI_`）。
#[test]
fn ambiguous_model_aliases_do_not_fallback() {
    with_temp_dir("ambiguous", || {
        let a = "VID_046D&PID_C52B&MI_00";
        let b = "VID_046D&PID_C52B&MI_00&Col01";
        assert_ne!(a, b, "夹具得是两个不同身份，否则并成一台就没有歧义可判");
        assert_eq!(
            model_key(a).as_deref(),
            model_key(b).as_deref(),
            "夹具的两个身份必须共用一个型号回退键"
        );
        set(a, "旧鼠标").unwrap();
        set(b, "新鼠标").unwrap();
        // 第三台：型号回退键一样，但没有任何一条精确别名 —— 这才轮到回退说话。
        // （注意别用 `HID#VID_046D&PID_C52B&MI_00#…` 那种完整路径当"陌生设备"：
        // 它归一之后就是 a 自己，命中的是精确别名，不是回退。）
        let unknown = "VID_046D&PID_C52B&MI_00&Col03";
        assert_eq!(
            model_key(unknown).as_deref(),
            model_key(a).as_deref(),
            "夹具的陌生设备必须与 a 共用型号回退键"
        );
        assert_eq!(table().resolve(unknown), None, "歧义型号不应回退");
        // 但精确匹配照常
        assert_eq!(table().resolve(a), Some("旧鼠标"));
        assert_eq!(table().resolve(b), Some("新鼠标"));
        // 换口的 a 走精确（身份段一致），不受歧义影响
        assert_eq!(
            table().resolve("HID#VID_046D&PID_C52B&MI_00#7&9999&0&0000"),
            Some("旧鼠标")
        );
    });
}

/// 空白别名等同删除；超长别名按字符截断；坏文件不影响主流程。
#[test]
fn edge_cases_do_not_break() {
    with_temp_dir("edge", || {
        let key = "HID#VID_1234&PID_5678#x";
        set(key, "   ").unwrap();
        assert!(table().is_empty(), "全空白别名应视为删除");

        let long = "鼠".repeat(MAX_ALIAS_CHARS + 10);
        set(key, &long).unwrap();
        let got = table().resolve(key).unwrap().to_string();
        assert_eq!(got.chars().count(), MAX_ALIAS_CHARS);
        assert_eq!(clamp_alias("  短名  "), "短名");

        std::fs::write(alias_path(), "{ 坏掉的 json").unwrap();
        invalidate_cache();
        assert!(table().is_empty(), "坏文件应退化为空表而不是 panic");
        // 坏文件后仍可正常写入
        set(key, "恢复").unwrap();
        assert_eq!(table().resolve(key), Some("恢复"));
    });
}

/// 手改别名 JSON 存成 UTF-8 带 BOM 时照常读；下一次改名写回必须保留其余条目。
#[test]
fn a_utf8_bom_from_manual_editing_is_not_corruption() {
    with_temp_dir("bom", || {
        let a = "HID#VID_1234&PID_5678#x";
        let b = "HID#VID_9ABC&PID_DEF0#y";
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(format!(r#"{{"{a}":"旧名A","{b}":"旧名B"}}"#).as_bytes());
        std::fs::write(alias_path(), bytes).unwrap();
        invalidate_cache();
        assert_eq!(table().resolve(a), Some("旧名A"), "BOM 不该让整表变空");
        assert_eq!(table().resolve(b), Some("旧名B"));

        set(a, "新名A").unwrap();
        let t = table();
        assert_eq!(t.resolve(a), Some("新名A"));
        assert_eq!(
            t.resolve(b),
            Some("旧名B"),
            "一次改名写回不能把同文件里其余别名抹掉"
        );
    });
}

/// 无 VID/PID 的设备（触控板、PS/2、ACPI 键盘）：只按身份段认，没有型号回退。
///
/// 口径与 B14-2 一致 —— 换个实例号（`#5&36f79095&0&0000` 那一段）还是同一台设备，
/// 别名跟着走；而"同一段设备 ID 的另一个接口"（`&Col02`）是另一台，不落。
/// 老用例在这里断言的是"换个实例路径就不认"，那是完整实例路径当主键时代的口径，
/// 归组键换轨之后已经反过来了。
#[test]
fn no_vid_pid_devices_match_by_identity_only() {
    with_temp_dir("novid", || {
        set("HID#MSFT0001&Col01#5&36f79095&0&0000", "触控板").unwrap();
        assert_eq!(
            table().resolve("HID#MSFT0001&Col01#5&36f79095&0&0000"),
            Some("触控板")
        );
        assert_eq!(
            table().resolve("HID#MSFT0001&Col01#7&9999&0&0001"),
            Some("触控板"),
            "同一台设备换个实例号，别名必须跟着走"
        );
        assert_eq!(
            table().resolve("HID#MSFT0001&Col02#5&36f79095&0&0001"),
            None,
            "另一个接口是另一台设备"
        );
        // 没有 VID/PID 就没有型号回退键可用
        assert_eq!(model_key("MSFT0001&Col01"), None);
    });
}

/// 别名与键形态无关：写、认、还原都只看身份键。
///
/// 这一条盯的是"设备名称改名之后失效"那组形态 —— 库里存完整实例路径
/// （历史库没迁成）而界面交回来的是身份键，或别名文件是照 README 手改的：
/// ① 别名只认写入时那一种形态 → 换个统计周期名字消失；
/// ② 「还原」只删当前行键 → 另一形态那条赖在文件里，名字删不掉。
#[test]
fn rename_lookup_and_restore_ignore_the_key_form() {
    with_temp_dir("forms", || {
        let legacy = "HID#VID_046D&PID_C52B&MI_00#7&OLDPORT&0&0000";
        let ident = "VID_046D&PID_C52B&MI_00";

        // 手改文件（README 说"纯文本，可直接手改"）写的是历史形态
        let map = BTreeMap::from([(legacy.to_string(), "手写的名字".to_string())]);
        std::fs::create_dir_all(alias_path().parent().unwrap()).unwrap();
        std::fs::write(alias_path(), serde_json::to_string(&map).unwrap()).unwrap();
        invalidate_cache();
        assert_eq!(
            table().resolve(ident),
            Some("手写的名字"),
            "历史形态写的别名，按身份键也该认"
        );
        // 「还原」按当前行键（身份形态）来，历史形态那条必须跟着走
        assert!(
            clear(ident).unwrap(),
            "换一种键形态就删不掉，名字会赖在文件里"
        );
        assert!(table().is_empty(), "还原之后不该留任何形态的条目");

        // 改名落在历史形态的键上，查询用身份键
        set(legacy, "办公鼠标").unwrap();
        assert_eq!(table().resolve(ident), Some("办公鼠标"));
        // 再在身份键上改一次：文件里只该有一条，不能两种形态各留一个名字
        set(ident, "家里那把").unwrap();
        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        assert_eq!(after.len(), 1, "同一台设备在文件里只该有一条: {text}");
        assert_eq!(after.get(ident).map(|s| s.as_str()), Some("家里那把"));
        assert!(!text.contains(legacy), "旧形态不该再留在文件里: {text}");
    });
}

/// B14-2：身份键的三段提取 + 幂等性。
#[test]
fn hardware_identity_key_extracts_the_middle_segment() {
    // 标准三段：取中间
    assert_eq!(
        hardware_identity_key("HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000"),
        "VID_046D&PID_C52B&MI_00"
    );
    // 换 USB 口只动第三段：身份不变 —— 这就是归组键要的稳定性
    assert_eq!(
        hardware_identity_key("HID#VID_046D&PID_C52B&MI_00#8&2c5f77d4&0&0001"),
        "VID_046D&PID_C52B&MI_00"
    );
    // 接口段在键里：复合设备的键盘面与鼠标面不并组
    assert_eq!(
        hardware_identity_key("HID#VID_24AE&PID_1464&MI_01#7&2222&0&0001"),
        "VID_24AE&PID_1464&MI_01"
    );
    // 已是身份键：原样返回（幂等，迁移重跑是空操作）
    assert_eq!(
        hardware_identity_key("VID_046D&PID_C52B&MI_00"),
        "VID_046D&PID_C52B&MI_00"
    );
    // 形状认不准（只有两段 / 无 #）：不改 —— 宁可保持原状也不错并
    assert_eq!(hardware_identity_key("HID#ORPHAN"), "HID#ORPHAN");
    assert_eq!(hardware_identity_key("RDP_MOU"), "RDP_MOU");
}

/// 照**旧版本的写法**把别名原样落盘（不经 `set()` 的键归一）。
///
/// `set()` 现在总是把键收拢到身份段，所以"两种键形态并存"的文件只可能来自
/// 旧版本或用户手改 —— 那正是下面两条迁移用例要处理的对象，用 `set()` 造不出来。
fn write_raw_alias_file(entries: &[(&str, &str)]) {
    let map: BTreeMap<String, String> = entries
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    std::fs::create_dir_all(alias_path().parent().unwrap()).unwrap();
    std::fs::write(alias_path(), serde_json::to_string(&map).unwrap()).unwrap();
    invalidate_cache();
}

/// B14-2：别名文件的精确键跟着 device_key 换轨。
#[test]
fn alias_exact_keys_migrate_to_identity() {
    with_temp_dir("migrate_keys", || {
        let old_a = "HID#VID_046D&PID_C52B&MI_00#7&OLD&0&0000";
        let old_b = "HID#VID_046D&PID_C52B&MI_00#8&NEW&0&0001";
        let kb = "VID_1B1C&PID_1B2D"; // 已是身份形态：必须原样保留
        write_raw_alias_file(&[(old_a, "办公鼠标"), (old_b, "家里那把"), (kb, "办公键盘")]);

        migrate_exact_keys_to_identity();

        // 两个旧路径同身份：保留一个（键序在前的），另一个被挤掉要留日志
        let text = std::fs::read_to_string(alias_path()).unwrap();
        assert!(
            text.contains("VID_046D&PID_C52B&MI_00"),
            "别名应改挂到身份键: {text}"
        );
        assert!(
            !text.contains("#OLD") && !text.contains("#NEW"),
            "完整路径键不该再留在别名文件里: {text}"
        );
        assert!(
            text.contains("VID_1B1C&PID_1B2D"),
            "已是身份键的原样保留: {text}"
        );
        // 新键上解析得到别名（换口后仍然命中，不再只靠型号回退）
        assert_eq!(
            table().resolve("VID_046D&PID_C52B&MI_00"),
            Some("办公鼠标"),
            "键序在前的赢（BTreeMap 序：#8 开头的键排在 #7 之后）"
        );
        assert_eq!(table().resolve(kb), Some("办公键盘"));

        // 幂等：再跑一遍不再变化
        migrate_exact_keys_to_identity();
        let text2 = std::fs::read_to_string(alias_path()).unwrap();
        assert_eq!(text, text2, "第二次迁移应是空操作");
    });
}

/// A①（§十五 第 15 条）：迁移撞上**已有身份键**时，序在前的赢，被挤掉的必须留 warn。
///
/// 完整路径 `HID#…` 在 BTreeMap 里必排在身份键 `VID_…` 之前，所以"已是身份键"
/// 那一支的无条件 insert 是后来者覆盖：用户的别名被无声换掉、一条日志都没有。
#[test]
fn migration_keeps_the_first_alias_and_warns_about_the_dropped_one() {
    with_temp_dir("migrate_collide", || {
        let full = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
        let ident = "VID_046D&PID_C52B&MI_00";
        // 直接写文件：`set()` 已经把两种形态收拢成一条，用它造不出"旧版遗留的
        // 两条并存"这份输入。
        write_raw_alias_file(&[(full, "办公鼠标"), (ident, "家里那把")]);

        let ((), logs) = crate::logger::capture_logs(migrate_exact_keys_to_identity);

        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        assert_eq!(
            after.len(),
            1,
            "两条应并成一条身份键条目（而不是留下两个键）: {text}"
        );
        assert_eq!(
            after.get(ident).map(|s| s.as_str()),
            Some("办公鼠标"),
            "承诺的是「序在前的赢」，不是后来者覆盖: {text}"
        );
        assert!(
            logs.iter().any(|l| l.contains("丢弃")),
            "被挤掉的那条必须留 warn，否则用户不知道名字什么时候换的: {logs:?}"
        );
    });
}

/// 完整实例路径带 `\\?\` 前缀时在 BTreeMap 里会排到身份键 `VID_…` 后面，
/// 旧逻辑因此把“完整路径优先”翻成“身份键优先”。读侧归并与一次性迁移必须
/// 和不带前缀时给出同一个胜者。
#[test]
fn a_prefixed_instance_path_is_not_pushed_behind_the_identity_key() {
    let full = r"\\?\HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
    let ident = "VID_046D&PID_C52B&MI_00";

    let mut map = BTreeMap::new();
    map.insert(full.to_string(), "办公鼠标".to_string());
    map.insert(ident.to_string(), "家里那把".to_string());
    let table = AliasTable::from_map(&map);
    assert_eq!(
        table.resolve(ident),
        Some("办公鼠标"),
        "读侧归并：带前缀的完整路径应和不带前缀时同样排在身份键之前"
    );

    with_temp_dir("migrate_prefixed_collide", || {
        write_raw_alias_file(&[(full, "办公鼠标"), (ident, "家里那把")]);
        migrate_exact_keys_to_identity();
        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        assert_eq!(
            after.get(ident).map(|s| s.as_str()),
            Some("办公鼠标"),
            "迁移：带前缀的完整路径也必须保留为胜者: {text}"
        );
    });
}

/// A②（§十五 第 16 条）：长度闸不能只在 `set()` 里 —— 手改的文件读进来也要钳。
#[test]
fn hand_edited_overlong_alias_is_clamped_when_read() {
    with_temp_dir("clamp_read", || {
        let key = "HID#VID_046D&PID_C52B&MI_00#7&1f126e19&0&0000";
        let long = "鼠".repeat(MAX_ALIAS_CHARS + 36);
        let map = BTreeMap::from([(key.to_string(), long.clone())]);
        std::fs::create_dir_all(alias_path().parent().unwrap()).unwrap();
        std::fs::write(alias_path(), serde_json::to_string(&map).unwrap()).unwrap();
        invalidate_cache();

        // 夹具必须是真超长的，否则这条用例什么都没测
        let text = std::fs::read_to_string(alias_path()).unwrap();
        assert!(text.contains(&long), "文件里应留着超长原文: {text}");

        let cached = table();
        let got = cached.resolve(key).expect("手改的别名应能读到");
        assert_eq!(
            got.chars().count(),
            MAX_ALIAS_CHARS,
            "读侧必须过长度闸（撑破表格的防线不能只在写侧）: {got}"
        );
        // 型号回退用的是同一份索引，也必须是被钳过的值
        let replugged = "HID#VID_046D&PID_C52B&MI_00#9&2c5f77d4&0&0001";
        assert_eq!(
            table().resolve(replugged).map(|s| s.chars().count()),
            Some(MAX_ALIAS_CHARS),
            "回退命中时不该拿出未钳的别名"
        );
    });
}

/// A② 的另一半：迁移「读原样 → 写回」时不得把超长别名再落一次盘。
#[test]
fn migration_writes_aliases_through_the_length_gate() {
    with_temp_dir("clamp_migrate", || {
        let full = "HID#VID_1B1C&PID_1B2D#7&1111&0&0000";
        let long = "键".repeat(MAX_ALIAS_CHARS + 20);
        let map = BTreeMap::from([(full.to_string(), long.clone())]);
        std::fs::create_dir_all(alias_path().parent().unwrap()).unwrap();
        std::fs::write(alias_path(), serde_json::to_string(&map).unwrap()).unwrap();
        invalidate_cache();

        migrate_exact_keys_to_identity();

        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        let kept = after
            .get("VID_1B1C&PID_1B2D")
            .expect("完整路径应改挂到身份键");
        assert_eq!(
            kept.chars().count(),
            MAX_ALIAS_CHARS,
            "迁移写回要过长度闸: {kept}"
        );
        assert!(
            !text.contains(&long),
            "超长原文不该被迁移原样再落一次盘: {text}"
        );
    });
}

/// 并发改名不得互相吃掉。
///
/// `set()` 的形态是「读全表 → 动一行 → 整表写回」：没有串行锁时这一批线程
/// 各自读到同一份旧快照，最后落盘的那一份只剩自己那一条，其余 N-1 个名字
/// **静默消失**而每次调用都返回 Ok。用 Barrier 把起点钉在同一刻，
/// 这条用例才是"盯着交错"而不是"碰巧没交错"。
#[test]
fn concurrent_renames_do_not_eat_each_other() {
    with_temp_dir("concurrent_set", || {
        const N: usize = 24;
        let gate = std::sync::Arc::new(std::sync::Barrier::new(N));
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let gate = std::sync::Arc::clone(&gate);
                std::thread::spawn(move || {
                    gate.wait();
                    set(&format!("VID_000{i}&PID_{i:04}"), &format!("设备{i}"))
                })
            })
            .collect();
        let errs: Vec<String> = handles
            .into_iter()
            .flat_map(|h| h.join())
            .filter_map(|r| r.err().map(|e| e.to_string()))
            .collect();
        assert!(errs.is_empty(), "并发改名每一条都该成功: {errs:?}");

        let text = std::fs::read_to_string(alias_path()).unwrap();
        let after: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        assert_eq!(after.len(), N, "{N} 个名字都得留在文件里: {text}");
        for i in 0..N {
            assert_eq!(
                after
                    .get(&format!("VID_000{i}&PID_{i:04}"))
                    .map(|s| s.as_str()),
                Some(format!("设备{i}")).as_deref(),
                "第 {i} 条被并发改名吃掉了: {text}"
            );
        }
        // 临时文件不得残留：固定名的 .tmp 会被另一个写者的 rename 抢走，
        // 剩下那一方直接报"找不到文件"，改名就失败
        let leftovers: Vec<String> = temp_names_with(".tmp");
        assert!(leftovers.is_empty(), "写完之后不留临时文件: {leftovers:?}");
    });
}

/// 写回失败那一次：必须报错、原文件一字不动、临时文件不留。
///
/// 失败面用只读位造 —— 这是本机唯一稳定的「读得动、就是 rename 不进去」的形态
/// （同一手法见 `config.rs` 的 `a_failed_save_keeps_the_pending_marks`）。
/// 原来这条路径是 `std::fs::rename(&tmp, &path)?` 直接上抛：错误是报了，
/// 但同目录留一个 `device_aliases.json.tmp` 没人清；改名再多次也只是往那里堆。
#[cfg(windows)]
#[test]
fn a_failed_alias_rewrite_reports_and_leaves_no_temp_file() {
    // 只读位用 `attrib` 设：`PermissionsExt::set_readonly` 在本工具链还没稳定
    // （E0658，issue #152956）
    let attrib_ro = |p: &std::path::Path, on: bool| {
        let flag = if on { "+R" } else { "-R" };
        std::process::Command::new("cmd")
            .args(["/C", "attrib", flag, &p.to_string_lossy()])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    // panic 路径也要撤掉只读位，否则 TestAppDir::drop 删不动目录（%TEMP% 泄漏）
    struct RoGuard<'a>(
        &'a std::path::Path,
        &'a dyn Fn(&std::path::Path, bool) -> bool,
    );
    impl Drop for RoGuard<'_> {
        fn drop(&mut self) {
            let _ = (self.1)(self.0, false);
        }
    }

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("alias_write_fails");
    invalidate_cache();
    set("VID_0001&PID_0001", "第一只").unwrap();
    set("VID_0002&PID_0002", "第二只").unwrap();
    let path = alias_path();
    let good = std::fs::read(&path).unwrap();
    if !attrib_ro(&path, true) {
        eprintln!("attrib +R 没生效，跳过（夹具做不出来）");
        return;
    }
    let _ro = RoGuard(&path, &attrib_ro);

    let err =
        set("VID_0003&PID_0003", "第三只").expect_err("目标写不进去时必须报错，不能静默当成写好了");
    assert!(
        err.to_string().contains("设备别名文件"),
        "错误要说清楚是哪个文件（界面上就把这句给用户）: {err}"
    );
    assert_eq!(
        std::fs::read(&path).expect("原文件必须还在"),
        good,
        "失败的写回绝不能碰原文件"
    );
    let leftovers: Vec<String> = temp_names_with(".tmp");
    assert!(
        leftovers.is_empty(),
        "写回失败要把临时文件清掉: {leftovers:?}"
    );
    // 撤掉只读位后同一次改名要能落成，且原有两条一条不少
    assert!(attrib_ro(&path, false), "撤掉只读位该成功");
    drop(_ro);
    let n = set("VID_0003&PID_0003", "第三只").expect("解锁后应当写得动");
    assert_eq!(n, 3, "原有的两条别名必须还在: {n}");
    assert_eq!(table().resolve("VID_0002&PID_0002"), Some("第二只"));
}

/// 数据目录里名字含指定片段的文件（临时文件残留的观察量）。
fn temp_names_with(part: &str) -> Vec<String> {
    std::fs::read_dir(alias_path().parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(part))
        .collect()
}
