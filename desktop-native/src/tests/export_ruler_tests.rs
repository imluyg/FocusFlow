use super::*;

/// 接线腿：导出这一支的早退必须与旁边的早退分支做同样两件事。
///
/// 快照那份锁读不动时（只有别的线程正持着它 panic 过才会这样）这一支从前是一条光秃秃的
/// `return`：既不往 `ops` 里留一句回执，也不投 `WM_OP_DONE`，而界面的 `busy` 只有那条
/// 消息会清 ⇒ 三颗「执行」从此永远灰着，非重启不活。判据比的是**这一支里两件事都在**
/// 的形状（`ops.lock()` 与 `WM_OP_DONE` 都要在这个 else 块里出现），不是数函数名。
#[test]
fn the_export_arm_that_gives_up_still_reports_done() {
    // O1.1：导出早退那一支随 `run_action` 搬到了 `app_actions.rs`，扫「不含 ui」夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let at = src
        .find("let Some(s) = snap_data else")
        .expect("导出那一支的快照早退不见了");
    let block: String = src[at..].chars().take(900).collect();
    let end = block.find("};").expect("这一支的 else 块没收尾");
    let body = &block[..end];
    assert!(
        body.contains("ops.lock()") && body.contains("WM_OP_DONE"),
        "这一支早退时既不留回执也不投 done，`busy` 会闩到重启：{body}"
    );
}

/// 键名/应用名/设备名各挑一个会咬人的形状。
fn evil_snap() -> data::Snapshot {
    data::Snapshot {
        period: -1,
        period_total: 10,
        rank: vec![("-2+3".to_string(), 6i64), ("=1+1".to_string(), 4i64)],
        apps: vec![("@evil.exe".to_string(), 3661i64)],
        devices: vec![data::DevRow {
            key: "k".to_string(),
            name: "A&B<x>'q".to_string(),
            auto_name: "A&B<x>'q".to_string(),
            has_alias: false,
            kind: "mouse".to_string(),
            count: 10,
        }],
        ..Default::default()
    }
}

/// 屏上「导出 CSV」那颗按钮写的必须是 core 那一份转义：本地那份抄漏了公式前缀
/// 防护，而减号键的名字就以 `-` 开头（core 的注释里写明了这一点），Excel 会求值。
#[test]
fn the_native_csv_export_blocks_formula_injection() {
    let csv = export_csv_text(&evil_snap());
    assert!(csv.contains("'-2+3"), "以 - 开头的键名要被挡住:\n{csv}");
    assert!(csv.contains("'=1+1"), "以 = 开头的键名要被挡住:\n{csv}");
    assert!(
        csv.contains("'@evil.exe"),
        "以 @ 开头的文件名要被挡住:\n{csv}"
    );
    // 紧凑时长也只剩一份实现（悬浮窗那一列同一个形状）
    assert!(csv.contains("1h 1m"), "3661 秒该念成紧凑式:\n{csv}");
}

/// 桌面端 CSV 与 CLI 导出口径一致：带 UTF-8 BOM，中文 Windows 的 Excel 双击打开不乱码。
#[test]
fn the_native_csv_export_starts_with_a_utf8_bom() {
    let csv = export_csv_text(&evil_snap());
    assert!(
        csv.starts_with('\u{feff}'),
        "桌面端 CSV 导出缺 UTF-8 BOM：Excel 会把中文表头和键名按 ANSI 读成乱码"
    );
    assert_eq!(
        csv.as_bytes().get(..3),
        Some(&[0xEF, 0xBB, 0xBF][..]),
        "UTF-8 BOM 必须是文件最前面的三个字节"
    );
}

/// HTML 导出同理：core 那一份连单引号一起转，本地那份不转。
#[test]
fn the_native_html_export_escapes_every_context() {
    let html = export_html_text(&evil_snap());
    assert!(
        html.contains("A&amp;B&lt;x&gt;&#39;q"),
        "设备名里的 & < > 与单引号都得转:\n{html}"
    );
    assert!(!html.contains("<x>"), "不许把名字当标记解析:\n{html}");
}

/// 这三条规则在原生侧都不许再长出第二份手抄。
#[test]
fn the_export_rules_have_one_owner() {
    let src = include_str!("../main.rs").replace("\r\n", "\n");
    let cut = src.find("#[cfg(test)]").expect("找不到测试模块的起点了");
    let prod: String = src[..cut]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    for banned in ["fncsv_field(", "fnhtml_escape(", "fnduration_text("] {
        assert!(!flat.contains(banned), "原生侧又长出第二份实现：{banned}");
    }
    assert!(
        flat.contains("usecrate::floating_render::fmt_durationasduration_text;"),
        "紧凑时长不再从悬浮窗那一份借用实现"
    );
    assert!(
        flat.contains("usefocusflow_core::format::{csv_field,html_escape};"),
        "CSV/HTML 转义不再从 core 那一份借用实现"
    );
}
