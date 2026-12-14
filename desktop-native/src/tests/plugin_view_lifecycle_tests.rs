fn prod() -> String {
    // O1.1：视图/重扫那两头搬到了 `app_plugins.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    crate::src_scan_util::prod_src_without_ui()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

#[test]
fn a_missing_view_closes_the_open_state_in_both_doors() {
    let flat = prod();
    assert!(
        flat.contains(
            "letSome((n,view))=pvelse{self.plugin_open=None;self.reset_plugin_view_state();"
        ),
        "点击那一头：视图取不出来时没有收掉 plugin_open —— 清单会被吞掉所有点击"
    );
    // 「重扫那一头」随热重载一起没了（P5 拆掉插件运行时），只剩点击这一头要钉。
}
