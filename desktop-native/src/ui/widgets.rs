//! 通用 UI 绘制/几何助手：O1.1 起从 main.rs 逐步拆出，先搬最底层的 rect/hit。
use windows::Win32::Graphics::Direct2D::Common::*;

pub(crate) fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

pub(crate) fn hit(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}
