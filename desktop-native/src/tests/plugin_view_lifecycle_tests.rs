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
    // 内置页面在 `pm` 里查不到（它根本没进 Lua），所以这一问要放它一马；
    // 其余插件照旧：文件没了就收掉，否则屏上是清单、点击全被吞。
    assert!(
        flat.contains(
            "if!alive&&!self.panels.has(&name){self.plugin_open=None;self.reset_plugin_view_state();}"
        ),
        "重扫那一头：插件没了没有收掉 plugin_open —— 屏上是清单，点击全被吞"
    );
}
