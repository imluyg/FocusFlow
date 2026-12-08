use super::*;

fn prod() -> String {
    crate::src_scan_util::prod_src()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 还原那一步只有这条规则兜底：存下的矩形可能在屏幕外（拔了副屏、换了分辨率）。
/// 夹的次序也是判据 —— 先夹坐标再夹尺寸，"比屏幕还宽"的存档会把左边顶出屏外。
#[test]
fn a_saved_rect_is_clamped_back_into_the_work_area() {
    let work = (0, 0, 1920, 1040);
    assert_eq!(
        clamp_main_rect(work, (300, 150, 1200, 860), 480, 360),
        (300, 150, 1200, 860),
        "本来就完整可见的窗口不许被挪"
    );
    assert_eq!(
        clamp_main_rect(work, (5000, 5000, 1200, 860), 480, 360),
        (720, 180, 1200, 860),
        "右下角之外的窗口要推回来，且右下边贴住工作区"
    );
    assert_eq!(
        clamp_main_rect(work, (-500, -400, 1200, 860), 480, 360),
        (0, 0, 1200, 860),
        "拔掉左边那块屏之后，负坐标要被收回来"
    );
    assert_eq!(
        clamp_main_rect(work, (100, 100, 3000, 2000), 480, 360),
        (0, 0, 1920, 1040),
        "比屏幕还大的存档要先缩到工作区、再贴左上角"
    );
    assert_eq!(
        clamp_main_rect(work, (100, 100, 10, 10), 480, 360),
        (100, 100, 480, 360),
        "小到抓不住的尺寸要抬到下限"
    );
    let left_monitor = (-1920, 0, 0, 1040);
    assert_eq!(
        clamp_main_rect(left_monitor, (-2000, 100, 1200, 860), 480, 360),
        (-1920, 100, 1200, 860),
        "副屏在主屏左边时负的原点是合法工作区"
    );
}

/// 存档是逻辑像素 + 存盘时的缩放：还原按存档里那个倍数换回物理像素，
/// 不能拿建完窗问到的 DPI 去猜（多屏缩放不同时会猜错屏）。
#[test]
fn the_saved_scale_is_used_to_restore_physical_pixels() {
    let st = MainWindowState {
        left: 100.0,
        top: 50.0,
        width: 1000.0,
        height: 700.0,
        scale: 1.0,
        maximized: false,
    };
    assert_eq!(physical_rect_of(&st), (100, 50, 1000, 700));
    assert_eq!(
        physical_rect_of(&MainWindowState { scale: 1.5, ..st }),
        (150, 75, 1500, 1050)
    );
    assert_eq!(
        physical_rect_of(&MainWindowState { scale: 0.0, ..st }),
        (100, 50, 1000, 700),
        "缩放坏掉时按 100% 算，别把窗口缩成一条缝"
    );
}

/// 接线腿：启动要读存档、三条保存路径都要在，"退出前保存"还得排在销毁窗口之前。
#[test]
fn the_geometry_is_restored_at_startup_and_written_on_every_exit_path() {
    let prod = prod();
    assert_eq!(
        prod.matches("let saved_window = focusflow_core::window_state::load();")
            .count(),
        1,
        "启动读存档应当只有一处（另一处是保存时用来补正常位置的读）"
    );
    assert_eq!(
        prod.matches("save_main_geometry(hwnd);").count(),
        3,
        "保存点应当是「拖完 / 最大化换档 / 退出」各一处"
    );
    let at = prod
        .find("fn quit_app(hwnd: HWND)")
        .expect("quit_app 不见了");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n}\n").expect("quit_app 的函数体切不出来")];
    let saved = body
        .find("save_main_geometry(hwnd);")
        .expect("退出前不保存几何：拖完最后一下马上退出就白拖了");
    let destroyed = body
        .find("DestroyWindow(hwnd)")
        .expect("退出路径里没有 DestroyWindow（这条判据的锚变了）");
    assert!(
        saved < destroyed,
        "几何写在销毁窗口之后：那一次已经读不到矩形"
    );
    // 唤窗不再无条件 `SW_RESTORE`：那会把最大化好的窗口压回普通尺寸。
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("ifunsafe{IsIconic(hwnd)}.as_bool(){let_=ShowWindow(hwnd,SW_RESTORE);}"),
        "唤窗又变成无条件 SW_RESTORE 了：最大化好的窗口会被压回普通尺寸"
    );
}
