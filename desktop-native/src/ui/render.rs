//! 渲染目标 / 交换链：合成(Comp: D3D11 + DirectComposition) 与 Hwnd 两条路统一到 ID2D1RenderTarget。
//!
//! O1.1 PR2 从 main.rs 搬出：纯搬家、不改逻辑（`Target`/`Kind`/`Comp`/`present`/`resize`/`target_bitmap`）。
use super::theme::*;
use crate::tracing_note;
use std::mem::ManuallyDrop;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

// ===== 渲染目标 =====

/// 两条路都归到 `ID2D1RenderTarget` 上画图。
///
/// - `Comp`：D3D11 + `CreateSwapChainForComposition` + DirectComposition。
pub(crate) struct Target {
    pub(crate) rt: ID2D1RenderTarget,
    kind: Kind,
}

enum Kind {
    Comp(Comp),
    Hwnd(ID2D1HwndRenderTarget),
}

struct Comp {
    swap: IDXGISwapChain1,
    ctx: ID2D1DeviceContext,
    /// 必须先放掉它再重建：后台缓冲还被它引用时 `ResizeBuffers` 会返回 INVALID_CALL。
    bitmap: Option<ID2D1Bitmap1>,
    /// 这三个必须活着：visual 挂着 swapchain，target 挂着 visual。
    _dcomp: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    /// 驱动在设备上的分配（每次建目标涨约 0.3 MB，放掉目标也不还）。`drop_target` 在
    /// 目标真的拆掉之后调 `Trim` 让驱动把没用的还回来 —— 现量与判据见 §十七。
    dxgi: Option<IDXGIDevice3>,
    size: (u32, u32),
}

impl Drop for Comp {
    fn drop(&mut self) {
        // 视觉树上的根要显式摘掉：`SetRoot` 持有引用，只 drop 本地指针
        // 旧画面还会被合进窗口（缩放过一次就会看到两层错位）。
        unsafe {
            self.ctx.SetTarget(None);
            let _ = self._dcomp_target.SetRoot(None);
            let _ = self._dcomp.Commit();
        }
    }
}

impl Target {
    /// 这一份走的是合成（D3D11 + DComp）那条路吗？首帧预建要不要把玻璃档打开靠它判。
    pub(crate) fn is_comp(&self) -> bool {
        matches!(self.kind, Kind::Comp(_))
    }

    /// 合成目标的 DXGI 设备（只用来在目标拆掉之后 `Trim` 一次）。
    pub(crate) fn dxgi_device(&self) -> Option<IDXGIDevice3> {
        match &self.kind {
            Kind::Comp(c) => c.dxgi.clone(),
            Kind::Hwnd(_) => None,
        }
    }

    /// 合成路径用哪块 D3D 设备：`[gui] render_device = warp` 走 WARP（软件光栅化）。
    ///
    /// 为什么留这个口子：主窗口可见时的 ~45 MB 私有提交几乎全是**硬件设备**的驱动分配
    /// （见 docs/memory-baseline.md §十六）。WARP 走同一套 D2D/DComp 管线、像素结果相同，
    /// 省的是驱动堆，付的是 CPU。默认 `hardware`，行为一个字节都不变。
    pub(crate) fn comp_driver_type(name: &str) -> D3D_DRIVER_TYPE {
        if name.trim().eq_ignore_ascii_case("warp") {
            D3D_DRIVER_TYPE_WARP
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        }
    }

    /// 按 `[gui] render_device` 建合成目标：warp 建不起来就退回 hardware，
    /// 再建不起来才由调用方退 `Hwnd`（失败路径不许把窗口留在"什么都没有"上）。
    pub(crate) fn new_comp_for_device(
        hwnd: HWND,
        dpi: f32,
        w: u32,
        h: u32,
        name: &str,
    ) -> Option<Self> {
        let driver = Self::comp_driver_type(name);
        let made = Self::new_comp(hwnd, dpi, w, h, driver);
        if made.is_none() && driver.0 == D3D_DRIVER_TYPE_WARP.0 {
            crate::tracing_note("WARP 合成目标建不起来，退回硬件设备");
            return Self::new_comp(hwnd, dpi, w, h, D3D_DRIVER_TYPE_HARDWARE);
        }
        made
    }

    pub(crate) fn new_comp(
        hwnd: HWND,
        dpi: f32,
        w: u32,
        h: u32,
        driver: D3D_DRIVER_TYPE,
    ) -> Option<Self> {
        unsafe {
            let levels = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut device: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .ok()?;
            let device = device?;
            let dxgi_device: IDXGIDevice = device.cast().ok()?;
            let adapter = dxgi_device.GetAdapter().ok()?;
            let factory: IDXGIFactory2 = adapter.GetParent().ok()?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap = factory
                .CreateSwapChainForComposition(&device, &desc, None)
                .ok()?;

            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device).ok()?;
            // `topmost = false`：直接合成的内容要压在**子窗口之下**。行内编辑用的是原生
            // EDIT 子窗口，`true` 时这层 D2D 表面永远盖在它们上面 —— 字打进去了、
            // 光标也在，屏上却一个字都看不见，点「查询」提交后才由插件视图画出来。
            let dcomp_target = dcomp.CreateTargetForHwnd(hwnd, true).ok()?;
            let visual = dcomp.CreateVisual().ok()?;
            visual.SetContent(&swap).ok()?;
            dcomp_target.SetRoot(&visual).ok()?;
            dcomp.Commit().ok()?;

            let factory1: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
            let d2d_device = factory1.CreateDevice(&dxgi_device).ok()?;
            let ctx = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .ok()?;
            let bitmap = target_bitmap(&ctx, &swap, dpi)?;
            ctx.SetTarget(&bitmap);
            let rt: ID2D1RenderTarget = ctx.cast().ok()?;
            Some(Self {
                rt,
                kind: Kind::Comp(Comp {
                    swap,
                    ctx,
                    bitmap: Some(bitmap),
                    _dcomp: dcomp,
                    _dcomp_target: dcomp_target,
                    _visual: visual,
                    dxgi: dxgi_device.cast().ok(),
                    size: (w, h),
                }),
            })
        }
    }

    pub(crate) fn new_hwnd(
        factory: &ID2D1Factory,
        hwnd: HWND,
        dpi: f32,
        w: u32,
        h: u32,
    ) -> Option<Self> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: w,
                height: h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        unsafe {
            let hwnd_rt = factory.CreateHwndRenderTarget(&props, &hprops).ok()?;
            let rt: ID2D1RenderTarget = hwnd_rt.cast().ok()?;
            Some(Self {
                rt,
                kind: Kind::Hwnd(hwnd_rt),
            })
        }
    }

    pub(crate) fn resize(&mut self, dpi: f32, w: u32, h: u32) {
        match &mut self.kind {
            Kind::Hwnd(rt) => {
                let size = D2D_SIZE_U {
                    width: w,
                    height: h,
                };
                unsafe {
                    let _ = rt.Resize(&size);
                }
            }
            Kind::Comp(c) => {
                if c.size == (w, h) {
                    return;
                }
                unsafe {
                    c.ctx.SetTarget(None);
                    // 先放掉位图：它持有对后台缓冲的引用，不放掉 ResizeBuffers 必失败。
                    c.bitmap = None;
                    let r =
                        c.swap
                            .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
                    if r.is_err() {
                        tracing_note(&format!("ResizeBuffers({w}x{h}) 失败：{r:?}，下一帧重试"));
                        return;
                    }
                    if let Some(bmp) = target_bitmap(&c.ctx, &c.swap, dpi) {
                        c.ctx.SetTarget(&bmp);
                        c.bitmap = Some(bmp);
                        c.size = (w, h);
                        // 合成树也得重提一次：ResizeBuffers 换了后台缓冲。
                        let _ = c._visual.SetContent(&c.swap);
                        let _ = c._dcomp.Commit();
                    }
                }
            }
        }
    }

    pub(crate) fn present(&self) -> bool {
        match &self.kind {
            Kind::Hwnd(_) => true,
            Kind::Comp(c) => unsafe { c.swap.Present(1, DXGI_PRESENT(0)).is_ok() },
        }
    }
}

fn target_bitmap(
    ctx: &ID2D1DeviceContext,
    swap: &IDXGISwapChain1,
    dpi: f32,
) -> Option<ID2D1Bitmap1> {
    unsafe {
        let surface: IDXGISurface = swap.GetBuffer(0).ok()?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: ManuallyDrop::new(None),
        };
        ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props)).ok()
    }
}

// ===== 绘制资源 =====

pub(crate) struct Brushes {
    pub(crate) card: ID2D1SolidColorBrush,
    pub(crate) header: ID2D1SolidColorBrush,
    pub(crate) border: ID2D1SolidColorBrush,
    pub(crate) fg: ID2D1SolidColorBrush,
    pub(crate) muted: ID2D1SolidColorBrush,
    pub(crate) accent: ID2D1SolidColorBrush,
    pub(crate) accent_soft: ID2D1SolidColorBrush,
    pub(crate) grid: ID2D1SolidColorBrush,
    pub(crate) white: ID2D1SolidColorBrush,
    /// 达标/周末用的绿色。
    pub(crate) success: ID2D1SolidColorBrush,
    /// 弹窗底色**始终不透明**。玻璃模式下 `card` 是半透明的，
    /// 拿它当弹窗底会把下面的表格文字透出来（旧版 tokens.css 的 --modal-bg 就是为这个单开的）。
    pub(crate) modal: ID2D1SolidColorBrush,
    /// 危险/失败用的红色（插件加载失败、开机自启没生效）。
    pub(crate) danger: ID2D1SolidColorBrush,
    /// 模态遮罩：压在整屏上的半透明层。
    pub(crate) overlay: ID2D1SolidColorBrush,
    /// 卡片落影（按 [`SHADOW_RINGS`] 从内到外各一把）与浮层用的加强版。
    pub(crate) shadow: Vec<ID2D1SolidColorBrush>,
    pub(crate) shadow_strong: Vec<ID2D1SolidColorBrush>,
    pub(crate) highlight: ID2D1SolidColorBrush,
    pub(crate) zebra: ID2D1SolidColorBrush,
    pub(crate) row_hover: ID2D1SolidColorBrush,
    pub(crate) hover: ID2D1SolidColorBrush,
    /// 现调笔（图表柱 / 键盘热力板按强度叠 alpha，日历热力图取实色档位）的缓存，
    /// 键是颜色四个分量的位模式。
    ///
    /// 画刷是绑在渲染目标上的设备资源，所以这份缓存跟着 `Brushes` 一起生灭 ——
    /// 目标重建、主题换了它自然就没了，不会拿旧设备的刷子去画新目标。
    /// 上限 [`TINT_CACHE_MAX`]：热力板的 alpha 是连续的，换一批数据就换一批颜色，
    /// 不封顶会长成一份没人回收的清单。
    pub(crate) tint: std::cell::RefCell<Vec<([u32; 4], ID2D1SolidColorBrush)>>,
}

/// 现调笔缓存的条数上限。热力板 96 键 + 图例 5 档 + 小时图 24 根柱，一帧用得到的
/// 颜色远在这条线下面；撞到上限就整份清空重来（宁可多建一次，也不留无界的清单）。
pub(crate) const TINT_CACHE_MAX: usize = 512;

impl Brushes {
    pub(crate) fn new(rt: &ID2D1RenderTarget, t: &Theme) -> windows::core::Result<Self> {
        let mk = |c: D2D1_COLOR_F| unsafe { rt.CreateSolidColorBrush(&c, None) };
        let rings = |k: f32| -> windows::core::Result<Vec<ID2D1SolidColorBrush>> {
            SHADOW_RINGS
                .iter()
                .map(|(_, a)| {
                    mk(D2D1_COLOR_F {
                        a: (t.shadow.a * a * k).min(1.0),
                        ..t.shadow
                    })
                })
                .collect()
        };
        Ok(Self {
            card: mk(t.card)?,
            header: mk(t.header)?,
            border: mk(t.border)?,
            fg: mk(t.fg)?,
            muted: mk(t.muted)?,
            accent: mk(t.accent)?,
            accent_soft: mk(t.accent_soft)?,
            grid: mk(t.grid)?,
            white: mk(t.white)?,
            success: mk(t.success)?,
            danger: mk(t.danger)?,
            modal: mk(t.modal)?,
            overlay: mk(t.overlay)?,
            shadow: rings(1.0)?,
            shadow_strong: rings(1.8)?,
            highlight: mk(t.highlight)?,
            zebra: mk(t.zebra)?,
            row_hover: mk(t.row_hover)?,
            hover: mk(t.hover)?,
            tint: std::cell::RefCell::new(Vec::new()),
        })
    }
}

pub(crate) struct Formats {
    pub(crate) h1: IDWriteTextFormat,
    pub(crate) value: IDWriteTextFormat,
    /// 次要信息的常规档（说明行、表头、脚注、图例、坐标刻度）。三档字重的分工见
    /// [`UI_WEIGHT_REG`] 那段：这一档是"第二眼才读"的字，与正文拉开的就是粗细本身。
    pub(crate) caption: IDWriteTextFormat,
    /// 同上，右对齐（坐标刻度 / 占比列 / 版本号）。
    pub(crate) caption_right: IDWriteTextFormat,
    /// 同上，居中（星期标签）。
    pub(crate) caption_center: IDWriteTextFormat,
    /// 设置页左侧未选中的分类：与选中项同字号，只差字重与颜色。
    pub(crate) nav_item: IDWriteTextFormat,
    pub(crate) body: IDWriteTextFormat,
    pub(crate) small: IDWriteTextFormat,
    pub(crate) right: IDWriteTextFormat,
    pub(crate) center_small: IDWriteTextFormat,
    /// 键帽上那种小一号的字（窄键放不下 11px）。
    pub(crate) center_tiny: IDWriteTextFormat,
    pub(crate) tab: IDWriteTextFormat,
    /// 设置页专用的一整套，尺寸逐项照旧 WebView `desktop/ui/styles.css`：
    /// `.ff-h2` 15/700、`.ff-name` 14/600（继承 body 14）、`.ff-desc`/`.ff-foot` 12/400、
    /// `.ff-nav button` 13/400 且 `.on` 600、`.ff-search` 与 `.ff-item .btn`/`input` 13。
    /// 三处比旧版再重一档（他 2026-10-28 点的）：按钮那颗章 13/600、页内分组小标题
    /// 与"要人处理"的状态行 12/600 —— 白字压在饱和底色上时 400 看着比实际细。
    ///
    /// 为什么单开一档而不是改 `body`/`small`：那两档主界面、表格、图表刻度都在用，
    /// 动它们等于把每个版面一起推挤（那些地方是固定矩形，字一大就裁切）。而设置页
    /// 以前整页借的是 12.5/400 与 11/400 —— 比旧版小一号又细一号，就是"字体还有差距"。
    pub(crate) settings_h: IDWriteTextFormat,
    pub(crate) row_name: IDWriteTextFormat,
    /// 表格里名字那一列（键名 / 应用名 / 设备名 / 分组名）。比正文重一档：他 2026-10-30
    /// 点的"窗口界面字体都加粗，像键鼠排行的键鼠名、应用排行的应用名"。
    /// ⚠ 雅黑只有 400/700 两档，SEMI_BOLD(600) 在汉字上会落到 700 —— 这不是 bug，
    /// 想要"稍微粗一点"只能靠字号或颜色，见 `row_name` 那段注释。
    pub(crate) table_name: IDWriteTextFormat,
    pub(crate) text13: IDWriteTextFormat,
    pub(crate) text13_em: IDWriteTextFormat,
    pub(crate) text12: IDWriteTextFormat,
    pub(crate) text12_em: IDWriteTextFormat,
    pub(crate) center13: IDWriteTextFormat,
}

/// 主窗口那一套字号/字重。单列出来是为了让 `text_tier_tests` 能建一份真的来问
/// `GetFontWeight()` —— 三档字重是本轮观感的骨架，光靠源码里看起来对不对不算数。
pub(crate) fn build_formats(dw: &IDWriteFactory) -> windows::core::Result<Formats> {
    Ok(Formats {
        h1: text_format(dw, 22.0, UI_WEIGHT_EM)?,
        value: text_format(dw, 25.0, DWRITE_FONT_WEIGHT_BOLD)?,
        caption: text_format(dw, CAPTION_PT, UI_WEIGHT_REG)?,
        caption_right: right_format_w(dw, CAPTION_PT, UI_WEIGHT_REG)?,
        caption_center: center_format_w(dw, CAPTION_PT, UI_WEIGHT_REG)?,
        nav_item: text_format(dw, SETTINGS_TEXT_PT, UI_WEIGHT_REG)?,
        body: text_format(dw, BODY_PT, UI_WEIGHT)?,
        small: text_format(dw, SMALL_PT, UI_WEIGHT)?,
        right: right_format(dw, SMALL_PT)?,
        center_small: center_format(dw, SMALL_PT)?,
        center_tiny: center_format(dw, 9.0)?,
        tab: center_format(dw, BODY_PT)?,
        settings_h: text_format(dw, 16.0, DWRITE_FONT_WEIGHT_BOLD)?,
        row_name: text_format(dw, 15.0, UI_WEIGHT)?,
        table_name: text_format(dw, BODY_PT, UI_WEIGHT)?,
        text13: text_format(dw, SETTINGS_TEXT_PT, UI_WEIGHT)?,
        text13_em: text_format(dw, SETTINGS_TEXT_PT, UI_WEIGHT_EM)?,
        text12: text_format(dw, SETTINGS_HELP_PT, UI_WEIGHT_REG)?,
        text12_em: text_format(dw, SETTINGS_HELP_PT, UI_WEIGHT_EM)?,
        center13: center_format_w(dw, SETTINGS_TEXT_PT, UI_WEIGHT)?,
    })
}

/// 把 `s` 编成 UTF-16 交给 `f` 用：短串走栈上缓冲，长串才落到堆上。
///
/// 为什么要有这一层：`P::text` 与 `measure_text` 一帧里要被调几百次（表格每一格、图表
/// 每个刻度、设置页每一行），而 DirectWrite 只收 `&[u16]` —— 逐次
/// `encode_utf16().collect::<Vec<u16>>()` 是这块 UI 最密的一处小分配。
/// 按**字节数**判长度：UTF-16 单元数不会超过字节数，所以 `s.len() <= CAP` 时一定装得下。
pub(crate) fn with_utf16<R>(s: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    const CAP: usize = 128;
    if s.len() <= CAP {
        let mut buf = [0u16; CAP];
        let mut n = 0;
        for ch in s.encode_utf16() {
            buf[n] = ch;
            n += 1;
        }
        f(&buf[..n])
    } else {
        let v: Vec<u16> = s.encode_utf16().collect();
        f(&v)
    }
}

/// 量一行文字的实际宽度（DIP）。`P::text` 走 `DrawText`，拿不到度量，所以单独建一次
/// layout；只给页签下划线用，一次重画最多问一次。建不出来就交回 `None`（退回旧宽度）。
pub(crate) fn measure_text(dw: &IDWriteFactory, s: &str, f: &IDWriteTextFormat) -> Option<f32> {
    with_utf16(s, |u| unsafe {
        let layout = dw.CreateTextLayout(u, f, f32::MAX, f32::MAX).ok()?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m).ok()?;
        Some(m.widthIncludingTrailingWhitespace)
    })
}

/// 量宽度，但按（字号, 字重, 对齐, 文本）记住答案。
///
/// 为什么值得：`clip_to_cell` 在设置页/表格/剪贴板页里**一帧要调上百次**（每一行的名字、
/// 说明、状态各一次），而它量一次就要 `CreateTextLayout` + `GetMetrics` —— 那是这一格里
/// 最贵的一跳。同一个（档位, 文本）跨帧的答案是一样的。
///
/// 键为什么只取这三项：主窗口每一档都出自 [`text_format`]（同一个族名、同一个 locale、
/// 同一句 `NO_WRAP`、同一个 style/stretch），彼此只差字号、字重与对齐。对齐要进键 ——
/// 右对齐与居中那两档量回来是 0（见 `measure_format` 那段），与左起不是同一个答案。
///
/// 量不到就照旧交回 `None`（调用方退回全角尺子），**不缓存失败**。
pub(crate) fn measure_text_cached(
    dw: &IDWriteFactory,
    s: &str,
    f: &IDWriteTextFormat,
) -> Option<f32> {
    let (size, weight, align) =
        unsafe { (f.GetFontSize(), f.GetFontWeight(), f.GetTextAlignment()) };
    let fmt_key: MeasureFmtKey = (size.to_bits(), weight.0, align.0);
    MEASURED.with(|cache| {
        if let Some(hit) = cache.borrow().get(&fmt_key).and_then(|m| m.get(s)) {
            return Some(*hit);
        }
        let w = measure_text(dw, s, f)?;
        let mut cache = cache.borrow_mut();
        let per_fmt = cache.entry(fmt_key).or_default();
        if per_fmt.len() >= MEASURE_CACHE_MAX {
            per_fmt.clear();
        }
        per_fmt.insert(s.to_string(), w);
        Some(w)
    })
}

/// 每一档最多记住多少条度量。设置页那几十行的名字/说明/状态是固定的，表格里的键名与
/// 应用名随数据变 —— 撞到上限就整档清空重来，不留一份没人回收的清单。
pub(crate) const MEASURE_CACHE_MAX: usize = 512;

/// 一档的键：（字号位模式, 字重, 对齐）。主窗口每一档都出自 [`text_format`]，
/// 彼此只差这三样，见 [`measure_text_cached`] 那段。
type MeasureFmtKey = (u32, i32, i32);
/// 某一档下"文本 → 宽度"。
type MeasurePerFmt = std::collections::BTreeMap<String, f32>;

thread_local! {
    /// 度量缓存：外层按档位（字号, 字重, 对齐）分桶，内层按文本。
    ///
    /// 内层用 `String` 当键、拿 `&str` 查（`String: Borrow<str>`）—— 命中时**一次分配都没有**，
    /// 只有头一回见到的文本才付那一次。画图只在 UI 线程上跑，线程局部就够。
    static MEASURED: std::cell::RefCell<std::collections::BTreeMap<MeasureFmtKey, MeasurePerFmt>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

pub(crate) fn text_format(
    dw: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        // 与旧 WebView 的 `--font: "Segoe UI", "Microsoft YaHei", "微软雅黑", sans-serif`
        // 同一顺序：拉丁字母与数字用 Segoe UI，中文由 DirectWrite 的字体回退落到雅黑。
        // 原来这里直接写 "Microsoft YaHei UI"，把数字也交给了雅黑 —— 主界面的 14,114、
        // 图表刻度、表格数字全比旧版粗一档，就是"字体看着不对"的来源。
        let f = dw.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )?;
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        Ok(f)
    }
}

/// 主窗口所有文字的基准字重。他 2026-10-30 先点了"名字加粗"，看过之后又要**整体**加粗 ⇒
/// 常规那一档抬到 600。⚠ 雅黑只有 400/700 两档，汉字在 600 上会落到 700（真的粗），
/// 拉丁字母与数字落在 Segoe UI Semibold 上 —— 两边的"粗"程度本来就不同，这是字体本身的
/// 限制，不是两种尺子。
pub(crate) const UI_WEIGHT: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_SEMI_BOLD;
/// 强调档：比基准再重一级。拉丁字母上看得见差别；汉字两边都是 700，只能靠字号或颜色分。
pub(crate) const UI_WEIGHT_EM: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_BOLD;
/// 次要信息的常规档。三档字重是本轮观感的骨架：
/// 展示 700（`h1` / `value` / `settings_h`）→ 强档 600（正文、名字、要扫的数字）
/// → 常规 400（说明、表头、刻度、脚注）。
///
/// ⚠ 雅黑只有 400/700 两档：600 的汉字会落到 700，所以"600 与 700"在中文上没有区别，
/// 层级只能靠 **regular↔strong 这一跳 + 颜色**。次要文字若一律写 600，整屏就是一片同重的粗字。
pub(crate) const UI_WEIGHT_REG: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_NORMAL;

/// 设置页值框与正文那一档的字号（`text13` / `center13`），以及说明行那一档（`text12`）。
///
/// 说明行的宽度守卫（`data.rs` 的 `every_help_row_fits_before_its_value_box`）现在不再自己
/// 按字号换算：它拿 `build_formats` 交回的 `text12` 那一档实测宽度，所以字号一改判据跟着改。
/// 两档还是要单列成常量 —— 这块 UI 不按矩形裁切（`NO_WRAP`、不设 `DWRITE_TRIMMING`），
/// 说明越宽就照画进右边那颗值框，宽度只许有一把尺子。
pub(crate) const SETTINGS_TEXT_PT: f32 = 14.0;
pub(crate) const SETTINGS_HELP_PT: f32 = 13.5;
/// 次要信息那一档（`caption` / `caption_right` / `caption_center`）的字号。
///
/// 列出来是因为排行页摘要那一格的**字符预算**要按它换算。以前那格直接借了
/// `char_budget`（按 `SETTINGS_HELP_PT` 算）：两档字号不相等，预算与屏上像素就不是
/// 一把尺子 —— 窄窗口下按"装得下"放行、字照画到胶囊底下。
pub(crate) const CAPTION_PT: f32 = 13.0;
/// 正文那一档（`body` / `tab` / `table_name`）的字号。
///
/// 与前两档同一个理由：设备名、插件名这类**画在定宽格子里的动态文本**要按这一档算字符
/// 预算，字号写两遍就等于两把尺子（这块 UI 不按矩形裁切，超出去的字照画）。
pub(crate) const BODY_PT: f32 = 13.5;
/// 最小的一档（`small` / `right` / `center_small`）：图上悬停读数吃的是它，
/// 而那颗气泡只有 150 DIP 宽 —— 预算与字号同样得是同一把尺子。
pub(crate) const SMALL_PT: f32 = 13.0;

fn right_format(dw: &IDWriteFactory, size: f32) -> windows::core::Result<IDWriteTextFormat> {
    right_format_w(dw, size, UI_WEIGHT)
}

fn right_format_w(
    dw: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    let f = text_format(dw, size, weight)?;
    unsafe {
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
    }
    Ok(f)
}

fn center_format(dw: &IDWriteFactory, size: f32) -> windows::core::Result<IDWriteTextFormat> {
    center_format_w(dw, size, UI_WEIGHT)
}

/// 居中且带字重的一档：设置页那些章（「开」「执行」「没有贴图」）是白字压在饱和底色上，
/// 400 那一档在这种底色上看着比实际细。
/// ⚠ 汉字这一侧要留意：雅黑只有 400/700 两档，600 会被就近挑到 700，
/// 所以"稍微粗一点"只对拉丁字母与数字成立。
fn center_format_w(
    dw: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    let f = text_format(dw, size, weight)?;
    unsafe {
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
    }
    Ok(f)
}
