//! 「清理 90 天前截图…」的状态行与读数（A2 / F-2）。
//!
//! 真正删文件那一支（Shell 回收站）不进自动用例：那会往用户真实回收站里放东西。
//! 这里钉的是**说给用户听的那几句** —— 少删几张却不点名，比"删了"更难发现。

use crate::app_actions::{mb_text, shot_recycle_line};

#[test]
fn megabytes_keep_one_decimal() {
    assert_eq!(mb_text(0), "0.0 MB");
    assert_eq!(mb_text(1024 * 1024), "1.0 MB");
    assert_eq!(mb_text(1536 * 1024), "1.5 MB");
}

#[test]
fn the_status_line_names_every_failure_it_can() {
    let failed = vec![
        (
            "snip_a.png".to_string(),
            "没有权限，或被别的程序占着".to_string(),
        ),
        ("snip_b.png".to_string(), "系统返回 0x2".to_string()),
    ];
    let line = shot_recycle_line(3, 2 * 1024 * 1024, &failed);
    assert!(
        line.starts_with("已把 3 张截图移进回收站，释放 2.0 MB"),
        "成功的张数与字节要先说出来: {line}"
    );
    assert!(line.contains("2 张没删成"), "失败总数要说出来: {line}");
    assert!(
        line.contains("snip_a.png（没有权限，或被别的程序占着）"),
        "失败要逐条点名: {line}"
    );
    assert!(
        line.contains("snip_b.png（系统返回 0x2）"),
        "第二份也要点名: {line}"
    );
    assert!(
        !line.contains("可撤销"),
        "有失败时不许说「可撤销」（用户会以为全都进了回收站）: {line}"
    );
}

#[test]
fn a_long_failure_list_is_capped_but_still_counts_them_all() {
    let failed: Vec<(String, String)> = (0..8)
        .map(|i| (format!("snip_{i}.png"), "系统返回 0x2".to_string()))
        .collect();
    let line = shot_recycle_line(0, 0, &failed);
    assert!(line.starts_with("一张截图都没删成"), "{line}");
    assert_eq!(line.matches("snip_").count(), 5, "只点名前 5 个: {line}");
    assert!(line.contains("等共 8 张"), "剩下的说总数: {line}");
}

#[test]
fn success_says_the_recycle_bin_is_undoable() {
    let line = shot_recycle_line(4, 1024 * 1024, &[]);
    assert_eq!(line, "已把 4 张截图移进回收站，释放 1.0 MB（可撤销）");
}
