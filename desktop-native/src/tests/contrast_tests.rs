use super::*;

/// WCAG 的相对亮度。
fn lum(c: D2D1_COLOR_F) -> f32 {
    let ch = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}

fn ratio(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> f32 {
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// 半透明层压在底色上之后的实际颜色（只算 RGB，够用来比对比度）。
fn over(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let a = fg.a;
    D2D1_COLOR_F {
        r: fg.r * a + bg.r * (1.0 - a),
        g: fg.g * a + bg.g * (1.0 - a),
        b: fg.b * a + bg.b * (1.0 - a),
        a: 1.0,
    }
}

/// 两套主题、两个玻璃档：正文 ≥7:1、次要文字 ≥4.5:1、强调色 ≥3:1。
///
/// 这一轮把 `muted` 调亮/调深、又给卡片加了半透明阴影，最容易出的事故是
/// "看着更雅了，但说明行读不清"。对比度是能把这件事变成数字的那把尺子。
#[test]
fn text_colours_stay_readable_on_their_surfaces() {
    for glass in [false, true] {
        for (name, t) in [("light", light_theme(glass)), ("dark", dark_theme(glass))] {
            // 玻璃档卡片半透明：拿页面底当最坏背衬比。
            let card = if glass { t.page } else { t.card };
            let fg = ratio(t.fg, card);
            let muted = ratio(t.muted, card);
            let accent = ratio(t.accent, card);
            assert!(fg >= 7.0, "{name} glass={glass} 正文对比度只有 {fg:.2}:1");
            assert!(
                muted >= 4.5,
                "{name} glass={glass} 次要文字对比度只有 {muted:.2}:1"
            );
            assert!(
                accent >= 3.0,
                "{name} glass={glass} 强调色对比度只有 {accent:.2}:1"
            );
        }
    }
}

/// 斑马纹要看得见，悬停必须比斑马纹更明显 —— 这两条同时成立，"奇数行悬停没反应"
/// 那个 bug 才算真的修掉（以前两者是同一个颜色）。
#[test]
fn zebra_is_visible_and_hover_is_stronger() {
    for glass in [false, true] {
        for (name, t) in [("light", light_theme(glass)), ("dark", dark_theme(glass))] {
            let card = if glass { t.page } else { t.card };
            let zebra = ratio(over(t.zebra, card), card);
            let hover = ratio(over(t.row_hover, card), card);
            assert!(
                zebra > 1.02,
                "{name} glass={glass} 斑马纹看不见（{zebra:.3}）"
            );
            assert!(
                hover > zebra,
                "{name} glass={glass} 悬停 {hover:.3} 不比斑马纹 {zebra:.3} 明显"
            );
        }
    }
}
