/// 托盘那颗读的是随包的 `assets/focusflow.ico`。这条用例不测渲染，测的是那个文件
/// **真的是个图标容器**：把 PNG 改名成 `.ico` 会让 `Icon::from_path` 静默失败，
/// 屏上退回代码画的那颗圆点，而日志里只有一行——正是"图标看着不对"最难查的那条路。
#[test]
fn the_shipped_icon_file_is_a_real_icon_container() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/focusflow.ico");
    let bytes = std::fs::read(path).expect("随包的图标文件读不出来");
    assert!(bytes.len() > 64, "图标文件只有 {} 字节", bytes.len());
    assert_eq!(
        &bytes[0..4],
        &[0x00, 0x00, 0x01, 0x00],
        "这不是 ICO 容器（前 4 字节应是 00 00 01 00）：托盘会静默退回那颗圆点"
    );
    let entries = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    assert!(entries >= 2, "ICO 里只有 {entries} 档尺寸");
    // 托盘按系统"小图标"那一档取（100% 缩放下 16 像素）。没有 16 这一档就是拿大档硬压，
    // 症状正是"图标糊"——所以这一条也算判据，不是顺手数个数。
    let has_16 = (0..entries).any(|i| bytes[6 + i * 16] == 16);
    assert!(has_16, "这份 ICO 里没有 16 像素那一档，托盘只能靠缩放");
}

#[test]
fn every_tray_menu_id_has_a_handler() {
    let src = crate::src_scan_util::prod_src();
    // 只扫托盘那一段：别的控件也有 id，扫全文会连这条用例自己的源码一起读进来
    // （那句 needle 的字面量本身就长得像一次声明）。
    let from = match src.find("fn make_tray") {
        Some(i) => i,
        None => panic!("托盘构造函数改名了，这条守卫要跟着改"),
    };
    let body = &src[from..];
    let body = match body.find("\nfn ") {
        Some(end) => &body[..end],
        None => body,
    };
    let head = "with_id";
    let head = format!("{head}(");
    let mut ids: Vec<String> = Vec::new();
    let mut at = 0usize;
    while let Some(i) = body[at..].find(head.as_str()) {
        let start = at + i + head.len();
        if !body[start..].starts_with('"') {
            at = start;
            continue;
        }
        let start = start + 1;
        match body[start..].find('"') {
            Some(k) => {
                let id = &body[start..start + k];
                if !id.is_empty() && !ids.iter().any(|x| x == id) {
                    ids.push(id.to_string());
                }
                at = start + k;
            }
            None => break,
        }
    }
    assert!(
        ids.len() >= 6,
        "托盘项只扫到 {ids:?}：源码形状变了，这条守卫要改"
    );
    for id in &ids {
        let arm = format!("\"{id}\" =>");
        assert!(
            src.contains(&arm),
            "托盘项 {id} 没有接它的那条臂（点下去不会有任何反应）"
        );
    }
}

/// 次数那一格画的是 `u64` 千分位：坏数据/外部导入留下的负数直接 `as u64` 会在托盘上
/// 念出一个二十位数（与卡片、排行同一族；那几处早已夹 0）。
#[test]
fn a_negative_today_count_does_not_become_a_twenty_digit_tooltip() {
    let tip = super::tray_tooltip(-5);
    assert!(
        tip.starts_with("FocusFlow · 今日 0"),
        "负数不许折成天文数字: {tip}"
    );
}

#[test]
fn the_same_copied_text_is_posted_once_per_second() {
    let t0 = std::time::Instant::now();
    let last = Some(("h".to_string(), t0));
    assert!(
        super::clip_event_is_duplicate(
            last.as_ref(),
            "h",
            t0 + std::time::Duration::from_millis(200)
        ),
        "同一段文本在一秒内的重复发布不算新事件"
    );
    assert!(
        !super::clip_event_is_duplicate(
            last.as_ref(),
            "h",
            t0 + std::time::Duration::from_millis(1500)
        ),
        "过了窗口再复制同一段应当算新事件"
    );
    assert!(
        !super::clip_event_is_duplicate(last.as_ref(), "other", t0),
        "不同内容永远算新事件"
    );
    assert!(!super::clip_event_is_duplicate(None, "h", t0));
}

/// 同一次复制的重复发布要共用一把入库去重键；不同内容不能撞键。
#[test]
fn republished_captures_share_an_ingest_key() {
    let make = |text: &str| focusflow_core::clipboard::Captured::Text {
        text: text.to_string(),
        source_app: "paint.exe".to_string(),
        copied_at_ms: 1,
        capture_order: 1,
        capture_start: 1,
        clipboard_sequence: 1,
    };
    let a = super::capture_republish_key(&make("same"));
    let b = super::capture_republish_key(&make("same"));
    let c = super::capture_republish_key(&make("other"));
    assert_eq!(a, b, "同内容的重复发布必须共用一把键");
    assert_ne!(a, c, "不同内容不能撞键");
}

/// 入库失败时不能提前记下去重指纹：否则同一次复制在 1 秒内的重试会被桌面层
/// 当成重复发布直接丢掉，core 留出的重试路径永远走不到。
#[test]
fn a_failed_ingest_does_not_poison_the_republish_dedup() {
    use focusflow_core::clipboard::IngestOutcome;
    let t0 = std::time::Instant::now();
    let key = Some("same-content".to_string());
    let mut slot = None;
    crate::app_plugins::record_clip_ingest_fingerprint(
        &mut slot,
        key.clone(),
        &Err("database is locked".to_string()),
        t0,
    );
    assert!(slot.is_none(), "入库失败不能记指纹");
    assert!(
        !super::clip_event_is_duplicate(slot.as_ref(), "same-content", t0),
        "失败后的重试必须放行"
    );

    crate::app_plugins::record_clip_ingest_fingerprint(
        &mut slot,
        key,
        &Ok(IngestOutcome::Stored {
            id: 1,
            dedup: false,
        }),
        t0,
    );
    assert!(
        super::clip_event_is_duplicate(
            slot.as_ref(),
            "same-content",
            t0 + std::time::Duration::from_millis(100)
        ),
        "入库成功后才记指纹，用来压掉紧随其后的重复发布"
    );
}

#[test]
fn clipboard_pause_label_is_hh_mm_and_zero_means_none() {
    assert_eq!(super::clipboard_pause_label(0), None);
    assert_eq!(super::clipboard_pause_label(-1), None, "负数按没暂停处理");
    let label = super::clipboard_pause_label(1_700_000_000_000).expect("有效时间戳应有标签");
    assert_eq!(label.len(), 5, "HH:MM，实际是 {label}");
    assert_eq!(&label[2..3], ":");
}

#[test]
fn tooltip_carries_the_clipboard_pause_deadline() {
    let plain = super::tray_tooltip_with(3, false, false, false, 0);
    assert_eq!(plain, "FocusFlow · 今日 3");
    let paused = super::tray_tooltip_with(3, true, false, false, 1_700_000_000_000);
    assert!(
        paused.contains("剪贴板暂停至 "),
        "暂停截止时刻要进托盘提示: {paused}"
    );
    assert!(paused.contains("采集中"), "提示前两截不能被挤掉: {paused}");
}
