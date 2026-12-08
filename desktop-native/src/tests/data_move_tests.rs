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
