//! 主题令牌：浅/深两套颜色 × 玻璃/不透明两档（对照旧 WebView 的 ui/tokens.css）。
//!
//! O1.1 从 main.rs 搬出：纯搬家、不改逻辑。颜色逐项照抄旧 tokens.css：
//! `:root` 浅色、`body.dark` 深色；玻璃档只改页面底/卡片底/标题栏底/边框。
use windows::Win32::Graphics::Direct2D::Common::*;

// ===== 主题令牌（对照旧 WebView 那份 ui/tokens.css 的 dark 档）=====

pub(crate) fn color(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}
pub(crate) fn color_a(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    let mut c = color(r, g, b);
    c.a = a;
    c
}

/// `COLORREF` 是 `0x00BBGGRR`（与网页里的 RRGGBB 反着）—— GDI 那几个入口只收这个。
pub(crate) fn rgb_ref(r: u8, g: u8, b: u8) -> u32 {
    ((b as u32) << 16) | ((g as u32) << 8) | r as u32
}

// ===== 主题令牌 =====
//
// 两套颜色，逐项照抄旧 `desktop/ui/tokens.css`：`:root` 是浅色、`body.dark` 是深色；
// `body.glass` / `body.glass.dark` 只把**页面底 / 卡片底 / 标题栏底 / 边框**改成半透明，
// 文字与强调色不随档变。
// 切换只认 `[gui] theme`：`dark` 走深色，其余（含读不到）一律浅色 —— 与旧版默认一致。

/// 一套主题的颜色。
#[derive(Clone, Copy)]
pub struct Theme {
    pub card: D2D1_COLOR_F,
    pub header: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub fg: D2D1_COLOR_F,
    pub muted: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    /// 日历热力图的五档实色：下标 0 = 无记录，1..=4 越往后越「热」（浅色逐档更深、
    /// 深色逐档更亮）。两档玻璃共用、全部不透明：以前拿主色叠 alpha，浅色卡上第一档
    /// 与空格子只差 1.05:1，玻璃档还会被半透明卡片透得更淡。
    pub heat: [D2D1_COLOR_F; 5],
    pub grid: D2D1_COLOR_F,
    pub white: D2D1_COLOR_F,
    /// 达标/周末用的绿色。
    pub success: D2D1_COLOR_F,
    /// 危险/失败用的红色（插件加载失败、开机自启没生效）。
    pub danger: D2D1_COLOR_F,
    /// 弹窗底色：**始终不透明**。玻璃模式下 `card` 是半透明的，
    /// 拿它当弹窗底会把下面的表格文字透出来（tokens.css 的 `--modal-bg` 就是为这个单开的）。
    pub modal: D2D1_COLOR_F,
    /// 模态遮罩：压在整屏上的半透明层。
    pub overlay: D2D1_COLOR_F,
    /// 页面底色（清屏色）。
    pub page: D2D1_COLOR_F,
    /// 卡片/浮层的落影底色（逐环 alpha 见 [`SHADOW_RINGS`]）。alpha 为 0 = 这个主题不画阴影。
    pub shadow: D2D1_COLOR_F,
    /// 卡片/浮层顶部那条 1px 高光。alpha 为 0 = 不画（浅色实心档）。
    pub highlight: D2D1_COLOR_F,
    /// 表格斑马纹。**单开一格**：以前斑马纹、表头、悬停共用 `header`，
    /// 奇数行悬停时颜色一点不变，看着像"这一行点了没反应"。
    pub zebra: D2D1_COLOR_F,
    /// 行悬停底色（压在斑马纹之上，表格/设置/插件三处共用）。
    pub row_hover: D2D1_COLOR_F,
    /// 控件悬停叠加层：盖在按钮/药丸自己的底色上，白底与主色底上都成立。
    pub hover: D2D1_COLOR_F,
    /// 原生 EDIT 的底色与文字色：EDIT 不认 D2D，只能单独喂给 `WM_CTLCOLOREDIT`。
    pub edit_bg: (u8, u8, u8),
    pub edit_fg: (u8, u8, u8),
}

/// 一个主题的两档：玻璃（Mica 可用）与不透明（材质不可用）。
#[derive(Clone, Copy)]
pub struct Tokens {
    pub dark: bool,
    pub glass: Theme,
    pub solid: Theme,
}

impl Tokens {
    pub fn pick(&self, glass: bool) -> &Theme {
        if glass {
            &self.glass
        } else {
            &self.solid
        }
    }
}

/// 投影 = 6 圈同心圆角矩形，外→内 alpha 递增，叠出来是一条软边。
///
/// 不用 `ID2D1Effect`（那是另一套设备资源，Mica 合成路径上拿不到，本仓也没有
/// effect 资源管线）；6 次 `FillRoundedRectangle` 每帧不到 100 次，不值得引新管线。
pub(crate) const SHADOW_RINGS: [(f32, f32); 6] = [
    (1.0, 0.030),
    (2.0, 0.024),
    (4.0, 0.018),
    (6.0, 0.013),
    (8.0, 0.009),
    (10.0, 0.006),
];

pub(crate) fn light_theme(glass: bool) -> Theme {
    let (page, card, header, border) = if glass {
        (
            color_a(0xF2, 0xF6, 0xFC, 0.86),
            color_a(0xFF, 0xFF, 0xFF, 0.62),
            color_a(0xF1, 0xF5, 0xFB, 0.72),
            color(0xE5, 0xEC, 0xF8),
        )
    } else {
        (
            color(0xF2, 0xF6, 0xFC),
            color(0xFF, 0xFF, 0xFF),
            color(0xF1, 0xF5, 0xFB),
            color(0xE5, 0xEC, 0xF8),
        )
    };
    Theme {
        card,
        header,
        border,
        fg: color(0x1A, 0x1A, 0x2E),
        muted: color(0x59, 0x60, 0x74),
        accent: color(0x4D, 0x8C, 0xF7),
        accent_soft: color(0xE8, 0xF0, 0xFE),
        heat: [
            color(0xE3, 0xEA, 0xF6),
            color(0xB3, 0xCF, 0xFC),
            color(0x86, 0xB1, 0xFA),
            color(0x4D, 0x8C, 0xF7),
            color(0x23, 0x58, 0xC9),
        ],
        grid: color(0xE3, 0xEA, 0xF6),
        white: color(0xFF, 0xFF, 0xFF),
        success: color(0x10, 0xB9, 0x81),
        danger: color(0xE5, 0x48, 0x4D),
        modal: color(0xFF, 0xFF, 0xFF),
        overlay: color_a(0x18, 0x28, 0x50, 0.35),
        page,
        // 带一点蓝的深色：纯黑落在淡蓝页面上像脏污。
        shadow: color(0x1B, 0x2A, 0x4A),
        // 玻璃档的卡片是半透明的，阴影会从卡片里面透出来 ⇒ 只留顶部一条高光。
        highlight: if glass {
            color_a(0xFF, 0xFF, 0xFF, 0.30)
        } else {
            color_a(0xFF, 0xFF, 0xFF, 0.0)
        },
        zebra: color_a(0x4D, 0x8C, 0xF7, 0.045),
        row_hover: color_a(0x4D, 0x8C, 0xF7, 0.10),
        hover: color_a(0x0F, 0x17, 0x2A, if glass { 0.06 } else { 0.05 }),
        edit_bg: (0xFF, 0xFF, 0xFF),
        edit_fg: (0x1A, 0x1A, 0x2E),
    }
}

pub(crate) fn dark_theme(glass: bool) -> Theme {
    let (page, card, header, border) = if glass {
        (
            // 深色玻璃这一档沿用 §10b 调过的 0.86：壁纸只淡淡透出，界面仍是深色。
            color_a(0x10, 0x13, 0x1C, 0.86),
            color_a(0x21, 0x27, 0x36, 0.55),
            color_a(0x28, 0x30, 0x44, 0.70),
            color_a(0x2A, 0x30, 0x42, 0.90),
        )
    } else {
        (
            color(0x10, 0x13, 0x1C),
            color(0x21, 0x27, 0x36),
            color(0x28, 0x30, 0x44),
            color(0x2A, 0x30, 0x42),
        )
    };
    Theme {
        card,
        header,
        border,
        fg: color(0xE8, 0xEA, 0xEE),
        muted: color(0x98, 0xA1, 0xB5),
        accent: color(0x5B, 0x9C, 0xF7),
        accent_soft: color_a(0x22, 0x30, 0x4A, 0.95),
        heat: [
            color(0x2E, 0x35, 0x48),
            color(0x36, 0x4F, 0x88),
            color(0x3F, 0x6F, 0xC9),
            color(0x5B, 0x9C, 0xF7),
            color(0x9F, 0xC4, 0xFF),
        ],
        grid: color(0x2E, 0x35, 0x48),
        white: color(0xFF, 0xFF, 0xFF),
        success: color(0x34, 0xD3, 0x99),
        danger: color(0xF8, 0x71, 0x71),
        modal: color(0x24, 0x2A, 0x3B),
        overlay: color_a(0x05, 0x07, 0x0B, 0.55),
        page,
        // 深色页面上黑影看不见，只会把卡片边缘糊掉 ⇒ 不画阴影，改顶部高光。
        shadow: color_a(0x00, 0x00, 0x00, 0.0),
        highlight: color_a(0xFF, 0xFF, 0xFF, if glass { 0.10 } else { 0.055 }),
        zebra: color_a(0xFF, 0xFF, 0xFF, 0.03),
        row_hover: color_a(0x5B, 0x9C, 0xF7, 0.14),
        hover: color_a(0xFF, 0xFF, 0xFF, if glass { 0.08 } else { 0.07 }),
        edit_bg: (0x21, 0x27, 0x36),
        edit_fg: (0xE8, 0xEA, 0xEE),
    }
}

pub fn tokens_for(name: &str) -> Tokens {
    let dark = name.trim() == "dark";
    let (solid, glass) = if dark {
        (dark_theme(false), dark_theme(true))
    } else {
        (light_theme(false), light_theme(true))
    };
    Tokens { dark, solid, glass }
}

/// 现在配置说的是哪一套（`[gui] theme`）。
pub fn theme_name() -> String {
    focusflow_core::config::instance().get("gui", "theme")
}

/// 同色换一个 alpha（图表柱/键盘热力板按强度叠色要用；日历热力图改取 [`Theme::heat`] 实色）。
pub(crate) fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

impl Theme {
    /// 日历热力图某一档的实色：0 = 无记录，1..=4 逐档更热；越界的未知档按最深档画，
    /// 渲染器不该因为数据多了一档就消失一块。
    pub(crate) fn heat_color(&self, level: u8) -> D2D1_COLOR_F {
        self.heat[usize::from(level).min(self.heat.len() - 1)]
    }
}
