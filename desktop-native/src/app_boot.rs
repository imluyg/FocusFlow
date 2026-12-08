//! 启动、托盘图标与 panic 提示（从 `main.rs` 抽出，逻辑未改）。
//!
//! `app_ptr`（`GWLP_USERDATA` 取 App）、`copy_text_to_clipboard`、图标（资源表 → 散文件回退）、
//! 托盘图、panic 提示窗，以及 `main()`：装 panic hook、开库、建窗、跑消息循环、退出收尾。
use crate::*;

// ===== 窗口过程 =====

pub(crate) unsafe fn app_ptr(hwnd: HWND) -> Option<&'static mut App> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut App;
    if p.is_null() {
        None
    } else {
        Some(unsafe { &mut *p })
    }
}

/// 把一段文字放进剪贴板（CF_UNICODETEXT）。
///
/// 实现挪到 core 的 `clipboard::write_text`：那边与监听线程共用同一把"自写抑制"尺子
/// （序号在锁内、关闭之前记录），否则程序自己复制的内容会被剪贴板历史再收一遍。
/// 这里的函数名与调用形态保留给既有接线守卫。
pub(crate) fn copy_text_to_clipboard(_hwnd: HWND, text: &str) -> std::result::Result<(), String> {
    focusflow_core::clipboard::write_text(text)
}

/// 散文件那份图标在哪 —— `build.rs` 的输入，运行时只在**资源表读不到**时才走到这里。
///
/// 发布包不再随 exe 附 `assets\`：图标已经编进镜像的 `RT_GROUP_ICON`（id 1），托盘、标题栏
/// 与资源管理器都先读它。这里留两个落点是为了开发期直接跑 `target\...`（回到仓库那份）
/// 与非 msvc 构建（`build.rs` 不写资源）—— 两个都认，但**只写这一遍**：标题栏、任务栏与
/// 托盘要的是同一颗图，路径各解一遍迟早出现"托盘和标题栏不一样"。
pub(crate) fn app_icon_file() -> Option<std::path::PathBuf> {
    [
        focusflow_core::paths::app_dir()
            .join("assets")
            .join("focusflow.ico"),
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("assets").join("focusflow.ico")))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// 应用图标：先问**自己的镜像**，再问随包的散文件，最后才退系统默认图标。
///
/// `build.rs` 早就把 `assets/focusflow.ico` 编成了 `RT_GROUP_ICON`（资源管理器、快捷方式
/// 里那颗就是它），但这里以前只认散文件 —— 于是"只拷 exe、不拷 `assets\`"这种换版本的
/// 装法上，文件图标是对的、托盘与标题栏却是另一颗，看着就像程序自己画错了。
/// ⚠ `PCWSTR(1usize as *const u16)` 就是 `MAKEINTRESOURCEW(1)`：低位是资源 id、不是地址，
/// 这是 Win32 的约定而非笔误，所以按 lint 说的换成 `std::ptr::dangling` 反而会拿不到资源。
#[allow(clippy::manual_dangling_ptr)]
pub(crate) fn load_app_icon() -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        // MAKEINTRESOURCEW(1)：资源表里那条 `RT_GROUP_ICON` 的 id 就是 1（见 build.rs）。
        if let Ok(h) = LoadIconW(Some(hinst), PCWSTR(1usize as *const u16)) {
            return h;
        }
        if let Some(p) = app_icon_file() {
            let wide: Vec<u16> = p
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(h) = LoadImageW(
                None,
                PCWSTR(wide.as_ptr()),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            ) {
                return HICON(h.0);
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

/// 托盘那颗图：先取 exe 自己资源表里那份（`build.rs` 把 `assets/focusflow.ico` 编成了
/// `RT_GROUP_ICON`，id 就是 1），再退随包的散文件，两处都没有才退代码画的那颗圆点。
///
/// 现场起因：他把新 exe 单独拷进安装目录、没带 `assets\` —— 资源管理器里是蓝底白 F，
/// 托盘里却是另一颗，而同一颗图一直就在这个镜像里，只是运行时没人读它（"同一颗图两条
/// 取法，少接的那一条恰好是屏上走的那一条"）。
///
/// 按系统的"小图标"尺寸取档（100% 缩放下 16 像素，那份 `.ico` 里正好有 16 那一档 ⇒
/// 不是把 32 硬压小）。`from_resource` 与 `from_path` 用的是同一个解码器 ⇒ 颜色与 alpha
/// 不经过第二把尺子（贴图过曝那次事故的原因就是多了一道转换）。
pub(crate) fn tray_icon_image() -> std::result::Result<Icon, String> {
    let px = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let side = if px > 0 { px as u32 } else { 16 };
    if let Ok(icon) = Icon::from_resource(1, Some((side, side))) {
        return Ok(icon);
    }
    let path =
        app_icon_file().ok_or_else(|| "镜像资源与 assets/focusflow.ico 都没读到".to_string())?;
    Icon::from_path(path, Some((side, side))).map_err(|e| format!("{e}"))
}

/// panic hook 的可见出口：进程只剩最后一口气时，至少让用户知道发生了什么。
///
/// 不挂父窗口：panic 可能发生在窗口还没建好、或已经销毁的时候。
pub(crate) fn show_panic_notice(text: &str) {
    let text = windows::core::HSTRING::from(text);
    unsafe {
        MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            w!("FocusFlow 遇到内部错误"),
            MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONERROR.0),
        );
    }
}

pub(crate) fn main() -> windows::core::Result<()> {
    // 插件看到的「程序版本」是 native 的产品版本，不是 core 包自己的版本号。
    focusflow_core::paths::set_product_version(env!("CARGO_PKG_VERSION"));
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // 单实例：互斥体活到进程结束（句柄 drop 即关闭，退出时自然释放）。
    let Some(_mutex) = already_running() else {
        return Ok(());
    };

    ACCEPTANCE.store(
        std::env::var("FOCUSFLOW_ACCEPTANCE").as_deref() == Ok("1"),
        std::sync::atomic::Ordering::Relaxed,
    );

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let app_icon = load_app_icon();
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinstance.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hIcon: app_icon,
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    unsafe {
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_win32());
        }
    }

    // 静默启动必须在**建窗之前**定下来：带着 WS_VISIBLE 建，创建那一下就已经画出来了。
    let hidden = hidden_at_startup(
        &std::env::args().skip(1).collect::<Vec<_>>(),
        start_to_tray_cfg(),
    );
    GLASS_ON_FIRST_SHOW.store(hidden, std::sync::atomic::Ordering::Relaxed);
    // 上一次的窗口矩形（逻辑像素）。没有文件 / 存档坏了就回默认那一组：新装用户看到的
    // 仍是接这根线之前的那副样子。
    let saved_window = focusflow_core::window_state::load();
    let start_maximized = saved_window.as_ref().is_some_and(|s| s.maximized);
    MAIN_MAXIMIZED.store(start_maximized, std::sync::atomic::Ordering::Relaxed);
    // 静默启动时窗口建出来是隐藏的：最大化不能在建窗这一下做（那会直接把窗口亮出来），
    // 欠的这一次由 `bring_to_front` 在第一次唤出时补。
    MAIN_MAXIMIZE_ON_SHOW.store(
        hidden && start_maximized,
        std::sync::atomic::Ordering::Relaxed,
    );
    // 存档里带着"量这组坐标时那块屏的缩放"，直接换成物理像素建窗；
    // 建完只需要把可能落在屏幕外的矩形夹回来。没有存档时，默认的 1200×860 也是
    // **逻辑像素**，要按系统 DPI 换成物理像素，否则 150% 下首启会开出一个偏小的窗。
    let initial_scale = saved_window
        .as_ref()
        .map(|s| s.scale)
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or_else(|| dpi_scale_from(unsafe { GetDpiForSystem() }));
    let (init_x, init_y, init_w, init_h) = match &saved_window {
        Some(st) => physical_rect_of(st),
        None => {
            let mut defaults = MainWindowState::defaults();
            defaults.scale = initial_scale;
            physical_rect_of(&defaults)
        }
    };
    let style = if hidden {
        WS_OVERLAPPEDWINDOW
    } else {
        WS_OVERLAPPEDWINDOW | WS_VISIBLE
    };
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            w!("FocusFlow"),
            style,
            init_x,
            init_y,
            init_w,
            init_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?
    };

    // 创建窗口时那条 WM_NCCALCSIZE 的 wParam 是 FALSE（系统按"带标题条"给出的建议值），
    // 强制重算一次框架，才会走 TRUE 那条把客户区撑满整窗 —— 拆原生标题条的标准触发点。
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }

    // 建完之后无条件夹一次：换分辨率、拔掉副屏之后上次坐标可能整块在屏幕外；
    // **首次启动**的默认 1200×860 在 125% 笔记本上也比工作区大，不夹就会把底部
    // 状态行和任务栏一起压出屏。下限取 `min_track_px`，小屏上它会自动退到工作区。
    let work = work_area_near_window(hwnd);
    let work_w = (work.2 - work.0).max(1);
    let work_h = (work.3 - work.1).max(1);
    // 存档里的缩放可能是另一块屏的；这条下限同时再按**当前窗口**的 DPI 夹一次，
    // 免得从 100% 屏搬到 125% 屏时把窗口还原成低于版面的尺寸。
    let (min_w, min_h) = min_track_px(initial_scale.max(dpi_scale_of(hwnd)), work_w, work_h);
    let target = clamp_main_rect(work, (init_x, init_y, init_w, init_h), min_w, min_h);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            target.0,
            target.1,
            target.2,
            target.3,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    let app = Box::into_raw(Box::new(App::new(hwnd, false)?));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        if hidden {
            // 静默那一趟不唤窗、也不贴材质（贴了白贴，见 `GLASS_ON_FIRST_SHOW`），欠的这一次
            // 由 `bring_to_front` 在第一次真的唤出时补。托盘照旧在 —— 它是这扇窗唯一的入口。
            tracing_note("静默启动：只进托盘（命令行 --hidden 或 [gui] start_to_tray）");
        } else {
            // 存档说上次是最大化：`SW_SHOWMAXIMIZED` 连显示一起做，别先显示再最大化（会闪一下
            // 普通尺寸的版面）。
            let _ = ShowWindow(
                hwnd,
                if start_maximized {
                    SW_SHOWMAXIMIZED
                } else {
                    SW_SHOW
                },
            );
            // 材质必须在**显示之后**贴：窗口还没显示时 DWM 会把深色属性/背板丢掉。
            (*app).mica = apply_glass(hwnd);
        }
        // 主窗口**不置顶**：置顶留给悬浮窗（它要压在任务栏上）。原型期这里挂过
        // `HWND_TOPMOST`，理由是"自动化截图时会被浏览器盖住"——那是测试的麻烦，
        // 代价却是用户切到别的窗口时这块界面永远压在上面（他 2026-10-30 点的）。
        // 验收套件的截图走 `PrintWindow`、点击走 `PostMessage`，不依赖窗口在最上层。
        // 攒批的按键增量得有收件方：插件在启动这一趟就加载，不再等第一次进插件页。
        (*app).load_plugins_at_startup();
        let _ = SetTimer(Some(hwnd), TIMER_EVENTS, 100, None);
        let _ = UpdateWindow(hwnd);
    }

    // 截图的两条测试钩子：一条直接截固定区域落盘，一条把覆盖层打开等外部截图。
    if let Ok(spec) = std::env::var("FOCUSFLOW_SNIP_TEST") {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let mut parts = spec.split(';');
            let rect_part = parts.next().unwrap_or("");
            let out = parts
                .next()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("focusflow_snip_test.png"));
            let nums: Vec<i32> = rect_part
                .split(',')
                .filter_map(|v| v.trim().parse().ok())
                .collect();
            if nums.len() != 4 {
                tracing_note("截图测试：参数要写成 x,y,w,h;out.png");
                return;
            }
            snip::test_capture_to((nums[0], nums[1], nums[2], nums[3]), &out);
        });
    }
    if let Ok(mode) = std::env::var("FOCUSFLOW_SNIP_OVERLAY") {
        let raw = hwnd.0 as isize;
        // 值写成 annotate 走标注那条、pin 走并贴图那条；其它值（含 1）都是"松手即存"。
        let start_arg = if mode.trim().eq_ignore_ascii_case("annotate") {
            1usize
        } else if mode.trim().eq_ignore_ascii_case("pin") {
            2usize
        } else {
            0usize
        };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            // 窗口必须建在跑消息循环的线程上，所以这里只投一条消息过去。
            let target = HWND(raw as *mut core::ffi::c_void);
            let _ =
                unsafe { PostMessageW(Some(target), WM_SNIP_START, WPARAM(start_arg), LPARAM(0)) };
        });
    }
    if std::env::var("FOCUSFLOW_PLUGIN_SEL").is_ok() {
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let target = HWND(raw as *mut core::ffi::c_void);
            let _ = unsafe { PostMessageW(Some(target), WM_SEL_TEST, WPARAM(0), LPARAM(0)) };
        });
    }
    // 上周周报：旧版是"每周一 / 启动时"生成上一个完整周。这里在消息循环起来几秒后补一次，
    // 该在的那份已经在就什么都不做（生成走设置页那颗按钮同一条路）。
    {
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(4000));
            let target = HWND(raw as *mut core::ffi::c_void);
            let _ = unsafe { PostMessageW(Some(target), WM_WEEKLY_REPORT, WPARAM(0), LPARAM(0)) };
        });
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(Some(hwnd), TIMER_EVENTS);
        drop(Box::from_raw(app));
    }
    Ok(())
}
