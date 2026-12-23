/// 时钟换算的三条腿：正常值、历元整点、历元之前。
///
/// 第三条是重点：老写法 `unwrap_or(0)` 会把"时间拿不到"变成一个**看起来合法**的
/// 1970-01-01，按键因此永久落进 `focusflow_1970.db` 并留在「总计」里。
#[test]
fn pre_epoch_clock_is_not_turned_into_year_1970() {
    use std::time::{Duration, UNIX_EPOCH};
    assert_eq!(
        unix_ts_secs(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        Some(1_700_000_000)
    );
    assert_eq!(unix_ts_secs(UNIX_EPOCH), Some(0));
    assert_eq!(
        unix_ts_secs(UNIX_EPOCH - Duration::from_secs(1)),
        None,
        "历元之前的时钟必须报不出来"
    );
    // 生产路径：这台机器时钟正常，必须拿得到（拿不到就等于全程不记录）
    assert!(super::now_ts_secs().is_some());
}
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// 测试用的 `&'static` 配置。
///
/// `InputListener` 按 `&'static FocusFlowConfig` 持有配置（生产里它就是全局单例），
/// 所以这份只能泄漏到进程结束 —— RAII 的 `TestAppDir` 用不上。也正因如此，草稿
/// 不能放 `%TEMP%`：那里的名字带 pid，每跑一次测试就永久多留一个目录（本机攒到
/// 179 个）。放到 `target/` 下的**固定路径**才是对的：跨运行复用同一个目录，
/// 一次 `cargo clean` 全部带走，`%TEMP%` 不再增长。
fn test_config() -> &'static FocusFlowConfig {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ff_listener_cfg");
    std::fs::create_dir_all(&dir).ok();
    Box::leak(Box::new(
        FocusFlowConfig::load(dir.join("config.ini")).unwrap(),
    ))
}

/// 启动日志要说的是"热路径现在按哪套开关跑"，不是"配置里写着什么"。
///
/// 那句 info 原先现读 `config.get_bool`，而这三个原子才是每次按键与滚轮真正查的；
/// `refresh_config()` 之前两者可以不一致 ⇒ 日志报出一组现场根本没在用的值。
/// 这台机器上 `logs/` 是唯一诊断渠道，一条与现场不符的日志比没有日志更坏。
#[test]
fn the_startup_line_names_the_switches_the_hot_path_actually_uses() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ff_listener_startup.ini");
    std::fs::write(
        &path,
        "[listener]\nmouse_enabled = false\nignore_modifier_keys = false\n\
         ignore_function_keys = false\n",
    )
    .unwrap();
    let cfg = FocusFlowConfig::load(&path).unwrap();
    let snap = ListenerCfg::default();
    snap.reload(&cfg);

    // 配置被改了、但快照还没 refresh：这一刻现场仍然是 false
    cfg.set("listener", "mouse_enabled", "true").unwrap();
    cfg.set("listener", "ignore_function_keys", "true").unwrap();
    let line = InputListener::effective_switches(&snap);
    assert!(
        line.contains("mouse_enabled=false") && line.contains("ignore_functions=false"),
        "日志要跟着现场那份快照，不许报配置里刚写下的新值: {line}"
    );

    // refresh 之后两者一致了，那句才跟着变 —— 这条腿证明它不是恒说 false 的空话
    snap.reload(&cfg);
    let line = InputListener::effective_switches(&snap);
    assert!(
        line.contains("mouse_enabled=true") && line.contains("ignore_functions=true"),
        "快照跟上之后要说出现场真正生效的值: {line}"
    );
    // 三个字段各自的配对：只断"值在不在句子里"会被张冠李戴混过去
    // （这一句里 `ignore_modifier_keys` 始终是配置里那个 false）
    assert!(
        line.contains("ignore_modifiers=false"),
        "修饰键过滤没开就该说 false，字段不许串位: {line}"
    );

    // 形状腿：`start()` 里那句日志不许再自己去问 config
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src
        .find("\n#[cfg(test)]\nmod tests;")
        .or_else(|| src.find("#[cfg(test)]"))
        .expect("测试模块的起点找不到了")];
    let at = prod
        .find("pub fn start(self: &Arc<Self>")
        .expect("start 找不到了（判据要跟着改）");
    let body = &prod[at..at + prod[at..].find("\n    }").expect("方法体切不出来")];
    assert!(
        body.contains("effective_switches(&self.cfg)"),
        "启动那句必须取自热路径那份快照"
    );
    assert!(
        !body.contains("get_bool"),
        "start() 又在日志里现读配置了 —— 那报出来的可能不是现场值"
    );
}

/// `[listener] key_repeat_stale_seconds = inf` 这一句手写配置，改之前会让
/// **下一次按键**在 `Duration::from_secs_f64` 上 panic（`get_float` 用的
/// `parse::<f64>()` 认 `inf`/`nan`/`1e300`，而 `.max(0.1)` 只挡下限），
/// release 是 panic=abort 且无控制台 —— 症状是"正打字呢程序没了"。
/// 现在配置入口就该挡掉，并且挡完还得是一个能换算的有限值。
#[test]
fn absurd_second_values_never_reach_the_duration() {
    for raw in ["inf", "-inf", "nan", "1e300", "-5", "0"] {
        // 每个取值一个文件：cargo 并行跑用例，共用一份会互相盖
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/ff_listener_clamp_{raw}.ini"));
        std::fs::write(
            &path,
            format!("[listener]\nkey_repeat_stale_seconds = {raw}\nscroll_burst_window = {raw}\n"),
        )
        .unwrap();
        let cfg = FocusFlowConfig::load(&path).unwrap();
        let c = ListenerCfg::default();
        c.reload(&cfg);
        let (stale, burst) = (c.stale_secs(), c.burst_window());
        assert!(
            (0.1..=86_400.0).contains(&stale),
            "`{raw}` 的 stale 该被夹进 0.1..=86400，实际 {stale}"
        );
        assert!(
            (0.01..=86_400.0).contains(&burst),
            "`{raw}` 的 burst 窗口该被夹进 0.01..=86400，实际 {burst}"
        );
        // 生产路径上真正会炸的那一步，连同测试里用的 `+ 1.0` 一起走一遍
        let _ = Duration::from_secs_f64(stale + 1.0);
        let _ = Duration::from_secs_f64(burst);
    }
}

#[test]
fn unknown_key_name_format_is_stable() {
    // 未知键在 process_event 中被过滤、不计数；
    // KeyRelease 清理 pressed 依赖 KeyPress/KeyRelease 生成相同键名，
    // 此测试保证 Unknown(N) 格式契约不因实现调整而漂移
    assert_eq!(normalize_key(&Key::Unknown(173)), "Unknown(173)");
    assert_eq!(normalize_key(&Key::Unknown(0)), "Unknown(0)");
}

/// 小键盘小数点必须与小键盘其它键同一套名字，而不是顶着主 Delete 的名字。
///
/// rdev 码 110（VK_DECIMAL）→ `Key::KpDelete`，原先念成 "Delete"：排行榜把按
/// 小数点的人记成按 Delete，而设备明细那一链对同一次按键叫「数字键盘.」——
/// 同一颗键两条链各说各的。
#[test]
fn the_numpad_decimal_is_not_the_delete_key() {
    assert_eq!(normalize_key(&Key::KpDelete), "数字键盘.");
    assert_ne!(
        normalize_key(&Key::KpDelete),
        normalize_key(&Key::Delete),
        "两把不同的物理键不许共用一个显示名"
    );
    assert_eq!(
        normalize_key(&Key::KpDelete).as_ref(),
        crate::device_stats::classify::vkey_name(0x6E).expect("VK_DECIMAL 有名字"),
        "与设备明细那一链同一套名字（rdev KpDelete = VK_DECIMAL）"
    );
}

/// 显示名相同的两个物理键，长按去重锚点必须分开。
///
/// 按住主 `\`（BackSlash）时敲 ISO 那颗 `\`（IntlBackslash）：共用一个锚点时
/// 第二下被当成长按重复吞掉，抬手又删掉第一颗的锚点 —— 之后那一串自动重复再计一遍。
/// 显示名仍允许合并成一行，被分开的只是去重身份。
#[test]
fn distinct_physical_keys_keep_distinct_press_anchors() {
    use Key::*;
    for (a, b) in [(BackSlash, IntlBackslash), (Delete, KpDelete)] {
        assert_ne!(
            press_anchor(&a),
            press_anchor(&b),
            "{a:?} 与 {b:?} 的去重锚点撞了：一颗按住时另一颗会被当成重复"
        );
    }
    assert_eq!(
        normalize_key(&BackSlash),
        normalize_key(&IntlBackslash),
        "显示名合并是刻意的（榜上同一行）；被分开的只是去重锚点"
    );

    // 行为腿：按住 Delete 时敲小键盘小数点，第二下必须照常计数；
    // 抬小数点也不能把 Delete 的锚点带走。
    let l = InputListener::new(test_config(), new_pause_flag());
    let held = press_anchor(&Delete);
    let tapped = press_anchor(&KpDelete);
    assert!(l.is_new_press(&held));
    assert!(l.is_new_press(&tapped), "另一颗物理键不是长按重复");
    l.pressed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(tapped.as_ref());
    assert!(
        !l.is_new_press(&held),
        "抬小键盘小数点不许把 Delete 的锚点删掉"
    );
}

/// 长按去重：窗口内重复按下不计数，stale 超时后重新计数。
#[test]
fn is_new_press_filters_repeat_until_stale() {
    let l = InputListener::new(test_config(), new_pause_flag());
    assert!(l.is_new_press("A"));
    assert!(!l.is_new_press("A"), "窗口内第二次按下应视为长按重复");

    // 手工把按下时刻拨到 stale 窗口之外（默认 15 秒，避免真实等待）。
    // checked_sub：裸减法低于时钟原点会 panic。
    let stale_secs = l.cfg.stale_secs();
    let aged = Instant::now()
        .checked_sub(Duration::from_secs_f64(stale_secs + 1.0))
        .unwrap_or_else(Instant::now);
    l.pressed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("A".to_string(), aged);
    assert!(l.is_new_press("A"), "stale 超时后应重新计数");
}

/// 安全阀：pressed 集合超过 256 时清理 stale 残留。
#[test]
fn is_new_press_cleans_up_stale_entries_when_large() {
    let l = InputListener::new(test_config(), new_pause_flag());
    {
        let mut pressed = l.pressed.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..250 {
            pressed.insert(format!("Fresh{i}"), Instant::now());
        }
        let stale = Instant::now()
            .checked_sub(Duration::from_secs_f64(l.cfg.stale_secs() + 1.0))
            .unwrap_or_else(Instant::now);
        for i in 0..60 {
            pressed.insert(format!("Aged{i}"), stale);
        }
    }
    // 集合 310 > 256：触发 retain 清理，stale 键被移除后可重新计数
    assert!(l.is_new_press("Aged0"));
    let pressed = l.pressed.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!pressed.contains_key("Aged1"), "stale 残留应被清理");
    assert!(pressed.contains_key("Fresh0"), "未超时按键应保留");
}

/// 滚轮这道闸：窗口内同方向只放行一次；方向切换或窗口过期重新放行。
#[test]
fn is_new_scroll_burst_merges_same_direction_only() {
    let l = InputListener::new(test_config(), new_pause_flag());
    assert!(l.is_new_scroll_burst("上"));
    assert!(!l.is_new_scroll_burst("上"), "窗口内同方向应合并");
    assert!(l.is_new_scroll_burst("下"), "方向切换应立即计数");
    assert!(!l.is_new_scroll_burst("下"));

    // 造一个确实已超出合并窗口的时刻。用 checked_sub 而不是裸减法：
    // Instant 减法低于时钟原点（开机时刻）会 panic，正是生产路径这轮修掉的坑。
    let expired = Instant::now()
        .checked_sub(Duration::from_secs_f64(l.cfg.burst_window() + 1.0))
        .unwrap_or_else(Instant::now);
    *l.scroll.lock().unwrap_or_else(|e| e.into_inner()) = (Some(expired), "上");
    assert!(l.is_new_scroll_burst("上"), "窗口过期后应重新计数");
}

/// 真实手感那一刀：**每格间隔都短于窗口、但一直在滚**，总时长远超窗口时该计多次。
///
/// 上面那条用例证明不了它 —— 它只测"背靠背"和"手工造一个过期时刻"。原实现把
/// 时间戳无条件推到"现在"，于是截止点跟着每一格往后跑，10 格滚了 2.7 个窗口
/// 仍然只放行一次（要停手满一个窗口才可能有第二次）。锚在**上一次计数**之后：
/// 同一轮里前 4 格合并，满了窗口才再计一次。
#[test]
fn scroll_burst_merges_from_the_last_count_not_the_last_event() {
    let l = InputListener::new(test_config(), new_pause_flag());
    let window = Duration::from_secs_f64(l.cfg.burst_window());
    let t0 = Instant::now();

    // 每 0.3 个窗口滚一格，共 10 格（跨 2.7 个窗口），全程没有停手
    let mut counted = 0;
    for i in 0..10u32 {
        if l.is_new_scroll_burst_at("上", t0 + window.mul_f32(0.3 * i as f32)) {
            counted += 1;
        }
    }
    assert_eq!(
        counted, 3,
        "锚在上次计数：0、>窗口、再>窗口 各计一次，其余合并"
    );

    // 反向对照：同一轮里密密麻麻的短间隔滚动（总时长不出一个窗口）仍然只放行一次，
    // 合并本身没被削弱 —— 一次甩动不该变成好几次。
    let l2 = InputListener::new(test_config(), new_pause_flag());
    let mut rapid = 0;
    for i in 0..8u32 {
        if l2.is_new_scroll_burst_at("上", t0 + window.mul_f32(0.1 * i as f32)) {
            rapid += 1;
        }
    }
    assert_eq!(rapid, 1, "0.7 个窗口内的 8 格还是一次动作");
}

/// process_event 过滤分支：修饰键/功能键/未知键/鼠标关闭均不触发回调；
/// ignore_key_repeat 生效时长按重复也不计数。
#[test]
fn process_event_filters_keys_and_respects_mouse_toggle() {
    let _lock = crate::paths::test_app_dir_lock();
    let dir = std::env::temp_dir().join(format!("ff_listener_db_{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok();
    crate::paths::set_app_dir(&dir);
    let db = crate::db::Database::init_readonly();

    let l = InputListener::new(test_config(), new_pause_flag());
    l.cfg.ignore_modifiers.store(true, Ordering::Relaxed);
    l.cfg.ignore_functions.store(true, Ordering::Relaxed);
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    l.add_key_callback(Arc::new(move |_| {
        hits_cb.fetch_add(1, Ordering::Relaxed);
    }));

    let ev = |t: rdev::EventType| rdev::Event {
        event_type: t,
        name: None,
        time: SystemTime::now(),
    };
    l.process_event(&db, &ev(rdev::EventType::KeyPress(Key::ShiftLeft)));
    l.process_event(&db, &ev(rdev::EventType::KeyPress(Key::F5)));
    l.process_event(&db, &ev(rdev::EventType::KeyPress(Key::Unknown(173))));
    assert_eq!(
        hits.load(Ordering::Relaxed),
        0,
        "修饰键/功能键/未知键不应触发回调"
    );

    l.process_event(&db, &ev(rdev::EventType::KeyPress(Key::KeyA)));
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    // ignore_key_repeat 默认开启：窗口内重复按下不计
    l.process_event(&db, &ev(rdev::EventType::KeyPress(Key::KeyA)));
    assert_eq!(hits.load(Ordering::Relaxed), 1, "长按重复不应计数");

    // 鼠标统计关闭：滚轮不触发；重新开启后同方向窗口内合并
    l.cfg.mouse_enabled.store(false, Ordering::Relaxed);
    l.process_event(
        &db,
        &ev(rdev::EventType::Wheel {
            delta_x: 0,
            delta_y: 120,
        }),
    );
    assert_eq!(
        hits.load(Ordering::Relaxed),
        1,
        "mouse_enabled=false 时滚轮不应计数"
    );

    l.cfg.mouse_enabled.store(true, Ordering::Relaxed);
    // delta_y 的语义是 rdev 整除后的**格数**（不是原始 delta）：1 = 一格
    l.process_event(
        &db,
        &ev(rdev::EventType::Wheel {
            delta_x: 0,
            delta_y: 1,
        }),
    );
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    l.process_event(
        &db,
        &ev(rdev::EventType::Wheel {
            delta_x: 0,
            delta_y: 1,
        }),
    );
    assert_eq!(hits.load(Ordering::Relaxed), 2, "窗口内同方向滚轮应合并");
    l.process_event(
        &db,
        &ev(rdev::EventType::Wheel {
            delta_x: 0,
            delta_y: -1,
        }),
    );
    assert_eq!(hits.load(Ordering::Relaxed), 3, "方向切换应计数");

    crate::paths::set_app_dir(crate::paths::test_scratch_app_dir());
    std::fs::remove_dir_all(&dir).ok();
}

/// 多格合并上报（§九·2）：Windows/驱动会把快速滚动**合并进一条消息**
/// （delta_y = 物理格数，rdev 交付的已是整除后的格数）。物理 3 格要计 3 次，
/// 不能只计 1；窗口限速（§九）与亚格丢弃的口径不能被这刀破坏。
#[test]
fn wheel_event_carrying_multiple_notches_counts_each() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("listener_wheel_multi");
    let db = crate::db::Database::init_readonly();
    let l = InputListener::new(test_config(), new_pause_flag());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    l.add_key_callback(Arc::new(move |_| {
        hits_cb.fetch_add(1, Ordering::Relaxed);
    }));
    let ev = |dy: i64| rdev::Event {
        event_type: rdev::EventType::Wheel {
            delta_x: 0,
            delta_y: dy,
        },
        name: None,
        time: SystemTime::now(),
    };

    // 一条消息 3 格：物理 3 格计 3 次
    l.process_event(&db, &ev(3));
    assert_eq!(hits.load(Ordering::Relaxed), 3, "多格消息应按格数计数");

    // 同方向 0.25s 窗口内的下一个事件照旧被合并（限速没被这刀削弱）
    l.process_event(&db, &ev(2));
    assert_eq!(
        hits.load(Ordering::Relaxed),
        3,
        "窗口内同方向事件应照旧合并"
    );

    // 反方向立刻计数（2 格计 2 次）
    l.process_event(&db, &ev(-2));
    assert_eq!(hits.load(Ordering::Relaxed), 5, "方向切换照旧按格计数");

    // 亚格事件（rdev 整除后为 0）：信息已销毁，丢弃且不改变窗口锚
    l.process_event(&db, &ev(0));
    assert_eq!(hits.load(Ordering::Relaxed), 5, "亚格事件不应计数");

    // 上限那条腿：反向 ⇒ 放行一批，但 40 格只按上限计。模块文档里那句"上限 16 格"
    // 说的就是这一条，改常数必须同时改这条断言。
    l.process_event(&db, &ev(40));
    assert_eq!(
        hits.load(Ordering::Relaxed),
        21,
        "一条消息刷 40 格时只能按上限 16 计，否则异常驱动能把排行刷爆"
    );
}

/// 暂停位必须是**共享**的那一份：`set_paused`/`toggle_pause` 翻动的就是设备侧信道
/// 读的同一个 `Arc<AtomicBool>`，两侧同停同起。
///
/// 反着的形态就是那条回归：`InputListener` 自持 `Mutex<bool>` 时，设备线程只拿得到
/// `Arc<DbWriter>`，结构上看不到暂停 → 托盘暂停后继续敲键盘，「今日计数」冻住而
/// 「设备排行」还在涨，看着像"暂停失效"。这里两侧都验（主链路走回调，
/// 设备侧走落库点 `record_device_event` —— rdev/Raw Input 回调在本机注入不了）。
#[test]
fn pause_flag_is_shared_by_listener_and_device_channel() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("listener_pause_shared");
    let db = crate::db::Database::init_readonly();
    let writer =
        crate::db::DbWriter::start(Duration::from_secs(3600)).expect("测试里 DB 写线程必须能启动");

    let paused = new_pause_flag();
    let l = InputListener::new(test_config(), Arc::clone(&paused));
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    l.add_key_callback(Arc::new(move |_| {
        hits_cb.fetch_add(1, Ordering::Relaxed);
    }));
    let ev = |t: rdev::EventType| rdev::Event {
        event_type: t,
        name: None,
        time: SystemTime::now(),
    };
    let device_side = |w: &crate::db::DbWriter| {
        crate::device_stats::record_device_event(
            w,
            &paused,
            r"HID#VID_046D&PID_C52B#7&1",
            "HID 鼠标 · 046D/C52B",
            "mouse",
            Some("鼠标左键"),
            now_ts_secs().unwrap_or(0),
        )
    };

    // 未暂停：两侧都记
    l.process_event(&db, &ev(EventType::KeyPress(Key::KeyA)));
    assert_eq!(hits.load(Ordering::Relaxed), 1, "未暂停时主链路应记录");
    assert!(device_side(&writer), "未暂停时设备侧应记录");
    assert!(writer.has_pending(), "未暂停时设备计数应落到写入器");

    // 暂停（走对外唯一入口）：共享位被翻起来，两侧一起停
    assert!(l.toggle_pause());
    assert!(
        paused.load(Ordering::Relaxed),
        "toggle_pause 改的必须是那份共享 Arc，而不是监听器自己的拷贝"
    );
    l.process_event(&db, &ev(EventType::KeyPress(Key::KeyB)));
    assert_eq!(
        hits.load(Ordering::Relaxed),
        1,
        "暂停后主链路不得记录（换个键名，绕开长按去重）"
    );
    assert!(!device_side(&writer), "暂停后设备侧不得记录");

    // 继续：同一份标志翻回去，两侧一起恢复
    l.set_paused(false);
    assert!(!l.is_paused() && !paused.load(Ordering::Relaxed));
    l.process_event(&db, &ev(EventType::KeyPress(Key::KeyC)));
    assert_eq!(hits.load(Ordering::Relaxed), 2, "恢复后主链路应重新记录");
    assert!(device_side(&writer), "恢复后设备侧应重新记录");

    // 线程退出要在临时目录被删之前（见 stop_and_wait 的注释）
    writer.stop_and_wait();
}

/// 暂停期间被消费掉的去重锚点，不许吃掉恢复后的第一次计数。
///
/// 形状：`is_new_scroll_burst` / `is_new_press` 都调在 `record_event` 的暂停闸**之前**，
/// 所以暂停时滚的那一下、按的那一键已经把锚点吃掉了，只是没落库。旧写法只在
/// "进入暂停"那一沿清锚点 ⇒ 恢复后的同方向滚轮还在 burst 窗口里、那个键还在
/// "已按下"集合里 ⇒ 各少计 1 次（每个方向、每个键，每暂停一次少一次）。
#[test]
fn events_consumed_while_paused_do_not_swallow_the_first_count_after_resume() {
    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("listener_pause_anchor");
    let db = crate::db::Database::init_readonly();
    let paused = new_pause_flag();
    let l = InputListener::new(test_config(), Arc::clone(&paused));
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    l.add_key_callback(Arc::new(move |_| {
        hits_cb.fetch_add(1, Ordering::Relaxed);
    }));
    let ev = |t: rdev::EventType| rdev::Event {
        event_type: t,
        name: None,
        time: SystemTime::now(),
    };

    l.set_paused(true);
    l.process_event(
        &db,
        &ev(EventType::Wheel {
            delta_x: 0,
            delta_y: 1,
        }),
    );
    l.process_event(&db, &ev(EventType::KeyPress(Key::KeyA)));
    assert_eq!(hits.load(Ordering::Relaxed), 0, "暂停期间一条都不该计");

    // 恢复之后：同方向再滚一格、再按一次同一个键 —— 两条都该计
    l.set_paused(false);
    l.process_event(
        &db,
        &ev(EventType::Wheel {
            delta_x: 0,
            delta_y: 1,
        }),
    );
    l.process_event(&db, &ev(EventType::KeyPress(Key::KeyA)));
    assert_eq!(
        hits.load(Ordering::Relaxed),
        2,
        "暂停期间被消费掉的锚点必须在恢复那一沿也清掉，否则这里停在 0 或 1"
    );
}

/// 修饰键的键名必须全部落进「修饰键」分组（`format::classify_key` 是那张尺子）。
///
/// 右 Alt 是这里唯一一个不叫「右X」的修饰键：rdev 把 VK_RMENU(165) 交成
/// `Key::AltGr`，而设备侧与热力板都叫它「右Alt」。分类表原先漏收了这个名字，
/// 于是右 Alt 的每一次按下都被记进「其他」—— 同一个物理键在分组页和悬浮窗里
/// 被说成两件不同的事。
#[test]
fn every_modifier_key_classifies_as_a_modifier() {
    use crate::format::classify_key;
    for key in [
        Key::ShiftLeft,
        Key::ShiftRight,
        Key::ControlLeft,
        Key::ControlRight,
        Key::Alt,
        Key::AltGr,
        Key::MetaLeft,
        Key::MetaRight,
    ] {
        let name = normalize_key(&key);
        assert_eq!(
            classify_key(&name),
            "修饰键",
            "{key:?} 的键名是「{name}」，分类表把它分到了「{}」",
            classify_key(&name)
        );
    }
}

/// rdev 码表漏登记的那个码要补回它本来的身份，且**只**补我们已登记过名字的。
///
/// 现场取证：`rdev-0.5.3/src/windows/keycodes.rs` 的码表里只有 `MetaLeft, 91`，
/// 92(VK_RWIN) 没有臂 ⇒ 走 `_ => Key::Unknown(code)`；而本仓的名字表、分组表与
/// 热力板都登记了「右Win」，设备侧也按 0x5C 在计 —— 主链路却因为它"未知"而丢掉。
#[test]
fn the_rdev_gap_rescue_only_covers_registered_names() {
    assert_eq!(
        key_display_name(rescue_rdev_gap_key(&Key::Unknown(92))),
        "右Win",
        "92 必须补成右Win，否则热力板那一格永远空着"
    );
    assert_eq!(
        rescue_rdev_gap_key(&Key::Unknown(92)),
        &Key::MetaRight,
        "补的是身份本身，不是只换个显示名：修饰键过滤与分组都要按修饰键认"
    );
    // 其余 Unknown 一律照旧丢弃（93 菜单键主链路从没认过名字，补它等于新增功能）
    for code in [1u32, 2, 93, 124, 199, 255] {
        assert_eq!(
            rescue_rdev_gap_key(&Key::Unknown(code)),
            &Key::Unknown(code),
            "Unknown({code}) 不该被这条判据收走"
        );
    }
    // 已经登记过的键不许被动到
    assert_eq!(rescue_rdev_gap_key(&Key::MetaLeft), &Key::MetaLeft);
    assert_eq!(rescue_rdev_gap_key(&Key::Delete), &Key::Delete);

    // 补登之后这条键名在分组那把尺子里也算修饰键（与上面那条用例同一判据，
    // 差别是这里走的是"事件真的以 Unknown 到达"的那条路）
    assert_eq!(
        crate::format::classify_key(&normalize_key(rescue_rdev_gap_key(&Key::Unknown(92)))),
        "修饰键"
    );
}

/// running 必须紧贴 listen 的两侧，退避等待不能冒充正在监听；停止还要能唤醒退避。
///
/// 线程主体已抽到 `run_listener_thread`（与 `start()` 共用 `Life` 那把锁）；这里从
/// 线程主体起扫，同时钉住 `start()`/`stop()` 都在同一条件变量上叫醒。
#[test]
fn the_running_flag_brackets_the_listener_thread() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src
        .find("\n#[cfg(test)]\nmod tests;")
        .expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn run_listener_thread(")
        .expect("run_listener_thread 不见了");
    let body = &prod[at..];
    let flat: String = body
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        flat.contains("running.store(true,") && flat.contains("letresult=listen("),
        "必须先标记钩子已挂上，再进入 listen：退避等待不能冒充正在监听"
    );
    assert!(
        flat.find("running.store(true,").unwrap() < flat.find("letresult=listen(").unwrap(),
        "running 必须在 listen 之前置真"
    );
    assert!(
        flat[flat.find("letresult=listen(").unwrap()..].contains("running.store(false,"),
        "listen 每次返回都要清掉 running"
    );
    assert!(
        flat.contains("Duration::from_secs(5)") && flat.contains("cv.wait_timeout(l,"),
        "自动重启仍要保留 5 秒退避，且要在同一条件变量上被叫醒"
    );
    assert!(
        flat.contains("if!l.alive{"),
        "退避醒来必须在同一把锁里再看 alive，停用/恢复不能停在旧判定上"
    );
    // start() 与线程共用同一把 Life 锁：只唤醒不退出的旧实现已经不在了。
    let start_at = prod
        .find("pub fn start(self: &Arc<Self>")
        .expect("start 不见了");
    let start_end = prod[start_at..]
        .find("/// 停止监听")
        .map(|n| n + start_at)
        .expect("start 到 stop 的边界不见了");
    let start = &prod[start_at..start_end];
    assert!(
        start.contains("start_action(life.alive, life.exited)")
            && start.contains("life.alive = true")
            && start.contains("cv.notify_all()"),
        "start() 必须在 Life 锁里判定并复位/叫醒旧线程"
    );
    let stop_at = prod.find("pub fn stop(&self)").unwrap();
    let stop = &prod[stop_at..prod[stop_at..].find("\n    }").unwrap() + stop_at + 6];
    assert!(
        stop.contains("l.alive = false") && stop.contains("cv.notify_all()"),
        "stop 必须置 alive 并在同一条件变量上唤醒退避等待"
    );
    assert!(
        prod.contains("pub fn is_running(&self) -> bool"),
        "没有对外的存活读数：调用方只能靠猜"
    );
}

/// 接线腿：按下与抬起**两侧**都必须先补登，且补登要排在两道过滤之前。
///
/// 只在按下那侧补登 ⇒ `pressed` 集合里的「右Win」永远没人摘掉，之后每次重复过滤都
/// 把它当成已按住的旧键，症状从"一次都不计"变成"只计第一次"；补登排在未知键丢弃
/// 之后 ⇒ 这条救援根本走不到。
#[test]
fn both_press_and_release_arms_rescue_before_filtering() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    let at = prod
        .find("fn process_event")
        .expect("process_event 找不到了");
    let body = &prod[at..];
    let hits: Vec<usize> = body
        .match_indices("rescue_rdev_gap_key(raw_key)")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        hits.len(),
        2,
        "按下与抬起两侧都要补登（实际只在 {hits:?} 处看到调用）"
    );
    let drop_gate = body
        .find("matches!(key, Key::Unknown(_))")
        .expect("未知键丢弃那道闸不见了");
    assert!(
        hits[0] < drop_gate,
        "补登必须排在未知键丢弃之前（补登在第 {} 字、丢弃在第 {} 字），否则这条救援走不到",
        hits[0],
        drop_gate
    );
    let mod_gate = body.find("is_modifier(key)").expect("修饰键过滤不见了");
    assert!(
        hits[0] < mod_gate,
        "补登必须排在「忽略修饰键」过滤之前，否则左右 Win 的待遇会分叉"
    );
}

/// `start()` 的三种动作：活着就什么都不做；旧线程还没退出就只叫醒；真退出了才 spawn。
///
/// 只按 `alive` 判断的旧写法在“停用后旧线程还在 5 秒退避里”时再 spawn 一条，
/// 而旧线程醒来看到 `alive` 又被置真 ⇒ 两个 rdev 钩子，每次输入被记两遍。
#[test]
fn start_wakes_an_existing_thread_instead_of_spawning_a_second_one() {
    assert_eq!(start_action(false, true), StartAction::Spawn);
    assert_eq!(
        start_action(false, false),
        StartAction::WakeExisting,
        "旧线程还在（退避中或挂在钩子上）时只能叫醒，再 spawn 就是第二个钩子"
    );
    assert_eq!(start_action(true, false), StartAction::AlreadyAlive);
    assert_eq!(start_action(true, true), StartAction::AlreadyAlive);
}
