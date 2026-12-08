fn flat(src: &str) -> String {
    src.replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

#[test]
fn the_switch_pause_row_and_tray_read_the_listening_bit() {
    let code = flat(&crate::src_scan_util::prod_src());
    // 五处生产读点：设置页开关/暂停行、托盘提示（现在走 tray_tooltip_with 的入参）、
    // CPM 计时、托盘菜单勾选。托盘提示那一处以前是把 if collect::is_listening()
    // 直接写在排版里，后来拆成 tray_tooltip_with(.., listening, ..) 的单测核；
    // 旧针脚因此只在这条用例【自己的源码】里命中（扫全 main.rs 时代的自我匹配）。
    // O1.1 把 wndproc 搬走、改扫 prod_src() 之后这个假绿才露出来，这里一并更正。
    for needle in [
        "collector_on:collect::is_listening(),",
        "letmsg=if!collect::is_listening(){",
        "tray_tooltip_with(today,collect::is_listening(),",
        "letcpm_now=ifcollect::is_listening()&&!collect::is_paused()",
        "ifcollect::is_listening(){\"on\"}else{\"off\"}",
    ] {
        assert!(
            code.contains(needle),
            "这一处又读回了 is_started：{needle}（停用之后它仍为 true）"
        );
    }
}

#[test]
fn the_floating_pill_reads_the_listening_bit() {
    let src = crate::floating::prod_src();
    let code = flat(&src);
    assert!(
        code.contains("crate::collect::is_listening(),"),
        "悬浮窗把「起来过」当成「在计」"
    );
    assert!(!code.contains("crate::collect::is_started(),"));
}
