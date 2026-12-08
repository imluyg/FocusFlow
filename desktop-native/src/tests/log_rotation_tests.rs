use super::*;

/// 这份诊断日志是纯追加的（心跳每 5 秒一行），不设上限就会一直长。
/// 轮转只有两种结局：改名成功（旧内容整份进 `.1`）或原地截断；第三种"什么都不做、
/// 继续往后写"就是缺陷本身。第二条判据盯的是一次只留一份备份 —— 绝不越堆越多。
#[test]
fn an_oversized_note_log_is_rotated_and_keeps_a_single_backup() {
    let dir = std::env::temp_dir().join(format!(
        "ff_logrot_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("focusflow.log");
    let rotated = dir.join("focusflow.log.1");

    std::fs::write(&path, vec![b'x'; 2048]).unwrap();
    assert!(
        !rotate_log_if_oversized(&path, &rotated, 4096),
        "没到上限不许动"
    );

    assert!(rotate_log_if_oversized(&path, &rotated, 1024));
    let rotated_len = std::fs::metadata(&rotated).unwrap().len();
    assert_eq!(rotated_len, 2048, "旧内容要整份进 .1");
    assert!(
        !path.exists() || std::fs::metadata(&path).unwrap().len() == 0,
        "轮转后主文件要重新开始，不能留着旧内容继续长"
    );

    // 再来一轮：旧备份被覆盖，而不是又长出 .2/.3。
    std::fs::write(&path, vec![b'y'; 2048]).unwrap();
    assert!(rotate_log_if_oversized(&path, &rotated, 1024));
    let again = std::fs::read(&rotated).unwrap();
    assert_eq!(again.len(), 2048);
    assert_eq!(again[0], b'y', "备份里应当是最近一轮的内容");
    assert!(!dir.join("focusflow.log.2").exists(), "只留一份备份");

    let _ = std::fs::remove_dir_all(&dir);
}
