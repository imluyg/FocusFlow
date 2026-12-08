/// 「按日期清理」这颗按钮不许自己拼结论。同一次清理在命令行说「清理未完成」、
/// 在按钮上说「已清理 N 条」，就是两把尺子的形状；而那句还漏了单位
/// （`deleted` 数的是"每天每键一行"，2026-10-26 实测对应 1,166,643 次活动）。
/// 查的是**调用形态**：句子由 core 的 `cleanup_line` 说一遍，这里只许调用。
#[test]
fn the_cleanup_button_defers_to_the_core_sentence() {
    // O1.1：那颗按钮的接线已随设置页拆到 `settings_page.rs`，扫「不含 ui」夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let local = ["format!(\"", "已清理"].concat();
    assert!(
        !prod.contains(local.as_str()),
        "生产代码里又出现本地拼的那句清理结论了：要走 cleanup_line"
    );
    let call = ["cleanup_line", "("].concat();
    assert_eq!(
        prod.matches(call.as_str()).count(),
        1,
        "只许有那一处调用（按钮），数量变了说明接线动过"
    );
}

#[test]
fn the_cleanup_button_flushes_pending_before_deleting_history() {
    // O1.1：`run_action` 搬到了 `app_actions.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod.find("let line = match which").expect("执行分支不见了");
    let arm = prod[start..].find("2 => {").expect("清理分支不见了") + start;
    let end = prod[arm..].find("6 => {").expect("清理分支的边界") + arm;
    let flat: String = prod[arm..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let flush = flat
        .find("flush_for_backup()")
        .expect("清理前没把写线程增量逼出去");
    let delete = flat
        .find("cleanup_old_data(30)")
        .expect("清理按钮没接 core 清理");
    assert!(flush < delete, "必须先确认落库，再 DELETE 历史");
    assert!(
        flat.contains("BatchFlush::Missed") && flat.contains("清理未执行"),
        "flush 失败时必须拒绝删除并说明原因"
    );
}
