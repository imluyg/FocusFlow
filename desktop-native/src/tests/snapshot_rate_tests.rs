use super::*;

/// 两组测试都按同一个全局催位：并跑时一组会把另一组的位吃掉（或替它睡满），
/// 所以凡是要 poke/wait 两半的用例都先拿这把锁。
pub(super) static POKE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 刷新间隔的取值：正常值原样用；笔误那一支退回默认。放任 0 是"每秒狂转"，
/// 放任天文数字是"数字再也不动"——两种都比按默认值刷新更糟，而且看着像程序坏了。
#[test]
fn the_refresh_interval_clamps_instead_of_freezing_the_ui() {
    assert_eq!(snapshot_sleep_secs(7), 7);
    assert_eq!(snapshot_sleep_secs(1), 1);
    assert_eq!(snapshot_sleep_secs(600), 600);
    assert_eq!(
        snapshot_sleep_secs(0),
        DEFAULT_SNAPSHOT_SECS,
        "写 0 是笔误，不是「每秒都不停」"
    );
    assert_eq!(snapshot_sleep_secs(-3), DEFAULT_SNAPSHOT_SECS);
    assert_eq!(
        snapshot_sleep_secs(999_999),
        DEFAULT_SNAPSHOT_SECS,
        "写天文数字的症状是数字再也不动"
    );
}

/// 分档：短档（今日 / 7 / 15 / 30 天）按基准，长档（1 年 / 总计）按基准 × 3。
///
/// ⚠ 这一条钉的是 `PERIODS` **现有六格**各自落在哪一档；新增一格会走短档那一支而这条
/// 不会红 —— 所以同一条里另钉了格子数，多一颗胶囊时必须回来点一次档。
#[test]
fn the_long_periods_tick_three_times_slower() {
    assert_eq!(
        PERIODS.len(),
        6,
        "周期胶囊多了一格：这条用例里的分档期望要跟着补一行"
    );
    for (period, label) in PERIODS.iter() {
        let long = *period == 0 || *period >= 365;
        let want = if long { 3_000 } else { 1_000 };
        assert_eq!(
            snapshot_tick_ms(1, *period, 0, false),
            want,
            "「{label}」这一档（period={period}）的节拍归错了"
        );
    }
    // 基准仍然是用户写的那一行，倍率是乘在它上面而不是把它吃掉
    assert_eq!(snapshot_tick_ms(2, -1, 0, false), 2_000);
    assert_eq!(snapshot_tick_ms(2, 0, 0, false), 6_000);
    // 笔误那一支：基准退回默认，倍率照乘（"写错一个数"不该变成"再也不刷新"）
    assert_eq!(
        snapshot_tick_ms(snapshot_sleep_secs(0), 0, 0, false),
        DEFAULT_SNAPSHOT_SECS * LONG_PERIOD_TICKS * 1000,
        "写 0 是笔误，退回默认基准再按长档乘"
    );
    assert_eq!(
        snapshot_tick_ms(snapshot_sleep_secs(-3), -1, 0, false),
        DEFAULT_SNAPSHOT_SECS * 1000
    );
}

/// 全局周期药丸只在主页/排行/活跃分析出现；看板有自己的范围药丸，
/// 插件/设置/剪贴板没有周期数据。画出来就是"点了高亮、数字不动"的死控件。
#[test]
fn the_period_pills_only_show_where_they_are_read() {
    for view in [V_BOARD, V_KEYS, V_APPS, V_DEVICES, V_ANALYTICS] {
        assert!(period_pills_visible(view), "view={view} 应当显示周期药丸");
    }
    for view in [V_HANZI, V_CLIPBOARD, V_PLUGINS, V_SETTINGS] {
        assert!(
            !period_pills_visible(view),
            "view={view} 不读全局周期，不该画出可点的药丸"
        );
    }
}

/// 空闲阶梯：2 → 5 → 10 → 15 → 30，每档要待满自己的时长；到 30 就不再涨。
///
/// 边界直接钉成毫秒（2/7/17/32 秒）：改阶梯或者把"待满"改成"按拍数"都要回来看这一条。
#[test]
fn the_idle_ladder_walks_up_to_thirty_seconds() {
    let at = |ms| idle_tier_secs(2, ms);
    assert_eq!(at(0), 2);
    assert_eq!(
        at(1_999),
        2,
        "还没待满第一档就升级 = 阶梯被拍快照的耗时带漂"
    );
    assert_eq!(at(2_000), 5);
    assert_eq!(at(6_999), 5);
    assert_eq!(at(7_000), 10);
    assert_eq!(at(16_999), 10);
    assert_eq!(at(17_000), 15);
    assert_eq!(at(31_999), 15);
    assert_eq!(at(32_000), 30);
    assert_eq!(at(10 * 60_000), 30, "30 秒是上限，不再往上翻");
    // 配置比阶梯还慢时按配置走；阶梯里 ≤ 最快档的几档被顶掉
    assert_eq!(idle_tier_secs(10, 0), 10);
    assert_eq!(idle_tier_secs(10, 10_000), 15);
    assert_eq!(idle_tier_secs(10, 25_000), 30);
    assert_eq!(idle_tier_secs(60, 3_600_000), 60);
    assert_eq!(
        idle_tier_secs(1, 1_000),
        2,
        "最快档 1 秒时 2 秒那一档接在后面"
    );
}

/// 退避之后的节拍：长档倍率照乘，但**退避出来的档**封顶 30 秒；关掉退避与旧行为一致。
#[test]
fn the_backoff_tick_is_capped_and_can_be_switched_off() {
    // 今日档：2 / 5 / 10 / 15 / 30
    assert_eq!(snapshot_tick_ms(2, -1, 0, true), 2_000);
    assert_eq!(snapshot_tick_ms(2, -1, 2_000, true), 5_000);
    assert_eq!(snapshot_tick_ms(2, -1, 7_000, true), 10_000);
    assert_eq!(snapshot_tick_ms(2, -1, 17_000, true), 15_000);
    assert_eq!(snapshot_tick_ms(2, -1, 32_000, true), 30_000);
    // 总计档 ×3 之后再封顶 30 秒
    assert_eq!(snapshot_tick_ms(2, 0, 0, true), 6_000);
    assert_eq!(snapshot_tick_ms(2, 0, 2_000, true), 15_000);
    assert_eq!(snapshot_tick_ms(2, 0, 7_000, true), 30_000);
    assert_eq!(
        snapshot_tick_ms(2, 0, 17_000, true),
        30_000,
        "退避出来的档不许超过 30 秒"
    );
    // 关掉退避：一直按最快档（旧行为），上限也不压它
    assert_eq!(snapshot_tick_ms(2, -1, 3_600_000, false), 2_000);
    assert_eq!(snapshot_tick_ms(2, 0, 3_600_000, false), 6_000);
    assert_eq!(snapshot_tick_ms(15, 0, 3_600_000, false), 45_000);
    // 上限不许把比 30 秒还慢的活跃档"催快"：15 秒最快档 + 总计 ×3 = 45 秒，
    // 退避到 30 秒档时仍应保持 45 秒，而不是反着降成 30 秒。
    assert_eq!(
        snapshot_tick_ms(15, 0, 3_600_000, true),
        45_000,
        "退避不许把用户配置的慢档反着催快"
    );
}

/// 空闲钟：tick 一变就是有新输入（空闲归零）；32 位回绕只当"不等"，不需要做减法。
///
/// 这条守着整个退避的复位腿：少了它，阶梯只会往上爬、永远回不到最快档，
/// 而症状是"用户回来了数字还是每分钟才动一次"。
#[test]
fn an_input_resets_the_idle_clock_and_wrap_is_just_an_inequality() {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let mut w = InputWatch {
        tick: u32::MAX - 1,
        at: t0,
    };
    assert_eq!(
        w.observe(u32::MAX - 1, t0 + Duration::from_secs(5)),
        5_000,
        "同一个 tick 期间，空闲时间应当持续累加"
    );
    assert_eq!(
        w.observe(u32::MAX, t0 + Duration::from_secs(6)),
        0,
        "换了一个 tick 就是刚刚有输入，空闲必须归零"
    );
    assert_eq!(w.observe(u32::MAX, t0 + Duration::from_secs(12)), 6_000);
    assert_eq!(
        w.observe(0, t0 + Duration::from_secs(13)),
        0,
        "32 位 tick 回绕：只比较不等，不做减法"
    );
}

#[test]
fn changing_the_refresh_interval_pokes_the_snapshot_waiter() {
    let _guard = POKE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // O1.1：`finish_edit` 搬到了 `app_edit.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let at = prod
        .find("EditTarget::Setting(idx)")
        .expect("设置编辑分支不见了");
    let end = prod[at..]
        .find("EditTarget::PluginField")
        .map(|n| at + n)
        .unwrap_or(prod.len());
    let branch = &prod[at..end];
    assert!(
        branch.contains("set_now(section, key, &v)"),
        "设置提交入口不见了"
    );
    assert!(
        branch.contains("section == \"gui\" && key == \"active_refresh_interval\"")
            && branch.contains("poke_snapshot();"),
        "改刷新间隔后必须催醒快照线程，不能等旧周期"
    );

    SNAP_POKE.store(false, std::sync::atomic::Ordering::Relaxed);
    poke_snapshot();
    let mut input = InputWatch::new();
    let mut logged_tier = 0;
    assert!(
        wait_for_refresh(
            std::time::Instant::now(),
            600,
            -1,
            false,
            &mut input,
            &mut logged_tier,
        ),
        "催位必须能打断旧的长等待"
    );
}

/// 接线腿：那一拍真的睡在**分档之后**的毫秒上，而且每一片都读键鼠空闲钟。
/// 钉的是调用形态而不是函数名 —— 只数 `snapshot_sleep_secs(` 出现几次的话，
/// "函数写了、循环仍旧按老的秒数睡"这种接法照样能蒙过去。
#[test]
fn the_snapshot_loop_sleeps_on_the_tiered_tick() {
    // O1.1：设置页的分组表已拆到 `settings_page.rs`，扫「不含 ui」夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let key = ["\"", "active_refresh_interval", "\""].concat();
    assert_eq!(
            prod.matches(key.as_str()).count(),
            3,
            "三处：快照线程读值 + 设置页的分组表（后者不读值）+ 设置提交分支的催醒条件；再多就是多了个读者"
        );
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("get_int(\"gui\",\"active_refresh_interval\",DEFAULT_SNAPSHOT_SECSasi64"),
        "快照线程不再读这个键了"
    );
    let tick = ["snapshot_tick_ms", "("].concat();
    assert_eq!(
        prod.matches(tick.as_str()).count(),
        2,
        "一处定义 + 等待函数里一处调用，数量变了说明接线动过"
    );
    // 2026-11-09 起那一拍睡的是"按空闲档重算的小片"：分档出来的毫秒交给
    // `wait_for_refresh`，由它每片看一眼空闲钟与催位。换形状不等于换判据。
    let waits = ["wait_for_refresh", "("].concat();
    assert_eq!(
        prod.matches(waits.as_str()).count(),
        2,
        "一处定义 + 循环里一处调用，数量变了说明阶梯没接上"
    );
    // 2026-12-12：同一口空闲钟现在有两个读者 —— 快照等待循环（阶梯）与 UI 空闲回收
    // 工作集（`maybe_trim_idle_working_set`）。计数收窄到各自函数体：只数全篇的话，
    // 摘掉等待循环那一处仍然会被另一处蒙过去。
    let wait_at = prod
        .find("fn wait_for_refresh(")
        .expect("wait_for_refresh 不见了");
    let wait_body = &prod[wait_at..wait_at + prod[wait_at..].find("\n}").expect("函数体没收尾")];
    assert_eq!(
        wait_body.matches("idle_ms()").count(),
        1,
        "等待循环里没有读键鼠空闲钟：阶梯会永远停在第一档"
    );
    let trim_at = prod
        .find("fn maybe_trim_idle_working_set(")
        .expect("maybe_trim_idle_working_set 不见了：空闲回收没接线");
    let trim_body =
        &prod[trim_at..trim_at + prod[trim_at..].find("\n    }").expect("函数体没收尾")];
    assert_eq!(
        trim_body.matches("idle_ms()").count(),
        1,
        "空闲回收没读同一口键鼠空闲钟：它会在有人用机器时也回收"
    );
    // 2026-12-12（A4）：片长改成按档取（`wait_slice_ms`），"有没有真的睡"这条判据
    // 跟着接线形态走 —— 活跃 50ms、退避到 ≥15 秒的空闲档 250ms。
    let slice_sleep = [
        "Duration::from_millis(",
        "wait_slice_ms(tier, active_secs)",
        ")",
    ]
    .concat();
    assert!(
        prod.contains(slice_sleep.as_str()),
        "等待循环里没有真的睡那一片：催位与空闲钟都没人等"
    );
    let stale = ["Duration::from_secs(", "secs", ")"].concat();
    assert!(
        !prod.contains(stale.as_str()),
        "循环里还留着按秒睡的那一句，说明分档没真的接上"
    );
    let base = ["snapshot_sleep_secs", "("].concat();
    assert_eq!(
        prod.matches(base.as_str()).count(),
        2,
        "一处定义 + 循环里一处调用（等待函数收到的是夹过的秒数）"
    );
}

/// 三个读者都不在 ⇒ 那一拍不查。这条判据写歪的两种症状方向相反、都不好抓：
/// 多认一个"看得见"⇒ 收进托盘还在空转（省不下任何东西）；少认一个 ⇒ 卡片开着却不更新
/// （数字冻住，比慢更糟）。所以五种组合逐个钉。
///
/// 2026-10-31 起它不再回 bool 而是回 `Readers`：卡片一个人挂着时**必须**是 `Card`
/// 而不是 `Panel` —— 判成 `Panel` 的症状是"整批面板查询全天在跑"（现量今日档 10 条
/// 语句，而卡片只要 2 条），反过来判成 `None` 的症状是卡片数字冻住。
#[test]
fn polling_stops_only_when_nobody_is_watching() {
    assert_eq!(
        watching(true, false, false),
        Readers::Panel,
        "主窗口开着就要查整批"
    );
    assert_eq!(
        watching(true, false, true),
        Readers::Panel,
        "窗口与卡片都开着 ⇒ 按最宽的那个读者算"
    );
    assert_eq!(
        watching(false, false, true),
        Readers::Card,
        "主窗口收进托盘、卡片还开着 ⇒ 只查卡片那一问（卡片是直接看的那个）"
    );
    assert_eq!(watching(true, true, false), Readers::None, "最小化＝没人看");
    assert_eq!(
        watching(false, false, false),
        Readers::None,
        "隐藏且卡片关着＝一拍都不查"
    );
}

/// 接线腿：那把判据真的被快照线程用上了，而且**睡完还要再问一次**（睡这一拍的期间
/// 窗口可能又被藏起来，那就该把这批查询省掉）。只在纯函数里算而循环不读 ⇒ 等于没做。
#[test]
fn the_snapshot_loop_asks_whether_anyone_is_watching() {
    // O1.1：快照线程那一拍随 `App::new` 搬到了 `app_paint.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let call = ["watching_now", "("].concat();
    assert_eq!(
        prod.matches(call.as_str()).count(),
        3,
        "一处定义 + 快照循环里两处（睡前、睡完）—— 数量变了说明接线动过"
    );
    // 三档真的各有出口：`Card` 那一支必须把整批 `data::load` 换掉并当场 continue，
    // 少了那次 continue，卡片那一拍查完之后还是会跑整批 —— 数照旧、白加一问。
    let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        flat.contains("ifr==Readers::Card{") && flat.contains("letthin=data::load_card_only();"),
        "卡片单独在看时那一拍不再走薄臂了（`Readers::Card` 分支或那一问不见了）"
    );
    let card_at = flat.find("ifr==Readers::Card{").expect("Card 那一支不见了");
    // 按**字符**截窗口，不按字节：源码里全是中文，写死 `card_at + 900` 会落在
    // 某个汉字的中间字节上，切片直接 panic（改一行中文注释就能触发）。
    let branch: String = flat[card_at..].chars().take(900).collect();
    assert!(
        branch.contains("continue;"),
        "Card 那一支没有当场收尾：整批查询还是会跟着跑"
    );
    // 就地补写那两格：托盘 tooltip 与验收状态行读的就是它们，漏了会念出启动时那份旧数
    assert!(
        branch.contains("g.today=thin.today;")
            && branch.contains("g.today_app_seconds=thin.today_app_seconds;"),
        "只有卡片那一拍不再把今日/时长写回共享快照：托盘与验收读数会停在旧值"
    );
}

/// 接线腿：导入那一支真的在写完库之后重锚了「今日」。
///
/// 摘掉这一句的症状不是红、是屏上一个数字停在导入前的值：写线程那份内存缓存不会
/// 因为库里多了几行就自己动，而回执那句「导入完成：共 N 条」照样说得出口 ——
/// "说了、没改"是这一族最难自查的形状，所以它得被钉在**文本形状**上。
///
/// ⚠ 钉的是调用形态与次序，不是函数名：只数 `reanchor_today_after_external_write`
/// 会出现"注释里提一次就够数"的假绿。这里要的是「导入那一句之后、回执拼出来之前」
/// 有且只有一处带括号的调用 —— 挪到别的按钮上、或漏在某个早退分支后面，都算红。
///
/// **这条自己就假绿过一次，不是我预防到的**：本场把生产里那句调用整块注释掉来验区分性，
/// 判据照样绿 —— 因为它在整份 `prod` 上找字，而那三行注释里那句话与针脚逐字相同。
/// 所以这里先按行剥掉 `//` 之后的部分再数（同 `data.rs` 那批守卫的做法）；
/// 剥完再跑同一次变异才第一次看到它红。
#[test]
fn the_import_branch_reanchors_today_right_after_writing_the_db() {
    // O1.1：导入那一支随 `run_action` 搬到了 `app_actions.rs`，扫「不含 ui」夹具再剥注释。
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod: String = src
        .lines()
        .map(|line| match line.find("//") {
            Some(i) => &line[..i],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let call = ["collect::reanchor_today_after_external_write", "()"].concat();
    assert_eq!(
        prod.matches(call.as_str()).count(),
        1,
        "导入那一支要有且只有一处重锚调用（数量变了说明接线动过；注释里提一句不算调用）"
    );
    let imported_at = prod
        .find("import_legacy_data(&dir)")
        .expect("导入那一支不见了（改名或换了写法，判据的锚要跟着改）");
    let receipt_at = prod
        .find("导入完成")
        .expect("回执那句不见了（它是这条腿的次序右边界）");
    let call_at = prod.find(call.as_str()).expect("重锚调用不见了");
    assert!(
            call_at > imported_at && call_at < receipt_at,
            "重锚必须夹在「导入返回」与「拼回执」之间：导入={imported_at} 重锚={call_at} 回执={receipt_at}"
        );
    assert!(
        prod.contains("今日读数重锚未完成，将自动重试"),
        "重锚失败不能装作成功，回执必须说明会自动补做"
    );
}

/// 卡片那一拍不能只等它自己的每秒定时器：推完数据要**投一条重画消息**。
/// 摘掉这一句的症状是"数字平均慢半秒到一秒"，而它在任何单元测试里都看不出来
/// （缓存照样被写），所以钉的是接线形状：每一处推快照，紧跟一次催画。
#[test]
fn every_snapshot_push_nudges_the_pill_to_repaint() {
    // O1.1：一处推快照随 `App::new` 搬到了 `app_paint.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let push = ["publish_floating(&", "next"].concat();
    let nudge = ["floating::refresh", "("].concat();
    let mut at = 0;
    let mut sites = 0;
    while let Some(i) = prod[at..].find(push.as_str()) {
        sites += 1;
        let from = at + i + push.len();
        // 按字符取窗口：按字节切可能正好落在一个汉字的中间，那会直接 panic。
        let window: String = prod[from..].chars().take(900).collect();
        assert!(
            window.contains(nudge.as_str()),
            "第 {sites} 处推完快照没有催卡片重画：卡片会等到自己那一秒，数字看着就是慢"
        );
        at = from;
    }
    assert_eq!(
        sites, 2,
        "推快照的落点应是「快照线程那一拍」与「refresh_now」两处，数量变了要来看这条"
    );
}
/// 空闲档的睡眠片长：活跃仍 50ms，真的退避到 ≥15 秒才 250ms。
///
/// 「退避出来的档」才变慢：用户自己把最快档配成 30 秒时仍按 50ms 睡 —— 那一档他本来
/// 就在看，别让催醒多等 200ms。
#[test]
fn the_idle_tiers_sleep_in_longer_slices() {
    assert_eq!(wait_slice_ms(2, 2), 50);
    assert_eq!(wait_slice_ms(5, 2), 50);
    assert_eq!(wait_slice_ms(10, 2), 50);
    assert_eq!(wait_slice_ms(15, 2), 250);
    assert_eq!(wait_slice_ms(30, 2), 250);
    assert_eq!(wait_slice_ms(30, 30), 50, "用户配的最快档不是退避档");
    assert_eq!(wait_slice_ms(60, 60), 50);
}
