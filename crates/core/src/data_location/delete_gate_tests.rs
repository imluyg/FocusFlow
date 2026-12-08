use super::*;

/// 本 mod 自己的写文件小助手（`write_file` 住在 `tests` mod 里，跨 mod 够不着）。
fn fs_write(p: &Path, content: &str) {
    std::fs::write(p, content).unwrap();
}
/// 「这一棵问不出」与「这一棵本来没有」不许共用一个跳过。
///
/// 症状是**数据没了还念成功**：复制那一步 `!src.is_dir() ⇒ continue`、核对那一步同一个写法，
/// 于是那整棵（用户的全部历史都在 `data/` 里）一个文件都没搬、一个文件都没核对，
/// `Ok(())` 交出去，`remove_source_trees` 把旧目录删掉，回执念的是「迁移完成」。
/// 触发形状本机造得出来：自指 junction 让 `metadata` 报 os error 1921（`FilesystemLoop`），
/// 而 `Path::is_dir()` 对任何一次失败都回 `false` —— 与本仓 `year_db_presence`、
/// `is_confirmed_absent` 立过两次的规矩是同一件事。
#[test]
fn an_unanswerable_subtree_never_opens_the_delete_gate() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dl_unanswerable");

    // 控制带①：一切都答得出来的搬运，两道闸都该放行（否则下面的断言是恒真）
    let ok_src = app.path().join("ok_src");
    let ok_dst = app.path().join("ok_dst");
    std::fs::create_dir_all(ok_src.join("data")).unwrap();
    fs_write(&ok_src.join("data").join("focusflow_2026.db"), "一行历史");
    let s = copy_data_tree(&ok_src, &ok_dst);
    assert!(
        s.errors.is_empty(),
        "夹具前提：正常那棵不该报错，实得 {:?}",
        s.errors
    );
    assert_eq!(s.copied, 1, "夹具前提：真的要搬到一个文件");
    verify_copy(&ok_src, &ok_dst).expect("复制过且核对得上的那棵该放行");

    // 观察带：`data` 这一棵换成一个读不出真身的自指 junction
    let bad_src = app.path().join("bad_src");
    let bad_dst = app.path().join("bad_dst");
    std::fs::create_dir_all(&bad_src).unwrap();
    if !paths::test_self_loop_junction(&bad_src.join("data")) {
        eprintln!("这台机器建不出自指 junction ⇒ 这一条没测过，只是跳过了");
        return;
    }
    let s2 = copy_data_tree(&bad_src, &bad_dst);
    let text2 = s2.errors.join("\n");
    assert!(
        !s2.errors.is_empty(),
        "问不出「这一棵在不在」必须报错，不许与「本来没有」共用一个跳过"
    );
    assert!(
        text2.contains("问不出") && text2.contains("一个文件都没复制"),
        "错误要点名是哪一棵、这次搬了几个，实得: {text2}"
    );
    assert_eq!(s2.copied, 0, "夹具前提：这一棵一个都没搬成");
    let why =
        verify_copy(&bad_src, &bad_dst).expect_err("没核对过这一棵就不许说「敢删源」，实得 Ok");
    assert!(
        why.to_string().contains("不敢删源"),
        "要说清是「没能核对所以不许删源」，实得: {why}"
    );
}

/// 数据树**内部**的 junction：entry.file_type() 把它报成 symlink，旧复制/核对
/// 两侧都静默 continue，删源那一步再把链接本身摘掉，回执念「旧目录已清空」。
/// 现在必须在复制侧就报错，让整笔迁移停在「源侧一个字不动、标记保留」那一档。
#[test]
fn a_junction_inside_the_data_tree_blocks_the_delete_gate() {
    let _lock = paths::test_app_dir_lock();
    let app = paths::test_app_dir("dl_inner_junction");
    let src = app.path().join("src");
    let dst = app.path().join("dst");
    std::fs::create_dir_all(src.join("data")).unwrap();
    fs_write(&src.join("data").join("focusflow_2026.db"), "一行历史");
    if !paths::test_self_loop_junction(&src.join("data").join("linked")) {
        eprintln!("这台机器建不出 junction ⇒ 这一条没测过，只是跳过了");
        return;
    }

    let s = copy_data_tree(&src, &dst);
    let text = s.errors.join("\n");
    assert!(
        !s.errors.is_empty(),
        "链接条目被静默跳过 ⇒ 删源闸会放行，回执却说旧目录已清空"
    );
    assert!(
        text.contains("符号链接") || text.contains("重解析"),
        "错误里没点名是链接条目: {text}"
    );

    let err = migrate_data_tree(&src, &dst).expect_err("链接没搬成时必须放弃整笔迁移");
    assert!(
        err.contains("符号链接") || err.contains("重解析") || err.contains("普通文件"),
        "整笔迁移的错误里没带出链接那一条: {err}"
    );
    assert!(src.join("data").is_dir(), "迁移失败时源侧一个字都不许动");
}
