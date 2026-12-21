//! 屏幕截取：把「鼠标所在的那块屏」冻结成一份内存里的位图，并按选区裁出 PNG。
//!
//! 职责边界：这里**只负责取像素和算坐标** —— 不开窗口、不写盘、不驱动剪贴板。
//! 覆盖层窗口与会话状态在桌面端那一侧：原生 `desktop-native/src/main.rs` 的截图那一段。
//!
//! 为什么放 core 不放桌面端：`windows` 依赖的 `Win32_Graphics_Gdi` 特性只在 core 开着，
//! 而且这样纯函数（裁剪、换算、命名）能脱离窗口与消息循环被单测覆盖。
//!
//! 一条贯穿本模块的取值约定：**缓冲区的原点是那块屏自己的左上角**，不是虚拟屏幕原点。
//! 副屏的 `x` 是负数（显示器排在主屏左边时），把它带进 buffer 偏移里就会裁出空白；
//! 所以 `Shot` 只把 `rect` 当元数据、`bgra` 永远从 (0,0) 起算，选区换算统一走
//! [`css_rect_to_physical`]，它输出的是屏内相对偏移。

use serde::{Deserialize, Serialize};

/// 一块屏的物理矩形（像素；左上角是虚拟屏幕坐标系下的有符号原点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl MonitorRect {
    /// 单轴像素上限。真实 8K 屏是 7680，留出倍数余量；再大说明传进来的矩形是垃圾数据
    /// （未初始化的 0xFFFF…，或单位写错成了 DPI）。
    const MAX_SIDE: u32 = 32_768;

    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err(format!("尺寸为 0（{width}x{height}），无法截图"));
        }
        if width > Self::MAX_SIDE || height > Self::MAX_SIDE {
            return Err(format!(
                "尺寸异常（{width}x{height}），单轴超过上限 {}",
                Self::MAX_SIDE
            ));
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// 右/下边界（像素坐标，开区间）。
    pub fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// 缓冲区字节数（每像素 4 字节）；乘法溢出时报错而不是 wrap。
    pub fn buffer_bytes(&self) -> Result<usize, String> {
        (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("像素数溢出（{}x{}）", self.width, self.height))
    }
}

/// 一次冻结的成品：整块屏的 BGRA 像素 + 它来自哪块屏。
///
/// 存 BGRA 而不是 RGBA，因为 GDI 交回来的就是 BGRA，而剪贴板要的 CF_DIB 也要 BGRA。
/// RGBA 只在编码 PNG 的那一刻按需生成 —— 4K 整屏换一次要 33 MB，按需换比常驻两份便宜。
#[derive(Debug, Clone)]
pub struct Shot {
    pub rect: MonitorRect,
    pub bgra: Vec<u8>,
}

impl Shot {
    pub fn new(rect: MonitorRect, bgra: Vec<u8>) -> Result<Self, String> {
        let want = rect.buffer_bytes()?;
        if bgra.len() != want {
            return Err(format!(
                "位图长度不符：{} 字节，应为 {want}（{}x{}）",
                bgra.len(),
                rect.width,
                rect.height
            ));
        }
        Ok(Self { rect, bgra })
    }

    /// 整屏转 RGBA（覆盖层出图用）。
    pub fn rgba(&self) -> Vec<u8> {
        let mut buf = self.bgra.clone();
        bgra_to_rgba(&mut buf);
        buf
    }

    /// 按**屏内相对**像素矩形裁出一块新的 `Shot`（提交选区用）。
    ///
    /// 越界是 `Err`，不是悄悄钳小：钳小会让用户拿到比框的更小的一张图而毫不知情。
    pub fn crop(&self, rel_x: u32, rel_y: u32, w: u32, h: u32) -> Result<Shot, String> {
        let sub = MonitorRect::new(rel_x as i32, rel_y as i32, w, h)?;
        if rel_x as u64 + w as u64 > self.rect.width as u64
            || rel_y as u64 + h as u64 > self.rect.height as u64
        {
            return Err(format!(
                "选区 {w}x{h} @(rel {rel_x},{rel_y}) 超出屏幕 {}x{}",
                self.rect.width, self.rect.height
            ));
        }
        let src_stride = (self.rect.width as usize) * 4;
        let dst_stride = (w as usize) * 4;
        let mut out = vec![0u8; dst_stride * (h as usize)];
        for row in 0..(h as usize) {
            let src_start = (rel_y as usize + row) * src_stride + (rel_x as usize) * 4;
            let src_end = src_start + dst_stride;
            let slice = self.bgra.get(src_start..src_end).ok_or_else(|| {
                format!(
                    "裁剪第 {row} 行越界（请求 {src_start}..{src_end}，缓冲 {} 字节）",
                    self.bgra.len()
                )
            })?;
            out[row * dst_stride..(row + 1) * dst_stride].copy_from_slice(slice);
        }
        Ok(Shot {
            rect: sub,
            bgra: out,
        })
    }
}

/// BGRA → RGBA，就地交换 R/B 并把 alpha 钉成 255。
///
/// alpha 那一步不是洁癖：GDI 交回的第四字节恒为 0，直接当 RGBA 编码会写出**全透明** PNG
/// —— 文件存在、尺寸对、粘出去是黑的，而整条链路一行错误都不报。这是本模块最难发现的一类失败。
/// 尾段不足 4 字节的部分原样留着（不该发生；真发生了这样最容易看出来，而不是悄悄错位）。
pub fn bgra_to_rgba(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
}

/// 页面回报的选区：CSS 像素，原点是那块屏的左上角。
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct CssRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// CSS 像素选区 + DPR → 屏内相对物理像素矩形。
///
/// 三个坑都在这里处理完，别在调用方重复：
/// 1. **反向拖框**（从右下往左上按）给出负 `w`/`h`，先归一化成左上角 + 正宽高；否则负偏移
///    会绕过边界检查、裁到上一行去；
/// 2. **一律 `round()`**：125% 下 1 CSS 像素 = 1.25 物理像素，一处 floor 一处 ceil 会让裁出的
///    图比看着的位置偏 1 像素；
/// 3. **钳制顺序**是先左上角再宽高 —— 反过来会把右/下边各吃掉一像素。
///
/// 输出的 `x`/`y` 是非负的**屏内偏移**，不含 `mon.x`：副屏的负原点已由「缓冲区原点 = 那块屏
/// 自己」消化掉了，这里再加一次就裁偏。`mon` 只用来定边界。
///
/// `dpr` 由调用方负责先对账（页面的 `devicePixelRatio` vs Rust 的 `scale_factor()`，
/// 差超过 0.01 就该报错而不是取其中一个继续算）。
pub fn css_rect_to_physical(
    r: &CssRect,
    dpr: f64,
    mon: &MonitorRect,
) -> Result<MonitorRect, String> {
    if !dpr.is_finite() || dpr <= 0.0 {
        return Err(format!("缩放倍数不可用（{dpr}）"));
    }
    for v in [r.x, r.y, r.w, r.h] {
        if !v.is_finite() {
            return Err(format!("选区坐标不是有限数（{v}）"));
        }
    }
    let (left, top, w, h) = normalize(r.x, r.y, r.w, r.h);
    if w < 1.0 || h < 1.0 {
        return Err("选区不足 1 像素，什么都没框住".to_string());
    }

    let px = |v: f64| -> Result<i64, String> {
        let scaled = (v * dpr).round();
        if scaled > i64::MAX as f64 || scaled < i64::MIN as f64 {
            return Err(format!("选区坐标超出可表示范围（{v} × {dpr}）"));
        }
        Ok(scaled as i64)
    };
    // 先分别换算左/右、上/下两条边，再相减得到宽高。旧写法 round(原点) 与 round(宽高)
    // 各自取整：分数原点下右/下边会多出 1 像素；左/上越界时只把原点钳到 0 却不缩宽高，
    // 等于把整块选区向右/下平移，多截进屏内一条。
    let x0 = px(left)?;
    let x1 = px(left + w)?;
    let y0 = px(top)?;
    let y1 = px(top + h)?;

    // 框到屏外（覆盖层理论上盖满整屏，但切换显示器/DPI 变化时坐标会飘）：钳住而不是报错，
    // 因为用户看到的就是一块屏，"框到边框外面"是正常的拖拽过头。完全在屏外时给出合法的
    // 1px 落点（x 取最后一列、右边钳到屏宽），别 Err 让覆盖层白闪一下。
    let x = x0.clamp(0, mon.width as i64 - 1);
    let y = y0.clamp(0, mon.height as i64 - 1);
    let cw = x1.clamp(x + 1, mon.width as i64) - x;
    let ch = y1.clamp(y + 1, mon.height as i64) - y;

    MonitorRect::new(x as i32, y as i32, cw as u32, ch as u32)
        .map_err(|e| format!("选区换算结果不可用：{e}"))
}

/// 把可能反向拖出来的矩形折成「左上角 + 正宽高」。
fn normalize(x: f64, y: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let left = if w < 0.0 { x + w } else { x };
    let top = if h < 0.0 { y + h } else { y };
    (left, top, w.abs(), h.abs())
}

/// 由「已格式化的时间戳 + 尺寸」拼文件名主干。时间戳由调用方给，本模块不读时钟。
pub fn name_stem(ts: &str, width: u32, height: u32) -> String {
    format!("snip_{ts}_{width}x{height}")
}

/// 同一秒内连按两次时的去重后缀：`base` 已在 `listing` 里就试 `_2`、`_3`……
///
/// 目录清单由调用方传入，本函数不碰文件系统也不碰时钟 —— 它必须能脱离真实日期和真实磁盘
/// 被断言（这仓里有过一次「用例只在某个月份成立」的账）。
pub fn unique_name(base: &str, ext: &str, listing: &[String]) -> String {
    let mut n: Option<u32> = None;
    loop {
        let name = match n {
            None => format!("{base}.{ext}"),
            Some(n) => format!("{base}_{n}.{ext}"),
        };
        if !listing.iter().any(|existing| existing == &name) {
            return name;
        }
        match n {
            None => n = Some(2),
            // 这一支要到 `u32::MAX` 才走得到（同名的先例文件得凑满 42 亿个），用例造不出来，
            // 所以只能就地写对：名字必须仍是 `.<ext>` 结尾 —— 写成空格就成一个没有扩展名的
            // 文件，截图功能唯一的出口那次会落出一张谁都不认得的图。
            Some(v) if v == u32::MAX => return format!("{base}_{}.{ext}", u32::MAX),
            Some(v) => n = Some(v + 1),
        }
    }
}

/// RGBA → PNG 字节。只用 `png` 编码，不引 `image` 那种全家桶。
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let want = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("图像尺寸溢出（{width}x{height}）"))?;
    if rgba.len() != want {
        return Err(format!(
            "编码前像素长度不符：{} 字节，应为 {want}（{width}x{height}）",
            rgba.len()
        ));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG 头写入失败：{e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG 数据写入失败：{e}"))?;
    }
    if out.is_empty() {
        return Err("PNG 编码返回空字节".to_string());
    }
    Ok(out)
}

/// 标注层解码的内存上限（字节）。`png` 的默认值是 64 MiB，而一层覆盖 8K 屏的 RGBA
/// 就要 132 MB —— 标注层最大不过一块屏，所以放到 256 MiB；再大就不是标注层而是攻击面了。
const MAX_LAYER_BYTES: usize = 256 * 1024 * 1024;

/// 诊断消息里带的头字节个数：够认出签名对不对，又不会把整张图喷进日志。
const HEAD_DUMP: usize = 8;

/// PNG 字节 → RGBA8 像素，返回 `(像素, 宽, 高)`。
///
/// 存在的唯一理由：标注层是页面 `canvas.toDataURL('image/png')` 交回来的那一层透明像素，
/// Rust 要把它 1:1 合成到裁剪后的 BGRA 上。**只接 8 位 RGBA，其他色型直接报错、不做转换**：
/// 灰度/调色板/16 位都要先解释一遍才能落进缓冲，而"页面所见 = 落盘像素"正是这条链路唯一
/// 要保证的事 —— 宁可不画也不猜。页面自己产的那张 PNG 必然是 RGBA8，所以正常路径不受影响。
///
/// 不引新依赖：解码走 `encode_png` 用的那个 `png` crate（它自带解码，不是 image 全家桶）。
pub fn decode_png_rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: MAX_LAYER_BYTES,
    });
    let mut reader = decoder.read_info().map_err(|e| {
        format!(
            "PNG 头读不出来（前 {} 字节 {}）：{e}",
            HEAD_DUMP,
            head_hex(bytes)
        )
    })?;
    let info = reader.info();
    let (w, h) = (info.width, info.height);
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!(
            "标注层只支持 8 位 RGBA PNG，这份是 {:?} / {} 位",
            info.color_type, info.bit_depth as u8
        ));
    }
    if w == 0 || h == 0 || w > MonitorRect::MAX_SIDE || h > MonitorRect::MAX_SIDE {
        return Err(format!(
            "PNG 尺寸不可用（{w}x{h}，单轴上限 {}）",
            MonitorRect::MAX_SIDE
        ));
    }
    let want = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("PNG 像素数溢出（{w}x{h}）"))?;
    let mut buf = vec![0u8; want];
    let out = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG 数据解码失败（{w}x{h}）：{e}"))?;
    if out.buffer_size() != want {
        // 解码器算出来的行数和我们要的不是一回事：宁可整层不画，也不返回半张图。
        return Err(format!(
            "PNG 解码缓冲不符：解码器给了 {} 字节，按 {w}x{h} RGBA 应是 {want}",
            out.buffer_size()
        ));
    }
    Ok((buf, w, h))
}

/// 取前 `HEAD_DUMP` 个字节的十六进制。
fn head_hex(bytes: &[u8]) -> String {
    let n = bytes.len().min(HEAD_DUMP);
    let mut s = String::with_capacity(n * 3);
    for b in &bytes[..n] {
        s.push_str(&format!("{b:02x} "));
    }
    if bytes.len() > n {
        s.push('…');
    }
    s.trim_end().to_string()
}

/// 把一层 RGBA 标注**就地**合成到 BGRA 缓冲上。
///
/// `dst` 是裁剪出来的那块像素（[`Shot::crop`] 给的 BGRA，剪贴板 CF_DIB 用的就是它本体），
/// `layer` 是页面回传的标注层（RGBA），两者都必须严格等于 `width × height × 4` 字节 ——
/// 尺寸不符是 `Err`，绝不缩放：缩放会把"页面所见 = 落盘像素"变成一次重采样。
///
/// 三件事是刻意的，动之前先读：
/// 1. **R/B 显式换序**：layer 是 RGBA、dst 是 BGRA，红与蓝落在 0 和 2 两个下标上正好相反。
///    写反了的图只是"颜色差一点"，谁也都说不出哪里不对，所以用例
///    `composite_over_puts_rgba_red_onto_bgra_blue` 专门断颜色（只断 alpha 三档照不出来）。
/// 2. **dst 的 alpha 字节一个都不碰**：GDI 交回的第四字节恒为 0，[`bgra_to_rgba`] 在编码 PNG
///    那一刻才钉成 255。在这里写 alpha 会顺手改掉 CF_DIB 那份的字节。
/// 3. **alpha=0 整像素跳过**：这就是"未被标注覆盖的像素逐字节相等"那条红线的实现方式，
///    也比算一遍混合再取回原值更省 —— 且不给四舍五入留机会。
pub fn composite_over(dst: &mut [u8], layer: &[u8], width: u32, height: u32) -> Result<(), String> {
    let want = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("图像尺寸溢出（{width}x{height}）"))?;
    if dst.len() != want {
        return Err(format!(
            "底图像素长度不符：{} 字节，应为 {want}（{width}x{height}）",
            dst.len()
        ));
    }
    if layer.len() != want {
        return Err(format!(
            "标注层像素长度不符：{} 字节，应为 {want}（{width}x{height}）",
            layer.len()
        ));
    }
    for (d, s) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(layer.as_chunks::<4>().0)
    {
        let a = u32::from(s[3]);
        if a == 0 {
            continue;
        }
        if a == 255 {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            continue;
        }
        // 非预乘混合：src·a + dst·(1-a)，四舍五入用 +127（= 255/2 取整）而不是 +128。
        let inv = 255 - a;
        let mix =
            |s: u8, d: u8| -> u8 { ((u32::from(s) * a + u32::from(d) * inv + 127) / 255) as u8 };
        d[0] = mix(s[2], d[0]);
        d[1] = mix(s[1], d[1]);
        d[2] = mix(s[0], d[2]);
    }
    Ok(())
}

#[cfg(windows)]
pub mod win {
    //! 真正摸 Win32 的部分：问出鼠标所在那块屏的矩形，把它抓进内存，以及给剪贴板备料。

    use std::cell::Cell;
    use std::sync::OnceLock;
    use std::time::Duration;

    use windows::core::{w, BOOL};
    use windows::Win32::Foundation::{
        GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetDeviceCaps, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DESKTOPHORZRES, DESKTOPVERTRES, DIB_RGB_COLORS,
        HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, DPI_AWARENESS_CONTEXT_UNAWARE,
        DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, EnumWindows, GetCursorPos, GetWindowLongPtrW,
        GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        RegisterClassW, GWL_EXSTYLE, HWND_MESSAGE, WNDCLASSW, WS_EX_TOOLWINDOW,
    };

    use super::{MonitorRect, Shot};

    /// CF_DIB 的格式编号。
    ///
    /// `windows` 把这个常量放在 `Win32_System_Ole`，为一个数开整个模块不值，而
    /// `SetClipboardData` 收的就是 `u32`。值来自 WinUser.h：`#define CF_DIB 8`。
    /// 公开是为了让用例能盯同一个格式号 —— 别再在测试里抄一遍 8（这仓里栽过同一个常量写两遍的账）。
    pub const CF_DIB: u32 = 8;

    /// CF_HDROP 的格式编号（WinUser.h：`#define CF_HDROP 15`）。
    /// 资源管理器"往文件夹里 Ctrl+V 贴出一个 .png"读的就是这一格式 —— 只交 CF_DIB/PNG 时
    /// 粘进桌面什么都不发生，因为那两个格式里没有文件路径。
    pub const CF_HDROP: u32 = 15;

    /// 拼 CF_HDROP 的负载：`DROPFILES` 头 + UTF-16LE 的路径表，整张表以**双 null** 收尾。
    ///
    /// 头是 20 字节：`pFiles`（路径表相对负载起点的偏移）、`pt.x`、`pt.y`、`fNC`、`fWide`
    /// （1 = 宽字符）。这里刻意不碰剪贴板，只做字节布局：布局错了的症状是"粘出来是空的"
    /// 或资源管理器直接报错，而那只有真机才看得见 ⇒ 先把布局在用例里逐字节钉住。
    pub fn hdrop_payload(paths: &[std::path::PathBuf]) -> Vec<u8> {
        /// `DROPFILES` 的大小：四个 DWORD 加一个 POINT = 20 字节（Win32 与 Win64 同）。
        const HEADER: usize = 20;
        let mut out = Vec::with_capacity(HEADER);
        out.extend_from_slice(&(HEADER as u32).to_le_bytes()); // pFiles
        out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
        out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
        out.extend_from_slice(&0i32.to_le_bytes()); // fNC
        out.extend_from_slice(&1i32.to_le_bytes()); // fWide = 宽字符
        for p in paths {
            for unit in p.to_string_lossy().encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out.extend_from_slice(&0u16.to_le_bytes()); // 每条各自 null 结尾
        }
        out.extend_from_slice(&0u16.to_le_bytes()); // 整张表再补一个 null = 双 null 收尾
        out
    }

    /// 这一次要往剪贴板交哪几种格式（顺序＝写入次序），以及为什么有的不交。
    ///
    /// CF_HDROP 只在"文件已经落成、且是绝对路径"时加：这一格式交的是**路径**，
    /// 路径不对时资源管理器粘出来的是一个不存在的文件，比没有这一格式更糟。
    /// 空 `png` = 编码没成功（调用方只在有成图时才传字节），那一种只交 CF_DIB。
    pub fn clipboard_formats(png: &[u8], file: Option<&std::path::Path>) -> Vec<&'static str> {
        let mut out = vec!["CF_DIB"];
        if !png.is_empty() {
            out.push("PNG");
        }
        let drops = file.is_some_and(|p| p.is_absolute() && p.exists());
        if drops {
            out.push("CF_HDROP");
        }
        out
    }

    /// 鼠标所在屏的矩形。副屏 `x` 为负是正确结果，不是异常。
    pub fn monitor_at_cursor() -> Result<MonitorRect, String> {
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt).map_err(|e| format!("取不到鼠标位置：{e}"))?;
            let hmon: HMONITOR = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if hmon.is_invalid() {
                return Err(format!("鼠标位置 ({},{}) 找不到对应显示器", pt.x, pt.y));
            }
            // MONITORINFO 没有可用的 Default（Win32 结构体靠 cbSize 自报版本），先清零。
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
                return Err("GetMonitorInfoW 未返回显示器信息".to_string());
            }
            let rc: &RECT = &mi.rcMonitor;
            MonitorRect::new(
                rc.left,
                rc.top,
                (rc.right - rc.left).max(0) as u32,
                (rc.bottom - rc.top).max(0) as u32,
            )
        }
    }

    /// 整个虚拟屏幕的并集矩形，用来做「各屏是否落在同一片坐标系里」的自洽检查。
    pub fn virtual_screen() -> MonitorRect {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(0) as u32;
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(0) as u32;
            // 取不到桌面时（无会话/服务态）这些会是 0 ⇒ `MonitorRect::new` 挡下零尺寸，
            // 这里退成一枚 0×0 交出去：本函数不回 Result，调用方拿不到"问不出"这一档。
            // 现量（2026-10-29）生产端零调用方（只有两个 WebView 时代留下的 examples），
            // 所以这枚矩形暂时没人拿去做算术；要接进截图链路，得先把它改成回 Err。
            MonitorRect::new(x, y, width, height).unwrap_or(MonitorRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            })
        }
    }

    /// 本机主显的**物理**分辨率（GDI 视角，本进程 DPI 感知状态下看到的那一份）。
    ///
    /// ⚠ **不要拿它去否决截图。** 这句注释以前写的是"两者不一致就必须停下来"，而真机上
    /// 照它写的硬守卫把整条功能全挡死过（日志里六次截图六次被拒，而代价只是"可能糊一点"）——
    /// 当年覆盖层那边只把它记进日志等级。现在连这个读者也没有了：生产代码里零调用方，
    /// 读它的只剩本模块的自测与 `crates/core/tests/dpi_probe.rs` 那份探针 —— 用处还是把
    /// 「抓到的尺寸」与「显示器声称的尺寸」摆在同一行里，不是当闸用。
    pub fn desktop_caps_size() -> (i32, i32) {
        unsafe {
            let hdc = GetDC(None);
            let w = GetDeviceCaps(Some(hdc), DESKTOPHORZRES);
            let h = GetDeviceCaps(Some(hdc), DESKTOPVERTRES);
            ReleaseDC(None, hdc);
            (w, h)
        }
    }

    /// 本线程（= 进程默认）的 DPI 感知状态，一句给人读的话。
    ///
    /// 为什么不是 `GetWindowDpiAwarenessContext(GetDesktopWindow())`：那问的是**桌面窗口
    /// 所在线程**的上下文，跟本进程无关。真机上正是这个错判把一个已经是 Per-Monitor V2
    /// 的进程报成"未启用"，而我把它当硬失败用了 —— 于是一次截图都没成。
    /// `GetThreadDpiAwarenessContext` 才是问自己：新建的线程继承进程默认值，
    /// tao 在事件循环创建时设的那次 `SetProcessDpiAwarenessContext` 就在这里体现。
    pub fn dpi_awareness_text() -> String {
        unsafe {
            let ctx = GetThreadDpiAwarenessContext();
            let eq = |c: DPI_AWARENESS_CONTEXT| AreDpiAwarenessContextsEqual(ctx, c).as_bool();
            if eq(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
                "per-monitor-v2".to_string()
            } else if eq(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) {
                "per-monitor".to_string()
            } else if eq(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE) {
                "system".to_string()
            } else if eq(DPI_AWARENESS_CONTEXT_UNAWARE) {
                "unaware".to_string()
            } else if eq(DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED) {
                "unaware-gdiscaled".to_string()
            } else {
                // 走到这里说明系统回了一个我们不认识的上下文：说出来，不要折成上面任何一种
                format!("未知(0x{:x})", ctx.0 as isize)
            }
        }
    }

    /// 是否处于 Per-Monitor V2 感知。当年只用来决定日志等级、从不否决截图（理由见上面
    /// `desktop_caps_size` 那一段）；今天生产代码里同样零调用方，读它的是 `dpi_probe`。
    pub fn is_per_monitor_v2() -> bool {
        dpi_awareness_text() == "per-monitor-v2"
    }

    /// 抓取 `rect` 那块区域，返回**屏内相对**、原点在 (0,0) 的 BGRA 缓冲。
    ///
    /// `biHeight` 取**负值**让 `GetDIBits` 自上而下填行 —— 那正是 PNG 和裁剪代码要的朝向；
    /// 写成正值会得到上下颠倒的图，而且它"看起来仍是张正常的图"，只有粘出去才发觉。
    ///
    /// 32bpp 下每行 `width*4` 字节，天然 4 字节对齐，所以不需要 DIB 的行填充逻辑。
    pub fn grab(rect: &MonitorRect) -> Result<Vec<u8>, String> {
        let w = rect.width as i32;
        let h = rect.height as i32;
        let mut buf: Vec<u8> = vec![0u8; rect.buffer_bytes()?];
        unsafe {
            let hdc_screen: HDC = GetDC(None);
            if hdc_screen.is_invalid() {
                return Err("GetDC(屏幕) 失败：拿不到屏幕设备上下文".to_string());
            }
            let hdc_mem: HDC = CreateCompatibleDC(Some(hdc_screen));
            if hdc_mem.is_invalid() {
                ReleaseDC(None, hdc_screen);
                return Err("CreateCompatibleDC 失败".to_string());
            }
            let hbitmap: HBITMAP = CreateCompatibleBitmap(hdc_screen, w, h);
            if hbitmap.is_invalid() {
                let _ = DeleteDC(hdc_mem);
                ReleaseDC(None, hdc_screen);
                return Err(format!("CreateCompatibleBitmap({w}x{h}) 失败：资源不足"));
            }
            let old: HGDIOBJ = SelectObject(hdc_mem, hbitmap.into());
            if old.is_invalid() {
                let _ = DeleteObject(hbitmap.into());
                let _ = DeleteDC(hdc_mem);
                ReleaseDC(None, hdc_screen);
                return Err("SelectObject 未能挂上位图".to_string());
            }

            // BitBlt 的源坐标是**虚拟屏幕**坐标，所以副屏的负 x/y 要原样带上，
            // 不能像对缓冲区那样规整成非负 —— 那是两件事。
            let blt = BitBlt(
                hdc_mem,
                0,
                0,
                w,
                h,
                Some(hdc_screen),
                rect.x,
                rect.y,
                SRCCOPY,
            );

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = dib_header(rect.width, rect.height);
            let lines = if blt.is_ok() {
                GetDIBits(
                    hdc_mem,
                    hbitmap,
                    0,
                    h as u32,
                    Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

            SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbitmap.into());
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(None, hdc_screen);

            // 全黑（DRM protected 内容）是 BitBlt 成功且 lines==h 的正常结果，不报错。
            // 这里只拦"根本没拿到行"，那时 buf 还是全零，绝不能带着它继续往下走。
            if let Err(e) = blt {
                return Err(format!("屏幕截取失败（BitBlt）：{e}"));
            }
            if lines != h {
                return Err(format!("屏幕取回 {lines} 行，应为 {h} 行（GetDIBits）"));
            }
        }
        Ok(buf)
    }

    /// 组合：截鼠标所在屏，产出一张 [`Shot`]。上层一般只要调这个。
    pub fn capture_at_cursor() -> Result<Shot, String> {
        let rect = monitor_at_cursor()?;
        let bgra = grab(&rect)?;
        Shot::new(rect, bgra)
    }

    /// 32bpp 自上而下的 DIB 头。`GetDIBits` 与剪贴板的 CF_DIB **共用这一份定义**，
    /// 免得两处各写一遍、改一漏一（这仓里栽过同一个常量写两遍的账）。
    pub fn dib_header(width: u32, height: u32) -> BITMAPINFOHEADER {
        BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // 负高度 = 自上而下；GDI 与剪贴板两侧都按这个约定读。
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        }
    }

    /// CF_DIB 负载 = DIB 头的原始内存 + BGRA 行。
    ///
    /// `BITMAPINFOHEADER` 是 `#[repr(C)]` 且无内部填充，所以它的字节布局**就是** DIB 头，
    /// 直接按内存拷出来，不再手写一遍 40 字节的字段顺序。
    pub fn dib_bytes(header: &BITMAPINFOHEADER, bgra: &[u8]) -> Vec<u8> {
        let head = unsafe {
            std::slice::from_raw_parts(
                header as *const BITMAPINFOHEADER as *const u8,
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        let mut out = Vec::with_capacity(head.len() + bgra.len());
        out.extend_from_slice(head);
        out.extend_from_slice(bgra);
        out
    }

    // 剪贴板所有者窗口（**每线程一个**，数值缓存；0 = 本线程还没建过）。
    thread_local! {
        static CLIP_OWNER: Cell<isize> = const { Cell::new(0) };
    }

    // 窗口类只在进程内注册一次：类名是进程级命名空间，多线程各自注册会撞
    // `ERROR_CLASS_ALREADY_EXISTS`，而那看起来像失败。
    static CLIP_CLASS: OnceLock<Result<(), String>> = OnceLock::new();

    /// 所有者窗口只做消息转发：我们从不给它发消息，类能挂上即可。
    /// （`WNDPROC` 要的是 `unsafe extern "system" fn`，不能直接把 `DefWindowProcW` 塞进
    /// `Some(..)` —— 签名里少了 ABI 前缀就换不成那个函数指针类型。）
    unsafe extern "system" fn clip_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn clip_class_registered() -> Result<(), String> {
        CLIP_CLASS
            .get_or_init(|| unsafe {
                let Ok(hinstance) = GetModuleHandleW(None) else {
                    return Err(format!(
                        "GetModuleHandleW 失败：{}",
                        windows::core::Error::from_win32()
                    ));
                };
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(clip_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: w!("FocusFlowSnipClip"),
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    Err(format!(
                        "窗口类注册失败：{}",
                        windows::core::Error::from_win32()
                    ))
                } else {
                    Ok(())
                }
            })
            .clone()
    }

    /// 拿到本线程的剪贴板所有者窗口，必要时新建。
    ///
    /// 为什么要自己造一个窗口：`OpenClipboard(NULL)` 打开的剪贴板**没有关联窗口**，
    /// 紧随其后的 `EmptyClipboard` 按 Win32 规矩会失败；而剪贴板所有权又记在
    /// **调用线程**的窗口上。core 这层没有窗口（窗口都在 desktop 的 Tauri 侧），
    /// 所以照 `device_stats.rs` 的先例造一个 message-only 窗口专门当所有者，
    /// 于是剪贴板写入可以在任意线程完成（上层整块丢进 `spawn_blocking` 即可，不必回主线程）。
    ///
    /// 这个窗口不泵消息：我们不需要 `WM_DESTROYCLIPBOARD` 那类通知，系统只是把消息排进
    /// 本线程队列。代价是每用过一次剪贴板的线程留下一个隐藏窗口 —— `spawn_blocking`
    /// 的线程池是有界且复用的，所以数量不随截图次数增长。
    ///
    /// 公开它有两个用处：上层可以在启动时先把窗口备好；用例也能在不碰剪贴板内容的前提下
    /// 验一遍「类注册 + 建窗」这条路（所有写入用例都在参数校验处提前返回，覆盖不到它）。
    pub fn clip_owner_hwnd() -> Result<HWND, String> {
        let cached = CLIP_OWNER.get();
        if cached != 0 {
            let hwnd = HWND(cached as *mut core::ffi::c_void);
            // 线程被回收后窗口可能已销毁，句柄数值会被复用 —— 每次先验它还活着。
            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Ok(hwnd);
            }
            CLIP_OWNER.set(0);
        }
        clip_class_registered().map_err(|e| format!("剪贴板窗口类不可用：{e}"))?;
        let hinstance =
            unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW 失败：{e}"))?;
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("FocusFlowSnipClip"),
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .map_err(|e| format!("创建剪贴板所有者窗口失败：{e}"))?;
        CLIP_OWNER.set(hwnd.0 as isize);
        Ok(hwnd)
    }

    /// 校验 BGRA 与它声称的尺寸是否自洽。**不碰剪贴板**，所以尺寸不符时在动用户剪贴板之前就失败。
    fn check_bgra_size(bgra: &[u8], width: u32, height: u32) -> Result<usize, String> {
        if width == 0 || height == 0 {
            return Err(format!("剪贴板图像尺寸为 0（{width}x{height}）"));
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("剪贴板图像尺寸溢出（{width}x{height}）"))?;
        if bgra.len() != bytes {
            return Err(format!(
                "剪贴板图像长度不符：{} 字节，应为 {bytes}（{width}x{height}）",
                bgra.len()
            ));
        }
        Ok(bytes)
    }

    /// 拼**剪贴板专用**的 CF_DIB 负载：正高度（bottom-up）+ BGRA 行序倒过来。
    ///
    /// 为什么不复用 `dib_header` 的负高度：那一版是给 `GetDIBits` 用的（负高度在它那里表示
    /// 自上而下），而剪贴板的读者按 Windows 自己 PrtScn 交出的约定来。实测一份 top-down 的
    /// CF_DIB 让 .NET 的 `Clipboard.GetImage()` 抛 `NullReferenceException`（也就是走 WinForms /
    /// WPF 那一路的粘帖目标全拿不到图），症状就是"截图存了盘、粘出去什么都没有"。
    /// 纯函数，所以"方向"能脱离真实剪贴板被断言 —— 注意断言必须用**能区分上下**的图形，
    /// 1x1 的夹具里倒不倒序都看不出差别。
    pub fn dib_payload_bottom_up(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
        check_bgra_size(bgra, width, height)?;
        let mut header = dib_header(width, height);
        header.biHeight = height as i32; // 正 = bottom-up
        let row = (width as usize) * 4;
        let head = unsafe {
            std::slice::from_raw_parts(
                &header as *const BITMAPINFOHEADER as *const u8,
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        // **一次分配**：先写头，再倒着按行写像素。
        //
        // 原来是"倒序抄进 `flipped`，再 `dib_bytes(&header, &flipped)` 抄进 `out`"，
        // 于是两块全尺寸缓冲同时在（4K 下 33 MB × 2）。而这条路正是全程序瞬时峰值
        // 最高的地方（调用方那份 BGRA + 这里两块 + 下面 `prep_global` 的 HGLOBAL），
        // 省掉的这一块不改变任何字节 —— 方向由 `dib_payload_bottom_up_flips_the_rows` 钉着。
        let mut out = Vec::with_capacity(head.len() + bgra.len());
        out.extend_from_slice(head);
        for r in (0..height as usize).rev() {
            out.extend_from_slice(&bgra[r * row..(r + 1) * row]);
        }
        Ok(out)
    }

    /// 注册 `PNG` 剪贴板格式：浏览器与网页编辑器读 `image/png`，它们**不看** CF_DIB。
    /// 返回 `None` 表示系统没这个格式 ⇒ 只交 CF_DIB，不影响主路径。
    fn png_format() -> Option<u32> {
        let id = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if id == 0 {
            tracing::warn!("注册剪贴板格式 PNG 失败，本次只交 CF_DIB");
            None
        } else {
            Some(id)
        }
    }

    /// 把截图放进剪贴板：CF_DIB（bottom-up）+ `PNG`（`png` 非空时）+ `CF_HDROP`
    /// （`file` 是已落成的绝对路径时，于是往文件夹里 Ctrl+V 能贴出那张 .png）。
    ///
    /// 返回**真的写进去了哪几种**（顺序＝写入次序）：调用方要把这件事说给人看，
    /// 而"CF_DIB+PNG+CF_HDROP"是拼出来的话还是实际结果，取决于系统收不收 ——
    /// 报告与实际同源才有意义。
    ///
    /// 线程亲和：`Open → Empty → Set… → Close` 必须整段在同一个线程里跑完，所以这里不拆成三个
    /// 公开函数；调用方把整个调用放进一个 `spawn_blocking` 闭包就是对的。
    pub fn write_image_to_clipboard(
        bgra: &[u8],
        width: u32,
        height: u32,
        png: &[u8],
        file: Option<&std::path::Path>,
    ) -> Result<Vec<&'static str>, String> {
        // 先备料再开窗：校验失败时必须原样留下用户剪贴板里的东西。
        let payload = dib_payload_bottom_up(bgra, width, height)?;
        let png_fmt = if png.is_empty() { None } else { png_format() };
        // 路径那一格的负载也属于"备料"：它失败同样不许动用户的剪贴板。
        let drops = clipboard_formats(png, file).contains(&"CF_HDROP");
        let file_bytes: Option<Vec<u8>> = drops.then(|| {
            hdrop_payload(&[file.expect("CF_HDROP 只在拿到绝对路径时才加").to_path_buf()])
        });

        let owner = clip_owner_hwnd()?;
        let mut last = String::from("未尝试");
        for attempt in 1..=5u32 {
            match unsafe { OpenClipboard(Some(owner)) } {
                Ok(()) => {
                    let result = unsafe {
                        write_formats(&payload, png_fmt.zip(Some(png)), file_bytes.as_deref())
                    };
                    // 这一笔是程序自己写的（截图复制），剪贴板历史不该把它当成用户复制。
                    // 但只有**真动过剪贴板**（写成功或已清空后失败）才记：备料/清空失败时
                    // 板子还是别人的内容，记下当时的序号会把人家刚复制的那一笔吞掉。
                    // 序号必须在锁内、Close 之前记：顺序反了监听线程会抢在记录之前入库。
                    if image_write_is_ours(&result) {
                        crate::clipboard::note_self_sequence(unsafe {
                            GetClipboardSequenceNumber()
                        });
                    }
                    // 无论成败都要关：不关的话其它程序从此读不到剪贴板，症状比本次失败严重得多。
                    if let Err(e) = unsafe { CloseClipboard() } {
                        tracing::warn!("关闭剪贴板失败（本次结果仍按 {result:?} 上报）：{e}");
                    }
                    return result.map_err(|f| f.msg);
                }
                Err(e) => last = format!("{e}"),
            }
            if attempt < 5 {
                // 别的程序正开着剪贴板（浏览器、输入法、远端桌面都常见）：短促重试而不是立刻认输。
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Err(format!("剪贴板被其它程序占用，重试 5 次后放弃：{last}"))
    }

    /// 把字节搬进一块 `GMEM_MOVEABLE` 全局内存。调用方负责之后的 `SetClipboardData` 或释放。
    unsafe fn prep_global(bytes: &[u8]) -> Result<HGLOBAL, String> {
        let hg: HGLOBAL = match GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
            Ok(h) => h,
            Err(e) => return Err(format!("分配剪贴板内存失败（{} 字节）：{e}", bytes.len())),
        };
        let dst = GlobalLock(hg);
        if dst.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err(format!("GlobalLock 返回空指针（{} 字节）", bytes.len()));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
        // GlobalUnlock 的返回值在这里**必须丢掉**：锁计数归零时它就返回 0，而 0 正是"已经解锁"
        // 这个我们想要的结果。windows 把 BOOL 包成 Result，于是"成功解锁"被翻译成 Err，而它又不写
        //LastError ⇒ 报出来是那句自相矛盾的"失败：操作成功完成。(0x00000000)"。
        // 当成错误提前返回会让 SetClipboardData 永远不被调用：截图照样存盘，但粘不出任何东西
        // （这条成功路径原本没有任何用例覆盖，所以它在生产里错了三个版本）。
        let _ = GlobalUnlock(hg);
        Ok(hg)
    }

    /// 写剪贴板失败时"有没有动过用户原来的内容"。
    ///
    /// 自发序号只在动过剪贴板时才记：备料/清空失败时剪贴板仍是别人的内容，
    /// 把当时的序号记成"自己写的"会让监听线程丢掉别的程序刚复制的那一笔。
    #[derive(Debug)]
    pub(super) struct FormatFailure {
        pub(super) touched: bool,
        pub(super) msg: String,
    }

    /// 这次写图该不该记自发序号。
    pub(super) fn image_write_is_ours(outcome: &Result<Vec<&'static str>, FormatFailure>) -> bool {
        match outcome {
            Ok(_) => true,
            Err(f) => f.touched,
        }
    }

    /// 已持有剪贴板时的写入段。调用方负责 `CloseClipboard`。
    unsafe fn write_formats(
        dib: &[u8],
        png: Option<(u32, &[u8])>,
        hdrop: Option<&[u8]>,
    ) -> Result<Vec<&'static str>, FormatFailure> {
        // 顺序刻意是「先把内存备料完成，最后才 EmptyClipboard」：备料任何一步失败都不该动用户
        // 已有的剪贴板内容。旧写法先 Empty 再备料，失败就留下一个**空剪贴板** —— 症状比"没复制上"
        // 更糟，是把他原本要粘的东西擦掉了。
        let untouched = |msg: String| FormatFailure {
            touched: false,
            msg,
        };
        let h_dib = prep_global(dib).map_err(untouched)?;
        let h_png = match png {
            Some((fmt, bytes)) => match prep_global(bytes) {
                Ok(h) => Some((fmt, h)),
                Err(e) => {
                    let _ = GlobalFree(Some(h_dib));
                    return Err(untouched(e));
                }
            },
            None => None,
        };
        // CF_HDROP 的负载也属于"备料"：它失败同样不许动用户已有的剪贴板内容。
        let h_files = match hdrop {
            Some(bytes) => match prep_global(bytes) {
                Ok(h) => Some(h),
                Err(e) => {
                    if let Some((_, hp)) = h_png {
                        let _ = GlobalFree(Some(hp));
                    }
                    let _ = GlobalFree(Some(h_dib));
                    return Err(untouched(e));
                }
            },
            None => None,
        };

        // 清空失败 ⇒ 用户的剪贴板还原样在、这几块内存仍是我们自己的：必须释放。
        // （`SetClipboardData` 只有**成功**才接手所有权 —— 这一族 bug 的固定结局是双释放。）
        if let Err(e) = EmptyClipboard() {
            if let Some((_, hp)) = h_png {
                let _ = GlobalFree(Some(hp));
            }
            if let Some(hf) = h_files {
                let _ = GlobalFree(Some(hf));
            }
            let _ = GlobalFree(Some(h_dib));
            return Err(untouched(format!("清空剪贴板失败：{e}")));
        }
        // 从这一行起用户原来的内容**已经没了**。所以后面失败的症状不是"没复制上"，
        // 而是"原内容被擦掉、新内容也没进去" —— 这个残口按第 63 轮的口径**接受**：
        // 回灌要在每次复制都留一份全局内存副本，代价大于它救的那几个场景。
        // 但必须出声，否则用户只知道"粘出来是空的"。
        if let Err(e) = SetClipboardData(CF_DIB, Some(HANDLE(h_dib.0))) {
            if let Some((_, hp)) = h_png {
                let _ = GlobalFree(Some(hp));
            }
            if let Some(hf) = h_files {
                let _ = GlobalFree(Some(hf));
            }
            let _ = GlobalFree(Some(h_dib));
            tracing::error!(
                "剪贴板已清空却什么都没写进去（用户原来的内容没了，这次截图也没复制上）：{e}"
            );
            return Err(FormatFailure {
                touched: true,
                msg: format!("写入剪贴板失败：{e}"),
            });
        }
        let mut written = vec!["CF_DIB"];
        // PNG 是加分项：它失败不该让整次截图算失败（CF_DIB 已经进了剪贴板）。
        if let Some((fmt, hp)) = h_png {
            if let Err(e) = SetClipboardData(fmt, Some(HANDLE(hp.0))) {
                tracing::warn!("CF_DIB 已进剪贴板，但 PNG 没放进去：{e}");
                let _ = GlobalFree(Some(hp));
            } else {
                written.push("PNG");
            }
        }
        // CF_HDROP 也是加分项：它进不去的后果是"往文件夹里粘不出文件"，
        // 而图已经在剪贴板里了 —— 不该因此把整次截图判成失败。
        if let Some(hf) = h_files {
            if let Err(e) = SetClipboardData(CF_HDROP, Some(HANDLE(hf.0))) {
                tracing::warn!("CF_DIB/PNG 已进剪贴板，但 CF_HDROP 没放进去：{e}");
                let _ = GlobalFree(Some(hf));
            } else {
                written.push("CF_HDROP");
            }
        }
        Ok(written)
    }

    /// 一个窗口能被枚举到的全部事实。纯数据 ⇒ 过滤规则能脱离真实桌面窗口被断言：
    /// `snap_candidate` 有用例钉着，`snap_targets` 只负责把这些事实取回来。
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WinFacts {
        pub visible: bool,
        pub iconic: bool,
        pub cloaked: bool,
        pub tool_window: bool,
        pub own_process: bool,
        /// 物理边界 (left, top, right, bottom)；取不到就是 `None`。
        pub bounds: Option<(i32, i32, i32, i32)>,
    }

    /// 这个窗口能不能当"点一下选中整窗"的候选；能的话给出**裁进这块屏**的矩形。
    ///
    /// 每条过滤都对应一种真实噪声：
    /// - 不可见 / 最小化：框上去是一张空图。
    /// - DWM cloaked：UWP、Edge 那些"`IsWindowVisible` 说 TRUE、其实根本没在画"的窗口。
    /// - `WS_EX_TOOLWINDOW`：菜单、tooltip、自动补全弹层 —— 它们恰恰挂在最上层，
    ///   不排掉的话鼠标一停就吸到一条 8 像素高的悬浮条上。
    /// - 本进程的窗口：截图覆盖层自己铺满整屏，选中它等于"点一下＝整屏"，功能当场作废。
    ///   代价是程序自己的主窗口/悬浮窗也只能拖框 —— 绕不开，tauri 的窗口类名是 WebView2
    ///   那套通用名，认不出"哪个 hwnd 是我"。
    ///
    /// 裁剪不是可选项：窗口经常露出一屏外（贴边、跨屏），而 `Shot::crop` 对越界选区是**报错**，
    /// 不裁就成了"点一下整窗，结果截图失败"。小于 8x8 的一律不要 —— 选中只产出废图。
    pub fn snap_candidate(f: &WinFacts, monitor: &MonitorRect) -> Option<MonitorRect> {
        if !f.visible || f.iconic || f.cloaked || f.tool_window || f.own_process {
            return None;
        }
        let (l, t, r, b) = f.bounds?;
        let left = l.max(monitor.x);
        let top = t.max(monitor.y);
        let right = r.min(monitor.x + monitor.width as i32);
        let bottom = b.min(monitor.y + monitor.height as i32);
        let w = (right - left).max(0) as u32;
        let h = (bottom - top).max(0) as u32;
        if w < 8 || h < 8 {
            return None;
        }
        MonitorRect::new(left, top, w, h).ok()
    }

    /// 按 **z-order 从最上往下**列出这块屏上可吸附的窗口矩形（第一个包住光标的就是用户看到的）。
    ///
    /// `EnumWindows` 的枚举顺序就是桌面 z 序（顶层在前）。这件事对以后做贴图有实际作用：
    /// 贴图窗口是 topmost，它盖在目标之上时**应该吸到贴图**，按 z 序取第一个就自然成立，
    /// 不用为它写任何特例。
    ///
    /// 边界优先取 `DWMWA_EXTENDED_FRAME_BOUNDS`：Win10/11 的 `GetWindowRect` 含一圈不可见的
    /// 调整边框（每边约 7~8 像素），拿它当"这个窗口长什么样"会明显偏大一圈。
    pub fn snap_targets(monitor: &MonitorRect) -> Vec<MonitorRect> {
        struct Ctx {
            monitor: MonitorRect,
            own_pid: u32,
            out: Vec<MonitorRect>,
        }

        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            let mut r = RECT::default();
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut cloaked: u32 = 0;
            let bounds = if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut r as *mut RECT as *mut core::ffi::c_void,
                core::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
            {
                Some((r.left, r.top, r.right, r.bottom))
            } else if GetWindowRect(hwnd, &mut r).is_ok() {
                // DWM 拿不到（没合成、老驱动）就退回 GDI 那份：偏一点总比没有强。
                Some((r.left, r.top, r.right, r.bottom))
            } else {
                None
            };
            let facts = WinFacts {
                visible: IsWindowVisible(hwnd).as_bool(),
                iconic: IsIconic(hwnd).as_bool(),
                cloaked: DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                    core::mem::size_of::<u32>() as u32,
                )
                .is_ok()
                    && cloaked != 0,
                tool_window: (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize)
                    != 0,
                own_process: pid != 0 && pid == ctx.own_pid,
                bounds,
            };
            if let Some(rect) = snap_candidate(&facts, &ctx.monitor) {
                ctx.out.push(rect);
            }
            true.into()
        }

        let mut ctx = Ctx {
            monitor: *monitor,
            own_pid: std::process::id(),
            out: Vec::new(),
        };
        // 枚举失败不是错误而只是"这次没有候选"：底图已经抓好了，点选退化成拖框就行。
        if let Err(e) = unsafe { EnumWindows(Some(each), LPARAM(&mut ctx as *mut Ctx as isize)) } {
            tracing::warn!("枚举窗口失败，本次截图没有吸附候选：{e}");
            return Vec::new();
        }
        ctx.out
    }
}

#[cfg(test)]
mod tests;
