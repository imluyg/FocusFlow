/// `main.rs` 本体 + 已从它拆出的原生模块（`pin.rs`、`hotkey_tray.rs`、`date_picker.rs`、`report.rs`），
/// **不含 `ui/`**。
///
/// 按出现次数钉接口的守卫用这一条：拆文件不改变计数口径，`ui/` 里同名的调用也不会被误计。
/// 新拆一个原生模块时**必须**加进下面这份清单（漏加的症状是那一半守卫当场假红）。
pub fn prod_src_without_ui() -> String {
    let main = include_str!("../main.rs").replace("\r\n", "\n");
    let cut = main.find("#[cfg(test)]").expect("测试模块的起点找不到了");
    let mut out = String::new();
    for f in [
        include_str!("../pin.rs"),
        include_str!("../hotkey_tray.rs"),
        include_str!("../date_picker.rs"),
        include_str!("../floating_wire.rs"),
        include_str!("../heat.rs"),
        include_str!("../layout.rs"),
        include_str!("../plugin_view.rs"),
        include_str!("../report.rs"),
        include_str!("../app_boot.rs"),
        include_str!("../app_paint.rs"),
        include_str!("../app_plugins.rs"),
        include_str!("../app_clipboard.rs"),
        include_str!("../app_click.rs"),
        include_str!("../app_misc.rs"),
        include_str!("../app_actions.rs"),
        include_str!("../app_edit.rs"),
        include_str!("../app_input.rs"),
        include_str!("../detail_layer.rs"),
        include_str!("../edit_host.rs"),
        include_str!("../screen.rs"),
        include_str!("../settings_page.rs"),
        include_str!("../window_chrome.rs"),
    ] {
        out.push_str(&f.replace("\r\n", "\n"));
        out.push('\n');
    }
    out.push_str(&main[..cut]);
    out
}
pub fn prod_src() -> String {
    let mut out = String::new();
    for f in [
        include_str!("../ui/theme.rs"),
        include_str!("../ui/render.rs"),
        include_str!("../ui/widgets.rs"),
        include_str!("../ui/views/mod.rs"),
        include_str!("../ui/views/placeholder.rs"),
        include_str!("../ui/views/plugins.rs"),
        include_str!("../ui/views/board.rs"),
        include_str!("../ui/views/clipboard.rs"),
        include_str!("../ui/views/detail.rs"),
        include_str!("../ui/views/analytics.rs"),
        include_str!("../ui/views/settings.rs"),
        include_str!("../ui/views/table.rs"),
        include_str!("../ui/dialogs.rs"),
        include_str!("../ui/wndproc.rs"),
    ] {
        out.push_str(&f.replace("\r\n", "\n"));
        out.push('\n');
    }
    out.push_str(&prod_src_without_ui());
    out
}
