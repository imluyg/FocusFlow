use super::*;

/// 「没有这张表/这一列」与「读不出来」必须是两件事。
///
/// 回归的落点在记账迁移：那两次探测原先包着 `unwrap_or_default()` / `unwrap_or(0)`，
/// 于是库被别的连接握着那一轮，"subs 列在不在"与"旧的 subcategories 表还在不在"
/// 都读成"没有"—— 前者去 `ADD COLUMN` 撞出一条意义不明的 duplicate column 并**整段跳过合并**，
/// 后者干脆静默不合并，而 `init_db` 照样回 Ok ⇒ 记账的闩落下，这一整次运行不再重试。
/// "读不出来"那一臂把库文件换成一份不是 SQLite 的内容（同步盘占位、半截写入那一类，
/// 与本仓既有的"落盘失败要这么造"同一族手法），比拿锁更确定。
#[test]
fn presence_separates_absent_from_unreadable() {
    let dir = std::env::temp_dir().join("ff_rs_presence_probe");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("临时目录该建得出来");
    let path = dir.join("probe.db");

    let seed_db = || {
        std::fs::remove_file(&path).ok();
        let seed = Connection::open(&path).expect("建库失败");
        seed.execute_batch("CREATE TABLE t (a INTEGER, b TEXT);")
            .expect("建表失败");
    };
    seed_db();
    let probe = Connection::open(&path).expect("探测连接开不起来");

    // 确认有 / 确认没有
    assert_eq!(table_presence(&probe, "t"), Presence::Yes);
    assert_eq!(table_presence(&probe, "nope"), Presence::No);
    assert_eq!(column_presence(&probe, "t", "a"), Presence::Yes);
    assert_eq!(column_presence(&probe, "t", "c"), Presence::No);
    drop(probe);

    // 同一个文件被换成一份不是 SQLite 的东西（同步盘占位、半截写入那一类）：
    // 两个探测都必须交回 Unreadable，而不是"没有这张表/这一列"
    std::fs::write(&path, b"this is not a sqlite database at all").expect("写坏文件该成功");
    let broken = Connection::open(&path).expect("坏库的连接也开得起来（读的时候才失败）");
    let mut wrong: Vec<String> = Vec::new();
    if !matches!(table_presence(&broken, "t"), Presence::Unreadable(_)) {
        wrong.push("表在不在读不出来时被折成了有/没有".to_string());
    }
    if !matches!(column_presence(&broken, "t", "a"), Presence::Unreadable(_)) {
        wrong.push("列在不在读不出来时被折成了有/没有".to_string());
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    drop(broken);

    // 反向腿：文件修好之后同一个问题要能问出 Yes —— 上面那条不是恒真
    seed_db();
    let fixed = Connection::open(&path).expect("重开失败");
    assert_eq!(table_presence(&fixed, "t"), Presence::Yes);
    assert_eq!(column_presence(&fixed, "t", "b"), Presence::Yes);
    drop(fixed);
    std::fs::remove_dir_all(&dir).expect("临时库该收得掉");
}
