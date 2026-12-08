/// 页签下划线必须按文字实测的宽度画；固定 52px 时两个字和四个字挂同一条线。
#[test]
fn the_tab_underline_is_measured_not_fixed() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !prod.contains("r.left + 52.0"),
        "下划线又回到了固定 52px —— 它应该跟着文字宽度走"
    );
    assert!(
        prod.contains(".measure(label, &p.fmt.body)"),
        "下划线没有量文字宽度：`P::measure` 那一处调用不见了"
    );
}
