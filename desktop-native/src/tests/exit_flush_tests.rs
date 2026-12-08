/// 接线腿：GUI 退出这条路上必须显式收一次日志，而且要排在停采集**之后**。
///
/// 摘掉这一句的症状不在屏上、在排查现场：日志走 non_blocking 通道，`WorkerGuard`
/// 躺在 static 里不会自己析构，于是「数据库已关闭」「退出备份成/没成」这几条
/// 每次退出都留在缓冲区里没了 —— 而查崩溃与"退不干净"靠的正是日志的尾巴。
/// CLI 那条路早就显式收了，原生端当时漏下。
#[test]
fn quitting_the_gui_flushes_the_log_after_the_writer_stops() {
    // O1.1：`quit_app` 已拆到 `floating_wire.rs`。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let fn_at = prod
        .find("fn quit_app(hwnd: HWND)")
        .expect("quit_app 不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let rest = &prod[fn_at..];
    let end = rest.find("\n}\n").expect("quit_app 的函数体切不出来");
    let body = &rest[..end];
    let need = ["focusflow_core::logger", "::shutdown();"].concat();
    assert_eq!(
        body.matches(need.as_str()).count(),
        1,
        "退出这条路上要且只有一处显式收日志"
    );
    let collect_at = body
        .find("collect::shutdown(")
        .expect("停采集那一步不见了（它没了这条次序判据就没意义）");
    let logger_at = body.find(need.as_str()).expect("收日志那一步不见了");
    assert!(
        logger_at > collect_at,
        "收日志必须排在停采集之后，否则「数据库已关闭」那几条根本没写进来：\
             collect={collect_at} logger={logger_at}"
    );
}
