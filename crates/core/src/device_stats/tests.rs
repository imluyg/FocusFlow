use super::*;

/// 启动结论必须照线程的真话说：三条判决各说各的，谁都不许替谁撒谎。
///
/// 旧写法是 `spawn` 一成功就 `CheckResult::ok("已启动")`，而线程内部四条 API
/// 早退只写日志 ⇒ 自检报告与"设备排行整块空、一条计数不涨"这个现场脱节。
/// `Unanswered` 那一档特意也判 fail：没等到回音**不是**证明起来了的证据。
#[test]
fn the_startup_report_follows_the_thread_handshake() {
    let up = startup_check("设备统计线程", StartupSignal::Confirmed);
    assert!(up.ok && up.detail.contains("已启动"), "{up:?}");

    let refused = startup_check(
        "设备统计线程",
        StartupSignal::Refused("Raw Input 注册失败: 拒绝访问".to_string()),
    );
    assert!(!refused.ok, "线程自己报了失败，结论不能是 ok：{refused:?}");
    assert!(
        refused.detail.contains("Raw Input 注册失败"),
        "原因要原样递到启动报告，否则读报告的人只剩一句\"没起来\": {refused:?}"
    );

    let quiet = startup_check("设备统计线程", StartupSignal::Unanswered);
    assert!(!quiet.ok, "没等到回音不能写成已启动: {quiet:?}");
    assert!(
        quiet.detail.contains("没等到"),
        "这一档要说清是\"没等到\"，与\"确认失败\"是两件事: {quiet:?}"
    );
}

/// 回音通道的三种结局各归哪一档 —— 钉的是"等"那一步，不是判决表。
#[test]
fn the_handshake_maps_channel_outcomes_to_signals() {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ThreadReport::Ready).unwrap();
    assert_eq!(
        wait_for_report(&rx, std::time::Duration::from_millis(500)),
        StartupSignal::Confirmed
    );

    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ThreadReport::Failed("窗口类注册失败".to_string()))
        .unwrap();
    assert_eq!(
        wait_for_report(&rx, std::time::Duration::from_millis(500)),
        StartupSignal::Refused("窗口类注册失败".to_string())
    );

    // 线程退场却什么都没说（发送端被丢弃）与真超时，都归"没等到"
    let (tx, rx) = std::sync::mpsc::channel::<ThreadReport>();
    drop(tx);
    assert_eq!(
        wait_for_report(&rx, std::time::Duration::from_millis(500)),
        StartupSignal::Unanswered
    );
    let (_keep, rx) = std::sync::mpsc::channel::<ThreadReport>();
    assert_eq!(
        wait_for_report(&rx, std::time::Duration::from_millis(30)),
        StartupSignal::Unanswered
    );
}

/// 线程本体的每条早退都必须回音 —— 钉的是接线，不是判决表。
///
/// 为什么要在源码上数：`win::run` 里那段要真建消息窗口、真注册 Raw Input，还会
/// 一路 `GetMessageW` 卡住不放，用例起不了它；而"纯函数绿、调用方没接上"正是
/// 这类缺陷的盲点（`--device-keys` 那一次就是这么漏的）。四条 `return` 对四条
/// `refuse` 数不齐就红 —— 以后再加一条早退而忘了回音，红点会指在这里。
#[test]
fn every_early_exit_in_the_thread_body_reports_back() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let at = src.find("pub fn run(").expect("win::run 不见了");
    let rest = &src[at..];
    let body = &rest[..rest.find("SINK.with").expect("线程本体的锚点不见了")];
    let exits = body.match_indices("return;").count();
    let echoes = body.match_indices("refuse(&report").count();
    assert!(
        exits >= 4,
        "线程本体该有四条早退，现在数到 {exits} 条 —— 说明这一段被改过了，重新对一遍"
    );
    assert_eq!(
        exits, echoes,
        "{exits} 条 return 只配了 {echoes} 条回音 ⇒ 少掉的那条会让启动报告说谎"
    );
    assert_eq!(
        body.match_indices("ThreadReport::Ready").count(),
        1,
        "Ready 只许在 Raw Input 注册成功之后发一次"
    );
}

/// 解析不出实例路径的设备句柄：首个事件要试、六十秒内不许每个事件都试、到点再给一次机会。
///
/// 旧写法是 `None => return`，什么都不记 ⇒ 那个句柄的每个键鼠事件都在 Raw Input 的
/// 消息循环线程上重跑两趟 `GetRawInputDeviceInfoW` + 一次开注册表键，与本模块头
/// "只在每个设备的首个事件执行一次"的承诺正好相反；而那台设备永远不会出现在排行里，
/// 日志里一个字都没有。
#[test]
fn an_unresolvable_device_is_retried_on_a_budget_not_every_event() {
    assert!(
        reg_retry_allowed(None),
        "首个事件必须试一次，否则新设备永远进不了排行"
    );
    assert!(
        !reg_retry_allowed(Some(0)),
        "同一秒内的后续事件不能再跑一遍注册表查询"
    );
    assert!(!reg_retry_allowed(Some(59)));
    assert!(
        reg_retry_allowed(Some(60)),
        "到点要再给一次机会：注册表/即插即用可能只是忙一下"
    );
}

/// 接线守卫：那条早退必须真的走节流并出声（纯函数绿不代表调用方读了它）。
#[test]
fn the_unresolvable_branch_actually_uses_the_budget() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let start = src.find("fn on_input(").expect("Sink::on_input 不见了");
    let end = src[start..]
        .find("fn register_device(")
        .map(|n| n + start)
        .expect("register_device 不见了");
    let body = &src[start..end];
    assert!(
        body.contains("reg_retry_allowed(since)"),
        "解析失败那支又回到每个事件重跑一遍注册表查询"
    );
    // 光出现还不够：预算判断必须挡在 `register_device` 之前。旧写法是"先解析、
    // 再拿结果决定要不要出声"，于是节流只拦住了日志，两趟查询照样每事件一次。
    let budget = body
        .find("reg_retry_allowed(since)")
        .expect("预算判据不见了");
    let probe = body
        .find("register_device(header.hDevice)")
        .expect("设备解析调用不见了");
    assert!(
        budget < probe,
        "节流判断必须在昂贵的设备解析之前，否则每个输入事件都会重跑两趟 Win32 查询"
    );
    assert!(
        body.contains("tracing::warn!"),
        "这台设备不会出现在排行里，至少要说一句它为什么不见"
    );
}

/// 路径前缀剥离：`\\?\` 前缀去掉，无前缀原样返回。
#[test]
fn strip_prefix_variants() {
    assert_eq!(
        strip_device_prefix(r"\\?\HID#VID_046D&PID_C52B"),
        "HID#VID_046D&PID_C52B"
    );
    assert_eq!(strip_device_prefix("HID#X"), "HID#X");
}

/// 显示名组合：FriendlyName + VID/PID；通用英文名中文化；无名回退；无 VID/PID 用短标识。
#[test]
fn display_name_combinations() {
    assert_eq!(
        display_name(
            r"\\?\HID#VID_046D&PID_C52B&MI_00#x",
            Some("HID-compliant mouse")
        ),
        "HID 鼠标 · 046D/C52B"
    );
    assert_eq!(
        display_name(r"\\?\HID#VID_046D&PID_C52B&MI_00#x", None),
        "HID 设备 · 046D/C52B"
    );
    // 蓝牙形态（真机实测路径）
    assert_eq!(
        display_name(
            r"\\?\HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&0107d7_PID&efff_REV&0120_x&Col03#9&20337b89&0&0002#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            Some("HID Keyboard Device")
        ),
        "HID 键盘 · 07D7/EFFF"
    );
    // 无 VID/PID（触控板）：短标识兜底，不裸奔成同一个名字
    assert_eq!(
        display_name(
            r"\\?\HID#MSFT0001&Col01#5&36f79095&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            Some("HID-compliant mouse")
        ),
        "HID 鼠标 · MSFT0001&Col01"
    );
    // 非通用名（厂商名）原样保留
    assert_eq!(
        display_name(r"\\?\HID#VID_046D&PID_C52B#x", Some("USB 接收器")),
        "USB 接收器 · 046D/C52B"
    );
    assert_eq!(
        display_name(
            r"\\?\ACPI#MSFT0001#4&f25ce6e&0",
            Some("Standard PS/2 Keyboard")
        ),
        "PS/2 键盘 · MSFT0001"
    );
}

/// 注册表实例路径转换：`#`→`\`，末尾接口 `#{GUID}` 段剥离。
#[test]
fn registry_instance_path_conversion() {
    assert_eq!(
        registry_instance_path(
            r"\\?\HID#VID_24AE&PID_1464&MI_00#7&1f126e19&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
        ),
        r"HID\VID_24AE&PID_1464&MI_00\7&1f126e19&0&0000"
    );
    // 无接口 GUID 段时原样转换
    assert_eq!(
        registry_instance_path(r"\\?\ACPI#MSFT0001#4&f25ce6e&0"),
        r"ACPI\MSFT0001\4&f25ce6e&0"
    );
}

/// 通用英文设备名中文化；未知名不篡改。
#[test]
fn generic_names_localized() {
    assert_eq!(localize_generic_name("HID-compliant mouse"), "HID 鼠标");
    assert_eq!(localize_generic_name("HID Keyboard Device"), "HID 键盘");
    assert_eq!(localize_generic_name("Standard PS/2 Keyboard"), "PS/2 键盘");
    assert_eq!(localize_generic_name("USB Receiver"), "USB Receiver");
}

/// 键盘分类：按下计、释放不计。
#[test]
fn keyboard_flags_classification() {
    assert!(classify::keyboard_counts(0), "按下（无标志）计");
    assert!(
        classify::keyboard_counts(0x0002 | 0x0004),
        "E0/E1 前缀的按下也计"
    );
    assert!(!classify::keyboard_counts(0x0001), "释放不计");
    assert!(!classify::keyboard_counts(0x0001 | 0x0002), "E0 释放不计");
}

/// 鼠标分类：三类按键按下与滚轮计，移动（无标志）与释放不计。
#[test]
fn mouse_flags_classification() {
    assert!(classify::mouse_counts(0x0001), "左键按下");
    assert!(classify::mouse_counts(0x0004), "右键按下");
    assert!(classify::mouse_counts(0x0010), "中键按下");
    assert!(classify::mouse_counts(0x0400), "滚轮");
}

/// 键名映射：常见键覆盖 + 未识别返回 None（调用方归入「其他按键」）
#[test]
fn key_name_mapping_covers_common_keys() {
    assert_eq!(classify::vkey_name(0x41), Some("A"));
    assert_eq!(classify::vkey_name(0x5A), Some("Z"));
    assert_eq!(classify::vkey_name(0x31), Some("1"));
    assert_eq!(classify::vkey_name(0x20), Some("空格"));
    assert_eq!(classify::vkey_name(0x0D), Some("回车"));
    assert_eq!(classify::vkey_name(0x1B), Some("Esc"));
    assert_eq!(classify::vkey_name(0xA0), Some("左Shift"));
    assert_eq!(classify::vkey_name(0x25), Some("左方向键"));
    assert_eq!(classify::vkey_name(0x70), Some("F1"));
    assert_eq!(classify::vkey_name(0x87), Some("F24"));
    assert_eq!(classify::vkey_name(0x61), Some("数字键盘1"));
    assert_eq!(classify::vkey_name(0xDC), Some("\\"));
    assert_eq!(classify::vkey_name(0xFF), None, "无有效键码");
    assert_eq!(classify::vkey_name(0x07), None, "未覆盖的键");
}

/// 鼠标动作名：三键优先 + 滚轮方向（正=上滑）；抬起事件不记明细
#[test]
fn mouse_action_names() {
    assert_eq!(classify::mouse_action_name(0x0001, 0), Some("鼠标左键"));
    assert_eq!(classify::mouse_action_name(0x0004, 0), Some("鼠标右键"));
    assert_eq!(classify::mouse_action_name(0x0010, 0), Some("鼠标中键"));
    assert_eq!(classify::mouse_action_name(0x0400, 120), Some("滚轮上滑"));
    assert_eq!(classify::mouse_action_name(0x0400, -120), Some("滚轮下滑"));
    assert_eq!(classify::mouse_action_name(0x0002, 0), None, "按键抬起");
    assert_eq!(classify::mouse_action_name(0x0008, 0), None, "移动不记明细");
    assert!(
        classify::mouse_counts(0x0004 | 0x0008),
        "右键按下+释放（一次事件同报两个标志）"
    );
    assert!(!classify::mouse_counts(0), "纯移动不计");
    assert!(!classify::mouse_counts(0x0002), "左键释放不计");
    assert!(!classify::mouse_counts(0x0008), "右键释放不计");
    assert!(!classify::mouse_counts(0x0020), "中键释放不计");
}

/// 暂停必须同样闸住设备侧信道（回归「设备侧只持 `Arc<DbWriter>`、结构上拿不到暂停位」）：
/// 共享位置位时一次都不记、清掉后照常记。判的是真实 `DbWriter` 的待落库增量，
/// 所以「今日计数冻住、设备排行还在涨」这个形态被钉在这里。
///
/// 判定用 `record_device_event` 这个落库点：Raw Input 回调在本机注入不了（没人按键），
/// 而 `Sink::on_input` 落库前唯一经过的就是这个函数。
#[test]
fn device_records_are_gated_by_the_shared_pause_flag() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let _lock = crate::paths::test_app_dir_lock();
    let _dir = crate::paths::test_app_dir("dev_pause_gate");
    let paused = crate::listener::new_pause_flag();
    let ts = crate::listener::now_ts_secs().expect("本机时钟应正常");
    let key = r"HID#VID_046D&PID_C52B#7&1f126e19&0&0000";
    let name = "HID 鼠标 · 046D/C52B";
    // 一次设备输入的等价调用；writer 的 flush 间隔给到一小时，
    // 用例期间不会有后台落库把增量取走（has_pending 才是"这一条记没记"的判据）
    let write =
        |w: &DbWriter| record_device_event(w, &paused, key, name, "mouse", Some("鼠标左键"), ts);

    // 未暂停：次数 + 键名明细两条增量都进了写入器（尚未落库 → has_pending 为真）
    let running = DbWriter::start(Duration::from_secs(3600)).expect("测试里 DB 写线程必须能启动");
    assert!(write(&running), "未暂停时应记录");
    assert!(
        running.has_pending(),
        "未暂停时设备计数必须落到写入器，否则设备排行永远是空的"
    );

    // 暂停：一条都不记。另用一个 writer —— 复用上面那个的话 has_pending 恒为真，
    // 就测不出"这一条到底记没记"。
    let stopped = DbWriter::start(Duration::from_secs(3600)).expect("测试里 DB 写线程必须能启动");
    paused.store(true, Ordering::Relaxed);
    assert!(!write(&stopped), "暂停时应拒绝记录");
    assert!(
        !stopped.has_pending(),
        "暂停后设备侧信道不得再产生增量（这正是原 bug：托盘暂停后「设备排行」继续涨）"
    );

    // 解除暂停：同一份共享位翻回来，设备侧信道立刻跟着恢复
    paused.store(false, Ordering::Relaxed);
    assert!(write(&stopped), "恢复后应重新记录");
    assert!(stopped.has_pending(), "恢复后设备计数应重新落进写入器");

    // 收尾：线程必须在临时目录被删之前退出（见 DbWriter::stop_and_wait 的注释）
    running.stop_and_wait();
    stopped.stop_and_wait();
}

/// 手动冒烟：枚举本机 Raw Input 设备并打印解析出的展示名，
/// 用于在真机上确认「设备排行」里会出现的行（CI 无输入设备，默认不跑）。
/// 运行：`cargo test -p focusflow-core -- --ignored --nocapture smoke_list_local_devices`
#[cfg(windows)]
#[test]
#[ignore = "需要本机真实键鼠设备，手动运行"]
fn smoke_list_local_devices() {
    use windows::Win32::UI::Input::{GetRawInputDeviceList, RAWINPUTDEVICELIST};
    unsafe {
        let mut count: u32 = 0;
        let size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        assert_ne!(
            GetRawInputDeviceList(None, &mut count, size),
            u32::MAX,
            "设备枚举失败"
        );
        assert!(count > 0, "本机应至少有一个 Raw Input 设备");
        let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
        let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, size);
        assert_ne!(got, u32::MAX, "设备列表读取失败");
        println!("本机 Raw Input 设备（type / 实例路径 / 展示名）：");
        for d in list.iter().take(count as usize) {
            let kind = if d.dwType == windows::Win32::UI::Input::RIM_TYPEMOUSE {
                "mouse"
            } else if d.dwType == windows::Win32::UI::Input::RIM_TYPEKEYBOARD {
                "keyboard"
            } else {
                "other"
            };
            let path = win::device_path(d.hDevice).unwrap_or_default();
            let key = strip_device_prefix(&path).to_string();
            let name = display_name(&path, win::registry_device_name(&path).as_deref());
            println!("{kind:9} | {name}\n            {key}");
        }
    }
}

/// 句柄数值会被系统回收复用，拔插与睡眠唤醒各造一批新数值 —— 登记缓存必须有宽限期。
///
/// 旧写法是两张只插不删的 HashMap：长跑（托盘挂着几天）一是把拔插历史全留在账里，
/// 二是被同类型设备复用的旧数值会一直顶着旧设备的名字记数。这里钉的是
/// "命中刷新时刻 / 到点既不给值也真的删掉"。
#[test]
fn an_absent_device_handle_loses_its_cache_entry_after_the_grace() {
    let t0 = Instant::now();
    let later = |secs: u64| t0 + std::time::Duration::from_secs(secs);
    let key = (0x1234isize, "mouse");
    let value = ("k1".to_string(), "HID 鼠标 · 24AE/1464".to_string());
    let mut cache: HandleCache<(String, String)> = HandleCache::new(DEVICE_CACHE_GRACE_SECS);
    cache.record(key, value.clone(), t0);

    // 宽限期内命中：值照给
    assert_eq!(
        cache.see(key, later(DEVICE_CACHE_GRACE_SECS - 1)),
        Some(value.clone()),
        "没到点就把设备丢掉，等于每个事件重跑一遍注册表查询"
    );
    // 命中把时刻刷成了 t0+599，所以 t0+1198 仍然只隔了 599 秒 —— 正在用的设备不许被误伤
    assert_eq!(
        cache.see(key, later(2 * DEVICE_CACHE_GRACE_SECS - 2)),
        Some(value.clone()),
        "一直在发事件的设备不该因为「总时长」过宽限期而掉出排行"
    );
    // 真过了宽限期：不给值，而且要真的从表里删掉（只"不给值"照样是单调涨）。
    // 时刻已刷到 t0+1198，所以到点的那一刻是 t0+1198+600。
    assert_eq!(
        cache.see(key, later(3 * DEVICE_CACHE_GRACE_SECS - 2)),
        None,
        "久没见面的句柄不能再顶着旧设备的登记"
    );
    assert_eq!(cache.items.len(), 0, "过期条目要真的丢掉，不是留着占位");
}

/// 每来一个新句柄就把旧账一起清掉 —— 这条才是"只插不删"那处增长的判据。
#[test]
fn a_new_device_handle_also_sweeps_the_dead_ones() {
    let t0 = Instant::now();
    let mut cache: HandleCache<u32> = HandleCache::new(DEVICE_CACHE_GRACE_SECS);
    // 模拟 200 次拔插：每次都留下一个再也不会出现的句柄数值
    for i in 0..200u32 {
        cache.record((i as isize, "keyboard"), i, t0);
    }
    assert_eq!(cache.items.len(), 200, "都还在宽限期内时不许误伤");
    cache.record(
        (999, "keyboard"),
        999,
        t0 + std::time::Duration::from_secs(DEVICE_CACHE_GRACE_SECS + 1),
    );
    assert_eq!(
        cache.items.len(),
        1,
        "新登记一次就是清理的机会：长跑不许把拔插历史全留着"
    );
}

/// 宽限期算式的边界：`now` 早于 `seen` 时不许下溢 panic，`grace = 0` 是立刻作废。
#[test]
fn the_grace_math_does_not_underflow() {
    let t0 = Instant::now();
    assert!(
        !cache_entry_expired(t0 + std::time::Duration::from_secs(10), t0, 1),
        "拿到的 now 比登记时刻还早时要按 0 秒算，不能让减法 panic"
    );
    assert!(cache_entry_expired(
        t0,
        t0 + std::time::Duration::from_secs(1),
        1
    ));
    assert!(
        cache_entry_expired(t0, t0, 0),
        "宽限期为 0 就是每次都重解析，不许判成「还没到点」"
    );
}

/// 解析不出路径的那张节流账本同理：它也得随宽限期一起瘦，但到点要给下一次机会。
#[test]
fn the_failed_probe_ledger_gives_a_retry_then_forgets_the_dead_handle() {
    let t0 = Instant::now();
    let later = |secs: u64| t0 + std::time::Duration::from_secs(secs);
    let dead = (0x777isize, "mouse");
    let mut probes: HandleCache<()> = HandleCache::new(DEVICE_CACHE_GRACE_SECS);
    probes.record(dead, (), t0);

    assert_eq!(probes.age_secs(dead, later(59)), Some(59));
    assert!(
        !reg_retry_allowed(probes.age_secs(dead, later(59))),
        "60 秒之内不许再跑一遍注册表查询"
    );
    assert!(reg_retry_allowed(probes.age_secs(dead, later(61))));

    // 此后这只句柄再也不出现：宽限期一到，别的登记就把它的账一起清掉
    probes.record(
        (0x888, "keyboard"),
        (),
        later(DEVICE_CACHE_GRACE_SECS + 100),
    );
    assert_eq!(probes.items.len(), 1, "拔走的句柄不留在账里替它记账");
    assert_eq!(probes.age_secs(dead, t0), None);
}

/// 接线守卫：热路径必须真的走带宽限期那张缓存 —— 上面几条纯函数绿不代表调用方读了它。
#[test]
fn on_input_uses_the_expiring_cache_on_both_maps() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let start = src.find("fn on_input(").expect("Sink::on_input 不见了");
    let end = src[start..]
        .find("fn register_device(")
        .map(|n| n + start)
        .expect("register_device 不见了");
    let body = &src[start..end];
    assert!(
        body.contains("self.devices.see(cache_key, now)"),
        "命中那一路又回到只插不删的 get/clone"
    );
    assert!(
        body.contains("self.devices.record(cache_key, e.clone(), now)"),
        "登记那一路没走带清理的写入"
    );
    assert!(
        body.contains("self.failed_probe.age_secs(cache_key, now)"),
        "节流还在读旧的第二张表 ⇒ 那张表一样没人清"
    );
    assert!(
        body.contains("super::is_first_announcement(&mut self.announced, &e.0)"),
        "登记那一路又回到每次 info：宽限期一过同一批设备名一天十来条噪声"
    );
}

/// 同一台设备离开宽限期又回来，日志只留第一次：一天十来条「登记新设备」全是同一批名字。
///
/// 按 **device_key** 记而不按句柄：句柄会被系统回收再发给另一台设备。换一台设备仍然各留
/// 一条 `info` —— 「这台机器有哪些设备」必须能一次读全，降噪不能把设备清单也降没。
#[test]
fn a_reappearing_device_is_announced_once_per_process() {
    let mut seen = HashSet::new();
    assert!(is_first_announcement(
        &mut seen,
        "HID#VID_046D&PID_C52B&MI_00"
    ));
    assert!(
        !is_first_announcement(&mut seen, "HID#VID_046D&PID_C52B&MI_00"),
        "同一台设备再登记一次不该再出 info"
    );
    assert!(
        is_first_announcement(&mut seen, "HID#VID_1532&PID_0094"),
        "第二台设备仍要各留一条"
    );
    assert_eq!(seen.len(), 2, "账本按设备键记，不是按登记次数涨");
}

/// 非 Windows 没有 Raw Input：启动自检必须报「平台不支持（无操作）」而不是失败。
///
/// 旧代码的非 Windows 线程分支只丢弃 tx 就退出，等待方收到断开被归为 Unanswered
/// → 每次启动自检固定多一条「设备统计线程」失败，与「非 Windows 无操作」相矛盾。
#[test]
fn a_platform_without_device_stats_reports_not_applicable_not_failure() {
    let not_applicable = startup_check("设备统计线程", StartupSignal::Unsupported);
    assert!(
        not_applicable.ok,
        "非 Windows 没有设备统计不是失败: {not_applicable:?}"
    );
    assert!(
        not_applicable.detail.contains("非 Windows"),
        "要把原因说清: {not_applicable:?}"
    );

    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ThreadReport::Unsupported).unwrap();
    assert_eq!(
        wait_for_report(&rx, std::time::Duration::from_millis(500)),
        StartupSignal::Unsupported,
        "线程回报 Unsupported 要原样送到判决那一档，不能被当成 Unanswered"
    );
}

/// 接线守卫：非 Windows 分支必须回报 Unsupported，不能只丢下 tx 让自检误报失败。
#[test]
fn the_non_windows_branch_reports_unsupported_instead_of_dropping_the_sender() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let at = src
        .find("pub fn start_device_stats(")
        .expect("start_device_stats 不见了");
    let end = at + src[at..].find("\n}\n").expect("函数体没收尾");
    let body = &src[at..end];
    let branch_at = body
        .find("#[cfg(not(windows))]")
        .expect("非 Windows 分支不见了");
    let branch = &body[branch_at..];
    assert!(
        branch.contains("tx.send(ThreadReport::Unsupported)"),
        "非 Windows 分支必须回报 Unsupported，而不是丢掉 tx 让启动自检误报失败"
    );
}
