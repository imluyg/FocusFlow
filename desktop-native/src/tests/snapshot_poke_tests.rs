use super::*;

/// 催醒那两半都要读到：位被按下去 ⇒ 第一片就醒并把位清掉；没人催 ⇒ 睡满并回"没被催"。
///
/// 只测"能醒"那一半的话，把 `swap` 写成 `load`（醒过来但不清位）照样绿 —— 于是下一拍
/// 又白醒一次，而这条判据看不见。
#[test]
fn a_poke_wakes_the_sleep_and_an_unpoked_sleep_runs_its_full_length() {
    let _guard = super::snapshot_rate_tests::POKE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    SNAP_POKE.store(false, std::sync::atomic::Ordering::Relaxed);
    poke_snapshot();
    let t = std::time::Instant::now();
    assert!(sleep_or_poke(4_000), "按过催位却没醒");
    assert!(
        t.elapsed().as_millis() < 1_000,
        "醒了却把整段睡完了：{:?}",
        t.elapsed()
    );
    let t2 = std::time::Instant::now();
    assert!(
        !sleep_or_poke(120),
        "没人催却回来说被催醒了：那一位没清干净"
    );
    assert!(
        t2.elapsed().as_millis() >= 100,
        "没被催也提前醒了：{:?}",
        t2.elapsed()
    );
}

/// 被催醒的那一拍要等满节流才许再查：等得不够就补睡剩下的那一段。
///
/// 方向写反（`since - min_gap`）与不减（永远 0）在这里都会红：前者让刚查完的那一拍
/// 立刻再查一次，后者等于没有节流——打字高峰就变回每键 10 条语句。
#[test]
fn a_poked_tick_waits_out_the_throttle_before_querying_again() {
    assert_eq!(
        poke_backlog_ms(0, POKE_MIN_GAP_MS),
        250,
        "刚查完就该补满这一档"
    );
    assert_eq!(poke_backlog_ms(249, POKE_MIN_GAP_MS), 1);
    assert_eq!(
        poke_backlog_ms(250, POKE_MIN_GAP_MS),
        0,
        "等满了还不许立刻拍"
    );
    assert_eq!(
        poke_backlog_ms(9_000, POKE_MIN_GAP_MS),
        0,
        "等超了不许减成负数"
    );
    assert_eq!(poke_backlog_ms(1_000, 0), 0);
}

/// 催拍真的接在两个"该看的东西变了"的现场，而且唤窗那一下接在**上屏之后**。
///
/// 为什么钉源码而不是造一条验收腿：这条路的观察量是"第一帧新数比上一帧晚多少毫秒"，
/// 无头侧量不到（快照线程不在测试进程里跑），而 GUI 套件要的是屏上形状不是节拍。
/// 顺序那一半是硬的：先催后上屏，线程会醒在"还没人看"那一刻并把那一位花掉，
/// 症状照旧是点开窗口先看见旧数。
#[test]
fn the_poke_is_wired_after_the_show_and_on_the_key_callback() {
    let src = super::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("sleep_or_poke(IDLE_WAKE_MS)"),
        "空转那一段还在整片睡：唤窗催不动它"
    );
    // 2026-11-09 起按拍那一段换成 `wait_for_refresh`：它每一片都查催位，
    // 判据从"睡在哪个函数里"换成"按拍的等待循环真的 swap 催位、且没有整片睡"。
    let wait_at = flat
        .find("fnwait_for_refresh(")
        .expect("按拍等待函数不见了");
    let waits = &flat[wait_at..];
    assert!(
        waits.contains("SNAP_POKE.swap(false,std::sync::atomic::Ordering::Relaxed)"),
        "按拍那一段不再查催位：按键催不动它"
    );
    assert!(
        waits.contains("Duration::from_millis(wait_slice_ms(tier,active_secs))"),
        "按拍那一段整片睡（或不再按空闲档分片）：催位要等睡完才看得见"
    );
    assert!(
        flat.contains("poke_backlog_ms(last_query.elapsed().as_millis()asu64,POKE_MIN_GAP_MS"),
        "被催醒那一拍不再节流（或节流用的是别的钟）"
    );
    // 设置提交分支也有一处 `poke_snapshot();`（改刷新间隔当场催一拍），所以
    // 唤醒那条只能收在 `bring_to_front` 这一身之内比 —— 全文找第一处会撞上它。
    // 隐藏时放掉了渲染目标 ⇒ 唤回必须先画好再显示，否则屏上是一段"有底色没内容"的面板
    // （现量 9 帧 / 约 110 ms，`.scratch/hide_show_first_frame.ps1` 的连拍腿）。
    // 次序在这里是唯一有意义的判据：反过来写照样编译、照样跑绿，症状只在人眼里。
    // ⚠ 必须收在 `bring_to_front` 那一身之内比：`app.draw(hwnd);` 在 `WM_PAINT` 那支也有，
    // 全文 `find` 会先撞上别人，那条顺序断言就变成比两句无关文本的先后 —— 空判据。
    let bf_at = prod
        .find("unsafe fn bring_to_front(hwnd: HWND)")
        .expect("bring_to_front 不见了");
    let bf = &prod[bf_at..bf_at + prod[bf_at..].find("\n}").expect("函数体没收尾")];
    let draw_at = bf
        .find("app.draw(hwnd);")
        .expect("唤回前不再先画一帧：那一步是连拍腿抓出来的");
    let show_at = bf
        .find("ShowWindow(hwnd, SW_SHOW)")
        .expect("唤窗的显示那一步不见了");
    assert!(
        draw_at < show_at,
        "画帧排到显示之后了：打开面板会先闪一块只有底色的表面，再等首帧内容"
    );
    let poke_at = bf
        .find("poke_snapshot();")
        .expect("唤窗之后不再催拍：点开窗口还是先看见旧数");
    assert!(
        show_at < poke_at,
        "催拍排在上屏之前：线程会醒在还没人看那一刻"
    );
    // 针脚要挑**这一处**的调用形状：`refresh_now()` 里也有一句 `let next = data::load(`，
    // 只写前半会先撞上它，那条顺序断言就成了比两句话的先后而不是比这一拍。
    // 时刻要记在查库**之后**（否则那一拍自己的耗时被算进节流参照）。
    // 这里从前比的是两处文本的先后（`loaded < stamped`），2026-10-31 起它抓错了对象：
    // 卡片那一支的 `last_query` 在文件里更靠前，`find` 先撞上它，于是面板那条顺序
    // 变成"面板的查库 vs 卡片的记时刻"——一次假红。改成把**次序钉进相邻**的形状：
    // 两支各自"查完立刻记"，换不得也借得了别的分支才算红。（把 `find` 改成从
    // `loaded` 往后找会让这条永远成立 —— 那是把判据做成空的，不走。）
    assert!(
        flat.contains(
            "letnext=data::load(period_at_load);\
                 last_query=std::time::Instant::now();"
                .replace([' ', '\n', '\r'], "")
                .as_str()
        ),
        "面板那一拍不再「查完就记时刻」：节流没有参照，或时刻被记到查库之前"
    );
    assert!(
        flat.contains("letthin=data::load_card_only();last_query=std::time::Instant::now();"),
        "卡片那一拍不再「查完就记时刻」：被催醒的那一拍会照旧立刻再问一次"
    );

    let csrc = include_str!("../collect.rs").replace("\r\n", "\n");
    let cflat: String = csrc.chars().filter(|c| !c.is_whitespace()).collect();
    // 那两句之间夹着注释，所以比的是先后而不是拼成一串：整串匹配会被注释挡掉（红过一次）。
    let rec = cflat
        .find("record_key_at(Instant::now());")
        .expect("键回调里不再记账");
    let poked = cflat
        .find("crate::poke_snapshot();")
        .expect("键回调不再催这一拍");
    assert!(
        rec < poked,
        "催拍排在记账之前：数字还没进账就催，那一拍量到的是旧数"
    );
    assert_eq!(
        cflat.matches("crate::poke_snapshot();").count(),
        1,
        "collect.rs 里催拍的位置应当只有键回调那一处"
    );
}

/// 空转复用（O-2）的三条接线腿：排在查库之前、只读模式关掉、成功那一拍更新指纹。
///
/// 纯函数 `can_reuse_snapshot` 全绿不代表接线对：把它放到 `data::load` 之后照样能编译、
/// 纯函数照样绿，而每拍照旧跑那 17 条语句（等于 O-2 没做）；`is_started()` 那道闸漏了，
/// 只读模式会把别人刚写进库的数据冻在屏上。
#[test]
fn the_idle_tick_reuses_the_snapshot_before_querying_and_only_when_collecting() {
    let src = include_str!("../app_paint.rs").replace("\r\n", "\n");
    let flat: String = src.chars().filter(|c| !c.is_whitespace()).collect();
    let reuse = flat
        .find("can_reuse_snapshot(last_snap_key,key_now)")
        .expect("复用判断没接上：快照线程每拍照旧全量查库");
    let load = flat
        .find("letnext=data::load(period_at_load);")
        .expect("面板那一拍的查库入口不见了");
    assert!(
        reuse < load,
        "复用判断排在查库之后：每拍照样跑一遍，只是白读了一次"
    );
    assert!(
        flat.contains("ifcollect::is_started()&&data::can_reuse_snapshot("),
        "只读模式没关掉复用：别人写进库的数据会一直显示旧值"
    );
    assert!(
        flat.contains("last_snap_key=Some(key_now);"),
        "成功那一拍没更新指纹：下一拍会把刚查到的这一份又当成\"从没查过\""
    );

    // 复用那一拍跳过的不只是查询，还有非复用路径事后经 WM_REFRESH 做的配置刷新。
    // 暂停/空闲时 data_gen 不变，若复用分支不直接 refresh_config，设置页改的
    // `[listener] *` 会一直停在旧原子快照上，直到下一次按键才生效。
    let reuse_branch = &flat[reuse..load];
    assert!(
        reuse_branch.contains("collect::refresh_config();"),
        "复用分支跳过了 WM_REFRESH 却不直接 refresh_config：[listener]* 改完不生效"
    );
    let msrc = include_str!("../app_misc.rs").replace("\r\n", "\n");
    let mflat: String = msrc.chars().filter(|c| !c.is_whitespace()).collect();
    let refresh_now = mflat
        .find("pub(crate)fnrefresh_now(&mutself){")
        .expect("refresh_now 不见了");
    assert!(
        mflat[refresh_now..refresh_now + 800].contains("collect::refresh_config();"),
        "设置页改 [listener]* 后只重读快照、不刷新 listener 原子配置：界面显示已改、实际仍按旧过滤"
    );
}
