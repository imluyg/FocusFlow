//! 纯几何 / 像素裁决（从 `snip.rs` 抽出，逻辑未改）。
//!
//! 这一块不碰窗口、不碰后台缓冲：选区矩形与手柄、标记（矩形/箭头/笔/马赛克/文字）的命中、
//! 移动/缩放、工具条布局、像素拼合与裁剪。红利是它们全是纯函数，能被用例直接从数上钉住。
use super::*;

// ===== 纯几何 / 像素裁决 =====

/// 任意两点折成「左上 + 右下」，返回 (l, t, r, b)。
pub fn norm_rect(x0: i32, y0: i32, x1: i32, y1: i32) -> (i32, i32, i32, i32) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

/// 把 (l,t,r,b) 夹进 [0..w, 0..h]，并保证不退化成负面积。
pub fn clamp_rect(rc: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32, i32, i32) {
    let l = rc.0.clamp(0, w);
    let t = rc.1.clamp(0, h);
    let r = rc.2.clamp(0, w);
    let b = rc.3.clamp(0, h);
    (l.min(r), t.min(b), r.max(l), b.max(t))
}

/// 八个手柄的中心（顺序与 [`Drag::Handle`] 的编号一致）。
pub fn handle_points(rc: (i32, i32, i32, i32)) -> [(i32, i32); 8] {
    let (l, t, r, b) = rc;
    let (mx, my) = ((l + r) / 2, (t + b) / 2);
    [
        (l, t),
        (mx, t),
        (r, t),
        (r, my),
        (r, b),
        (mx, b),
        (l, b),
        (l, my),
    ]
}

/// 命中哪个手柄（没有就 `None`）。只在选区已定的阶段用。
pub fn hit_handle(rc: (i32, i32, i32, i32), x: i32, y: i32) -> Option<u8> {
    hit_handle_at(rc, x, y, ui_scale())
}

pub(super) fn hit_handle_at(rc: (i32, i32, i32, i32), x: i32, y: i32, scale: f32) -> Option<u8> {
    let half = ui_at(HANDLE_PX, scale) / 2;
    for (i, (hx, hy)) in handle_points(rc).iter().enumerate() {
        if x >= hx - half && x <= hx + half && y >= hy - half && y <= hy + half {
            return Some(i as u8);
        }
    }
    None
}

/// 点在选区里吗（边界上算里面）。
pub fn inside_rect(rc: (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    x >= rc.0 && x <= rc.2 && y >= rc.1 && y <= rc.3
}

/// 拖某个手柄到 (nx, ny) 之后的新选区：只动该动的那条边，夹住屏幕，不许翻面也不许缩成 0。
pub fn resize_rect(
    rc: (i32, i32, i32, i32),
    idx: u8,
    nx: i32,
    ny: i32,
    w: i32,
    h: i32,
) -> (i32, i32, i32, i32) {
    let (mut l, mut t, mut r, mut b) = rc;
    let min = MIN_SEL;
    match idx {
        0 => {
            l = nx.min(r - min);
            t = ny.min(b - min);
        }
        1 => t = ny.min(b - min),
        2 => {
            r = nx.max(l + min);
            t = ny.min(b - min);
        }
        3 => r = nx.max(l + min),
        4 => {
            r = nx.max(l + min);
            b = ny.max(t + min);
        }
        5 => b = ny.max(t + min),
        6 => {
            l = nx.min(r - min);
            b = ny.max(t + min);
        }
        _ => l = nx.min(r - min),
    }
    clamp_rect((l, t, r, b), w, h)
}

/// 整体搬动选区（保持大小），夹在屏幕里；选区比屏幕还宽时退回贴左/贴顶。
pub fn move_rect(
    rc: (i32, i32, i32, i32),
    dx: i32,
    dy: i32,
    w: i32,
    h: i32,
) -> (i32, i32, i32, i32) {
    let sw = rc.2 - rc.0;
    let sh = rc.3 - rc.1;
    let l = if w >= sw {
        (rc.0 + dx).clamp(0, w - sw)
    } else {
        0
    };
    let t = if h >= sh {
        (rc.1 + dy).clamp(0, h - sh)
    } else {
        0
    };
    (l, t, l + sw, t + sh)
}

/// 方向键挪一步。
pub fn nudge_rect(
    rc: (i32, i32, i32, i32),
    dx: i32,
    dy: i32,
    w: i32,
    h: i32,
) -> (i32, i32, i32, i32) {
    move_rect(rc, dx, dy, w, h)
}

/// Shift+方向键改大小：只动右下两条边，夹屏幕、夹最小尺寸。
pub fn grow_rect(
    rc: (i32, i32, i32, i32),
    dx: i32,
    dy: i32,
    w: i32,
    h: i32,
) -> (i32, i32, i32, i32) {
    resize_rect(
        rc,
        4,
        (rc.2 + dx).clamp(0, w),
        (rc.3 + dy).clamp(0, h),
        w,
        h,
    )
}

/// 蒙版：整幅 BGRA 每通道乘 [`VEIL_MUL`]，alpha 钉成 255。
///
/// 单独写成纯函数是因为"选区里外看到的是不是同一张图"这件事只能在这里判：
/// 压暗的一份铺满全屏，亮区由 [`compose_into_region`] 从同一批像素里抄回来。
pub fn dim_bgra(src: &[u8]) -> Vec<u8> {
    let (pixels, _) = src.as_chunks::<4>();
    // 先把目的地按像素数开好、再逐格写。旧写法是一像素四次 `push`（整屏就是七百多万次
    // 调用），开层那一下的压暗耗时几乎全在这里；原地写能让编译器把四个通道并成一次存取。
    let mut out = vec![0u8; pixels.len() * 4];
    for (o, px) in out.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
        o[0] = (px[0] as u32 * VEIL_MUL / 255) as u8;
        o[1] = (px[1] as u32 * VEIL_MUL / 255) as u8;
        o[2] = (px[2] as u32 * VEIL_MUL / 255) as u8;
        o[3] = 255;
    }
    out
}

/// 铺一帧的底：`clip` 之内先写压暗的那份，再把亮区（选区或悬停命中的窗口）那几行从原图抄回来。
///
/// 这是"每帧搬多少字节"的唯一裁决点，也是屏上与出图同源的那一处：
/// * 目标就是双缓冲那块内存位图的像素，写完再交给窗口，窗口整帧只被碰一次；
/// * 只动 `clip` 这一块，其余像素保持缓冲里已有的那份 —— 拖框时屏幕真正在变的只有选区、
///   放大镜与几条读数带，而整屏搬运在 1920x1080 上实测 1.5 毫秒，一帧的地板几乎全是它；
/// * 抓屏回来的 alpha 那一字节是 0（GDI 的 BGRA 不填它）。走内存位图 + `BitBlt` 时它会
///   原样落到窗口表面，压暗那份本来就是 255，所以这里把亮区也钉成 255 ——
///   否则"选区里"就变成"选区里透出个黑块"。
///
/// 三份缓冲长度都必须够一屏；不够就整帧不动笔（宁可这一帧没更新，也不要写脏别人的内存）。
///
/// 返回这一帧**搬了多少字节**：字节数是可以判的，毫秒在这台机器上有 ±1.5 ms 的噪声。
/// 于是"每帧只碰动过的那一块"这句话有了不靠计时的判据 —— 区域退化回整屏时，用例就叫。
pub fn compose_into_region(
    dst: &mut [u8],
    base: &[u8],
    dim: &[u8],
    bright: Option<(i32, i32, i32, i32)>,
    clip: (i32, i32, i32, i32),
    w: i32,
    h: i32,
) -> usize {
    if w <= 0 || h <= 0 {
        return 0;
    }
    let need = (w as usize) * (h as usize) * 4;
    if dst.len() < need || base.len() < need || dim.len() < need {
        return 0;
    }
    let (cl, ct, cr, cb) = clamp_rect(clip, w, h);
    let band = (cr - cl) as usize * 4;
    if band == 0 {
        return 0;
    }
    let mut moved = 0usize;
    for y in ct..cb {
        let i = (y as usize * w as usize + cl as usize) * 4;
        dst[i..i + band].copy_from_slice(&dim[i..i + band]);
        moved += band;
    }
    let Some((bl, bt, br, bb)) = bright else {
        return moved;
    };
    let (l, t) = (bl.max(cl).max(0), bt.max(ct));
    let (r, b) = (br.min(cr), bb.min(cb));
    let row = (r - l).max(0) as usize * 4;
    if row == 0 {
        return moved;
    }
    for y in t..b {
        let i = (y as usize * w as usize + l as usize) * 4;
        dst[i..i + row].copy_from_slice(&base[i..i + row]);
        for px in dst[i..i + row].as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        moved += row;
    }
    moved
}

/// 两个矩形的最小外包；空的那一侧直接交出另一侧。
///
/// 为什么不能省这一步：`(0,0,0,0)` 也参与 min/max 的话，并集会被那个原点吃掉，
/// 于是"上一帧碰过哪里"永远算不出来。
pub fn union_rect(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    if rect_empty(a) {
        return b;
    }
    if rect_empty(b) {
        return a;
    }
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

pub(super) fn rect_empty(r: (i32, i32, i32, i32)) -> bool {
    r.2 <= r.0 || r.3 <= r.1
}

pub(super) fn pad_rect(r: (i32, i32, i32, i32), pad: i32) -> (i32, i32, i32, i32) {
    (r.0 - pad, r.1 - pad, r.2 + pad, r.3 + pad)
}

/// 一整条横带（左右都到屏边）。
///
/// 读数那种底盒为什么按带走：`chip_origin` 会把超出可见区的盒子**向左/向上**夹回屏内，
/// 同一句读数在不同落点下占的列不一样。整条宽度只有 30 来像素高，比整屏便宜两个数量级，
/// 又保证不会把夹回去的那一格漏在范围外。
pub(super) fn band(y0: i32, y1: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    clamp_rect((0, y0, w, y1), w, h)
}

/// 一处读数底盒的最坏范围。
///
/// `draw_chip` 会把超出可见区的盒子**向左/向上**夹回屏内（走的是 `chip_origin`），于是同一句
/// 读数有两种落点：贴着锚点那一行，和被挤到屏幕底边那一行。两条都得算进来 —— 少算一条，
/// 屏幕上就把上一帧那句读数留在原地。横向按整条带走：夹回之后落在哪一列不必预知。
pub(super) fn chip_band(y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    chip_band_at(y, w, h, ui_scale())
}

pub(super) fn chip_band_at(y: i32, w: i32, h: i32, scale: f32) -> (i32, i32, i32, i32) {
    let max_h = ui_at(CHIP_MAX_H, scale);
    let margin = ui_at(6, scale);
    let mut r = band(y - margin, y + max_h + margin, w, h);
    if y < 0 {
        // 锚点在屏幕上方（选区贴着第一行）：盒子被夹到屏幕顶那一格才是真落点
        r = union_rect(r, band(0, max_h + margin, w, h));
    }
    if y + max_h > h {
        // 这一刻才可能挤回屏内，落点只能更靠上：把屏幕底边那一条一起算进来
        r = union_rect(r, band(h - max_h - margin, h, w, h));
    }
    r
}

/// 亮区落在哪一块：拖框中或选区已定用选区，Select 阶段用悬停命中的窗口。
///
/// 绘制与 [`frame_content`] 共用这一份判据 —— 两处各写一遍的话，范围算窄了会留残影。
pub fn bright_rect(s: &SnipState) -> Option<(i32, i32, i32, i32)> {
    match s.drag {
        Some((Drag::New, _, _))
        | Some((Drag::NewPending, _, _))
        | Some((Drag::Handle(_), _, _))
        | Some((Drag::Mark, _, _))
        | Some((Drag::Pick(_), _, _))
        | Some((Drag::Endpoint(_, _), _, _)) => Some(s.sel),
        None => {
            if s.phase == Phase::Adjust {
                Some(s.sel)
            } else {
                s.hover
            }
        }
    }
}

/// 画标注时要不要连旧笔迹一起画。
///
/// 重新框选（`Drag::New`）期间 `bright_rect` 已经换成新框原点，旧标注仍存着选区
/// 本地坐标；这时若照旧画，每一笔都会被按新框原点错位重画、跟着新框裁剪，直到松手
/// `finish_selection` 才清掉。所以拖新框期间只画新框与实时那一笔，旧标注先藏起来；
/// 待定态（`NewPending`，还没越过门槛）以及手柄/搬动/编辑都必须继续显示旧标注。
pub fn marks_visible(drag: Option<(Drag, i32, i32)>) -> bool {
    !matches!(drag, Some((Drag::New, _, _)))
}

/// 读数底盒的最坏高度：行高 + 内边距，再放一档给字形的外溢。
pub(super) const CHIP_MAX_H: i32 = CHIP_FONT_H + CHIP_PAD_V + 12;

/// 这一帧会画在蒙版**之上**的所有块（不含上一帧那一份）。
///
/// 这块范围是"帧与帧之间怎么接力"的唯一裁决点：绘制先把它恢复成纯蒙版再画新的，
/// 交出去也只交这一块。少算一像素，屏幕上就把上一帧的残影留在原地，
/// 所以每一块都往外多留几像素（描边 2、手柄 8、读数的落点还会被夹回屏内）。
pub fn frame_content(s: &SnipState) -> (i32, i32, i32, i32) {
    let (w, h) = (s.base_w, s.base_h);
    let mut r = (0, 0, 0, 0);
    if let Some(b) = bright_rect(s) {
        r = union_rect(r, pad_rect(b, ui(12)));
        r = union_rect(r, chip_band(b.1 - ui(24), w, h));
    }
    if s.phase == Phase::Adjust {
        let (_, bar) = bar_rects(s.sel, w, h);
        r = union_rect(
            r,
            pad_rect((bar.0, bar.1, bar.0 + bar.2, bar.1 + bar.3), ui(4)),
        );
    }
    if s.phase == Phase::Select && s.drag.is_none() {
        r = union_rect(r, chip_band(ui(COORD_Y), w, h));
        r = union_rect(r, chip_band(ui(COORD_Y + CHIP_MAX_H + 8), w, h));
    }
    if s.notice.is_some() {
        // 贴到屏幕顶时那句改画在选区里侧：两种落点都算进来
        r = union_rect(r, chip_band(s.sel.1 - ui(48), w, h));
        r = union_rect(r, chip_band(s.sel.1 + ui(26), w, h));
    }
    clamp_rect(r, w, h)
}

/// 把 src 里 (x,y,w,h) 这一块按**绝对**格网做格子平均，返回 w*h*4 的 BGRA（越界填 0）。
///
/// 格子锚在**保存下来的那张图**的原点，而不是这一块的左上角：两块马赛克挨着时缝不能
/// 错位，而"块起点不整格"是唯一能测出锚点的形状。
///
/// `anchor` 就是那张图的原点在 `src` 坐标系里的位置：烤图时 `src` 本身就是那张图 ⇒
/// `(0, 0)`；预览时 `src` 是整屏的冻结图 ⇒ 是选区的左上角。原来这一维根本没进参数，
/// 预览的格网于是锚在屏幕上、文件里的锚在选区上，选区起点不整格时两处把像素分成
/// 不同的组 ⇒ 屏幕上看到的马赛克不是存下来的那个（所见非所得）。
#[allow(clippy::too_many_arguments)] // 源图 + 源尺寸 + 矩形 + 格宽 + 锚点：拆开传反而要在调用点各抄一遍
pub fn mosaic_block(
    src: &[u8],
    src_w: i32,
    src_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    cell: i32,
    anchor: (i32, i32),
) -> Vec<u8> {
    let mut out = vec![0u8; (w.max(0) as usize) * (h.max(0) as usize) * 4];
    if w <= 0 || h <= 0 || cell <= 0 || src_w <= 0 || src_h <= 0 || out.is_empty() {
        return out;
    }
    let mut cy = anchor.1 + ((y.max(0) - anchor.1).div_euclid(cell) * cell);
    while cy < y + h {
        let mut cx = anchor.0 + ((x.max(0) - anchor.0).div_euclid(cell) * cell);
        while cx < x + w {
            let (gx0, gy0) = (cx.max(x).max(0), cy.max(y).max(0));
            let (gx1, gy1) = (
                (cx + cell).min(x + w).min(src_w),
                (cy + cell).min(y + h).min(src_h),
            );
            if gx1 > gx0 && gy1 > gy0 {
                let (mut sb, mut sg, mut sr, mut n) = (0u64, 0u64, 0u64, 0u64);
                for sy in gy0..gy1 {
                    for sx in gx0..gx1 {
                        let i = (sy as usize * src_w as usize + sx as usize) * 4;
                        if i + 3 < src.len() {
                            sb += src[i] as u64;
                            sg += src[i + 1] as u64;
                            sr += src[i + 2] as u64;
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    let (ab, ag, ar) = (
                        sb.checked_div(n).unwrap_or(0) as u8,
                        sg.checked_div(n).unwrap_or(0) as u8,
                        sr.checked_div(n).unwrap_or(0) as u8,
                    );
                    for py in gy0..gy1 {
                        for px in gx0..gx1 {
                            let oi = (((py - y) as usize) * w as usize + (px - x) as usize) * 4;
                            if oi + 3 < out.len() {
                                out[oi] = ab;
                                out[oi + 1] = ag;
                                out[oi + 2] = ar;
                                out[oi + 3] = 255;
                            }
                        }
                    }
                }
            }
            cx += cell;
        }
        cy += cell;
    }
    out
}

/// 从整幅缓冲里逐行裁一块；越界判失败（`None`），不许静默少裁几行。
pub fn crop_rect(src: &[u8], src_w: i32, x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if src_w <= 0 || w <= 0 || h <= 0 || x < 0 || y < 0 {
        return None;
    }
    let row_bytes = src_w as usize * 4;
    if row_bytes == 0 || !src.len().is_multiple_of(row_bytes) {
        return None;
    }
    let src_h = src.len() / row_bytes;
    if x + w > src_w || y + h > src_h as i32 {
        return None;
    }
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for row in 0..h as usize {
        let from = ((y as usize + row) * src_w as usize + x as usize) * 4;
        out.extend_from_slice(&src[from..from + w as usize * 4]);
    }
    Some(out)
}

/// 色块 = 一块纯色像素（w×h 个，一个不多一个不少）。
///
/// 不走 GDI 的 `Rectangle`：一是粗笔会往块外溢 1 像素（打码盖到旁边的桌面上），
/// 二是实测在 DIB 段里它只落下了左上角那一个像素 —— 纯色填充本来就是纯像素运算，没必要绕。
pub fn fill_block(w: i32, h: i32, color: u32) -> Vec<u8> {
    let (b, g, r) = (
        ((color >> 16) & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        (color & 0xFF) as u8,
    );
    let mut out = vec![0u8; (w.max(0) as usize) * (h.max(0) as usize) * 4];
    for px in out.as_chunks_mut::<4>().0 {
        px[0] = b;
        px[1] = g;
        px[2] = r;
        px[3] = 255;
    }
    out
}

/// 工具条排版：按最大宽度流式换行，返回**相对条内原点**的按钮与整条的宽、高。
// 100% 基线的纯几何包装：产品走 `bar_flow_scaled`，这里的入口留给按 DPI 分档的用例。
#[allow(dead_code)]
pub fn bar_flow(max_w: i32) -> (Vec<BarBtn>, i32, i32) {
    bar_flow_scaled(max_w, 1.0)
}

pub(super) fn bar_flow_scaled(max_w: i32, scale: f32) -> (Vec<BarBtn>, i32, i32) {
    let row_h = ui_at(BAR_ROW_H, scale);
    let gap = ui_at(BAR_GAP, scale);
    let group_gap = ui_at(BAR_GROUP_GAP, scale);
    let mut btns: Vec<BarBtn> = Vec::new();
    let (mut x, mut row, mut row_w, mut total_w) = (0i32, 0i32, 0i32, 0i32);
    for (i, (id, label, w, group)) in BAR_SPECS.iter().enumerate() {
        let w = ui_at(*w, scale);
        if i > 0 {
            x += if *group { group_gap } else { gap };
        }
        if x > 0 && x + w > max_w {
            total_w = total_w.max(row_w);
            row += 1;
            x = 0;
        }
        btns.push(BarBtn {
            id,
            label,
            x,
            y: row * (row_h + gap),
            w,
            h: row_h,
        });
        x += w;
        row_w = x;
    }
    total_w = total_w.max(row_w);
    let rows = row + 1;
    (btns, total_w, rows * row_h + (rows - 1) * gap)
}

/// 工具条整条的落点：默认贴选区下方 6 像素；底下放不下翻到选区上方，
/// 再把横向夹回屏幕（四周各留 4 像素）。
#[allow(dead_code)]
pub fn bar_placement(
    sel: (i32, i32, i32, i32),
    screen_w: i32,
    screen_h: i32,
    bar_w: i32,
    bar_h: i32,
) -> (i32, i32) {
    bar_placement_scaled(sel, screen_w, screen_h, bar_w, bar_h, 1.0)
}

pub(super) fn bar_placement_scaled(
    sel: (i32, i32, i32, i32),
    screen_w: i32,
    screen_h: i32,
    bar_w: i32,
    bar_h: i32,
    scale: f32,
) -> (i32, i32) {
    let gap = ui_at(6, scale);
    let margin = ui_at(4, scale);
    let mut y = sel.3 + gap;
    if y + bar_h > screen_h - margin {
        y = (sel.1 - bar_h - gap).max(margin);
    }
    if y < margin {
        y = margin;
    }
    let mut x = sel.0;
    if x + bar_w > screen_w - margin {
        x = (screen_w - margin - bar_w).max(0);
    }
    if x < margin {
        x = margin;
    }
    (x, y)
}

/// 工具条按钮（覆盖层客户区绝对坐标）+ 整条的外框。
pub fn bar_rects(
    sel: (i32, i32, i32, i32),
    screen_w: i32,
    screen_h: i32,
) -> (Vec<BarBtn>, (i32, i32, i32, i32)) {
    bar_rects_at(sel, screen_w, screen_h, ui_scale())
}

pub(super) fn bar_rects_at(
    sel: (i32, i32, i32, i32),
    screen_w: i32,
    screen_h: i32,
    scale: f32,
) -> (Vec<BarBtn>, (i32, i32, i32, i32)) {
    let pad = ui_at(BAR_PAD, scale);
    let min_screen = (screen_w - ui_at(8, scale)).max(ui_at(120, scale));
    let min_w = ui_at(360, scale);
    let max_w = ((sel.2 - sel.0) * 2).clamp(min_w, min_screen.max(min_w));
    let (mut btns, bw, bh) = bar_flow_scaled(max_w, scale);
    let (ox, oy) = bar_placement_scaled(sel, screen_w, screen_h, bw + 2 * pad, bh + 2 * pad, scale);
    for b in btns.iter_mut() {
        b.x += ox + pad;
        b.y += oy + pad;
    }
    (btns, (ox, oy, bw + 2 * pad, bh + 2 * pad))
}

pub(super) fn hit_btn(btns: &[BarBtn], x: i32, y: i32) -> Option<usize> {
    btns.iter()
        .position(|b| x >= b.x && x < b.x + b.w && y >= b.y && y < b.y + b.h)
}

/// 出图文件名：`snip_<时间戳>_<宽>x<高>.png`，同秒连按靠 `_2` 后缀区分。
///
/// 时间戳与目录清单都从外面喂进来，所以这条判据不依赖真实时钟和真实磁盘。
/// 同秒不区分就是**覆盖**：连按两次只剩一张，那正是旧命名（只到秒）丢图的方式。
pub fn out_name(ts: &str, w: u32, h: u32, listing: &[String]) -> String {
    let base = focusflow_core::capture::name_stem(ts, w, h);
    focusflow_core::capture::unique_name(&base, "png", listing)
}

/// 这一笔的包围盒（选区本地坐标）。文字按"字号 × 字数"估一个框：够让人点着它就行。
pub fn mark_bbox(m: &Mark) -> Option<(i32, i32, i32, i32)> {
    match &m.shape {
        Shape::Rect(x, y, w, h) | Shape::Block(x, y, w, h) | Shape::Mosaic(x, y, w, h) => {
            Some((*x, *y, *x + *w, *y + *h))
        }
        Shape::Arrow(x0, y0, x1, y1) => {
            let (mut l, mut t, mut r, mut b) = (
                (*x0).min(*x1),
                (*y0).min(*y1),
                (*x0).max(*x1),
                (*y0).max(*y1),
            );
            // 两翼也画在选区里：bbox 只取端点会让 move_mark 算成零高度，
            // 把箭头顶到边缘、翼尖被裁掉。
            for (hx, hy) in arrow_head_points(*x0, *y0, *x1, *y1) {
                l = l.min(hx);
                t = t.min(hy);
                r = r.max(hx);
                b = b.max(hy);
            }
            Some((l, t, r, b))
        }
        Shape::Pen(pts) => {
            let (mut l, mut t, mut r, mut b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for (x, y) in pts {
                l = l.min(*x);
                t = t.min(*y);
                r = r.max(*x);
                b = b.max(*y);
            }
            if pts.is_empty() {
                None
            } else {
                Some((l, t, r, b))
            }
        }
        Shape::Text(x, y, s) => {
            // 至少占一个字号宽：空串也不许缩成一个点，否则选中它得像素级准
            let f = m.style.font.max(1);
            let w = (s.encode_utf16().count() as i32 * f).max(f);
            Some((*x, *y, x + w, y + f))
        }
    }
}

/// 箭头尖端两翼的落点（与 `draw::draw_arrow` 同一公式、同一取整），供命中区使用。
///
/// 两翼从终点 (x1,y1) 朝起点方向退 25°、长 `ui(14)`：实际画出来的像素会落在
/// 线段包围盒之外（例如水平箭头的翼尖在 y1±6），命中区不认这两翼，用户点在
/// 箭头上就选不中。
fn arrow_head_points(x0: i32, y0: i32, x1: i32, y1: i32) -> [(i32, i32); 2] {
    let dx = (x1 - x0) as f32;
    let dy = (y1 - y0) as f32;
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (-dx / len, -dy / len);
    let a = 25f32.to_radians();
    let mut out = [(x1, y1); 2];
    for (i, s) in [1.0f32, -1.0].into_iter().enumerate() {
        let (c, sn) = (a.cos(), a.sin() * s);
        let rx = ux * c - uy * sn;
        let ry = ux * sn + uy * c;
        out[i] = (
            (x1 as f32 + rx * ui(14) as f32) as i32,
            (y1 as f32 + ry * ui(14) as f32) as i32,
        );
    }
    out
}

/// 这一点压在这一笔上了吗。空心形状按"包围盒 + 容差"：粗笔本来就该宽松点得到。
pub fn mark_hit(m: &Mark, x: i32, y: i32) -> bool {
    let tol = (m.style.w / 2).max(4);
    match &m.shape {
        Shape::Rect(..) | Shape::Pen(..) => match mark_bbox(m) {
            Some((l, t, r, b)) => x >= l - tol && x <= r + tol && y >= t - tol && y <= b + tol,
            None => false,
        },
        Shape::Arrow(x0, y0, x1, y1) => {
            let (mut l, mut t, mut r, mut b) = (
                (*x0).min(*x1),
                (*y0).min(*y1),
                (*x0).max(*x1),
                (*y0).max(*y1),
            );
            for (hx, hy) in arrow_head_points(*x0, *y0, *x1, *y1) {
                l = l.min(hx);
                t = t.min(hy);
                r = r.max(hx);
                b = b.max(hy);
            }
            x >= l - tol && x <= r + tol && y >= t - tol && y <= b + tol
        }
        Shape::Block(l, t, w, h) | Shape::Mosaic(l, t, w, h) => {
            x >= *l && x < *l + *w && y >= *t && y < *t + *h
        }
        Shape::Text(..) => match mark_bbox(m) {
            Some((l, t, r, b)) => x >= l && x <= r && y >= t && y <= b,
            None => false,
        },
    }
}

/// 从最上面那笔往下找：后画的盖在前面那笔上，取消时也该先被拿到。
pub fn topmost_hit(marks: &[Mark], x: i32, y: i32) -> Option<usize> {
    marks
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| mark_hit(m, x, y))
        .map(|(i, _)| i)
}

/// 把一笔整体搬 (dx,dy)，并把整个包围盒夹在选区里。
pub fn move_mark(m: &mut Mark, dx: i32, dy: i32, selection_w: i32, selection_h: i32) {
    let (dx, dy) = match mark_bbox(m) {
        Some((l, t, r, b)) => {
            let mark_w = (r - l).max(0) as i64;
            let mark_h = (b - t).max(0) as i64;
            let max_x = (selection_w as i64 - mark_w).max(0);
            let max_y = (selection_h as i64 - mark_h).max(0);
            let next_x = (l as i64 + dx as i64).clamp(0, max_x);
            let next_y = (t as i64 + dy as i64).clamp(0, max_y);
            ((next_x - l as i64) as i32, (next_y - t as i64) as i32)
        }
        None => (dx, dy),
    };
    shift_mark(m, dx, dy);
}

/// 把一笔平移 (dx,dy)，**不夹选区**：选区本身挪动后要把笔迹反向平移同量，
/// 让它们继续盖在同一块底图像素上（越出选区的部分由渲染裁剪负责）。
pub fn shift_mark(m: &mut Mark, dx: i32, dy: i32) {
    match &mut m.shape {
        Shape::Rect(x, y, ..) | Shape::Block(x, y, ..) | Shape::Mosaic(x, y, ..) => {
            *x += dx;
            *y += dy;
        }
        Shape::Arrow(x0, y0, x1, y1) => {
            *x0 += dx;
            *y0 += dy;
            *x1 += dx;
            *y1 += dy;
        }
        Shape::Pen(pts) => {
            for p in pts.iter_mut() {
                p.0 += dx;
                p.1 += dy;
            }
        }
        Shape::Text(x, y, _) => {
            *x += dx;
            *y += dy;
        }
    }
}

/// 选中那一笔的手柄槽（选区本地坐标）。文字没有手柄：它跟着字号走。
///
/// - 块/框/马赛克：包围盒四个角，顺序左上、右上、右下、左下；
/// - 箭头/画笔：没有四个角，只有**真实**起点与终点（画笔为首点/尾点）。四个槽填成
///   `[起, 起, 终, 终]`：前两槽都改起点、后两槽都改终点，绘制端按相邻去重只画两个方块。
///   旧实现拿包围盒四角充当手柄：逆方向箭头的「头」不在起点槽上，拖头反而把尾拖走；
///   斜画笔的方块落在笔迹之外，拖一下就把首/尾直接跳到包围盒角上。
pub fn endpoint_points(m: &Mark) -> Option<[(i32, i32); 4]> {
    match &m.shape {
        Shape::Text(..) => None,
        Shape::Arrow(x0, y0, x1, y1) => {
            let (s, e) = ((*x0, *y0), (*x1, *y1));
            Some([s, s, e, e])
        }
        Shape::Pen(pts) => {
            let first = *pts.first()?;
            let last = *pts.last()?;
            Some([first, first, last, last])
        }
        _ => mark_bbox(m).map(|(l, t, r, b)| [(l, t), (r, t), (r, b), (l, b)]),
    }
}

/// 压中了选中那一笔的哪个角（与选区手柄同一套 8 像素命中框）。
pub fn hit_endpoint(m: &Mark, x: i32, y: i32) -> Option<u8> {
    let half = ui(HANDLE_PX) / 2;
    for (i, (hx, hy)) in endpoint_points(m)?.iter().enumerate() {
        if x >= hx - half && x <= hx + half && y >= hy - half && y <= hy + half {
            return Some(i as u8);
        }
    }
    None
}

/// 把选中那一笔的某个手柄拖到 (x,y)。按形状的语义改：块/框/马赛克改包围盒（不许翻面，
/// 最小留 1 像素），箭头/画笔的 0/1 槽改起点（首点）、2/3 槽改终点（尾点），文字不动。
pub fn resize_mark(m: &mut Mark, idx: u8, x: i32, y: i32) {
    match &mut m.shape {
        Shape::Rect(l, t, w, h) | Shape::Block(l, t, w, h) | Shape::Mosaic(l, t, w, h) => {
            let (r0, b0) = (*l + *w, *t + *h);
            let (mut nl, mut nt, mut nr, mut nb) = (*l, *t, r0, b0);
            match idx {
                0 => {
                    nl = x;
                    nt = y;
                }
                1 => {
                    nr = x;
                    nt = y;
                }
                2 => {
                    nr = x;
                    nb = y;
                }
                _ => {
                    nl = x;
                    nb = y;
                }
            }
            *l = nl.min(nr);
            *t = nt.min(nb);
            *w = (nr.max(nl) - *l).max(1);
            *h = (nb.max(nt) - *t).max(1);
        }
        Shape::Arrow(x0, y0, x1, y1) => match idx {
            0 | 1 => {
                *x0 = x;
                *y0 = y;
            }
            _ => {
                *x1 = x;
                *y1 = y;
            }
        },
        Shape::Pen(pts) => {
            let target = if idx < 2 {
                pts.first_mut()
            } else {
                pts.last_mut()
            };
            if let Some(p) = target {
                p.0 = x;
                p.1 = y;
            }
        }
        Shape::Text(..) => {}
    }
}

/// 拖笔的起点/当前点折成选区本地坐标里的一笔；太小（或太近）返回 `None` 不落 mark。
pub fn shape_from_drag(
    tool: u8,
    start: (i32, i32),
    cur: (i32, i32),
    pen_pts: &[(i32, i32)],
    sel: (i32, i32, i32, i32),
) -> Option<Shape> {
    let to_local = |p: (i32, i32)| (p.0 - sel.0, p.1 - sel.1);
    let (sx, sy) = to_local(start);
    let (cx, cy) = to_local(cur);
    let (w, h) = (sel.2 - sel.0, sel.3 - sel.1);
    match tool {
        0 | 3 | 4 => {
            let (l, t) = (sx.min(cx).clamp(0, w), sy.min(cy).clamp(0, h));
            let (r, b) = (sx.max(cx).clamp(0, w), sy.max(cy).clamp(0, h));
            if r - l < MIN_SEL || b - t < MIN_SEL {
                return None;
            }
            Some(match tool {
                0 => Shape::Rect(l, t, r - l, b - t),
                3 => Shape::Mosaic(l, t, r - l, b - t),
                _ => Shape::Block(l, t, r - l, b - t),
            })
        }
        1 => {
            // 先夹进选区再判退化：从边框线上起笔朝外拖时，夹取后的两端点会重合，
            // 旧实现拿夹取前的距离判定，于是落下一笔零长度、看不见的箭头，还占一次撤销。
            let (x0, y0) = (sx.clamp(0, w), sy.clamp(0, h));
            let (x1, y1) = (cx.clamp(0, w), cy.clamp(0, h));
            if (x1 - x0).abs() + (y1 - y0).abs() < MIN_SEL {
                return None;
            }
            // 箭头也夹进选区：拖到选区外时 GDI 会把箭头部裁掉，落盘只剩无头线段，
            // mark_bbox 还会越界，把 move_mark 的可用位移算错。
            Some(Shape::Arrow(x0, y0, x1, y1))
        }
        2 => {
            if pen_pts.is_empty() {
                return None;
            }
            // 画笔的每个点也要夹进来：越界的点同样会被 GDI 裁掉，且把 mark_bbox 撑大。
            Some(Shape::Pen(
                pen_pts
                    .iter()
                    .map(|p| (p.0.clamp(0, w), p.1.clamp(0, h)))
                    .collect(),
            ))
        }
        _ => None,
    }
}
