//! 渲染目标 / 交换链：合成(Comp: D3D11 + DirectComposition) 与 Hwnd 两条路统一到 ID2D1RenderTarget。
//!
//! O1.1 PR2 从 main.rs 搬出：纯搬家、不改逻辑（`Target`/`Kind`/`Comp`/`present`/`resize`/`target_bitmap`）。
use crate::tracing_note;
use std::mem::ManuallyDrop;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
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
