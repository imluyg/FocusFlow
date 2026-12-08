use super::*;

fn dw() -> IDWriteFactory {
    unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DWrite 工厂") }
}

fn weight(f: &IDWriteTextFormat) -> DWRITE_FONT_WEIGHT {
    unsafe { f.GetFontWeight() }
}

fn size(f: &IDWriteTextFormat) -> f32 {
    unsafe { f.GetFontSize() }
}

/// 三档字重必须真的落在各自的槽位上：这条问的是 DWrite 交回来的值，不是源码里
/// 写了什么。汉字在 600/700 上同形（雅黑只有两档），所以"次要文字回 400"是
/// 整屏层级唯一看得见的那一跳；哪天有人把某一档改回 600，这条要红。
#[test]
fn the_three_weights_are_wired_to_the_right_slots() {
    let f = build_formats(&dw()).expect("Formats");
    for (slot, got) in [
        ("caption", weight(&f.caption)),
        ("caption_right", weight(&f.caption_right)),
        ("caption_center", weight(&f.caption_center)),
        ("nav_item", weight(&f.nav_item)),
        ("text12", weight(&f.text12)),
    ] {
        assert_eq!(got, UI_WEIGHT_REG, "{slot} 该是常规档（次要信息）");
    }
    for (slot, got) in [
        ("body", weight(&f.body)),
        ("table_name", weight(&f.table_name)),
        ("small", weight(&f.small)),
        ("right", weight(&f.right)),
        ("center_small", weight(&f.center_small)),
        ("tab", weight(&f.tab)),
    ] {
        assert_eq!(got, UI_WEIGHT, "{slot} 该是强档（要扫的字）");
    }
    for (slot, got) in [
        ("h1", weight(&f.h1)),
        ("value", weight(&f.value)),
        ("settings_h", weight(&f.settings_h)),
    ] {
        assert_eq!(got, UI_WEIGHT_EM, "{slot} 该是展示档（标题/大数）");
    }
}

/// 次要档这一轮抬到 13（原先 12.5 / 12 在 100% 缩放下偏小）；三处仍要同一个数。
#[test]
fn the_caption_tier_keeps_its_sizes() {
    let f = build_formats(&dw()).expect("Formats");
    assert_eq!(size(&f.caption), 13.0);
    // 夹取那一道现在直接问 `GetFontSize()`，但排行摘要那几条判据仍按 `CAPTION_PT` 折算：
    // 两边分家时判据量的就不是屏上那一格 —— 上面那条钉住 13，这条钉住"同一个数"。
    assert_eq!(
        CAPTION_PT,
        size(&f.caption),
        "摘要预算的字号档与 caption 那一档分家了"
    );
    assert_eq!(size(&f.caption_right), 13.0);
    assert_eq!(size(&f.caption_center), 13.0);
    assert_eq!(size(&f.nav_item), SETTINGS_TEXT_PT);
    assert_eq!(size(&f.text12), SETTINGS_HELP_PT);
}
