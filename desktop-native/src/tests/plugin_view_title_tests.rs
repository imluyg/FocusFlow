use super::{plugin_view_title_rect, rect};

#[test]
fn the_plugin_view_title_is_clipped_to_the_card_not_a_fixed_420() {
    let card = rect(16.0, 208.0, 900.0, 500.0);
    let back = rect(card.left + 16.0, card.top + 12.0, 64.0, 24.0);
    let t = plugin_view_title_rect(card, back);
    assert_eq!(t.left, back.right + 12.0);
    assert!(
        t.right <= card.right - 16.0 + 0.01,
        "标题格超出卡片右边：{t:?}"
    );
    assert!(
        t.right - t.left >= 400.0,
        "900 宽的卡片给标题的格子太窄：{}",
        t.right - t.left
    );

    // 接线：画那一头按这一格夹，而不是把长文本原样画出去。
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("plugin_view_title_rect(card, back)"),
        "带返回钮的标题格没走共用的那一份"
    );
    assert!(
        prod.contains("card.right - card.left - 32.0"),
        "一级页标题没有按卡宽夹住"
    );
    assert!(
        prod.contains("&p.clip(&title, &p.fmt.body, title_rect.right - title_rect.left)"),
        "插件视图标题没夹宽：长标题会画到卡片外"
    );
}
