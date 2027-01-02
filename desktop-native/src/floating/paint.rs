//! 浮动卡片的绘制（从 `floating.rs` 抽出，逻辑未改）。
//!
//! `Surface`（32bpp 顶向 DIB）与 D2D/DirectWrite 文字上下文：`ensure_text_ctx` 显式走 SOFTWARE 档
//! （DEFAULT 档常驻私有会悄悄涨回 36 MB，而屏上看不出差）；文字排版与两档画法都在这里。
use super::*;

/// 一块 32bpp 顶向 DIB。`bits` 指向预乘 BGRA，长度 `w*h*4`。
pub(super) struct Surface {
    pub(super) bmp: g::HBITMAP,
    pub(super) bits: *mut u8,
    pub(super) w: i32,
    pub(super) h: i32,
}

impl Surface {
    /// # Safety
    /// `hdc` 必须是有效的内存 DC；返回的 `bits` 由 GDI 拥有，必须在本对象删除之前
    /// 先从 DC 上摘下来。
    pub(super) unsafe fn new(hdc: g::HDC, w: i32, h: i32) -> Option<Self> {
        let info = g::BITMAPINFO {
            bmiHeader: g::BITMAPINFOHEADER {
                biSize: std::mem::size_of::<g::BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // 负高度 = 顶向：第 0 行就是屏幕最上面那一行，与版面的 y 轴同向
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: g::BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = g::CreateDIBSection(
            Some(hdc),
            &raw const info,
            g::DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok()?;
        if bits.is_null() {
            return None;
        }
        Some(Self {
            bmp,
            bits: bits as *mut u8,
            w,
            h,
        })
    }

    pub(super) fn buf(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) }
    }

    /// # Safety
    /// 创建它的那个 DC 还活着时调用（GDI 只要求对象已经不在 DC 上）。
    pub(super) unsafe fn delete(&mut self) {
        let _ = g::DeleteObject(g::HGDIOBJ(self.bmp.0));
        self.bits = std::ptr::null_mut();
    }
}

use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

// 卡片线程里那份久坐判定（每 500ms 一读；没有别的人碰）。
thread_local! {
    static REST: RefCell<focusflow_core::rest::RestTracker> =
        RefCell::new(focusflow_core::rest::RestTracker::default());
    /// 单调秒的零点：只用来算"这一段坐了多久"，进程内单调即可。
    static REST_CLOCK: std::time::Instant = std::time::Instant::now();
}

fn rest_now_secs() -> i64 {
    REST_CLOCK.with(|t| t.elapsed().as_secs() as i64)
}

/// 系统 tick（毫秒，32 位回绕）距今最后一次输入隔了多久。
///
/// `GetLastInputInfo.dwTime` 是最后一次输入时的 `GetTickCount`（32 位，约 49.7 天
/// 回绕一次）；`now_tick_ms` 是同一把尺子的当下读数。用回绕减法得到真实空闲，
/// 与主窗口的 `last_input_tick` 同一来源。
fn idle_ms_from_ticks(now_tick_ms: u32, last_input_tick_ms: u32) -> u32 {
    now_tick_ms.wrapping_sub(last_input_tick_ms)
}

/// 距上一次键鼠输入多少秒（系统口径，鼠标移动也算）—— 与主窗口的空闲钟同一来源。
///
/// 首次采样也必须给**真实**空闲秒数：只比较 dwTime 变没变会把程序启动前已经
/// 空闲的那一截记成 0（`after_minutes < break_gap_minutes` 时，启动前早已休息够
/// 的人会在启动后 `after_minutes` 被误报「久坐」）。GetTickCount64 的低 32 位
/// 与 dwTime 同一 tick 时钟，回绕相减即可。
fn input_idle_secs() -> Option<i64> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() || info.dwTime == 0 {
        return None;
    }
    let now_tick_ms = unsafe { GetTickCount64() } as u32;
    let idle_ms = idle_ms_from_ticks(now_tick_ms, info.dwTime);
    Some((idle_ms / 1000) as i64)
}

/// 用给定的单调秒与空闲秒推进一拍久坐判定（不碰系统钟、暂停位与全局配置）。
///
/// 可见绘制与隐藏期间的定时拍共用这一份状态推进：`RestTracker` 只有被 `observe` 时
/// 才能看见「空闲已够久」并清掉旧段，隐藏时若整个跳过，休息过的事实就永远看不见。
fn rest_observe_with(
    cfg: &focusflow_core::rest::RestConfig,
    now_secs: i64,
    idle_secs: i64,
) -> Option<i64> {
    REST.with(|r| r.borrow_mut().observe(now_secs, idle_secs.max(0), cfg))
}

/// 这一拍卡片上该不该出"久坐 N 分"：关着/暂停/刚休息过都回 `None`。
fn rest_minutes_now() -> Option<i64> {
    if crate::collect::is_paused() {
        REST.with(|r| r.borrow_mut().reset());
        return None;
    }
    let idle = input_idle_secs()?;
    let cfg = focusflow_core::rest::RestConfig::from_config(focusflow_core::config::instance());
    rest_observe_with(&cfg, rest_now_secs(), idle)
}

/// 隐藏期间这一拍也要喂久坐判定，只是不画（`WM_TIMER` 的隐藏分支调用）。
///
/// 隐藏时若连 `observe` 都跳过：用户趁隐藏去休息够久（`idle >= break_gap`）再回来点开卡片，
/// 回来的这次点击把 `dwTime` 刷新、`idle` 归 0，而 `RestTracker` 从没见过那次休息，
/// 旧 `session_start` 一减就是「久坐 60 分」立刻误报。定时器不随 `SW_HIDE` 停，所以隐藏时
/// 复用同一套判定（暂停时清段、休息够久清段、真坐够仍累计），只是丢掉返回值不绘制。
pub(super) fn tick_rest_while_hidden() {
    let _ = rest_minutes_now();
}

/// 把三格数拼成卡片内容（活跃 / 时长 / 速度；久坐到点时再加一行）。
pub(super) fn current_content() -> fr::PillContent {
    let cfg = focusflow_core::config::instance();
    let metric = fr::metric_from(&cfg.get("gui", "floating_metric"));
    let live = live_now();
    // 今日这一格直接问采集侧那个原子计数：`LIVE` 里那份是快照线程每 2 秒推过来的缓存，
    // 而卡片是他**当场盯着看**的东西 —— 走缓存等于在 2 秒之外再叠一层延迟。
    // 采集没起来时（`None`）退回那份缓存，与主界面同一个口径，不另起一把尺子。
    let (today, today_unreadable) = match crate::collect::today_total() {
        Some(n) => (n, false),
        None => (live.today, live.today_unreadable),
    };
    fr::build_content(
        metric,
        today,
        today_unreadable,
        live.duration_sec,
        live.duration_unreadable,
        crate::collect::is_listening(),
        crate::collect::is_paused(),
        crate::collect::cpm(),
        rest_minutes_now(),
    )
}

/// 值后面的小字单位（速度行的 `/分`）：位置要等数字量完宽度才知道。
pub(super) struct Suffix {
    text: String,
    color: Color,
    font_px: i32,
    face: &'static str,
}

/// 一段要画的文字：内容、矩形、颜色、字号、字体、是否右对齐，以及可选的小字单位。
pub(super) struct Run {
    text: String,
    rc: Rect,
    color: Color,
    font_px: i32,
    face: &'static str,
    weight: i32,
    right: bool,
    suffix: Option<Suffix>,
}

/// 值用哪种字体：纯 ASCII（数字/`h m`/`%`/`—`）用 Segoe UI，中文（如「暂停」）用雅黑。
/// GDI 的字体链接在 13px 下不一定可靠，显式选一下更稳。
pub(super) fn value_face(s: &str) -> &'static str {
    if s.is_ascii() {
        "Segoe UI"
    } else {
        "Microsoft YaHei UI"
    }
}

pub(super) fn text_runs(c: &fr::PillContent, w: i32, scale: f64, pal: Palette) -> Vec<Run> {
    let mut out = Vec::new();
    let rows = fr::layout_rows(w, scale, c.rows.len());
    for (row, lay) in c.rows.iter().zip(rows.iter()) {
        // 标签用雅黑（中文），值用 Segoe UI —— 与旧 WebView 的
        // `--font: "Segoe UI", "Microsoft YaHei"` 同一套回退顺序，字号同为 13px。
        out.push(Run {
            text: row.label.to_string(),
            rc: lay.label,
            color: pal.muted,
            font_px: fr::LABEL_PX,
            face: "Microsoft YaHei UI",
            weight: 400,
            right: false,
            suffix: None,
        });
        out.push(Run {
            text: row.value.clone(),
            rc: lay.value,
            color: if row.accent { pal.accent } else { pal.fg },
            font_px: fr::VALUE_PX,
            face: value_face(&row.value),
            weight: 400,
            right: false,
            suffix: if row.suffix.is_empty() {
                None
            } else {
                // `41` 用 13px Segoe + 强调色，`/分` 用 11px 雅黑 muted。
                Some(Suffix {
                    text: row.suffix.to_string(),
                    color: pal.muted,
                    font_px: fr::LABEL_PX - 2,
                    face: "Microsoft YaHei UI",
                })
            },
        });
    }
    out
}

/// 悬浮窗文字用 DirectWrite 画（与旧 WebView 同一个渲染栈）。
///
/// 原来走 GDI：13px 在透明底上只有灰度 AA，比浏览器（DirectWrite）毛糙一档；而且
/// GDI 里标签写死 `Microsoft YaHei UI`，数字也归雅黑。现在统一 Segoe UI + 系统字体回退，
/// 中文照样落到雅黑，数字/英文与主界面、旧 WebView 一致。
pub(super) struct TextCtx {
    rt: ID2D1DCRenderTarget,
    dwrite: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    /// 只为保活：DCRenderTarget 背后还引用着工厂。
    _factory: ID2D1Factory,
}

thread_local! {
    pub(super) static TEXT: RefCell<Option<TextCtx>> = const { RefCell::new(None) };
    pub(super) static TEXT_TRIED: Cell<bool> = const { Cell::new(false) };
}

/// 建一次（每个悬浮窗线程一份）。失败就退回 GDI 路径，不让"字画不出来"变成空卡片。
///
/// 档位是 **SOFTWARE**，不是 `DEFAULT`。这不是顺手一改，是 2026-11-01 那轮归因的落点：
/// `DEFAULT` 那一档的 DC 渲染目标在本机值 **37 796 KB** 私有工作集（`ctx_split_tests`），
/// 而卡片那 38 MB 的账整个挂在这一格参数上；换成 `SOFTWARE` 是 **1 448 KB**，
/// 并且**画出来的字节完全相同** —— 三档内容 × 两档缩放共六格，`identical=true`、
/// 差像素 0（判据 `text_path_ab_tests::pill_dw_software_matches_default`，同一把尺子
/// 在 DWrite-vs-GDI 那一腿报的是 1085 个差像素，所以这个 0 不是量具看不见）。
/// 每帧的绘制成本也顺带从 1.213–1.432 ms 降到 0.352–0.486 ms（release，同一格夹具）。
pub(super) unsafe fn ensure_text_ctx() -> bool {
    ensure_text_ctx_kind(D2D1_RENDER_TARGET_TYPE_SOFTWARE)
}

/// 同上，只是把渲染目标的**档位**交出来。
///
/// 为什么留这个口子：两档必须能在同一个进程里各画一张卡对拍（见
/// `text_path_ab_tests::pill_dw_software_matches_default`），而那份上下文是 thread_local
/// 且只建一次 —— 不参数化就没法把"另一档"装进第二条腿。
pub(super) unsafe fn ensure_text_ctx_kind(kind: D2D1_RENDER_TARGET_TYPE) -> bool {
    unsafe {
        if TEXT_TRIED.with(|t| t.get()) {
            return TEXT.with(|c| c.borrow().is_some());
        }
        TEXT_TRIED.with(|t| t.set(true));
        let made = (|| -> windows::core::Result<TextCtx> {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: kind,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let brush = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )?;
            Ok(TextCtx {
                rt,
                dwrite,
                brush,
                _factory: factory,
            })
        })()
        .ok();
        let ok = made.is_some();
        TEXT.with(|c| *c.borrow_mut() = made);
        crate::tracing_note(if ok {
            "悬浮窗文字：DirectWrite（Segoe UI，中文走系统回退）"
        } else {
            "悬浮窗文字：DirectWrite 起不来，退回 GDI"
        });
        ok
    }
}

/// 值的矩形与小字单位的矩形：值止于 `sx`、单位从 `sx` 起，**由构造保证互不重叠**。
///
/// 为什么单独拆成纯函数：一帧里所有文字现在一次画进同一张蒙版，之后要按矩形分别叠色；
/// 而小字单位的版心本来就落在值的版心里头（值的矩形一路到行右端）。两边一旦重叠，
/// 症状是"`/分` 的颜色糊到数字上"这种屏上没人会报的错 —— 所以那条不重叠必须是算出来的，
/// 不是看着对的（用例在下面 `ink_split_tests`）。
///
/// `adv_px` 是排版量出来的用掉宽度；越界一律夹进 `[rc.x, rc.x+rc.w]`，
/// 于是"挤没了"那一档自然得到零宽的单位矩形（什么都不画），而不是负宽度的矩形。
pub(super) fn split_overlay_rects(rc: Rect, adv_px: f32, scale: f64) -> (Rect, Rect) {
    // 全程 saturating：`adv_px` 来自 DWrite 的度量，遇到异常值（`f32::MAX`、NaN 取整）
    // `as i32` 会得到 `i32::MAX`，而 `rc.x + i32::MAX` 在 debug 下是**加法溢出 panic**、
    // 在 release 是回绕成一个负数落点 —— 2026-11-01 由 `ink_split_tests` 抓到。
    let right = rc.x.saturating_add(rc.w);
    let raw =
        rc.x.saturating_add(adv_px.round() as i32)
            .saturating_add(fr::px(1, scale));
    let sx = raw.clamp(rc.x.min(right), right.max(rc.x));
    (
        Rect {
            x: rc.x,
            y: rc.y,
            w: (sx - rc.x).max(0),
            h: rc.h,
        },
        Rect {
            x: sx,
            y: rc.y,
            w: (right - sx).max(0),
            h: rc.h,
        },
    )
}

/// 一段字的排版：字体 + 版心 + 度量。**不画** —— 一帧里所有段先各自排好，再由
/// `dw_draw_all` 一次画进同一张蒙版，于是 `BeginDraw/EndDraw` 从"每段一对"降到"每帧一对"
/// （现量：每段那一对约 1 ms、一帧约 6 对，正是 `text` 段里最厚的 6.172／7.486 ms）。
///
/// 字号与坐标都按物理像素传：渲染目标固定 96 dpi，1 DIP = 1 px。
/// 回 `(layout, 用掉的宽度)` —— 那个宽度决定小字单位落在哪，不能估。
pub(super) unsafe fn dw_layout(
    ctx: &TextCtx,
    text: &str,
    rc: Rect,
    font_px: i32,
    face: &str,
    right: bool,
) -> Option<(IDWriteTextLayout, f32)> {
    unsafe {
        if rc.w <= 0 || rc.h <= 0 {
            return None;
        }
        let l0 = Instant::now();
        let family = wide(face);
        let locale = wide("zh-cn");
        let fmt: IDWriteTextFormat = ctx
            .dwrite
            .CreateTextFormat(
                windows::core::PCWSTR(family.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT(400),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_px as f32,
                windows::core::PCWSTR(locale.as_ptr()),
            )
            .ok()?;
        let _ = fmt.SetTextAlignment(if right {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let text16: Vec<u16> = text.encode_utf16().collect();
        let layout = ctx
            .dwrite
            .CreateTextLayout(&text16, &fmt, rc.w as f32, rc.h as f32)
            .ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics).ok()?;
        PAINT_TEXT_LAYOUT.fetch_add(l0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Some((layout, metrics.widthIncludingTrailingWhitespace))
    }
}

/// 一帧一对：挂 DC → 清黑 → 把所有段画进同一张蒙版 → 收尾。
///
/// 清黑靠的是这次 `Clear` 而不是从前那句 `mask.buf().fill(0)`：DC 已经绑在蒙版上，
/// 两者做的是同一件事，旧写法每段既 `fill` 又 `Clear` 等于清两遍（那一格现在归
/// `mask_clear`，DWrite 这一路应当恒 0，只有 GDI 兜底还在用它）。
///
/// 回 false = 这一帧没画上（调用方因此不叠色）。`EndDraw` 的返回值必须看：
/// 它失败而蒙版留着上帧的字，叠色就会把旧字再染一次。
pub(super) unsafe fn dw_draw_all(
    ctx: &TextCtx,
    hdc: g::HDC,
    w: i32,
    h: i32,
    items: &[(&IDWriteTextLayout, Rect)],
) -> bool {
    unsafe {
        let d0 = Instant::now();
        if ctx
            .rt
            .BindDC(
                hdc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
            )
            .is_err()
        {
            return false;
        }
        ctx.rt.BeginDraw();
        ctx.rt.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }));
        ctx.rt
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        for (layout, rc) in items {
            ctx.rt.DrawTextLayout(
                Vector2 {
                    X: rc.x as f32,
                    Y: rc.y as f32,
                },
                // 解一层引用：`DrawTextLayout` 的参数要 `Param<IDWriteTextLayout>`，
                // 而 `items` 是 `&[(&IDWriteTextLayout, Rect)]`，模式里拿到的是 `&&_`。
                *layout,
                &ctx.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        let ok = ctx.rt.EndDraw(None, None).is_ok();
        PAINT_TEXT_DRAW.fetch_add(d0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        ok
    }
}

/// DirectWrite 版本的整卡文字。返回 false 表示这一拍根本没画（上下文起不来）。
#[allow(clippy::too_many_arguments)] // 目标尺寸 + 蒙版 + 卡片 + 内容 + 缩放 + 调色板：一次整卡文字的输入
pub(super) unsafe fn draw_text_dw(
    hdc: g::HDC,
    mask: &mut Surface,
    card: &mut Surface,
    content: &fr::PillContent,
    w: i32,
    h: i32,
    scale: f64,
    pal: Palette,
) {
    TEXT.with(|cell| {
        let Ok(cell) = cell.try_borrow() else {
            return;
        };
        let Some(ctx) = cell.as_ref() else {
            return;
        };
        // 1) 先排版，一段都不画：每行的值、以及它后面那串小字单位，各排一次。
        //    两遍不能并成一遍 —— 单位的落点要等值的宽度量出来才定。
        let mut items: Vec<(IDWriteTextLayout, Rect, Color)> = Vec::new();
        for run in text_runs(content, w, scale, pal) {
            let Some((layout, adv)) = dw_layout(
                ctx,
                &run.text,
                run.rc,
                fr::px(run.font_px, scale),
                run.face,
                run.right,
            ) else {
                continue;
            };
            let mut vrect = run.rc;
            let mut srect = None;
            if run.suffix.is_some() {
                let (v, s) = split_overlay_rects(run.rc, adv, scale);
                vrect = v;
                srect = Some(s);
            }
            items.push((layout, vrect, run.color));
            if let (Some(sfx), Some(sr)) = (&run.suffix, srect) {
                if sr.w <= 0 {
                    continue; // 挤没了：单位不画，也不许它把整行染成自己的颜色
                }
                if let Some((lay, _)) = dw_layout(
                    ctx,
                    &sfx.text,
                    sr,
                    fr::px(sfx.font_px, scale),
                    sfx.face,
                    false,
                ) {
                    items.push((lay, sr, sfx.color));
                }
            }
        }
        if items.is_empty() {
            return;
        }
        // 2) 一次画进同一张蒙版：整帧清黑是 `dw_draw_all` 里那次 `Clear` 干的
        //    （DC 绑的就是这张蒙版）。旧写法每段先 `fill(0)` 再 `Clear`，等于把同一帧
        //    清两遍 —— 所以 `mask_clear` 那一格在 DWrite 这一路应当恒 0。
        let refs: Vec<(&IDWriteTextLayout, Rect)> = items.iter().map(|(l, r, _)| (l, *r)).collect();
        if !dw_draw_all(ctx, hdc, w, h, &refs) {
            return;
        }
        // 3) 分段叠色：每段只叠自己的矩形。一帧一次画完 ⇒ 蒙版里同时有好几段的字，
        //    再拿"整帧 + 单色"去叠就会把别人的字也涂了（互不重叠由 `split_overlay_rects` 保证）。
        for (_layout, rc, color) in &items {
            timed(&PAINT_MASK_OVERLAY, || {
                fr::overlay_text_coverage_rect(
                    card.buf(),
                    mask.buf(),
                    *color,
                    w.max(0) as usize,
                    *rc,
                )
            });
        }
    });
}

/// GDI 兜底：DirectWrite 上下文起不来时才走（老机器/极端权限）。
/// 画的仍是"白字黑底"蒙版，之后按 R 通道叠色 —— 抗锯齿只有灰度。
#[allow(clippy::too_many_arguments)] // 与 draw_text_dw 同一份输入（它不看不用高度，只为对称留着）
pub(super) unsafe fn draw_text_gdi(
    hdc: g::HDC,
    mask: &mut Surface,
    card: &mut Surface,
    content: &fr::PillContent,
    w: i32,
    _h: i32,
    scale: f64,
    pal: Palette,
) {
    for run in text_runs(content, w, scale, pal) {
        let Some(font) = make_font(run.font_px, scale, run.face, run.weight) else {
            crate::tracing_note(&format!("悬浮窗建字体失败，这一段没画出来: {}", run.text));
            continue;
        };
        let adv = {
            timed(&PAINT_MASK_CLEAR, || mask.buf().fill(0));
            let prev_font = g::SelectObject(hdc, g::HGDIOBJ(font.0));
            // BACKGROUND_MODE(1) = wingdi.h 的 TRANSPARENT：不填背景，蒙版上没字的地方
            // 保持黑色（覆盖度 0）。留成 OPAQUE 会把整个矩形涂白，整行都变成"字"。
            let _ = g::SetBkMode(hdc, g::BACKGROUND_MODE(1));
            let _ = g::SetTextColor(hdc, COLORREF(0x00FF_FFFF));
            let mut rc = RECT {
                left: run.rc.x,
                top: run.rc.y,
                right: run.rc.x + run.rc.w,
                bottom: run.rc.y + run.rc.h,
            };
            // 注意：这里的文本**不能**带结尾 NUL。`DrawTextW` 按切片长度认字符数，
            // 多送一个 0 就是多一个字符 —— 它会占掉一个字形宽度。
            let mut text: Vec<u16> = run.text.encode_utf16().collect();
            let mut adv = SIZE::default();
            let _ = g::GetTextExtentPoint32W(hdc, &text, &mut adv);
            let mut flags =
                g::DT_SINGLELINE.0 | g::DT_VCENTER.0 | g::DT_NOPREFIX.0 | g::DT_END_ELLIPSIS.0;
            if run.right {
                flags |= g::DT_RIGHT.0;
            }
            let _ = g::DrawTextW(hdc, &mut text, &raw mut rc, g::DRAW_TEXT_FORMAT(flags));
            let _ = g::SelectObject(hdc, prev_font);
            adv.cx
        };
        let _ = g::DeleteObject(g::HGDIOBJ(font.0));
        timed(&PAINT_MASK_OVERLAY, || {
            fr::overlay_text_coverage(card.buf(), mask.buf(), run.color)
        });

        if let Some(sfx) = &run.suffix {
            let Some(sfont) = make_font(sfx.font_px, scale, sfx.face, 400) else {
                continue;
            };
            timed(&PAINT_MASK_CLEAR, || mask.buf().fill(0));
            let prev = g::SelectObject(hdc, g::HGDIOBJ(sfont.0));
            let _ = g::SetBkMode(hdc, g::BACKGROUND_MODE(1));
            let _ = g::SetTextColor(hdc, COLORREF(0x00FF_FFFF));
            let sx = (run.rc.x + adv + fr::px(1, scale)).min(run.rc.x + run.rc.w);
            let mut rc = RECT {
                left: sx,
                top: run.rc.y,
                right: run.rc.x + run.rc.w,
                bottom: run.rc.y + run.rc.h,
            };
            let mut text: Vec<u16> = sfx.text.encode_utf16().collect();
            let _ = g::DrawTextW(
                hdc,
                &mut text,
                &raw mut rc,
                g::DRAW_TEXT_FORMAT(
                    g::DT_SINGLELINE.0 | g::DT_VCENTER.0 | g::DT_NOPREFIX.0 | g::DT_END_ELLIPSIS.0,
                ),
            );
            let _ = g::SelectObject(hdc, prev);
            let _ = g::DeleteObject(g::HGDIOBJ(sfont.0));
            timed(&PAINT_MASK_OVERLAY, || {
                fr::overlay_text_coverage(card.buf(), mask.buf(), sfx.color)
            });
        }
    }
}

pub(super) unsafe fn make_font(
    logical_px: i32,
    scale: f64,
    face: &str,
    weight: i32,
) -> Option<g::HFONT> {
    unsafe {
        let mut lf: g::LOGFONTW = std::mem::zeroed();
        // 负高度 = 按字符高度（不含内部 Leading），与 CSS font-size 同口径
        lf.lfHeight = -fr::px(logical_px, scale);
        lf.lfWeight = weight;
        lf.lfCharSet = g::DEFAULT_CHARSET;
        lf.lfQuality = g::ANTIALIASED_QUALITY;
        let face = wide(face);
        for (i, c) in face.iter().take(31).enumerate() {
            lf.lfFaceName[i] = *c;
        }
        let h = g::CreateFontIndirectW(&raw const lf);
        (!h.0.is_null()).then_some(h)
    }
}

#[cfg(test)]
mod rest_hidden_tests {
    use super::*;
    use focusflow_core::rest::RestConfig;

    /// 隐藏期间也要喂判定：坐了 40 分后趁隐藏休息 6 分钟，回来点开卡片不能立刻报久坐。
    ///
    /// 旧行为隐藏期间根本不调用 `observe`：旧段一直留到重新显示，回来的那次点击把
    /// `idle` 归 0，`now - 旧 session_start` 正好越过 50 分阈值 ⇒ 立刻误报「久坐 N 分」。
    #[test]
    fn a_break_taken_while_hidden_clears_the_sitting_streak() {
        let cfg = RestConfig::from_values(true, 50, 5);
        assert_eq!(rest_observe_with(&cfg, 0, 0), None);
        assert_eq!(
            rest_observe_with(&cfg, 2400, 0),
            None,
            "40 分还没到 50 分阈值"
        );
        // 隐藏期间用户离开，t=2760 这一拍照常看到 idle=360（≥ 300 算休息够）。
        assert_eq!(
            rest_observe_with(&cfg, 2760, 360),
            None,
            "休息够久必须清掉旧段"
        );
        // 回来点开卡片：点击让 idle 归 0；此时只坐了 1 秒，不能报「久坐 50 分」。
        assert_eq!(
            rest_observe_with(&cfg, 2761, 0),
            None,
            "隐藏期间的休息被当成一直在坐着"
        );
    }

    /// 反向腿：隐藏期间一直坐着没休息，重新显示后累计不能丢，到点照样提醒。
    #[test]
    fn sitting_through_the_hidden_period_still_reaches_the_reminder() {
        let cfg = RestConfig::from_values(true, 50, 5);
        assert_eq!(rest_observe_with(&cfg, 0, 0), None);
        assert_eq!(
            rest_observe_with(&cfg, 2999, 120),
            None,
            "不到 break_gap 的短暂停顿不清段"
        );
        assert_eq!(
            rest_observe_with(&cfg, 3000, 0),
            Some(50),
            "隐藏期间没休息的连续久坐到点要照常提醒"
        );
    }

    /// 接线守卫：`WM_TIMER` 的隐藏分支真的调用 `tick_rest_while_hidden()`，且不绘制。
    ///
    /// 上面两条只钉状态推进；没有这条，把隐藏分支留成空操作也能全绿。
    #[test]
    fn the_hidden_timer_branch_feeds_the_rest_tracker_without_repainting() {
        let src = include_str!("../floating.rs").replace("\r\n", "\n");
        let at = src.find("wm::WM_TIMER =>").expect("WM_TIMER 分支不见了");
        let rest = &src[at..];
        let body = &rest[..rest
            .find("WM_APP_REFRESH =>")
            .expect("WM_APP_REFRESH 分支不见了")];
        let code: String = body
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let visible = code.find("if is_visible() {").expect("可见分支不见了");
        let hidden = code
            .find("} else {")
            .expect("隐藏分支不见了：隐藏期间不喂判定，休息后重新显示会立刻误报久坐");
        assert!(visible < hidden);
        let hidden_branch = &code[hidden..];
        assert!(
            hidden_branch.contains("tick_rest_while_hidden()"),
            "WM_TIMER 隐藏分支没喂久坐判定: {hidden_branch}"
        );
        assert!(
            !hidden_branch.contains("repaint("),
            "隐藏分支不该绘制（分层窗口不可见）: {hidden_branch}"
        );
    }

    /// tick 差的回绕：跨过 u32 边界仍要得到真实毫秒数。
    #[test]
    fn idle_ms_from_ticks_handles_normal_and_wrapped_tick_counts() {
        assert_eq!(idle_ms_from_ticks(12_345, 2_345), 10_000);
        assert_eq!(idle_ms_from_ticks(7, 7), 0);
        // 最后一次输入在回绕前 1999ms，现在在回绕后 3000ms ⇒ 空闲 5000ms。
        assert_eq!(idle_ms_from_ticks(3_000, u32::MAX - 1_999), 5_000);
    }

    /// 启动前已经空闲 60 分钟：首次采样就要按真实空闲起段并提醒。
    ///
    /// 旧实现首次观察恒回 idle=0：after=50 < gap=120 时按「刚坐下」起段，
    /// 启动后还要再等 50 分钟才提醒（启动前早已空闲的 60 分钟被丢掉）。
    #[test]
    fn a_long_idle_before_the_first_sample_is_not_read_as_zero() {
        let cfg = RestConfig::from_values(true, 50, 120);
        let idle_ms = idle_ms_from_ticks(3_601_000, 1_000);
        let idle_secs = (idle_ms / 1000) as i64;
        assert_eq!(idle_secs, 3_600);
        assert_eq!(
            rest_observe_with(&cfg, 0, idle_secs),
            Some(60),
            "启动前就空闲 60 分（未到 120 分休息门槛）应在首拍立刻报「久坐 60 分」"
        );
    }

    /// 接线守卫：真实空闲必须由 GetTickCount64 与 dwTime 相减得到，
    /// 不许再走「首次观察记 0」那条路。
    #[test]
    fn the_first_idle_sample_uses_the_real_system_idle_time() {
        let src = include_str!("paint.rs").replace("\r\n", "\n");
        let at = src.find("fn input_idle_secs()").expect("input_idle_secs 不见了");
        let rest = &src[at..];
        let body = &rest[..rest.find("\n}\n").expect("input_idle_secs 没收尾")];
        assert!(
            body.contains("GetTickCount64") && body.contains("idle_ms_from_ticks"),
            "首次采样必须用系统 tick 求真实空闲: {body}"
        );
        assert!(
            !body.contains("Duration::ZERO"),
            "首次采样不许再把空闲记成 0: {body}"
        );
    }
}
