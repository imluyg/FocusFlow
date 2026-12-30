//! 剪贴板图片编解码：像素 hash、DIB/PNG 解码、尺寸校验与缩略图。
//! 从 `clipboard/mod.rs` 抽出（O1.2 生产段按域拆，逻辑未改）。

use super::*;

// ---------------------------------------------------------------------------
// 写入剪贴板（供界面与弹窗共用）
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

// ---------------------------------------------------------------------------
// 图片：解码、缩略图、落盘
// ---------------------------------------------------------------------------

pub fn images_dir() -> PathBuf {
    paths::data_dir().join("clipboard").join("images")
}

pub fn thumbs_dir() -> PathBuf {
    paths::data_dir().join("clipboard").join("thumbs")
}

/// 像素数据的 hash：宽高一起进哈希，免得"2×2 与 1×4 字节恰好相同"的两张图被合并。
pub fn image_hash(rgba: &[u8], w: u32, h: u32) -> String {
    let mut hsh = Sha256::new();
    hsh.update(w.to_le_bytes());
    hsh.update(h.to_le_bytes());
    hsh.update(rgba);
    format!("{:x}", hsh.finalize())
}

pub fn check_image_dims(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err(format!("图片尺寸不可用（{w}x{h}）"));
    }
    if w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE {
        return Err(format!("图片太大（{w}x{h}，单轴上限 {MAX_IMAGE_SIDE}）"));
    }
    if w as u64 * h as u64 > MAX_IMAGE_PIXELS {
        return Err(format!(
            "图片太大（{w}x{h}，总像素上限 {MAX_IMAGE_PIXELS}）"
        ));
    }
    Ok(())
}

/// `CF_DIB` → RGBA8。只接 `BI_RGB` 的 24/32 bpp（GDI 与绝大多数应用交的就是这两种）；
/// 其他压缩交给调用方跳过并记日志 —— 猜错格式的代价是存进来一张花屏。
///
/// `biHeight < 0` 是 top-down（屏幕截图常见），正数是 bottom-up（GDI 默认）。
/// 32 bpp 的 alpha 常常整片为 0（GDI 不填）：全 0 时按不透明处理，否则粘回去是透明的。
pub fn dib_to_rgba(dib: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if dib.len() < 40 {
        return Err(format!("DIB 太短（{} 字节）", dib.len()));
    }
    // 少数程序把带 BITMAPFILEHEADER 的整张 .bmp 塞进 CF_DIB：认出来就跳过 14 字节。
    let at = if dib.len() >= 54 && &dib[0..2] == b"BM" {
        14
    } else {
        0
    };
    if dib.len() < at + 40 {
        return Err("DIB 头被截断".to_string());
    }
    let rd_u32 = |off: usize| u32::from_le_bytes(dib[off..off + 4].try_into().unwrap());
    let rd_i32 = |off: usize| i32::from_le_bytes(dib[off..off + 4].try_into().unwrap());
    let header_size = rd_u32(at) as usize;
    if header_size < 40 || at + header_size > dib.len() {
        return Err(format!("DIB 头长度不可用（{header_size}）"));
    }
    let w = rd_i32(at + 4);
    let raw_h = rd_i32(at + 8);
    let planes = u16::from_le_bytes(dib[at + 12..at + 14].try_into().unwrap());
    let bpp = u16::from_le_bytes(dib[at + 14..at + 16].try_into().unwrap());
    let compression = rd_u32(at + 16);
    let clr_used = rd_u32(at + 32) as usize;
    if planes != 1 {
        return Err(format!("DIB 平面数异常（{planes}）"));
    }
    if w <= 0 || raw_h == 0 {
        return Err(format!("DIB 尺寸异常（{w}x{raw_h}）"));
    }
    let (w, h) = (w as u32, raw_h.unsigned_abs());
    check_image_dims(w, h)?;
    if bpp != 24 && bpp != 32 {
        return Err(format!("不支持的 DIB 位深（{bpp} bpp）"));
    }
    let stride = (w as usize * (bpp as usize / 8)).div_ceil(4) * 4;
    let pixel_bytes = stride * h as usize;
    // BI_RGB(0) 是直接通道顺序；BI_BITFIELDS(3) 把红绿蓝掩码放在头后面
    //（40 字节的老头紧跟着 12 字节掩码；V4/V5 头则已经含在头里）。
    // .NET 的 `Clipboard.SetImage` 交的就是后者，不认它等于"从 WinForms 应用复制图片收不到"。
    let (masks, mask_bytes): (Option<(u32, u32, u32, u32)>, usize) = match compression {
        0 => (None, 0),
        3 => {
            if bpp != 32 {
                return Err(format!("BI_BITFIELDS 只支持 32 bpp，这份是 {bpp}"));
            }
            let m_off = if header_size >= 52 {
                at + 40
            } else {
                at + header_size
            };
            if dib.len() < m_off + 12 {
                return Err("DIB 通道掩码被截断".to_string());
            }
            let rm = rd_u32(m_off);
            let gm = rd_u32(m_off + 4);
            let bm = rd_u32(m_off + 8);
            if rm == 0 || gm == 0 || bm == 0 {
                return Err(format!("DIB 通道掩码不可用（{rm:#x}/{gm:#x}/{bm:#x}）"));
            }
            let alpha_off = m_off + 12;
            let (am, extra) = if header_size >= 56 {
                (rd_u32(alpha_off), 0)
            } else if dib.len() >= alpha_off + 4 + pixel_bytes {
                let candidate = rd_u32(alpha_off);
                // 40 字节老头的第四掩码是非标准形态；GlobalSize 常把缓冲区补齐到分配
                // 粒度，那段尾部余量会让「长度够」恒成立，像素前 4 字节于是被当成
                // alpha 掩码、pixel_at 整体错位。只认真像掩码的值。
                // 三掩码布局里这个位置就是第一颗像素，四掩码布局里最后 4 字节是最后一颗
                // 像素。缓冲区长度两种布局都可能刚好够（三掩码 + 4 字节余量），此时要看
                // 那 4 字节：零填充是 GlobalSize 的余量，说明前面只有三把掩码；像像素数据
                // 才按第四把 alpha 掩码处理。标准 BI_BITFIELDS 本就只带三把掩码，歧义时
                // 宁可退回三掩码，不要把所有像素整体挪一格。
                let last_four_look_like_padding = dib
                    [alpha_off + pixel_bytes..alpha_off + 4 + pixel_bytes]
                    .iter()
                    .all(|b| *b == 0);
                if plausible_alpha_mask(candidate, rm, gm, bm) && !last_four_look_like_padding {
                    (candidate, 4)
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };
            let rgb_bytes = if header_size < 52 { 12 } else { 0 };
            (Some((rm, gm, bm, am)), rgb_bytes + extra)
        }
        other => return Err(format!("不支持的 DIB 压缩方式（{other}）")),
    };
    let pixel_at = at + header_size + mask_bytes + clr_used * 4;
    let need = pixel_at + stride * h as usize;
    if need > dib.len() {
        return Err(format!(
            "DIB 数据不完整：需要 {need} 字节，只有 {}",
            dib.len()
        ));
    }
    let top_down = raw_h < 0;
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let src_row = if top_down { y } else { h as usize - 1 - y };
        let row = &dib[pixel_at + src_row * stride..];
        let dst = &mut rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
        for x in 0..w as usize {
            let d = &mut dst[x * 4..x * 4 + 4];
            match masks {
                Some((rm, gm, bm, am)) => {
                    let px = u32::from_le_bytes(
                        row[x * 4..x * 4 + 4]
                            .try_into()
                            .expect("32 bpp 每像素四字节"),
                    );
                    d[0] = channel8(px, rm);
                    d[1] = channel8(px, gm);
                    d[2] = channel8(px, bm);
                    d[3] = if am == 0 { 255 } else { channel8(px, am) };
                }
                None => {
                    let s = &row[x * (bpp as usize / 8)..];
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = if bpp == 32 { s[3] } else { 255 };
                    any_alpha |= d[3] != 0;
                }
            }
        }
    }
    if masks.is_none() && bpp == 32 && !any_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok((rgba, w, h))
}

/// 这一个 DWORD 像不像 alpha 掩码：非零、位连续（从最低位一直连到最高位），
/// 且不与 RGB 任一掩码重叠。缓冲尾部的零填充或像素数据不会满足其中几条，
/// 用它避免把 GlobalSize 的余量误当第四掩码。
fn plausible_alpha_mask(mask: u32, rm: u32, gm: u32, bm: u32) -> bool {
    if mask == 0 || (mask & (rm | gm | bm)) != 0 {
        return false;
    }
    let shifted = mask >> mask.trailing_zeros();
    shifted & shifted.wrapping_add(1) == 0
}

/// 按掩码取一个通道并缩到 0..255。
///
/// 用 u64 算：坏 DIB 可能把 24 位以上的掩码塞进来，`v * 255` 在 u32 里会溢出
/// （debug 直接 panic，release 静默回绕）。这份数据来自别的进程，不能按"掩码总是 8 位"假设。
pub(super) fn channel8(px: u32, mask: u32) -> u8 {
    let shift = mask.trailing_zeros();
    let max = (mask >> shift) as u64;
    let v = ((px & mask) >> shift) as u64;
    ((v * 255 + max / 2) / max) as u8
}

/// 任意常见 PNG → RGBA8。剪贴板上别家应用交来的 PNG 可能是调色板/灰度/带 tRNS，
/// 而落盘统一是 RGBA8：这里用 `png` 的变换把差异抹平，落盘之后就只有一种形状。
pub fn decode_png_rgba_loose(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    use png::Transformations;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(Transformations::ALPHA | Transformations::STRIP_16);
    decoder.set_limits(png::Limits {
        bytes: 256 * 1024 * 1024,
    });
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG 头读不出来：{e}"))?;
    let (w, h) = {
        let info = reader.info();
        (info.width, info.height)
    };
    check_image_dims(w, h)?;
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let out = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG 解码失败（{w}x{h}）：{e}"))?;
    match out.color_type {
        png::ColorType::Rgba
        | png::ColorType::GrayscaleAlpha
        | png::ColorType::Rgb
        | png::ColorType::Grayscale => {}
        other => return Err(format!("PNG 色型不受支持：{other:?}")),
    }
    let px = w as usize * h as usize;
    let src = &buf[..out.buffer_size()];
    let rgba = match out.color_type {
        png::ColorType::Rgba => src.to_vec(),
        png::ColorType::Rgb => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                v[i * 4] = src[i * 3];
                v[i * 4 + 1] = src[i * 3 + 1];
                v[i * 4 + 2] = src[i * 3 + 2];
                v[i * 4 + 3] = 255;
            }
            v
        }
        png::ColorType::Grayscale => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                let g = src[i];
                v[i * 4] = g;
                v[i * 4 + 1] = g;
                v[i * 4 + 2] = g;
                v[i * 4 + 3] = 255;
            }
            v
        }
        png::ColorType::GrayscaleAlpha => {
            let mut v = vec![0u8; px * 4];
            for i in 0..px {
                let g = src[i * 2];
                v[i * 4] = g;
                v[i * 4 + 1] = g;
                v[i * 4 + 2] = g;
                v[i * 4 + 3] = src[i * 2 + 1];
            }
            v
        }
        _ => unreachable!("上面已经挡掉了"),
    };
    if rgba.len() != px * 4 {
        return Err(format!(
            "PNG 像素长度不符：{} 字节，按 {w}x{h} RGBA 应是 {}",
            rgba.len(),
            px * 4
        ));
    }
    Ok((rgba, w, h))
}

/// 长边压到 `max_side` 以内（区域平均）。图本身比上限小就原样返回。
pub fn make_thumb(
    rgba: &[u8],
    w: u32,
    h: u32,
    max_side: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    check_image_dims(w, h)?;
    let want = w as usize * h as usize * 4;
    if rgba.len() != want {
        return Err(format!(
            "缩略图输入长度不符：{} 字节，应为 {want}（{w}x{h}）",
            rgba.len()
        ));
    }
    let max_side = max_side.max(1);
    if w <= max_side && h <= max_side {
        return Ok((rgba.to_vec(), w, h));
    }
    let long = w.max(h) as f64;
    let scale = max_side as f64 / long;
    let dw = ((w as f64 * scale).round() as u32).max(1).min(max_side);
    let dh = ((h as f64 * scale).round() as u32).max(1).min(max_side);
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    for dy in 0..dh as usize {
        let y0 = dy * h as usize / dh as usize;
        let y1 = ((dy + 1) * h as usize / dh as usize).max(y0 + 1);
        for dx in 0..dw as usize {
            let x0 = dx * w as usize / dw as usize;
            let x1 = ((dx + 1) * w as usize / dw as usize).max(x0 + 1);
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in y0..y1.min(h as usize) {
                for x in x0..x1.min(w as usize) {
                    let i = (y * w as usize + x) * 4;
                    for c in 0..4 {
                        acc[c] += rgba[i + c] as u64;
                    }
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = (dy * dw as usize + dx) * 4;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    Ok((out, dw, dh))
}
