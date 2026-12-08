/// 「打开数据目录」这个按钮不许自己起 Explorer。
///
/// 症状只在 `data_home` 写成正斜杠形式时露出来（README 里就那么写着，core 也一路容忍）：
/// `explorer C:/…` 开出来的是「文档」，不报错、不提示，日志还写着「打开数据目录：C:/…」，
/// 于是用户以为数据在文档里。本机 2026-10-30 实测三种写法，只有反斜杠那一版开到目标。
/// 斜杠与引号那把尺子在 `focusflow_core::reveal` 里已经有一份了，这里只许调用。
#[test]
fn the_data_dir_button_reuses_the_explorer_ruler() {
    // O1.1：`open_data_dir` 搬到了 `app_misc.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let body = &prod[prod
        .find("fn open_data_dir(")
        .expect("open_data_dir 不见了")..];
    let body = &body[..body
        .find("\n    }")
        .expect("open_data_dir 的函数体结束不见了")];
    assert!(
        body.contains("reveal::open_dir("),
        "「打开数据目录」不再走 core 那把斜杠尺子: {body}"
    );
    assert!(
        !body.contains("Command::new(\"explorer\")"),
        "这里又自己起了一次 Explorer：斜杠与引号的规矩从此有两份"
    );
}
