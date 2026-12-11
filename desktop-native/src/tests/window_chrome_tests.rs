use super::*;

/// 三颗按钮必须贴在右上角、彼此不重叠、整条高度落在标题带里（不伸进内容区），
/// 也不许压到周期药丸那一行（y=48 起）。
#[test]
fn the_three_caption_buttons_sit_at_the_top_right_without_overlapping() {
    let w = 1200.0;
    let b = win_buttons(w);
    assert_eq!(b[0].left, w - WIN_BTN_W * 3.0);
    assert_eq!(b[2].right, w);
    for (i, r) in b.iter().enumerate() {
        assert_eq!(r.top, 0.0);
        assert_eq!(r.bottom, WIN_BTN_H);
        assert_eq!(r.right - r.left, WIN_BTN_W);
        if i > 0 {
            assert_eq!(b[i - 1].right, r.left, "第 {i} 颗按钮与左边那颗重叠了");
        }
    }
    assert!(b[0].bottom <= TITLEBAR_H, "按钮比标题带还高");
    assert!(b[0].bottom <= 48.0, "按钮伸进了周期药丸那一行");
}

/// 命中按按钮自己的矩形来：右到左依次是关闭 / 最大化 / 最小化，
/// 标题带左侧与按钮下方都不算按钮（否则拖窗会被按钮吃掉）。
#[test]
fn the_caption_buttons_answer_on_their_own_rects() {
    let w = 1200.0;
    assert_eq!(win_button_at(w, w - 20.0, 10.0), Some(2));
    assert_eq!(win_button_at(w, w - 60.0, 10.0), Some(1));
    assert_eq!(win_button_at(w, w - 110.0, 10.0), Some(0));
    assert_eq!(win_button_at(w, 300.0, 20.0), None);
    assert_eq!(win_button_at(w, w - 20.0, 60.0), None);
}

/// 设备详情弹窗是页面模态，不是窗口模态：右上角三颗必须照常归窗口。
///
/// 拆掉原生标题条之前那三颗在窗口外面，弹窗再大也压不到它们；搬进客户区之后
/// "谁在最上面"只剩这一段代码说了算，而当时弹窗分支排在了按钮之前——症状是弹窗
/// 开着时点最小化/最大化/关闭只关掉弹窗，要关程序得点两下。
#[test]
fn the_detail_modal_does_not_swallow_the_window_buttons() {
    let w = 1200.0;
    // 三颗各自的中点，弹窗开着也照样点名到按钮。
    for (i, dx) in [(0u8, 115.0f32), (1, 69.0), (2, 23.0)] {
        assert_eq!(
            top_owner(true, w, w - dx, 20.0),
            TopOwner::WinBtn(i),
            "弹窗开着时第 {i} 颗按钮被吞掉了"
        );
    }
    // 弹窗仍然吃得到页面那一片：只有按钮那一格例外。
    assert_eq!(top_owner(true, w, 600.0, 400.0), TopOwner::DetailModal);
    assert_eq!(top_owner(true, w, 300.0, 20.0), TopOwner::DetailModal);
    // 弹窗没开时同一格是页面。
    assert_eq!(top_owner(false, w, 600.0, 400.0), TopOwner::Page);
    assert_eq!(top_owner(false, w, w - 23.0, 20.0), TopOwner::WinBtn(2));
    // 按钮带之外的标题带（y>=40）不算按钮：它要交回系统当拖动带。
    assert_eq!(top_owner(true, w, w - 23.0, 42.0), TopOwner::DetailModal);
}

/// 接线腿：这一层只许由 `top_owner` 一处决定，画图/悬停/点击三条路读同一份。
/// 上面那条行为判据盯得住 `top_owner` 自己排序，盯不到"某条路绕过它又抄了一遍
/// 弹窗判据"——那条只能钉调用形态。
#[test]
fn only_one_place_decides_who_is_on_top() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 一份定义 + 两处调用：`top_owner` 决定归谁，`WM_NCHITTEST` 只问"这颗按钮要不要
    // 交回客户区"。多出来的一眼就是有人绕过 top_owner 自己排了一遍弹窗。
    assert_eq!(
        prod.matches("win_button_at(").count(),
        3,
        "`win_button_at` 的生产调用点不再是 top_owner + WM_NCHITTEST 这两处了"
    );
    assert_eq!(
        prod.matches("top_owner(self.detail.is_some(), w, x, y)")
            .count(),
        2,
        "悬停与点击两条路里有一条不再问 top_owner 谁在最上面了"
    );
    // 点击那条路必须先在 top_owner 之后才碰弹窗矩形。
    let click = &prod[prod.find("fn on_click(").expect("on_click 不见了")..];
    let owner = click
        .find("top_owner(")
        .expect("on_click 不再问谁在最上面这一层");
    // 弹窗矩形改由 `DetailView::rects` 统一给（设备/应用两页各一份几何）：这里钉的是
    // "点击那条路仍先问 top_owner、再碰弹窗"这个顺序，不是某一份具体几何的出处。
    let rects = click
        .find("let (dialog, close) = d.rects(w, h);")
        .expect("on_click 里弹窗那一段不见了");
    assert!(
        owner < rects,
        "弹窗那一段又排回窗口按钮之前（top_owner 在 {owner}，弹窗矩形在 {rects}）"
    );
}

/// 右上角那一格归缩放，不归按钮。
///
/// 三颗按钮一直画到窗口右沿，而可拖动的边框带也是那 8 DIP：按钮先吃的话
/// "右上角拖不动、顶边在按钮那一段也拖不动"，原生标题条时代这条优先级是系统给的。
#[test]
fn the_frame_band_grabs_the_corner_before_the_caption_buttons() {
    let (w, h) = (1200.0f32, 860.0f32);
    let (bx, by) = (8.0f32, 8.0f32);
    // 右沿 8 DIP 从上到下都是缩放带，压在关闭按钮那一段也一样。
    assert_eq!(nc_hit_code(false, w, h, bx, by, w - 4.0, 20.0), HTRIGHT);
    assert_eq!(nc_hit_code(false, w, h, bx, by, w - 4.0, 4.0), HTTOPRIGHT);
    // 顶边 8 DIP 压在最大化和最小化那两颗上：给 HTTOP（系统才有拖动/双击的入口）。
    assert_eq!(nc_hit_code(false, w, h, bx, by, w - 69.0, 3.0), HTTOP);
    assert_eq!(nc_hit_code(false, w, h, bx, by, w - 115.0, 3.0), HTTOP);
    // 按钮内侧照旧是客户区——验收脚本点的就是这几格。
    for dx in [20.0f32, 69.0, 115.0] {
        assert_eq!(
            nc_hit_code(false, w, h, bx, by, w - dx, 20.0),
            HTCLIENT,
            "离右沿 {dx} DIP 那点不再归按钮了"
        );
    }
    // 最大化时没有边框带：右沿那一格还给按钮。
    assert_eq!(nc_hit_code(true, w, h, bx, by, w - 4.0, 20.0), HTCLIENT);
    assert_eq!(nc_hit_code(true, w, h, bx, by, 4.0, 300.0), HTCLIENT);
    // 标题带与页面本体。
    assert_eq!(nc_hit_code(false, w, h, bx, by, 300.0, 20.0), HTCAPTION);
    assert_eq!(nc_hit_code(false, w, h, bx, by, 300.0, 300.0), HTCLIENT);
    assert_eq!(nc_hit_code(false, w, h, bx, by, 4.0, 300.0), HTLEFT);
    assert_eq!(nc_hit_code(false, w, h, bx, by, 300.0, h - 3.0), HTBOTTOM);
}

/// 接线腿：窗口过程只许问 `nc_hit_code` 这一份顺序（钉调用形态，不是钉函数名出现过）。
#[test]
fn the_window_procedure_asks_the_same_hit_order() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        prod.matches("nc_hit_code(zoomed, cw, ch, bx, by, x, y)")
            .count(),
        1,
        "窗口过程不再把命中顺序交给 nc_hit_code 了（或在别处又复刻了一遍）"
    );
    let ht = &prod[prod.find("WM_NCHITTEST => {").expect("WM_NCHITTEST 不见了")..];
    let ht = &ht[..ht
        .find("WM_NCACTIVATE =>")
        .expect("WM_NCHITTEST 的尾巴不见了")];
    assert!(
        !ht.contains("win_button_at(") && !ht.contains("HTTOPLEFT"),
        "窗口过程里又复刻了一遍命中顺序（按钮尺子或八向判断），nc_hit_code 不再是唯一那一份"
    );
    assert!(
        ht.contains("let zoomed = ") && ht.contains("frame_thickness(hwnd)"),
        "WM_NCHITTEST 没把\"最大化\"与边框厚度交给 nc_hit_code"
    );
}
