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

/// 日历热力图：五档都是不透明实色；空格子与第一档、相邻两档之间都要一眼分得开。
///
/// 以前是拿主色 #4D8CF7 按 alpha 0.22 / 0.42 / 0.68 / 1.0 叠在卡片上：浅色下 0 档
/// #E3EAF6 与 1 档 #D7E5FD 的亮度只差 1.05:1，整张图看着一片淡；玻璃档还会被半透明
/// 卡片透得更淡。现在改成主题里调好的五档实色，这条把「每档都看得清」量成数字。
#[test]
fn heat_levels_are_opaque_and_each_step_is_clearly_visible() {
    for (name, t_solid, t_glass) in [
        ("light", light_theme(false), light_theme(true)),
        ("dark", dark_theme(false), dark_theme(true)),
    ] {
        let n = t_solid.heat.len();
        assert_eq!(n, 5, "{name} 热力色应为 0..=4 五档");
        for (tier, t) in [("solid", t_solid), ("glass", t_glass)] {
            for level in 0..n {
                let c = t.heat[level];
                let base = t_solid.heat[level];
                assert!(
                    c.a >= 0.999,
                    "{name}/{tier} 第 {level} 档不是不透明实色（alpha={}）",
                    c.a
                );
                assert_eq!(
                    (c.r, c.g, c.b, c.a),
                    (base.r, base.g, base.b, base.a),
                    "{name}/{tier} 第 {level} 档跟着玻璃档变了色（会被卡片底透淡）"
                );
            }
            // 0 档 = 无记录，沿用网格底色；之后每一档都要与前一档拉开对比度。
            assert_eq!(
                (t.heat[0].r, t.heat[0].g, t.heat[0].b),
                (t.grid.r, t.grid.g, t.grid.b),
                "{name}/{tier} 无记录的格子应保持网格底色"
            );
            let dir = if name == "light" { -1.0 } else { 1.0 };
            for level in 1..n {
                let prev = lum(t.heat[level - 1]);
                let cur = lum(t.heat[level]);
                let step = ratio(t.heat[level - 1], t.heat[level]);
                assert!(
                    step >= 1.30,
                    "{name}/{tier} 第 {}→{} 档对比度只有 {step:.2}:1，难分清",
                    level - 1,
                    level
                );
                assert!(
                    (cur - prev) * dir > 0.0,
                    "{name}/{tier} 第 {level} 档亮度方向不对：{prev:.3} → {cur:.3}"
                );
            }
            // 越界的未知档按最深档画，不消失。
            let deepest = t.heat[n - 1];
            for level in [n as u8, 9, 255] {
                let c = t.heat_color(level);
                assert_eq!(
                    (c.r, c.g, c.b, c.a),
                    (deepest.r, deepest.g, deepest.b, deepest.a),
                    "{name}/{tier} 未知档 {level} 没按最深档画"
                );
            }
        }
    }
}
