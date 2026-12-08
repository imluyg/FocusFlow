use super::*;

fn doc_with(view_calls: u64, view_p95_us: u64, view_over: u64) -> HealthDoc {
    let mut doc = HealthDoc {
        version: HEALTH_DOC_VERSION,
        hooks: HookKind::ALL
            .iter()
            .map(|k| HookDoc {
                kind: k.keyword().to_string(),
                calls: 0,
                last_us: 0,
                p95_us: 0,
                over_budget: 0,
                recent_us: Vec::new(),
            })
            .collect(),
        errors: Vec::new(),
        throttle_flips: 0,
        stops: 0,
    };
    let view = doc
        .hooks
        .iter_mut()
        .find(|h| h.kind == HookKind::View.keyword())
        .expect("四类都写出来才有这一格");
    view.calls = view_calls;
    view.last_us = view_p95_us;
    view.p95_us = view_p95_us;
    view.over_budget = view_over;
    doc
}

/// 四类钩子**恒四行**，且"没跑过"不许读成"跑过且是 0"。
///
/// 这一页要答的是"哪一类根本没接线"（方案 3.12 点破的那句：只测视图会漏掉最要命的一类）。
/// 把没跑过的那三档省掉，屏上就只剩一行读数，而"这一类从没记过"与"这一类没地方显示"
/// 正是同一句话的两种读法。
#[test]
fn the_detail_page_lists_all_four_buckets_and_names_the_ones_that_never_ran() {
    let detail = detail_from(&doc_with(7, 3_000, 2));
    assert_eq!(
        detail.hooks.len(),
        HookKind::ALL.len(),
        "详情页那张表的行数必须与档位一样多"
    );
    for (i, kind) in HookKind::ALL.iter().enumerate() {
        assert_eq!(
            detail.hooks[i].label,
            kind.label(),
            "行的顺序就是 HookKind::ALL 的顺序，页面才有固定的表头"
        );
        assert_eq!(
            detail.hooks[i].budget,
            format!("{:.1} ms", kind.budget_us() as f64 / 1000.0),
            "预算那一格读的是这一档自己的常量"
        );
    }
    let ran = &detail.hooks[0];
    assert_eq!(ran.calls, "7 次");
    assert_eq!(ran.p95, "3.0 ms");
    assert_eq!(ran.over, "2 次");
    assert!(ran.over_flag, "窗口里超了预算的那几次要能画成坏消息");
    for quiet in &detail.hooks[1..] {
        assert_eq!(quiet.calls, "没跑过", "次数没跑过就说没跑过");
        assert_eq!(quiet.last, "—", "没跑过的耗时是一横，不是 0.0 ms");
        assert_eq!(quiet.p95, "—");
        assert!(!quiet.over_flag, "没跑过的一档不该被画成红的");
    }
    assert!(
        detail.window_note.contains("窗口"),
        "「超预算」那一列得说清它数的是哪一扇窗口：{}",
        detail.window_note
    );
}

/// 每一格自己停在界上。
///
/// 这一页的字体全是 `NO_WRAP`、`DrawText` 不按矩形裁切：不自带上界的句子不是"被夹掉一半"，
/// 而是**画到窗口外面去**（本仓在胶囊与标题栏上各踩过一次）。
#[test]
fn every_detail_cell_stops_on_its_own_bound() {
    let mut doc = doc_with(u64::MAX, u64::MAX, u64::MAX);
    doc.stops = u32::MAX;
    doc.throttle_flips = u32::MAX;
    doc.errors.push(ErrorNote {
        at: "很久以前的一个很长很长的时刻串".repeat(12),
        msg: "原因".repeat(400),
    });
    let detail = detail_from(&doc);
    assert_eq!(detail.hooks.len(), HookKind::ALL.len());
    for row in &detail.hooks {
        for cell in [
            &row.label,
            &row.calls,
            &row.last,
            &row.p95,
            &row.over,
            &row.budget,
        ] {
            assert!(
                cell.chars().count() <= DETAIL_CELL_MAX_CHARS,
                "一格越过了自己的上界：{cell}"
            );
        }
    }
    assert!(
        detail.note.chars().count() <= SUMMARY_MAX_CHARS,
        "顶上那句用的是行上那把尺子：{}",
        detail.note
    );
    assert_eq!(detail.errors.len(), 1);
    assert!(
        detail.errors[0].chars().count() <= DETAIL_ERROR_MAX_CHARS,
        "错误历史那一条要停在页面上的一行之内"
    );
    assert!(
        detail.errors[0].ends_with('…'),
        "越界的那一半要说得出被夹过"
    );
}

/// 历史那一栏是"上一次为什么坏了"，所以**新的在最上面**，且每条带着时刻。
///
/// 落盘那份是按写入顺序排的（旧的在头上）；页面直接照抄顺序，作者看到的最后一条
/// 就永远是**最旧**那一次，而他要的是刚发生的那一次。
#[test]
fn the_error_history_reads_newest_first_and_each_line_carries_its_time() {
    let mut doc = doc_with(1, 10, 0);
    doc.errors.push(ErrorNote {
        at: "07:31".to_string(),
        msg: "第一次坏的原因".to_string(),
    });
    doc.errors.push(ErrorNote {
        at: "08:02".to_string(),
        msg: "第二次坏的原因".to_string(),
    });
    let detail = detail_from(&doc);
    assert_eq!(detail.errors.len(), 2);
    assert!(
        detail.errors[0].starts_with("08:02"),
        "最上面那条必须是最近一次：{}",
        detail.errors[0]
    );
    assert!(
        detail.errors[1].starts_with("07:31"),
        "上一条排在它下面：{}",
        detail.errors[1]
    );
    assert!(
        detail.errors[0].contains("第二次坏的原因"),
        "原因正文归这一栏"
    );
    assert!(detail.has_errors);
    assert!(detail.has_trouble, "有错误历史的那一页，顶上那句是坏消息");
    // 计数那句与错误正文各管一头：句里只报几条
    assert!(detail.note.contains("失败记录 2 条"), "{}", detail.note);
}

/// 什么都没跑过、也什么都没坏过 —— 这一屏不许一句话都不说，也不许说成"坏了"。
///
/// 行上那句在这种时候回 `None`（不占格），而详情页是用户**主动点进来的**：
/// 那里空着会被读成"这一页没接上"，所以要一句"没有记录"。
#[test]
fn an_empty_ledger_still_says_what_is_not_there() {
    let detail = detail_from(&HealthDoc::default());
    assert_eq!(detail.note, "没有失败、停用或降频的记录");
    assert!(!detail.has_errors);
    assert!(!detail.has_trouble, "空台账那一句不是坏消息");
    assert!(detail.errors.is_empty());
    assert_eq!(detail.hooks.len(), HookKind::ALL.len());
    assert!(
        detail.hooks.iter().all(|r| r.calls == "没跑过"),
        "空台账四档都说没跑过"
    );
}

/// 退出前那一问：有内容的格要落，没内容的格一个文件都不许造。
///
/// 常驻插件在退出时不会走卸载那条路，所以少了这一问，这一场的耗时、错误历史与
/// 降频次数在重启后就是"没有记录"；反过来，给每个只被页面问过一次的格子都落一份
/// 空台账，又会在数据目录里造出一片空 state 目录（卸载时"这一格没有状态"也会变成"有"）。
#[test]
fn flush_all_writes_only_the_boards_with_something_to_say() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_flush_all");
    {
        let busy = board_for("busy_exit");
        busy.lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(HookKind::View, Duration::from_micros(1_000));
    }
    let _quiet = board_for("quiet_exit");
    let failed = flush_all();
    assert!(
        !failed
            .iter()
            .any(|f| f.contains("busy_exit") || f.contains("quiet_exit")),
        "{failed:?}"
    );
    assert!(
        health_file("busy_exit").expect("夹具 stem 安全").is_file(),
        "跑过的那一格没落盘"
    );
    assert!(
        !paths::plugin_state_path("quiet_exit").exists(),
        "没跑过的格子在退出时造出了一份空台账"
    );
    let back = read("busy_exit")
        .expect("刚写下去的那份要读得动")
        .expect("刚写下去的那份要在盘上");
    assert_eq!(back.hook(HookKind::View).map(|h| h.calls), Some(1));
}

/// 单格落盘与退出那一问同一档：页面问过一次只会建起空的一格，
/// 加载路径"先落再摘"跟着一叫，就会给从没跑过的插件造出 state 目录 ——
/// 之后卸载时"这一格没有状态"被读成"有"，用户以为保留了设置。
#[test]
fn flushing_a_cell_with_nothing_to_say_writes_nothing() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_flush_quiet");
    board_for("quiet_flush");
    flush("quiet_flush").expect("空台账不是失败");
    assert!(
        !paths::plugin_state_path("quiet_flush").exists(),
        "空台账落了盘 = 卸载时会从「没有状态」变成「有」"
    );
}

/// 反面：记过一条就必须落，别为了"空的不写"把有内容的也一起吞掉。
#[test]
fn flushing_a_cell_with_records_still_writes_them() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_flush_busy");
    board_for("busy_flush")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(HookKind::View, Duration::from_micros(3_000));
    flush("busy_flush").expect("有内容的格该落得下去");
    let back = read("busy_flush")
        .expect("刚写下去的那份要读得动")
        .expect("刚写下去的那份要在盘上");
    assert_eq!(back.hook(HookKind::View).map(|h| h.calls), Some(1));
}

/// 退出那一问：这一跑读盘失败过、但确实记了东西的格必须写出去 ——
/// 跳过等于整场数据丢掉，而盘上那份坏文件没有任何一处会去修，下次启动照旧说读不回来。
#[test]
fn flush_all_repairs_an_unreadable_board_that_did_record_something() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_flush_all_unreadable");
    let stem = "hurt_exit";
    let path = health_file(stem).expect("夹具 stem 安全");
    std::fs::create_dir_all(path.parent().expect("状态目录")).expect("建状态目录");
    std::fs::write(&path, "不是 JSON").expect("写坏夹具");
    {
        let board = board_for(stem);
        let mut guard = board.lock().unwrap_or_else(|e| e.into_inner());
        assert!(guard.load_error.is_some(), "前提：这一格该是读盘失败的状态");
        guard.record(HookKind::View, Duration::from_micros(1_500));
    }
    let failed = flush_all();
    assert!(!failed.iter().any(|f| f.contains(stem)), "{failed:?}");
    let back = read(stem).expect("读得动").expect("刚写下去的那份要在盘上");
    assert_eq!(back.hook(HookKind::View).map(|h| h.calls), Some(1));
    let said = summary_for(stem).expect("有记录时行上该有话");
    assert!(!said.contains("读不回来"), "盘已经换成可读的一份：{said}");
}

/// 摘格子不许落盘：插件文件都已经删了（卸载时选了「删除设置」），
/// 这一写会把刚被清掉的 `plugins/state/<stem>/` 又建回来。
#[test]
fn a_failed_flush_does_not_discard_the_live_health_cell() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_forget_failed");
    let state = paths::plugin_state_path("stuck_health");
    std::fs::create_dir_all(state.join("health.json")).unwrap();
    let board = board_for("stuck_health");
    board
        .lock()
        .unwrap()
        .record(HookKind::View, Duration::from_micros(2_000));
    assert!(!forget("stuck_health"), "落盘失败时不许摘掉内存台账");
    assert!(std::sync::Arc::ptr_eq(&board, &board_for("stuck_health")));
    assert_eq!(
        board_for("stuck_health")
            .lock()
            .unwrap()
            .samples(HookKind::View)
            .map(|h| h.calls),
        Some(1)
    );
}

#[test]
fn health_write_uses_the_shared_atomic_writer() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点")];
    let at = prod.find("pub fn write(").expect("台账写入不见了");
    let end = prod[at..]
        .find("\n}\n")
        .map(|n| at + n + 3)
        .unwrap_or(prod.len());
    let body = &prod[at..end];
    assert!(
        body.contains("crate::config::atomic_write"),
        "台账要走原子写"
    );
    assert!(!body.contains("remove_file(&path)"), "不能先删旧台账再换名");
}

#[cfg(windows)]
#[test]
fn a_locked_health_file_keeps_the_old_doc_when_replacement_fails() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_locked_write");
    let old = HealthDoc {
        stops: 1,
        ..HealthDoc::default()
    };
    write("locked_health", &old).unwrap();
    let path = health_file("locked_health").expect("夹具 stem 安全");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&path)
        .unwrap();
    let edited = HealthDoc {
        stops: 2,
        ..HealthDoc::default()
    };
    assert!(write("locked_health", &edited).is_err());
    assert_eq!(read("locked_health").unwrap(), Some(old));
    drop(holder);
}

#[test]
fn discard_drops_the_cell_without_writing_anything() {
    let _lock = paths::test_app_dir_lock();
    let _app = paths::test_app_dir("health_discard");
    board_for("gone_exit")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(HookKind::View, Duration::from_micros(2_000));
    assert!(discard("gone_exit"), "这一格该在名册里");
    assert!(
        !paths::plugin_state_path("gone_exit").exists(),
        "摘格子却写出了 state 目录"
    );
    assert!(
        board_for("gone_exit")
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .samples(HookKind::View)
            .is_none(),
        "摘掉之后问到的必须是一格新的"
    );
}
