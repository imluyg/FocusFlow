use super::*;
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::time::Duration;

fn make_db_at(path: &std::path::Path, value: i64) {
    let conn = Connection::open(path).expect("建库失败");
    conn.execute_batch("CREATE TABLE IF NOT EXISTS t (v INTEGER);")
        .expect("建表失败");
    conn.execute("INSERT INTO t (v) VALUES (?1)", [value])
        .expect("插入失败");
    drop(conn);
}

fn read_t(conn: &Connection) -> i64 {
    conn.query_row("SELECT v FROM t ORDER BY v LIMIT 1", [], |r| {
        r.get::<_, i64>(0)
    })
    .unwrap_or(-999)
}

/// 别的线程调用 `clear_ro_cache()` 之后，本线程的连接池必须真的作废。
///
/// 池子是 thread_local，而失效动作（归档/导入/压缩/按日期删数据）跑在 init 主线程
/// 或 async 命令的 tokio worker 上：旧实现只清得掉调用者自己那一份，于是存活几个月
/// 的统计线程会一直复用指向"已被换掉的同名文件"的旧句柄。
/// 断的是"重开了连接"而不是"读到了新内容"—— 后者要在 Windows 上换掉一个正被
/// 打开着的文件（改名/删除都受共享句柄阻挡），换成计次既确定又不依赖文件系统脾气。
#[test]
fn clear_ro_cache_invalidates_other_threads_too() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = crate::paths::test_app_dir("ro_gen");
    let path = dir.path().join("gen_year.db");
    make_db_at(&path, 5);

    let (started_tx, started_rx) = channel::<(u64, i64)>();
    let (go_tx, go_rx) = channel::<()>();
    let worker_path = path.clone();
    let worker = std::thread::spawn(move || {
        let before = RO_OPENS.load(Ordering::Relaxed);
        let first = with_ro_conn(&worker_path, read_t).expect("首次读取失败");
        let after_first = RO_OPENS.load(Ordering::Relaxed);
        let _ = started_tx.send((after_first - before, first));
        let released = go_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        let again_before = RO_OPENS.load(Ordering::Relaxed);
        let second = with_ro_conn(&worker_path, read_t).unwrap_or(-1);
        let after_second = RO_OPENS.load(Ordering::Relaxed);
        (released, second, after_second - again_before)
    });

    let (opens_first, first) = started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("工作线程没能完成首次读取");
    assert_eq!(opens_first, 1, "前置条件：首次使用应当新开一条连接");
    assert_eq!(first, 5, "前置条件：读到的是建库时写入的值");

    clear_ro_cache(); // 从**另一个线程**失效
    let _ = go_tx.send(());

    let (released, second, opens_second) = worker.join().expect("工作线程 panic");
    assert!(released, "工作线程等待失效信号超时");
    assert_eq!(second, 5, "内容没变，值应当一致");
    assert_eq!(
        opens_second, 1,
        "另一个线程 clear_ro_cache() 之后，本线程必须重开连接（旧实现这里复用陈旧句柄 → 0）"
    );
}
