//! GDI 绘制（从 `snip.rs` 抽出，逻辑未改）。
//!
//! 后台缓冲、笔刷与字体缓存、箭头/标记/文字/工具条的绘制，以及屏上预览与出图共用的
//! `render_marks`。这一层只读状态、不推进状态机（状态与交互仍在 `snip.rs`）。
use super::*;

// ===== GDI 绘制 =====

/// 把一块 BGRA 写进 DIB 段的内存：越出图像的部分丢掉，绝不许写花相邻的行。
/// `bytes` 的长度必须是 w*h*4（`mosaic_block` 与 `fill_block` 都按这个承诺返回）。
/// 烤图那块缓冲的尺寸：宽与高**成对**传。
///
/// 为什么不拆成两个平行参数：`poke_pixels` 的旧签名里只有 `img_w`，图像高度根本没进来，
/// 于是"图外不落笔"只判得到左、右、上三边。成对传之后，漏掉高度这一件事在签名上就不成立。
#[derive(Clone, Copy)]
pub(super) struct DibSize {
    pub(super) w: i32,
    pub(super) h: i32,
}

/// 目标像素在那块缓冲里的字节下标：**四个边都判**，越出图像就不落笔。
///
/// 为什么要单独有这一层：旧写法只挡 `dy < 0`，所以把「色块 / 马赛克」那一笔往选区底边
/// 外面一拖，算出来的下标就落到 `w*h*4` 那块 DIB 之外。拖角那条（`Drag::Endpoint`）把
/// 局部坐标夹进 `[0, 宽高]`，而 `Drag::Pick` 走的 `move_mark` 只加增量、不夹界 ⇒ 拖得出
/// 界是真的会发生。release 是 `panic = "abort"`，越界写连一句报错都不会留在屏上。
pub(super) fn poke_dst_index(size: DibSize, x: i32, y: i32) -> Option<usize> {
    if x < 0 || y < 0 || x >= size.w || y >= size.h {
        return None;
    }
    Some((y as usize * size.w as usize + x as usize) * 4)
}

pub(super) unsafe fn poke_pixels(
    pv: *mut core::ffi::c_void,
    size: DibSize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bytes: &[u8],
) {
    unsafe {
        let dst = pv as *mut u8;
        for row in 0..h.max(0) {
            let dy = y + row;
            for col in 0..w.max(0) {
                let dx = x + col;
                let Some(di) = poke_dst_index(size, dx, dy) else {
                    continue;
                };
                let si = ((row * w.max(0)) + col) as usize * 4;
                if si + 3 >= bytes.len() {
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr().add(si), dst.add(di), 4);
            }
        }
    }
}

/// 读数条用的字号：`draw_chip` 的 `yaihe` 就用这一个数。
pub const CHIP_FONT_H: i32 = 20;
/// 读数条的上下内边距：底盒比文字高这么多（画的那一侧与预留的那一侧共用这一份）。
pub const CHIP_PAD_V: i32 = 6;

pub(super) unsafe fn blit_bgra(hdc: HDC, buf: &[u8], w: i32, h: i32, dx: i32, dy: i32) {
    if buf.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let info = BITMAPINFO {
        bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
        ..Default::default()
    };
    let _ = SetDIBitsToDevice(
        hdc,
        dx,
        dy,
        w as u32,
        h as u32,
        0,
        0,
        0,
        h as u32,
        buf.as_ptr() as *const _,
        &info,
        DIB_RGB_COLORS,
    );
}

/// 保证有一块 `w`×`h` 的双缓冲在位，返回它的 DC 与像素首地址。
///
/// 尺寸没变（绝大多数帧）就直接复用；拔屏/换分辨率后旧的还掉重开。
/// 建不出来时回 `None`：调用方改回"直接画窗口"那条老路 —— 少一次缓冲只是可能闪一下，
/// 而为一块没批下来的内存把整屏画成黑的，比原来的毛病更糟。
pub(super) unsafe fn back_acquire(bb: &mut BackBuffer, w: i32, h: i32) -> Option<(HDC, *mut u8)> {
    unsafe {
        if bb.fits(w, h) {
            return Some((HDC(bb.mem as *mut core::ffi::c_void), bb.bits as *mut u8));
        }
        back_release(bb);
        let info = BITMAPINFO {
            bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
            ..Default::default()
        };
        let screen = GetDC(None);
        let mut pv: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pv, None, 0) {
            Ok(d) => d,
            Err(_) => {
                ReleaseDC(None, screen);
                return None;
            }
        };
        if pv.is_null() {
            let _ = DeleteObject(dib.into());
            ReleaseDC(None, screen);
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        if mem.0.is_null() {
            let _ = DeleteObject(dib.into());
            return None;
        }
        let old = SelectObject(mem, dib.into());
        bb.mem = mem.0 as isize;
        bb.dib = dib.0 as isize;
        bb.old = old.0 as isize;
        bb.bits = pv as usize;
        bb.w = w;
        bb.h = h;
        Some((mem, pv as *mut u8))
    }
}

/// 还掉双缓冲：覆盖层关掉、或虚拟屏尺寸变了都走这一条（一屏就是八 MB 以上，挂着不放等于泄漏）。
pub(super) unsafe fn back_release(bb: &mut BackBuffer) {
    unsafe {
        if bb.mem != 0 {
            let mem = HDC(bb.mem as *mut core::ffi::c_void);
            if bb.old != 0 {
                let _ = SelectObject(mem, HGDIOBJ(bb.old as *mut core::ffi::c_void));
            }
            let _ = DeleteDC(mem);
        }
        if bb.dib != 0 {
            let _ = DeleteObject(HBITMAP(bb.dib as *mut core::ffi::c_void).into());
        }
        *bb = BackBuffer::empty();
    }
}

/// 粗线用几何笔（圆头圆角），细线用普通实线笔。
///
/// 为什么分两支：GDI 的 cosmetic 笔**无视宽度**，`CreatePen(PS_SOLID, 7, ..)` 画出来还是 1 像素，
/// "细/粗"两档在屏幕上会长得一模一样。
/// 屏上实时画一笔（与烤图同源：色块/马赛克都是像素运算，别的走 GDI）。
pub(super) unsafe fn draw_live(
    hdc: HDC,
    base: &[u8],
    base_w: i32,
    base_h: i32,
    rc: (i32, i32, i32, i32),
    m: &Mark,
) {
    unsafe {
        match &m.shape {
            Shape::Mosaic(x, y, mw, mh) => {
                let block = mosaic_block(
                    base,
                    base_w,
                    base_h,
                    rc.0 + *x,
                    rc.1 + *y,
                    *mw,
                    *mh,
                    MOSAIC_CELL,
                    (rc.0, rc.1),
                );
                blit_bgra(hdc, &block, *mw, *mh, rc.0 + *x, rc.1 + *y);
            }
            Shape::Block(x, y, mw, mh) => {
                let block = fill_block(*mw, *mh, m.style.rgb);
                blit_bgra(hdc, &block, *mw, *mh, rc.0 + *x, rc.1 + *y);
            }
            other => draw_shape(hdc, other, m.style, rc.0, rc.1),
        }
    }
}

pub(super) unsafe fn make_pen(st: Style) -> HPEN {
    unsafe {
        if st.w > 1 {
            let brush = LOGBRUSH {
                lbStyle: BS_SOLID,
                lbColor: COLORREF(st.rgb),
                lbHatch: 0,
            };
            ExtCreatePen(
                PS_GEOMETRIC | PS_ENDCAP_ROUND | PS_JOIN_ROUND,
                st.w as u32,
                &brush,
                None,
            )
        } else {
            CreatePen(PS_SOLID, 1, COLORREF(st.rgb))
        }
    }
}

pub(super) unsafe fn draw_arrow(hdc: HDC, x0: i32, y0: i32, x1: i32, y1: i32) {
    unsafe {
        let _ = MoveToEx(hdc, x0, y0, None);
        let _ = LineTo(hdc, x1, y1);
        let dx = (x1 - x0) as f32;
        let dy = (y1 - y0) as f32;
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let (ux, uy) = (-dx / len, -dy / len);
        let a = 25f32.to_radians();
        for s in [1.0f32, -1.0] {
            let (c, sn) = (a.cos(), a.sin() * s);
            let rx = ux * c - uy * sn;
            let ry = ux * sn + uy * c;
            let _ = MoveToEx(hdc, x1, y1, None);
            let _ = LineTo(
                hdc,
                (x1 as f32 + rx * ui(14) as f32) as i32,
                (y1 as f32 + ry * ui(14) as f32) as i32,
            );
        }
    }
}

/// 标注字号 → `CreateFontW` 的高度参数：取**负**（字符高度 em），不取正（单元格高度）。
///
/// 同一个数字，正值那一边比负值小一成以上，而 `mark_bbox` 把 `font` 同时当行高和
/// 一个全角字的步进用（全角 advance 恰为 1 em ⇒ 规格站在 em 这一侧）。旧写法里烤图走
/// 负、就地输入框走正，于是"框里打的字"比"烤进图的那行"小一圈 —— 所见非所得。
pub(super) fn text_font_height(font: i32) -> i32 {
    -font.max(1)
}

/// 标注文字那一笔的字体：烤图与就地输入框**两处共用这一份**（原来两边各写一遍
/// 十八个参数的 `CreateFontW`，只有第一个参数不一样，就是这么写漏出来的）。
pub(super) unsafe fn mark_text_font(font: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe { font_of(text_font_height(font), false) }
}

/// 在 hdc 上画一笔（马赛克除外）。`ox/oy` 把选区本地坐标搬到目标原点。
pub(super) unsafe fn draw_shape(hdc: HDC, shape: &Shape, st: Style, ox: i32, oy: i32) {
    unsafe {
        let pen = make_pen(st);
        let old = SelectObject(hdc, pen.into());
        let null = GetStockObject(NULL_BRUSH);
        let oldb = SelectObject(hdc, null);
        match shape {
            Shape::Rect(x, y, w, h) => {
                let _ = Rectangle(hdc, ox + *x, oy + *y, ox + *x + *w, oy + *y + *h);
            }
            Shape::Arrow(x0, y0, x1, y1) => draw_arrow(hdc, ox + *x0, oy + *y0, ox + *x1, oy + *y1),
            Shape::Pen(pts) => {
                for pair in pts.windows(2) {
                    let _ = MoveToEx(hdc, ox + pair[0].0, oy + pair[0].1, None);
                    let _ = LineTo(hdc, ox + pair[1].0, oy + pair[1].1);
                }
                // 只有一个点（原样单击）也要留个看得见的痕迹
                if pts.len() == 1 {
                    let _ = MoveToEx(hdc, ox + pts[0].0, oy + pts[0].1, None);
                    let _ = LineTo(hdc, ox + pts[0].0 + 1, oy + pts[0].1);
                }
            }
            Shape::Block(..) => {
                // 纯色填充走像素路径（见 fill_block），这一支只负责描边以外的形状
            }
            Shape::Text(x, y, s) => {
                let font = mark_text_font(st.font);
                let oldf = SelectObject(hdc, font.into());
                let _ = SetTextColor(hdc, COLORREF(st.rgb));
                let _ = SetBkMode(hdc, TRANSPARENT);
                let wide: Vec<u16> = s.encode_utf16().collect();
                let _ = TextOutW(hdc, ox + *x, oy + *y, &wide);
                SelectObject(hdc, oldf);
            }
            // 马赛克是像素运算，不走 DC：预览与烤图两处各自调 mosaic_block
            Shape::Mosaic(..) => {}
        }
        SelectObject(hdc, oldb);
        SelectObject(hdc, old);
        let _ = DeleteObject(pen.into());
    }
}

/// 把标注烤进像素：DIB 段贴底图 → 逐笔画上去（马赛克直接写格子平均）→ 读回。
///
/// 用 DIB 段而不是 `CreateCompatibleBitmap`：马赛克要**读原图、写结果**，只有 DIB 段能同时
/// 拿到那块内存；顺带省掉一次 `GetDIBits` 往返。马赛克永远从传进来的 `img` 取样，
/// 所以压在它下面的笔迹会被它盖掉而不是被它打码 —— 与旧 Webview 版一致。
///
/// GDI 失败（取不到屏幕 DC、建不了 DIB/内存 DC、位图选不进 DC、DIB 内存为空）必须交回
/// `Err`：旧实现把前两种失败直接 `return out`（原图 = 没有任何标注），后面又不管
/// `CreateCompatibleDC`/`SelectObject` 的空句柄，把「标注一笔没画」当成烘焙成功交给
/// 保存路径落盘并报「截图已存」。失败要说出来，让调用方留在覆盖层让人重试。
pub fn render_marks(
    img: &[u8],
    w: i32,
    h: i32,
    marks: &[Mark],
) -> std::result::Result<Vec<u8>, String> {
    let need = (w.max(0) as usize) * (h.max(0) as usize) * 4;
    let mut out = img.to_vec();
    if marks.is_empty() || w <= 0 || h <= 0 || img.len() != need {
        return Ok(out);
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return Err("合成标注位图时拿不到屏幕 DC（GDI 资源不足或桌面会话不可用）".to_string());
        }
        let info = BITMAPINFO {
            bmiHeader: focusflow_core::capture::win::dib_header(w as u32, h as u32),
            ..Default::default()
        };
        let mut pv: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pv, None, 0) {
            Ok(d) => d,
            Err(e) => {
                ReleaseDC(None, screen);
                return Err(format!(
                    "合成标注位图时建不了 DIB 内存（GDI 资源不足）: {e}"
                ));
            }
        };
        if pv.is_null() {
            let _ = DeleteObject(dib.into());
            ReleaseDC(None, screen);
            return Err("合成标注位图时 DIB 内存为空（GDI 资源不足）".to_string());
        }
        std::ptr::copy_nonoverlapping(img.as_ptr(), pv as *mut u8, need);
        let mem = CreateCompatibleDC(Some(screen));
        if mem.0.is_null() {
            let _ = DeleteObject(dib.into());
            ReleaseDC(None, screen);
            return Err("合成标注位图时建不了内存 DC（GDI 资源不足）".to_string());
        }
        let old = SelectObject(mem, dib.into());
        if old.0.is_null() {
            let _ = DeleteDC(mem);
            let _ = DeleteObject(dib.into());
            ReleaseDC(None, screen);
            return Err("合成标注位图时无法把 DIB 选进内存 DC（GDI 资源不足）".to_string());
        }
        for m in marks {
            match &m.shape {
                Shape::Mosaic(x, y, mw, mh) => {
                    let block = mosaic_block(img, w, h, *x, *y, *mw, *mh, MOSAIC_CELL, (0, 0));
                    poke_pixels(pv, DibSize { w, h }, *x, *y, *mw, *mh, &block);
                }
                Shape::Block(x, y, mw, mh) => {
                    poke_pixels(
                        pv,
                        DibSize { w, h },
                        *x,
                        *y,
                        *mw,
                        *mh,
                        &fill_block(*mw, *mh, m.style.rgb),
                    );
                }
                other => draw_shape(mem, other, m.style, 0, 0),
            }
        }
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        out = std::slice::from_raw_parts(pv as *const u8, need).to_vec();
        let _ = DeleteObject(dib.into());
        ReleaseDC(None, screen);
    }
    Ok(out)
}

/// 读数条的左上角该落在哪：**整条盒子**都必须留在 DC 的可见区里。
///
/// 为什么要单独成函数：尺寸读数贴着选区上沿，长文本在右沿会被切掉、贴底边时下半截
/// 出屏，而"读数字"的东西读不到数字是最不该发生的一种坏。
pub fn chip_origin(x: i32, y: i32, w: i32, h: i32, vis: (i32, i32)) -> (i32, i32) {
    (
        x.min((vis.0 - w).max(0)).max(0),
        y.min((vis.1 - h).max(0)).max(0),
    )
}

pub(super) unsafe fn draw_chip(hdc: HDC, x: i32, y: i32, text: &str, fg: u32) {
    unsafe {
        let font = yaihe(ui(CHIP_FONT_H), false);
        let oldf = SelectObject(hdc, font.into());
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
        let (cw, ch) = (sz.cx + ui(12), sz.cy + ui(CHIP_PAD_V));
        let mut vis = RECT::default();
        let _ = GetClipBox(hdc, &mut vis);
        let (x, y) = chip_origin(x, y, cw, ch, (vis.right, vis.bottom));
        let brush = CreateSolidBrush(COLORREF(0x0014_1414));
        let old = SelectObject(hdc, brush.into());
        let _ = Rectangle(hdc, x, y, x + cw, y + ch);
        SelectObject(hdc, old);
        let _ = DeleteObject(brush.into());
        let _ = SetTextColor(hdc, COLORREF(fg));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = TextOutW(hdc, x + ui(6), y + ui(3), &wide);
        SelectObject(hdc, oldf);
    }
}

pub(super) unsafe fn yaihe(height: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe { font_of(height, bold) }
}

/// 同一档字体只建一次（键 = 高度 + 粗体）。
///
/// 为什么值得缓存：`CreateFontW` 每次都要走一遍字体匹配，而覆盖层每一帧至少有
/// 「尺寸读数 + 屏幕坐标」两处、标注阶段再加一条工具条与每笔文字标注要用它 ——
/// 实测一帧 5.3 毫秒里，除了搬像素，剩下的几乎全耗在建字体上。
/// 这张表的上界就是本文件写死的那几档（读数、工具条、`FONTS` 三档标注字号），
/// 不随截图次数涨；换来的句柄活到进程结束，所以调用方**不许再 DeleteObject**。
pub(super) static YAIHE_CACHE: Mutex<Vec<(i32, bool, isize)>> = Mutex::new(Vec::new());

pub(super) unsafe fn font_of(height: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe {
        if let Ok(c) = YAIHE_CACHE.lock() {
            if let Some(item) = c.iter().find(|(h, b, _)| *h == height && *b == bold) {
                return windows::Win32::Graphics::Gdi::HFONT(item.2 as *mut core::ffi::c_void);
            }
        }
        let f = CreateFontW(
            height,
            0,
            0,
            0,
            if bold { 700 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            w!("Microsoft YaHei UI"),
        );
        if let Ok(mut c) = YAIHE_CACHE.lock() {
            c.push((height, bold, f.0 as isize));
        }
        f
    }
}

/// 某颗按钮现在是不是"按下状态"（当前工具 / 当前色 / 当前粗细 / 当前字号）。
pub fn btn_active(id: &str, tool: u8, color: u32, width: i32, font: i32) -> bool {
    match id {
        "rect" => tool == 0,
        "arrow" => tool == 1,
        "pen" => tool == 2,
        "mosaic" => tool == 3,
        "block" => tool == 4,
        "text" => tool == 5,
        "pick" => tool == 6,
        c => {
            PALETTE.iter().any(|(v, id2)| *id2 == c && *v == color)
                || WIDTHS.iter().any(|(v, id2)| *id2 == c && *v == width)
                || FONTS.iter().any(|(v, id2)| *id2 == c && *v == font)
        }
    }
}

pub(super) unsafe fn draw_bar(
    hdc: HDC,
    sel: (i32, i32, i32, i32),
    screen_w: i32,
    screen_h: i32,
    now: (u8, u32, i32, i32),
    geom: &mut Option<(i32, i32, i32, i32)>,
) {
    unsafe {
        let (tool, color, width, font) = now;
        let (btns, bar) = bar_rects(sel, screen_w, screen_h);
        // 选区一改，工具条就跟着换地方。日志里那份几何是验收脚本唯一的瞄准依据，
        // 所以改过之后要重新亮一次；只在真的变了时打，每帧都打会把日志刷满。
        let republish = if *geom == Some(sel) {
            false
        } else {
            *geom = Some(sel);
            true
        };
        if republish {
            // 二十行按钮几何**一次写出**：拖角与方向键那一段每帧选区都变，逐行调用就是
            // 每帧二十次文件开合（实测把一帧从 5.6 ms 抬到 9.7 ms）。
            // 行内容一字没改，验收脚本照旧按 `snip-btn <id> <x> <y> <w> <h>` 逐行匹配。
            let mut block = String::new();
            for b in &btns {
                block.push_str(&format!(
                    "snip-btn {} {} {} {} {}\n",
                    b.id, b.x, b.y, b.w, b.h
                ));
            }
            tracing_note(block.trim_end());
        }
        let bg = CreateSolidBrush(COLORREF(BAR_BG));
        let old = SelectObject(hdc, bg.into());
        let _ = Rectangle(hdc, bar.0, bar.1, bar.0 + bar.2, bar.1 + bar.3);
        SelectObject(hdc, old);
        let _ = DeleteObject(bg.into());
        let hfont = yaihe(ui(14), false);
        let oldf = SelectObject(hdc, hfont.into());
        let _ = SetBkMode(hdc, TRANSPARENT);
        for b in &btns {
            let active = btn_active(b.id, tool, color, width, font);
            let fill = if active {
                COLORREF(ACCENT)
            } else {
                COLORREF(BTN_BG)
            };
            let br = CreateSolidBrush(fill);
            let oldb = SelectObject(hdc, br.into());
            let p = CreatePen(PS_SOLID, 1, COLORREF(BTN_EDGE));
            let oldp = SelectObject(hdc, p.into());
            let _ = Rectangle(hdc, b.x, b.y, b.x + b.w, b.y + b.h);
            SelectObject(hdc, oldp);
            SelectObject(hdc, oldb);
            let _ = DeleteObject(p.into());
            let _ = DeleteObject(br.into());
            if let Some((c, _)) = PALETTE.iter().find(|(_, id)| *id == b.id) {
                // 色块按钮涂成它代表的那色，比汉字好认
                let sw = CreateSolidBrush(COLORREF(*c));
                let olds = SelectObject(hdc, sw.into());
                let _ = Rectangle(
                    hdc,
                    b.x + ui(4),
                    b.y + b.h - ui(9),
                    b.x + b.w - ui(4),
                    b.y + b.h - ui(4),
                );
                SelectObject(hdc, olds);
                let _ = DeleteObject(sw.into());
            }
            let _ = SetTextColor(
                hdc,
                if active {
                    COLORREF(0x00FF_FFFF)
                } else {
                    COLORREF(0x00E8_E8E8)
                },
            );
            let wide: Vec<u16> = b.label.encode_utf16().collect();
            let mut sz = SIZE { cx: 0, cy: 0 };
            let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
            let _ = TextOutW(hdc, b.x + (b.w - sz.cx) / 2, b.y + (b.h - sz.cy) / 2, &wide);
        }
        SelectObject(hdc, oldf);
    }
}
