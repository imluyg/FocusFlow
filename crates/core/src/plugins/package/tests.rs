use super::*;

fn entry(name: &str, text: &str) -> Entry {
    Entry {
        name: name.to_string(),
        data: text.as_bytes().to_vec(),
    }
}

fn sample() -> Vec<Entry> {
    vec![
        entry(SCRIPT_NAME, "PLUGIN_NAME = \"demo\"\n"),
        entry("assets/logo.txt", "logo"),
        entry("assets/icons/a.bin", "\u{1}\u{2}\u{3}"),
    ]
}

/// 确定性：同一组条目（顺序打乱也给）打出来必须是同一串字节。
///
/// 内容哈希要回答"这份包与授权时那一份是不是同一份"—— 每次重打包都变一个字节，
/// 用户就会每次启动都看到"插件已更新"。
#[test]
fn two_packs_of_the_same_entries_are_byte_identical() {
    let a = pack(sample()).unwrap();
    let mut shuffled = sample();
    shuffled.reverse();
    let b = pack(shuffled).unwrap();
    assert_eq!(a, b, "打包结果不许依赖调用方给的顺序");
    assert_eq!(a, pack(sample()).unwrap(), "同一组条目重打一次必须一样");
    // 时间戳是写死的 1980-01-01：文件里不许带"打包那一刻"
    assert_eq!(u16_at(&a, 10), Some(DOS_TIME));
    assert_eq!(u16_at(&a, 12), Some(DOS_DATE));
}

#[test]
fn a_pack_round_trips_through_the_reader() {
    let packed = pack(sample()).unwrap();
    let mut back = read(&packed).unwrap();
    back.sort_by(|a, b| a.name.cmp(&b.name));
    let mut want = sample();
    want.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(back, want);
    assert_eq!(script_source(&back).unwrap(), "PLUGIN_NAME = \"demo\"\n");
}

/// 读的一侧当不可信输入：目录项里写 `../evil.lua`，解包就会跑到目标目录外面。
#[test]
fn the_reader_refuses_a_name_that_climbs_out_of_the_package() {
    for bad in ["../evil.lua", "/abs.lua", "a\\b.lua", "assets//x", "./x"] {
        let err = read(&raw_zip(bad, b"x", 0)).expect_err("这种名字必须被拒");
        assert!(
            err.contains("条目名") || err.contains("相对路径"),
            "拒绝的理由要说清是名字的问题，实得：{err}"
        );
    }
}

#[test]
fn the_reader_refuses_compressed_entries_by_name() {
    let err = read(&raw_zip("plugin.lua", b"x", 8)).expect_err("deflate 不在支持范围");
    assert!(
        err.contains("STORED") && err.contains("8"),
        "要说清只认 STORED 以及那一项用的是什么方法：{err}"
    );
}

#[test]
fn a_truncated_package_says_it_is_truncated() {
    let packed = pack(sample()).unwrap();
    let cut = &packed[..packed.len() / 2];
    let err = read(cut).expect_err("截断的包不能被当成空包");
    assert!(
        err.contains("zip") || err.contains("截断") || err.contains("越过"),
        "拒绝的理由要指向包本身：{err}"
    );
}

/// 声明的原始大小远超实际数据（zip 炸弹的常见形状）必须在分配内存之前拒绝。
#[test]
fn a_declared_size_over_the_cap_is_refused_before_reading_data() {
    let mut zip = raw_zip("plugin.lua", b"x", 0);
    // 目录项与本地头里的"原始大小"都改成上限之上
    let huge = (MAX_ENTRY_BYTES + 1) as u32;
    let eocd = find_eocd(&zip).unwrap();
    let cd_offset = u32_at(&zip, eocd + 16).unwrap() as usize;
    // 压缩大小与原始大小一起改：只改一个的话先撞上的是"两处各说一套"那条检查。
    for at in [cd_offset + 20, cd_offset + 24, 18, 22] {
        zip[at..at + 4].copy_from_slice(&huge.to_le_bytes());
    }
    let err = read(&zip).expect_err("超大声明必须被拒");
    assert!(err.contains("上限"), "要说清是超了哪条上限：{err}");
}

/// 目录打进来只收 `plugin.lua` + `assets/`；少脚本、多别的都要点名。
#[test]
fn pack_dir_names_what_is_missing_or_extra() {
    let root = temp_dir("pack_dir_rules");
    std::fs::write(root.join("readme.md"), "hi").unwrap();
    let err = pack_dir(&root).expect_err("根上没有 plugin.lua 不行");
    assert!(err.contains(SCRIPT_NAME), "要说清少的是哪一份：{err}");

    std::fs::write(root.join(SCRIPT_NAME), "PLUGIN_NAME = \"x\"\n").unwrap();
    let err = pack_dir(&root).expect_err("多出来的 readme.md 不许悄悄丢掉");
    assert!(
        err.contains("readme.md") && err.contains("assets/"),
        "要说清多的是什么、该放哪里：{err}"
    );

    std::fs::remove_file(root.join("readme.md")).unwrap();
    std::fs::create_dir_all(root.join("assets/icons")).unwrap();
    std::fs::write(root.join("assets/icons/a.txt"), "a").unwrap();
    let entries = pack_dir(&root).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["assets/icons/a.txt", SCRIPT_NAME]);
    let _ = std::fs::remove_dir_all(&root);
}

/// 盘符藏在第二段也要挡：`checked_name` 原先只看整串的第 2 个字节，
/// 而解包那一侧是逐段 `Path::push` —— Windows 上 `push("C:evil")` 会把整个目标
/// 路径换成盘符相对路径，于是"解到目标目录里"这句话就不成立了。
#[test]
fn a_drive_letter_is_refused_wherever_it_sits() {
    for bad in ["C:evil.lua", "assets/C:evil", "assets/c:/x"] {
        let err = read(&raw_zip(bad, b"x", 0)).expect_err("带盘符的条目名必须被拒");
        assert!(
            err.contains("盘符") || err.contains("相对路径"),
            "拒绝的理由要说是名字的问题：{err}"
        );
    }
    let root = temp_dir("extract_drive");
    let err = extract_to(&[entry("assets/C:evil", "x")], &root)
        .expect_err("手工拼的条目也要过同一把尺子");
    assert!(
        err.contains("盘符") || err.contains("相对路径"),
        "写入那一侧也要挡住：{err}"
    );
    assert!(!root.join("assets").exists(), "被拒的条目不该留下半个目录");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn extract_writes_the_tree_and_nothing_outside_it() {
    let root = temp_dir("extract");
    extract_to(&sample(), &root).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(SCRIPT_NAME)).unwrap(),
        "PLUGIN_NAME = \"demo\"\n"
    );
    assert_eq!(
        std::fs::read(root.join("assets/icons/a.bin")).unwrap(),
        vec![1, 2, 3]
    );
    let err = extract_to(&[entry("../escape.txt", "x")], &root.join("nested"))
        .expect_err("手工拼的条目也要过路径纪律");
    assert!(err.contains(".."), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ff_pkg_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 手搓一个最小 zip（一个条目），用来喂"读的一侧"那些坏形状。
fn raw_zip(name: &str, data: &[u8], method: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let crc = crc32(data);
    let size = data.len() as u32;
    push_u32(&mut out, LOCAL_SIG);
    push_u16(&mut out, VERSION_NEEDED);
    push_u16(&mut out, FLAG_UTF8);
    push_u16(&mut out, method);
    push_u16(&mut out, DOS_TIME);
    push_u16(&mut out, DOS_DATE);
    push_u32(&mut out, crc);
    push_u32(&mut out, size);
    push_u32(&mut out, size);
    push_u16(&mut out, name.len() as u16);
    push_u16(&mut out, 0);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
    let cd_offset = out.len() as u32;
    let mut central = Vec::new();
    push_u32(&mut central, CENTRAL_SIG);
    push_u16(&mut central, VERSION_NEEDED);
    push_u16(&mut central, VERSION_NEEDED);
    push_u16(&mut central, FLAG_UTF8);
    push_u16(&mut central, method);
    push_u16(&mut central, DOS_TIME);
    push_u16(&mut central, DOS_DATE);
    push_u32(&mut central, crc);
    push_u32(&mut central, size);
    push_u32(&mut central, size);
    push_u16(&mut central, name.len() as u16);
    push_u16(&mut central, 0);
    push_u16(&mut central, 0);
    push_u16(&mut central, 0);
    push_u16(&mut central, 0);
    push_u32(&mut central, 0);
    push_u32(&mut central, 0);
    central.extend_from_slice(name.as_bytes());
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, EOCD_SIG);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, 1);
    push_u16(&mut out, 1);
    push_u32(&mut out, cd_size);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);
    out
}
