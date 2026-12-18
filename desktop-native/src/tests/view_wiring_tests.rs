fn prod() -> String {
    crate::src_scan_util::prod_src()
}

fn flat(s: &str) -> String {
    s.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// 页签加了一个，就必须同时加在**三处**：标签表、坐标表、以及分发那一支。
/// 少第三处的症状最难发现 —— 页签画出来了、也点得动，画面却是"这个页面还没做"。
#[test]
fn the_tabs_are_declared_drawn_and_dispatched() {
    let p = prod();
    let start = p
        .find("const VIEWS: [&str; 9]")
        .expect("页签标签表找不到了");
    // 按字符取前缀：按字节切会落在中文中间（本仓踩过一次）。
    let block: String = p[start..].chars().take(400).collect();
    for label in ["\"看板\"", "\"剪贴板\""] {
        assert_eq!(
            block.matches(label).count(),
            1,
            "页签标签应当只有 `VIEWS` 那一份"
        );
    }
    assert!(
        p.contains("fn visible_tabs(show_board: bool) -> Vec<(usize, D2D_RECT_F)>"),
        "页签坐标表不见了：画、悬停、键盘焦点与点击都读它"
    );
    let f = flat(&p);
    let board = f
        .find("V_BOARD=>draw_board_page(p,w,h,snap,vs)")
        .expect("看板页的分发不见了");
    let clip = f
        .find("V_CLIPBOARD=>draw_clipboard_page(p,w,h,clip,vs)")
        .expect("剪贴板页的分发不见了：它会落到 draw_placeholder 那句占位文案");
    let fallback = f
        .find("v=>draw_placeholder(p,w,h,v)")
        .expect("兜底那一支不在了（页签越界时画面会消失）");
    assert!(
        board < fallback && clip < fallback,
        "页签必须排在 `v => draw_placeholder` 兜底**之前**，否则永远走不到"
    );
}

/// 页签顺序：总览在前、配置在最后。顺序一变，命中、快捷键与验收脚本
/// 都会跟着错位，所以这里把九格的先后钉死。
#[test]
fn the_tab_order_starts_with_the_board_and_ends_with_settings() {
    let p = prod();
    let start = p
        .find("const VIEWS: [&str; 9]")
        .expect("页签标签表找不到了");
    // 按字符取前缀：按字节切会落在中文中间（本仓踩过一次）。
    let block: String = p[start..].chars().take(400).collect();
    let want = [
        "\"看板\"",
        "\"键鼠排行\"",
        "\"应用排行\"",
        "\"设备排行\"",
        "\"活跃分析\"",
        "\"汉字统计\"",
        "\"剪贴板\"",
        "\"内置页面\"",
        "\"设置\"",
    ];
    let mut at = 0;
    for label in want {
        let i = block
            .find(label)
            .unwrap_or_else(|| panic!("页签表里没有 {label}"));
        assert!(i >= at, "页签顺序错了：{label} 排到了前一个前面");
        at = i;
    }
}

/// 剪贴板页的数只能从 core 的 `clipboard` 要；桌面端不许自己写 SQL。
#[test]
fn the_clipboard_page_asks_core_and_reloads_on_entry() {
    let f = flat(&prod());
    assert!(
        f.contains("self.clip_page.reload("),
        "进剪贴板页没有重查：翻到的会是上一次离开时的旧列表"
    );
    assert!(
        f.contains("focusflow_core::clipboard::"),
        "剪贴板页没有走 core 的读取口"
    );
    assert_eq!(
        f.matches("SELECT ").count(),
        0,
        "桌面端生产段里出现了 SQL 语句：查库的口子应当只在 core"
    );
}

/// 落地页只读当前周期的快照：不再有独立的看板查询、独立时间胶囊或 30 秒重查。
#[test]
fn the_landing_page_reads_the_snapshot_and_has_no_own_query() {
    let f = flat(&prod());
    assert!(
        f.contains("board::board_view(snap,&period_text(snap.period))"),
        "落地页不再从当前周期的快照取数"
    );
    assert!(
        !f.contains("focusflow_core::dashboard") && !f.contains("dashboard::range_pills"),
        "落地页又接回了独立看板查询/独立范围胶囊"
    );
    assert!(
        !f.contains("self.reload_board()"),
        "落地页又多了自己的重查路径"
    );
}

/// 两列 Top 3 与「查看排行」落到对应的排行页。
#[test]
fn the_landing_rows_go_to_the_matching_ranking_page() {
    let f = flat(&prod());
    assert!(
        f.contains("self.switch_view(hwnd,ifc==0{V_APPS}else{V_KEYS})"),
        "看板的 Top 行/查看排行没有接到排行页"
    );
}

/// R-18：内置页面清单的点击要按同一份几何命中，并把点中的那一页交出去；
/// 关页/换页要把 `PANEL_CLOSED` 发给**上一**页（清提示与草稿）。
#[test]
fn the_builtin_page_list_clicks_and_closes_through_one_path() {
    let f = flat(&prod());
    assert!(
        f.contains("ifhit(builtin_page_rect(w,section_top,i),x,y){")
            && f.contains("letactions=builtin_page_actions(w,section_top,i);")
            && f.contains("self.move_panel_entry(hwnd,i,to);")
            && f.contains("self.open_panel_view(hwnd,entry.id);"),
        "清单点击没有走 `builtin_page_rect` + `open_panel_view(entry.id)`：画与点会各算一套"
    );
    assert!(
        f.contains("panel.action(focusflow_core::panels::PANEL_CLOSED);"),
        "换页/关页时没有把 PANEL_CLOSED 发给上一页：提示与草稿会留在下一帧"
    );
    // 上一页的收尾只认 `panel_was`，别把刚打开的那一页一起收掉。
    assert!(
        f.contains("ifSome(was.clone())!=now_open&&app.panels.has(&was)"),
        "关页收尾没有限定在「上一页」"
    );
}
