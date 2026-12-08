use super::write_user_text;

fn sandbox(name: &str) -> std::path::PathBuf {
    // 夹具落系统临时目录：target/ 里由普通进程建出来的目录，低完整性的测试
    // 进程删不掉也写不进（门禁里就是这么跑的），那与这条用例要证明的原子替换
    // 无关。名字带进程号与纳秒，并行/重跑都不会撞。
    let p = std::env::temp_dir().join(format!(
        "ff_user_write_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// 覆盖一份已有的用户文件：写完只剩目标本身，不许留下 `.tmp-*` 那种半成品。
#[test]
fn overwriting_a_user_file_leaves_no_stray_temp() {
    let dir = sandbox("clean");
    let target = dir.join("weekly.md");
    write_user_text(&target, "上一周的那一份").unwrap();
    write_user_text(&target, "这一周的新内容").unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "这一周的新内容",
        "覆盖写要交出新的整份内容"
    );
    let strays: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n != "weekly.md")
        .collect();
    assert!(
        strays.is_empty(),
        "原子替换之后不该再有临时文件: {strays:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 接线腿：这两条路不许哪天又直接落盘。只扫 `#[cfg(test)]` 之前的生产代码，
/// 否则这条用例自己的字面量会被它正在查的样式数进去（`listener.rs` 同一手）。
#[test]
fn the_user_file_paths_go_through_the_atomic_writer() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let direct = ["std::fs::write", "("].concat();
    assert!(
        !prod.contains(direct.as_str()),
        "main.rs 的生产代码里出现了直接落盘：写用户文件要走 write_user_text"
    );
    let wired = ["write_user_text", "("].concat();
    assert_eq!(
        prod.matches(wired.as_str()).count(),
        3,
        "两处调用（导出、周报）加一处定义，数量变了说明接线动过"
    );
}
