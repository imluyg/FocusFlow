use super::*;

fn p(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// 哈希先要对得上公开向量：这一串是整套授权的键，算错了症状是"所有人重新授权一次"。
#[test]
fn the_hash_matches_the_published_sha256_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // 56 字节那一档跨过 `0x7f` 长度边界（分组补位的另一条臂）。
    // 这三个期望值是**独立算出来的**（另一份实现同一串字节），不是抄被测函数的输出：
    // 抄输出的话，这一条永远绿，而哈希算错的症状是"所有人重新授权一次"。
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

/// 换个顺序、写重一项都不许改变授权（否则作者的写法决定用户要不要重点同意）。
#[test]
fn the_permission_hash_ignores_order_and_duplicates() {
    let a = permission_hash(&p(&["storage.write", "stats.read"]));
    let b = permission_hash(&p(&["stats.read", "storage.write"]));
    let c = permission_hash(&p(&["stats.read", "stats.read", "storage.write"]));
    assert_eq!(a, b, "权限顺序变了就换了授权");
    assert_eq!(a, c, "写重一项也换了授权");
    assert!(
        a.starts_with("sha256:"),
        "写法要与 grants.json 那一句一致: {a}"
    );
    // 少一项必须换（这一条挡住"哈希把权限集合吞成一个定长串"的写法）
    assert_ne!(a, permission_hash(&p(&["stats.read"])));
}

/// 内容哈希按字节算：一行换行符的差别就要看得见。
#[test]
fn the_content_hash_follows_the_file_bytes() {
    assert_eq!(content_hash(b"a"), content_hash(b"a"));
    assert_ne!(content_hash(b"a\n"), content_hash(b"a\r\n"));
}

/// 每一个通用 API 要么登记了权限，要么进那份"不要权限"的白名单，不许两边都不沾。
///
/// 两边都不沾的症状正是这套方案要治的那一类：能调、页面上写着已授权、而授权弹窗里
/// 看不见它（`stats` 若漏登记就是这一种）。
#[test]
fn every_api_asks_for_a_permission_or_is_listed() {
    let needs_permission = [
        "stats",
        "today_count",
        "daily_counts",
        "available_years",
        "query",
    ];
    for api in needs_permission {
        assert_eq!(
            required_for(api, None),
            Some("stats.read"),
            "{api} 该要 stats.read"
        );
    }
    for api in [
        "store",
        "now",
        "log",
        "app_info",
        "config_get",
        "invalidate",
    ] {
        // store 是表里的表：顶层不要权限，动词各自要
        if api == "store" {
            assert_eq!(required_for(api, None), None);
            for verb in ["get", "list"] {
                assert_eq!(
                    required_for(api, Some(verb)),
                    Some("storage.read"),
                    "store.{verb} 该要 storage.read"
                );
            }
            for verb in ["set", "delete", "clear", "flush"] {
                assert_eq!(
                    required_for(api, Some(verb)),
                    Some("storage.write"),
                    "store.{verb} 该要 storage.write"
                );
            }
            // 认不得的动词不许悄悄放行
            assert_eq!(required_for("store", Some("nope")), None);
        } else {
            assert!(
                PERMISSION_FREE_APIS.contains(&api),
                "{api} 既没登记权限也不在免权限清单里"
            );
        }
    }
    assert_eq!(required_for("every", None), Some("timer"));
    assert_eq!(required_for("on", None), Some("timer"));
    assert_eq!(required_for("off", None), Some("timer"));
    assert_eq!(required_for("notify", None), Some("notify"));
    // 剪贴板与 store 同属"表里的表"：顶层不要权限，动词各自要；
    // 订阅 `on("clipboard")` 归**读**那一侧（收到内容不比主动读弱）。
    assert_eq!(required_for("clipboard", None), None);
    assert_eq!(
        required_for("clipboard", Some("read")),
        Some("clipboard.read")
    );
    assert_eq!(
        required_for("clipboard", Some("write")),
        Some("clipboard.write")
    );
    assert_eq!(required_for("clipboard", Some("nope")), None);
    assert_eq!(
        required_for("on", Some("clipboard")),
        Some("clipboard.read")
    );
    assert_eq!(required_for("on", Some("app_change")), Some("events.app"));
    assert!(
        !guarded_api_names().contains(&"clipboard"),
        "表里的表由动词逐个包壳，顶层那一格不进名单"
    );
    assert_eq!(
        clipboard_verb_names(),
        vec!["read", "write"],
        "剪贴板的动词清单与 required_for 同源"
    );
    // `events.app` 现在是"清单里有、还没有人登记要用"的那一项：`app_change` 那个事件
    // 没接（3.6 的第三条），接它的时候才按事件名分权限。留在这里是有意的，
    // 但这条断言保证没人误以为 `on` 已经在吃它。
    assert!(
        KNOWN_PERMISSIONS.contains(&"events.app"),
        "清单里要有 events.app，留给 app_change"
    );
    // 内置专属那一组由 3.4 的视图挡住，不在这里登记（登记了也到不了这一头）
    for api in [
        "pomodoro_state",
        "accounting_add",
        "scheduler_tasks",
        "edge_counts",
    ] {
        assert_eq!(required_for(api, None), None, "{api} 不该出现在扩展侧");
    }
    assert_eq!(unknown_permissions(&p(&["fs", "stats.read"])), p(&["fs"]));
}

/// 三道判断的矩阵，一次点清（方案 3.7 那张流程表的每条边）。
#[test]
fn undeclared_is_asked_before_ungranted_and_both_are_denied() {
    // 没声明 + 没授权 ⇒ 说的是"没声明"，不是让用户去点一个点了也没用的按钮
    let gate = Gate::new(GateMode::Enforce { granted: false }, &p(&["stats.read"]));
    let e = gate.check("stats", "storage.write").unwrap_err();
    assert!(e.contains("没在 PLUGIN_PERMISSIONS 里声明"), "{e}");
    assert!(!e.contains("插件页点"), "没声明的事不该说成没授权: {e}");
    // 声明了 + 没授权 ⇒ 说的是"没授权"
    let e2 = gate.check("stats", "stats.read").unwrap_err();
    assert!(e2.contains("还没授权") && e2.contains("stats.read"), "{e2}");
    // 授权之后放行
    let ok = Gate::new(GateMode::Enforce { granted: true }, &p(&["stats.read"]));
    ok.check("stats", "stats.read").expect("该放行");
    // 免授权那一档一律放行
    let free = Gate::new(GateMode::Free, &p(&[]));
    free.check("stats", "storage.write").expect("内置不该被拦");
}

/// 连续三次被拒 ⇒ 这一格本次会话停用，而**成功一次就清零**。
///
/// 清零这一半是防误伤：插件按分支走错一次 API 不该攒到永久停用（那症状是"用着用着
/// 某格突然没了"，而页面上没有任何一句说为什么）。
#[test]
fn three_denials_disable_that_one_api_and_a_success_resets_it() {
    let gate = Gate::new(GateMode::Enforce { granted: false }, &p(&["stats.read"]));
    for i in 1..=3 {
        let e = gate.check("stats", "stats.read").unwrap_err();
        assert!(!e.contains("停用"), "第 {i} 次还该说原因，别说停用");
    }
    assert_eq!(gate.denial_count("stats"), 3);
    let fourth = gate.check("stats", "stats.read").unwrap_err();
    assert!(fourth.contains("停用"), "第四次该停用这一格: {fourth}");
    // 停用这一格不影响另一格，也不影响放行
    let other = gate.check("today_count", "stats.read");
    assert!(other.is_err(), "别的格也要过闸");
    let ok = Gate::new(GateMode::Enforce { granted: true }, &p(&["stats.read"]));
    for _ in 0..3 {
        ok.check("stats", "stats.read").expect("放行不该计数");
    }
    assert_eq!(ok.denial_count("stats"), 0);
}

/// 计数按 (api, 权限) 分格：读权限被拒满三次，不能把同格已授权的写权限一起停掉。
#[test]
fn a_denied_verb_does_not_disable_its_granted_siblings() {
    let gate = Gate::new(GateMode::Enforce { granted: true }, &p(&["storage.write"]));
    for i in 1..=3 {
        let e = gate.check("store", "storage.read").unwrap_err();
        assert!(!e.contains("停用"), "第 {i} 次还该说原因: {e}");
    }
    let stopped = gate.check("store", "storage.read").unwrap_err();
    assert!(
        stopped.contains("停用"),
        "第四次该停用 storage.read: {stopped}"
    );
    gate.check("store", "storage.write")
        .expect("写权限已声明且已授权，不该被读权限的拒绝连坐");
    assert_eq!(gate.denial_count("store"), 3);
}

/// 授权那份折叠：五档结局各要对得上盘上的事实，"问不出"不许折成"没授权过"。
#[test]
fn the_five_outcomes_each_name_what_they_saw() {
    let declared = p(&["stats.read"]);
    let ph = permission_hash(&declared);
    let ch = content_hash(b"script");
    let granted = Grants {
        permission_hash: ph.clone(),
        content_hash: ch.clone(),
        granted: declared.clone(),
    };
    let none = |a: GrantRead| authorize(None, &declared, &ph, &ch, &a);
    assert_eq!(
        none(GrantRead::Absent),
        Authorization::NotGranted,
        "没记录就该说需要授权"
    );
    assert_eq!(
        none(GrantRead::Found(granted.clone())),
        Authorization::Granted
    );
    // 只改代码 ⇒ 授权保留 + 提示已更新（方案 3.3 那句取舍）
    assert_eq!(
        none(GrantRead::Found(Grants {
            content_hash: content_hash(b"edited"),
            ..granted.clone()
        })),
        Authorization::ContentChanged
    );
    // 权限变了 ⇒ 点名新增了哪一项
    let wider = p(&["stats.read", "storage.write"]);
    let got = authorize(
        None,
        &wider,
        &permission_hash(&wider),
        &ch,
        &GrantRead::Found(granted.clone()),
    );
    assert_eq!(
        got,
        Authorization::PermissionChanged {
            newly: p(&["storage.write"])
        },
        "新增的权限必须在句子里点出来"
    );
    // 问不出 ≠ 没有：这一档必须原样把原因交出去
    let why = GrantRead::Unreadable("文件被占用".to_string());
    assert_eq!(
        none(why.clone()),
        Authorization::Undetermined("文件被占用".to_string())
    );
    assert!(why.grants().is_none());
    // 免授权那一档不吃后面的判断
    assert_eq!(
        authorize(
            Some(Authorization::Exempt),
            &declared,
            &ph,
            &ch,
            &GrantRead::Absent
        ),
        Authorization::Exempt
    );
    // 什么都没声明 ⇒ 没东西可授
    assert_eq!(
        authorize(None, &[], &ph, &ch, &GrantRead::Absent),
        Authorization::NothingToGrant
    );
}

/// 越界的 `stem` 既不能读也不能写：`../grants` 那一条路径纪律（方案 3.5 的硬约束）。
#[test]
fn an_escaping_stem_never_touches_the_grants_slot() {
    for evil in ["../grants", "..\\x", "a/b", "", ".."] {
        assert!(grants_file(evil).is_none(), "{evil} 该被挡在路径之外");
        let err = write_grants(evil, &Grants::default()).unwrap_err();
        assert!(err.contains("越界"), "{evil} 的写入口要说清为什么: {err}");
        revoke_grants(evil).unwrap_err();
    }
    // 读的一侧同形：不许回退到上一格去读别人的授权
    assert_eq!(read_grants("../grants"), GrantRead::UnsafeStem);
    assert_eq!(read_grants(""), GrantRead::UnsafeStem);
}

/// 点一次同意必须当场读得回来，而且要落在**备份会扫到的那一格**下。
///
/// 为什么核位置：授权写在 `plugins/state/<stem>/` 之外（比如错接到 `data/` 根上），
/// 读写两侧照样自洽、用例照样绿，而备份与体检扫的是 `plugins_state_dir()` 那一棵 ——
/// 症状是"换机器/重装之后所有人都要重新点一遍同意"，那正好是方案 3.8 要避免的那件事。
#[test]
fn a_grant_written_now_reads_back_from_the_slot_the_backup_scans() {
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("grants_roundtrip");
    let stem = "demo_plugin";
    assert_eq!(
        read_grants(stem),
        GrantRead::Absent,
        "一处没写过的目录该读成「没授权过」，不是「问不出」"
    );
    let record = Grants {
        permission_hash: permission_hash(&p(&["stats.read"])),
        content_hash: content_hash(b"local x = 1"),
        granted: p(&["stats.read"]),
    };
    write_grants(stem, &record).expect("授权该落得下去");
    assert_eq!(read_grants(stem), GrantRead::Found(record.clone()));
    let in_backup_slot = crate::paths::plugins_state_dir()
        .join(stem)
        .join("grants.json");
    assert!(
        in_backup_slot.is_file(),
        "授权没落在备份会扫的那一棵子树里: {}",
        in_backup_slot.display()
    );
    // 改一次内容（只改代码那一档）要看得见，否则「插件已更新」那句永远说不出口
    let edited = Grants {
        content_hash: content_hash(b"local x = 2"),
        ..record.clone()
    };
    write_grants(stem, &edited).expect("换一份记录该成功");
    assert_eq!(read_grants(stem), GrantRead::Found(edited));
    revoke_grants(stem).expect("撤销该成功");
    assert_eq!(read_grants(stem), GrantRead::Absent);
    revoke_grants(stem).expect("再撤一次是空操作，不该报错");
}

#[test]
fn write_grants_uses_the_shared_atomic_writer() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点")];
    let at = prod.find("pub fn write_grants(").expect("授权写入不见了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| at + n + 3)
        .unwrap_or(prod.len());
    let body = &prod[at..end];
    assert!(
        body.contains("crate::config::atomic_write"),
        "授权记录要走原子写"
    );
    assert!(!body.contains("remove_file(&path)"), "不能先删旧授权再换名");
}

#[cfg(windows)]
#[test]
fn a_locked_grants_file_keeps_the_old_record_when_replacement_fails() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::paths::test_app_dir_lock();
    let _app = crate::paths::test_app_dir("grants_locked");
    let stem = "locked_plugin";
    let old = Grants {
        permission_hash: permission_hash(&p(&["stats.read"])),
        content_hash: content_hash(b"old"),
        granted: p(&["stats.read"]),
    };
    write_grants(stem, &old).unwrap();
    let path = grants_file(stem).unwrap();
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&path)
        .unwrap();
    let edited = Grants {
        content_hash: content_hash(b"new"),
        ..old.clone()
    };
    assert!(write_grants(stem, &edited).is_err());
    assert_eq!(read_grants(stem), GrantRead::Found(old));
    drop(holder);
}

/// 判定那一头不许沾运行时类型（方案 3.4 那条判据在权限这一族的照法）。
///
/// 权限模型是"这个插件能不能做这件事"，与脚本用 Lua 还是别的东西写无关。哪天这些判定
/// 开始接 `Table`/`Function`，换运行时就要连授权与哈希一起重写 —— 而那正是 3.4 立这条
/// 判据要挡住的方向，所以钉在源文件形状上，而不是只写在注释里。
#[test]
fn the_ruler_does_not_name_a_runtime() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    for banned in ["mlua", "Lua", "Table", "Function", "Variadic"] {
        assert!(
            !prod.contains(banned),
            "权限判定里出现了运行时类型「{banned}」：这一份必须运行时无关"
        );
    }
}
