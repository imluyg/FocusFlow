use super::*;

/// 那两行的顺序是"先待搬运标记、后新数据根"。反过来的半态是"目录已改、标记没写"：
/// 新进程按空的新目录起步，旧历史永远不会再被搬 —— 这一条不可逆，所以钉住顺序。
#[test]
fn the_marker_is_written_before_the_new_home() {
    let writes = data_move_writes(
        std::path::Path::new("E:/ff/old"),
        std::path::Path::new("E:/ff/new"),
    );
    for (section, _, _) in writes.iter() {
        assert_eq!(section, &"paths", "两行都写在 [paths] 段");
    }
    assert_eq!(writes[0].1, "data_migrate_from", "第一行必须是待搬运标记");
    assert_eq!(writes[0].2, "E:/ff/old", "标记记的是搬走的来源");
    assert_eq!(writes[1].1, "data_home", "第二行才是新的数据根");
    assert_eq!(writes[1].2, "E:/ff/new");
}

/// 设置页的「已安排搬到」要显示**新**目录：`data_migrate_from` 只是标记，
/// 它的值是旧目录。本进程还钉在旧目录上，拿它来显示会得到「现在：<旧>｜
/// 已安排搬到：<旧>」，新选的目标完全看不见。
#[test]
fn pending_move_target_shows_the_new_home_not_the_source_marker() {
    assert_eq!(
        crate::data::pending_move_target("E:/old", "E:/new"),
        "E:/new",
        "标记是来源，屏上要念的是配置里的新目标"
    );
    assert_eq!(
        crate::data::pending_move_target("", "E:/new"),
        "",
        "没有待搬迁标记时不能凭 data_home 显示一份已安排的搬迁"
    );
    assert_eq!(
        crate::data::pending_move_target("  E:/old  ", " E:/new "),
        "E:/new",
        "两边都去掉首尾空白"
    );
}

/// 写盘失败时，`cfg.set` 已经改过的两格内存值必须回滚：否则失败回执旁边界面马上
/// 显示「已安排搬到新目录」，本进程还开始往新目录写、磁盘配置却还是旧目录。
#[test]
fn a_failed_move_arrangement_restores_both_paths_in_memory() {
    use std::collections::HashMap;
    let values = std::cell::RefCell::new(HashMap::<(String, String), String>::new());
    values.borrow_mut().insert(
        ("paths".to_string(), "data_home".to_string()),
        "E:/old".to_string(),
    );
    values.borrow_mut().insert(
        ("paths".to_string(), "data_migrate_from".to_string()),
        String::new(),
    );
    let writes = data_move_writes(
        std::path::Path::new("E:/old"),
        std::path::Path::new("E:/new"),
    );
    let err = write_data_move_config(
        "",
        "E:/old",
        &writes,
        |s, k, v| {
            values
                .borrow_mut()
                .insert((s.to_string(), k.to_string()), v.to_string());
            Ok(())
        },
        || Err("disk full".to_string()),
        |s, k, v| {
            values
                .borrow_mut()
                .insert((s.to_string(), k.to_string()), v.to_string());
        },
    )
    .expect_err("save 失败必须把错误交回");
    assert_eq!(err, "disk full", "原始写盘原因不能丢");
    assert_eq!(
        values
            .borrow()
            .get(&("paths".to_string(), "data_migrate_from".to_string()))
            .map(String::as_str),
        Some(""),
        "落盘失败后待搬运标记必须恢复原值"
    );
    assert_eq!(
        values
            .borrow()
            .get(&("paths".to_string(), "data_home".to_string()))
            .map(String::as_str),
        Some("E:/old"),
        "落盘失败后新 data_home 不能留在内存里冒充已安排"
    );

    // 反向腿：save 成功时两格保持新值，证明不是恒回滚。
    let ok = write_data_move_config(
        "",
        "E:/old",
        &writes,
        |s, k, v| {
            values
                .borrow_mut()
                .insert((s.to_string(), k.to_string()), v.to_string());
            Ok(())
        },
        || Ok(()),
        |s, k, v| {
            values
                .borrow_mut()
                .insert((s.to_string(), k.to_string()), v.to_string());
        },
    );
    assert!(ok.is_ok());
    assert_eq!(
        values
            .borrow()
            .get(&("paths".to_string(), "data_home".to_string()))
            .map(String::as_str),
        Some("E:/new")
    );
}
