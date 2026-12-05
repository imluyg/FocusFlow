//! 占位视图：「待迁移」卡片（O1.1 首个从 main.rs 拆出的视图）。
use crate::ui::widgets::rect;
use crate::{content_top, P, R_CARD};
use windows::Win32::Graphics::Direct2D::Common::*;

/// 还没接上的页签兜底：页签数越界时会走到这里，所以它必须留在 `match vs.view` 的最后一支。
pub(crate) fn draw_placeholder(p: &P<'_>, w: f32, h: f32, view: usize) {
    let m = 16.0;
    let top = content_top(view);
    draw_placeholder_card(p, rect(m, top, w - m * 2.0, h - top - m), "待迁移");
}

pub(crate) fn draw_placeholder_card(p: &P<'_>, r: D2D_RECT_F, text: &str) {
    p.card(r, R_CARD);
    p.text(
        text,
        rect(r.left, r.top + 120.0, r.right - r.left, 24.0),
        &p.fmt.center_small,
        &p.br.muted,
    );
}
