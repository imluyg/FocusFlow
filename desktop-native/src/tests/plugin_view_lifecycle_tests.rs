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
        flat.contains("letSome((n,view))=pvelse{self.close_panel_view(\"missing_view\");"),
        "点击那一头：视图取不出来时没有收掉 plugin_open —— 清单会被吞掉所有点击"
    );
    // 「重扫那一头」随热重载一起没了（P5 拆掉插件运行时），只剩点击这一头要钉。
}

/// R-14：清单行悬停要亮，而且亮的那一格与点得到的那一格是同一个矩形。
///
/// 原生化时把 `Ctl::PluginPage` 漏在悬停映射之外：清单行点得到、却没有任何悬停反馈。
/// 这条同时钉几何（画/命中/点击共用 `builtin_page_rect`）与两处接线。
#[test]
fn the_builtin_page_rows_hover_and_click_the_same_rect() {
    for i in 0..4 {
        let r = crate::builtin_page_rect(900.0, 200.0, i);
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        for j in 0..4 {
            let o = crate::builtin_page_rect(900.0, 200.0, j);
            let inside = cx > o.left && cx < o.right && cy > o.top && cy < o.bottom;
            assert_eq!(inside, i == j, "第 {i} 行的中心落进了第 {j} 行");
        }
    }

    let flat = prod();
    assert!(
        flat.contains("Some(Ctl::PluginPage(i))=>Some(iasusize)"),
        "悬停映射里没有 PluginPage：行会「点得到、却不亮」"
    );
    assert!(
        flat.contains(
            "draw_plugins(p,w,h,panel_entries,matchvs.ctl{Some(Ctl::PluginPage(i))=>Some(iasusize)"
        ),
        "清单绘制没有按 `Ctl::PluginPage` 的行号点亮"
    );
}

/// 清单行右侧的 置顶/上移/下移 三颗按钮必须在自己的行内、互不重叠，
/// 也不能压到行尾的「打开」那一格。
#[test]
fn the_builtin_page_reorder_buttons_stay_inside_their_row() {
    let w = 1200.0;
    let top = crate::content_top(crate::V_PLUGINS) + 44.0;
    let r = crate::builtin_page_rect(w, top, 0);
    let a = crate::builtin_page_actions(w, top, 0);
    for (name, b) in [("pin", a.pin), ("up", a.up), ("down", a.down)] {
        assert!(
            b.left >= r.left && b.right <= r.right && b.top >= r.top && b.bottom <= r.bottom,
            "{name} 按钮越出了行矩形: {b:?} vs {r:?}"
        );
    }
    assert!(
        a.pin.right < a.up.left && a.up.right < a.down.left,
        "排序按钮互相重叠"
    );
    assert!(
        a.down.right <= r.right - 60.0,
        "排序按钮压到了行尾的「打开」那一格"
    );
    assert_eq!(a.pin, crate::builtin_page_actions(w, top, 0).pin);
}

/// R-15：`refresh_ms() == 0` 是「不按时间自刷」，不是「每 0ms 到期」。
///
/// 旧 `Cadence::due` 对 0 答 false；原生化后写成 `elapsed >= ms`，将来任何一页把
/// `refresh_ms()` 填 0 就会每 100ms 重算一次（库查询翻十倍，屏上一个数都不变）。
#[test]
fn a_zero_refresh_interval_never_becomes_every_tick() {
    use crate::app_plugins::panel_refresh_due;
    assert!(!panel_refresh_due(0, 0), "0 = 不自刷");
    assert!(
        !panel_refresh_due(0, 10_000),
        "0 不许在过了很久之后变成「到点」"
    );
    assert!(!panel_refresh_due(1000, 999));
    assert!(panel_refresh_due(1000, 1000));
    assert!(panel_refresh_due(1000, 1500));

    let flat = prod();
    assert!(
        flat.contains("panel_refresh_due(ms,self.panel_refreshed_at.elapsed().as_millis()asu64)"),
        "`panel_view_due` 没走这同一句（自己再写一遍就漏了 0 这一档）"
    );
}

/// 汉字统计已经升为顶部一级页签：切换视图时要装入同一份页面状态，离开时收掉，
/// 菜单/滚动/下拉读的仍是 `plugin_open` + `panel_view` 这一套，不再靠内置清单行进入。
#[test]
fn the_hanzi_primary_tab_opens_and_closes_shared_panel_state() {
    let flat = prod();
    for needle in [
        "ifself.view==V_HANZI&&i!=V_HANZI{self.close_top_tab_panel();}",
        "ifi==V_HANZI{self.open_hanzi_tab();}",
        "V_PLUGINS|V_HANZI=>",
        "V_HANZI=>matchplugin_view{Some((_id,title,view))=>{draw_top_panel_view(p,w,h,title,view,pv_scroll,plugin_sel,vs,tip);}",
    ] {
        assert!(
            flat.contains(needle),
            "一级汉字统计页的接线缺了一段：{needle}"
        );
    }
    assert_eq!(
        flat.matches("V_PLUGINS|V_HANZI=>").count(),
        3,
        "命中、滚轮与盘键目标三路都要认汉字统计页（与内置页面共用）"
    );
}
