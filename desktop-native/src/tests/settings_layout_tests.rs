use super::*;

fn row(section: &'static str, key: &'static str) -> data::SettingRow {
    data::SettingRow {
        section,
        key,
        kind: 0,
        live: "改完立即生效",
        label: "x",
        help: "y",
        value: "true".to_string(),
        default: "true".to_string(),
    }
}

fn advanced_snapshot() -> Snapshot {
    Snapshot {
        settings: vec![
            row("gui", "start_to_tray"),
            row("clipboard", "enabled"),
            row("listener", "mouse_enabled"),
            row("rest", "enabled"),
            row("gui", "active_refresh_interval"),
            row("app_stats", "enabled"),
            row("device_stats", "enabled"),
            row("gui", "trace_log"),
        ],
        ..Default::default()
    }
}

#[test]
fn the_categories_collapse_to_five_and_the_old_ones_move() {
    assert_eq!(SETTINGS_CATS.len(), 5);
    assert_eq!(basic_cat(Basic::Floating), 0, "悬浮窗应并入常规");
    assert_eq!(
        setting_cat("gui", "start_to_tray"),
        0,
        "启动即进托盘应回常规"
    );
    assert_eq!(setting_cat("database", "max_backups"), 3);
    assert_eq!(setting_cat("clipboard", "enabled"), 4);
}

#[test]
fn the_advanced_page_has_group_headers_in_order() {
    let snap = advanced_snapshot();
    let items = settings_items(&snap, "", 4);
    let headers: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            SItem::Header(h) => Some(*h),
            _ => None,
        })
        .collect();
    assert_eq!(headers, ADVANCED_GROUPS.to_vec(), "分组标题与顺序对不上");
    // 搜索态不插分组标题：结果是命中清单，不是某一段的上下文。
    let searched = settings_items(&snap, "x", 4);
    assert!(
        searched.iter().all(|i| !matches!(i, SItem::Header(_))),
        "搜索态不该插分组标题"
    );
}

#[test]
fn floating_and_start_to_tray_live_under_regular() {
    let snap = advanced_snapshot();
    let items = settings_items(&snap, "", 0);
    assert!(
        items
            .iter()
            .any(|i| matches!(i, SItem::Basic(Basic::Floating))),
        "悬浮窗那一行没有回到常规"
    );
    assert!(
        items.iter().any(|i| matches!(i, SItem::Setting(idx)
                if snap.settings[*idx].section == "gui"
                    && snap.settings[*idx].key == "start_to_tray")),
        "启动即进托盘没有回到常规"
    );
}

/// 低内存渲染：行在「常规」、标签能搜到、点一下在 hardware ↔ warp 之间换，
/// 且只有 warp 这一个词算省内存档。
#[test]
fn the_low_memory_row_flips_between_hardware_and_warp() {
    assert!(
        BASIC_ROWS.contains(&Basic::RenderDevice),
        "低内存那一行没排进设置页的行表：屏上找不到这颗开关"
    );
    assert_eq!(basic_cat(Basic::RenderDevice), 0, "它应该和主题一起在常规");
    assert!(
        basic_label(Basic::RenderDevice).contains("内存"),
        "搜索框按「内存」找不到这一行"
    );
    assert_eq!(next_render_device("hardware"), "warp");
    assert_eq!(next_render_device("warp"), "hardware");
    assert_eq!(next_render_device(" WARP "), "hardware");
    assert_eq!(next_render_device(""), "warp");
    assert_eq!(next_render_device("warpy"), "warp");
}
