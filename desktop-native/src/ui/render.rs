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
    pub(crate) fn new_comp(hwnd: HWND, dpi: f32, w: u32, h: u32) -> Option<Self> {
        unsafe {
            let levels = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut device: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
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
}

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
