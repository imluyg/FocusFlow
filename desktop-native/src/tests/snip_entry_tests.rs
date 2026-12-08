use super::{basic_cat, basic_label, snip_mode_of, Basic, SnipStart, BASIC_ROWS, SETTINGS_CATS};

/// 三颗各开一档，且只有这三颗是截图入口。
#[test]
fn three_snip_entries_open_different_modes() {
    assert_eq!(
        snip_mode_of(Basic::Snip),
        Some(SnipStart::Annotate),
        "标注那颗开成了别的档"
    );
    assert_eq!(
        snip_mode_of(Basic::SnipQuick),
        Some(SnipStart::Save),
        "松手即存那颗开成了别的档"
    );
    assert_eq!(
        snip_mode_of(Basic::SnipPin),
        Some(SnipStart::Pin),
        "并贴图那颗开成了别的档"
    );
    // 别的行都不许是截图入口：否则一颗普通开关点下去会把全屏覆盖层弹出来。
    for b in BASIC_ROWS {
        if matches!(b, Basic::Snip | Basic::SnipQuick | Basic::SnipPin) {
            continue;
        }
        assert_eq!(snip_mode_of(b), None, "{} 不该是截图入口", basic_label(b));
    }
}

/// 加了变体、画它的分支和点它的分支都写了，唯独没排进 `BASIC_ROWS`——屏上就没有这颗按钮，
/// 而编译器一声不吭。这一条把"屏上的行"与"截图入口"对齐。
#[test]
fn every_snip_entry_is_a_row_on_the_settings_page() {
    for b in [Basic::Snip, Basic::SnipQuick, Basic::SnipPin] {
        assert!(
            BASIC_ROWS.contains(&b),
            "{} 没排进设置页的行表",
            basic_label(b)
        );
        let cat = basic_cat(b);
        assert_eq!(cat, basic_cat(Basic::Hotkey), "入口不在同一分类");
        assert!(
            SETTINGS_CATS[cat].0.contains("截图"),
            "它们挂在「{}」这一类，用户不会去那儿找截图",
            SETTINGS_CATS[cat].0
        );
        assert!(
            basic_label(b).contains("截图"),
            "搜索框按「截图」找不到：{}",
            basic_label(b)
        );
    }
    // 三行文案两两不同，否则屏上分不出点哪颗。
    let labels = [
        basic_label(Basic::Snip),
        basic_label(Basic::SnipQuick),
        basic_label(Basic::SnipPin),
    ];
    assert_ne!(labels[0], labels[1], "两行长得一模一样，屏上分不出点哪颗");
    assert_ne!(labels[1], labels[2], "两行长得一模一样，屏上分不出点哪颗");
    assert_ne!(labels[0], labels[2], "两行长得一模一样，屏上分不出点哪颗");
}
