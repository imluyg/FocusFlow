use super::*;

/// 「文件被占用」与「文件内容坏了」是两件事：前者绝不能覆盖，后者要能自救。
///
/// 旧实现把两者都当成"空表"，于是一次改名会连带**静默抹掉其余全部别名**并返回 Ok。
#[test]
fn unreadable_file_is_not_overwritten_but_broken_file_self_heals() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("alias_unreadable");
    set("k1", "办公键盘").expect("正常写入应当成功");
    set("k2", "游戏鼠标").expect("正常写入应当成功");
    let path = alias_path();
    let good = std::fs::read(&path).expect("别名文件应存在");
    assert!(String::from_utf8_lossy(&good).contains("办公键盘"));

    // ① 被别的程序独占打开（同步盘/杀软那一类，内容本身是好的）：必须停手
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0) // 拒绝一切共享：后续 open 直接报共享冲突
            .open(&path)
            .expect("占位句柄应能打开");
        let err = set("k3", "新名字").expect_err("读不出来时必须拒绝整体写回");
        assert!(err.to_string().contains("读不出来"), "{err}");
        assert!(
            !path.with_extension("json.bad").exists(),
            "内容没问题，不该被当成坏文件另存"
        );
        drop(hold);
        // 内容比对要放在释放占位句柄之后：share_mode(0) 之下连测试自己也读不到它
        assert_eq!(
            std::fs::read(&path).expect("文件应还在"),
            good,
            "被拒绝的写回绝不能碰原文件"
        );
        // 反向腿：占用结束后同一次改名要能成功，且原有别名一条不少
        let n = set("k3", "新名字").expect("释放占用后应当能写");
        assert_eq!(n, 3, "原有的两条别名必须还在: {n}");
        assert_eq!(table().resolve("k1"), Some("办公键盘"));
        assert_eq!(table().resolve("k3"), Some("新名字"));
    }

    // ② 内容真的坏了（非法 UTF-8 / 不是合法 JSON）：另存原文，从空表重新开始
    std::fs::write(&path, b"{ not json \xff\xfe ").expect("写坏文件失败");
    invalidate_cache();
    assert!(table().is_empty(), "坏文件不该让读路径 panic");
    let first_bad = b"{ not json \xff\xfe ".to_vec();
    set("k4", "重新开始").expect("坏文件应当可以自救（既有测试的语义保留）");
    assert_eq!(
        std::fs::read(path.with_extension("json.bad")).expect(".json.bad 应已写出"),
        first_bad,
        "原文要留一份，名字还有机会救回来"
    );
    assert_eq!(table().resolve("k4"), Some("重新开始"));

    // ③ 第二次弄坏文件：留档必须换成这一代原文。
    // 旧实现"只在文件不存在时写" ⇒ 新一代原文在随后 set() 写回时被直接覆盖，
    // 而日志还写着"原文另存为 .json.bad"。
    let second_bad = b"{ broken again \xfe\xff ".to_vec();
    std::fs::write(&path, &second_bad).expect("写第二次坏文件失败");
    invalidate_cache();
    set("k5", "再来一次").expect("第二次坏文件同样该能自救");
    assert_eq!(
        std::fs::read(path.with_extension("json.bad")).expect(".json.bad 应还在"),
        second_bad,
        "第二次弄坏文件时，留档的必须是这一代原文，不是上一代"
    );
    assert_eq!(table().resolve("k5"), Some("再来一次"));
}
