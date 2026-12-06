use super::*;

/// `focusflow.stats` 那条榜必须走全仓唯一那把排名尺子。
///
/// 手抄 `b.1.cmp(a.1).then_with(|| a.0.cmp(b.0))` 与 `cmp_rank_desc` 今天逐字等价，
/// 但两把尺子改一漏一正是本仓产出最高的缺陷形状；而 core 那条守卫只扫 `queries.rs`，
/// 抓不到这里 —— 抄第二份的下场见 `format.rs` 模块注释里那三次事故。
#[test]
fn the_plugin_stats_board_uses_the_one_comparator() {
    let src = include_str!("mod.rs").replace("\r\n", "\n");
    let prod = &src[..src.find("#[cfg(test)]").expect("测试模块的起点找不到了")];
    // 注释行先摘掉：上面讲"抄了哪一截"的那段注释里就有那个串。
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    // 针要拼出来，否则这条用例自己的字面量会被它正在查的样式数进去。
    let hand = [".cmp(&a.", "1).then_with"].concat();
    let hand2 = [".cmp(a.", "1).then_with"].concat();
    assert!(
        !code.contains(hand.as_str()) && !code.contains(hand2.as_str()),
        "host 里又手写了一遍排名尺子 ⇒ 它与 cmp_rank_desc 分叉时没有任何用例会红"
    );
    assert!(
        code.contains("cmp_rank_desc("),
        "插件榜没接那把唯一尺子，实得: {code}"
    );
}

/// 剪贴板那一格按版本收口：API 3 看得见，API 2 与更早的看不见。
#[test]
fn the_clipboard_table_exists_only_from_api_3() {
    let lua = Lua::new();
    let host = lua.create_table().expect("表");
    host.set("clipboard", lua.create_table().expect("剪贴板表"))
        .expect("放进去");
    assert!(
        !hide_clipboard_api(&host, 3).expect("收口"),
        "API 3 不该被摘"
    );
    assert!(host.contains_key("clipboard").expect("问一下"));
    assert!(hide_clipboard_api(&host, 2).expect("收口"), "API 2 该被摘");
    assert!(!host.contains_key("clipboard").expect("问一下"));
    assert!(
        !hide_clipboard_api(&host, 1).expect("收口"),
        "已经摘掉了，再摘不算一次"
    );
}

/// 权限闸要把 `clipboard` 的两个动词都包上：漏一个就是"没声明的插件照样能读剪贴板"。
#[test]
fn the_guard_wraps_both_clipboard_verbs() {
    let lua = Lua::new();
    let host = lua.create_table().expect("表");
    lua.globals().set("focusflow", &host).expect("挂全局");
    let clip = lua.create_table().expect("剪贴板表");
    clip.set(
        "read_text",
        lua.create_function(|_, ()| Ok((Option::<String>::None, None::<String>)))
            .expect("read"),
    )
    .expect("放 read");
    clip.set(
        "write_text",
        lua.create_function(|_, _t: String| Ok((true, None::<String>)))
            .expect("write"),
    )
    .expect("放 write");
    host.set("clipboard", clip).expect("挂表");

    let gate = Arc::new(crate::plugins::permissions::Gate::new(
        crate::plugins::permissions::GateMode::Free,
        &[],
    ));
    let wrapped =
        install_permission_guard(&lua, &host, gate, &[], &[], &["read", "write"]).expect("装壳");
    assert!(
        wrapped.contains(&"clipboard.read".to_string()),
        "read 那个动词没被包上: {wrapped:?}"
    );
    assert!(
        wrapped.contains(&"clipboard.write".to_string()),
        "write 那个动词没被包上: {wrapped:?}"
    );
    // 免闸这一档要能照常调用（壳只是问一次，不许改变返回形状）。
    let ok: bool = lua
        .load("local ok = focusflow.clipboard.write_text('x') return ok")
        .eval()
        .expect("免闸下该能调");
    assert!(ok);
}

/// 不合法的周期必须在入口被拒绝，不许折成"一天"。
///
/// `queries::is_valid_period` 的注释写着"周期值必须在入口拦截"，而 CLI 之外还有插件
/// 这一道：`stats` 的 match 从前只有 `-1 / 0 / 其余` 三支，`-2` 掉进 `Some(-2)`，
/// `clamp_query_days` 把它抬成 1 ⇒ 面板交回的是一份**看起来干净**的一日数，第四个
/// 返回值（"这次没读全"）还是空串 —— 数字错了却没有一处会响。
///
/// 三条读数都按插件自己看到的样子问（多返回值取第 N 个），不在 Rust 侧复刻一把尺子。
#[test]
fn an_invalid_period_is_refused_instead_of_becoming_one_day() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("host_period");
    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "period_test")
        .expect("注册宿主 API");

    let total: i64 = lua
        .load("local t = focusflow.stats(-2) return t")
        .eval()
        .expect("stats(-2) 要能调动");
    assert_eq!(total, 0, "被拒绝的这一问不许交出任何数字");
    let rows: i64 = lua
        .load("local _, r = focusflow.stats(-2) return #r")
        .eval()
        .expect("stats(-2) 的榜单要能读");
    assert_eq!(rows, 0, "被拒绝的这一问不许交出榜单");
    let gap: String = lua
        .load("local _, _, _, g = focusflow.stats(-2) return g")
        .eval()
        .expect("stats(-2) 的原因要能读");
    assert!(
        gap.contains("不合法的周期") && gap.contains("-2"),
        "拒绝要说清是哪一问（空原因＝把错数字念成完整答案），实得: {gap}"
    );

    // 反向腿：合法那三支不许一起被拒（把守卫写成恒真就红在这儿）。
    for period in ["-1", "0", "30"] {
        let gap: String = lua
            .load(format!(
                "local _, _, _, g = focusflow.stats({period}) return g"
            ))
            .eval()
            .unwrap_or_else(|e| panic!("周期 {period} 调不动: {e}"));
        assert!(
            !gap.contains("不合法的周期"),
            "合法周期 {period} 被当成不合法拒了，实得: {gap}"
        );
    }
}

/// `daily_counts` 的天数是同一道闸：不合法的那一支不许被 `max(1)` 抬成"一天"。
///
/// 上一笔只把 `stats` 的三分 match 设了闸，而这条绑定的写法是 `days.max(1)` ——
/// 它守得住下界（`-5`）与上限（`read_daily_pair` 里还有一道 `clamp_query_days`），
/// 守不住的是"传进来几天就交回几天"：`0`（插件作者从 `stats` 抄来的「总计」写法）、
/// `-5`、`40 000` 都会换回一段**看起来干净**的稠密序列，第二个返回值还是空串。
///
/// 三条腿各自盯一件事：被拒的那几问行数必须为 0（光有原因没坏处不算修好）、
/// 原因要点名收到的是哪个数、合法那支的行数必须**正好等于问的天数**
/// （把守卫写成恒真就红在最后这条，只查"没说不合法"盯不住它）。
#[test]
fn daily_counts_refuses_a_window_it_cannot_honour() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("host_daily_period");
    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "daily_test")
        .expect("注册宿主 API");

    for raw in ["-5", "0", "40000"] {
        let rows: i64 = lua
            .load(format!("local t = focusflow.daily_counts({raw}) return #t"))
            .eval()
            .unwrap_or_else(|e| panic!("daily_counts({raw}) 调不动: {e}"));
        assert_eq!(rows, 0, "daily_counts({raw}) 被拒了这一问不许交出序列");
        let gap: String = lua
            .load(format!(
                "local _, g = focusflow.daily_counts({raw}) return g"
            ))
            .eval()
            .unwrap_or_else(|e| panic!("daily_counts({raw}) 的原因要能读: {e}"));
        assert!(
            gap.contains("不合法的天数") && gap.contains(raw),
            "拒绝要说清收到的是哪个数（空原因＝把一段折出来的序列念成完整答案），实得: {gap}"
        );
    }

    // 反向腿：合法窗口按问的天数交回，一段不多一段不少。
    for (raw, want) in [("1", 1i64), ("3", 3), ("36500", 36500)] {
        let (rows, gap): (i64, String) = lua
            .load(format!(
                "local t, g = focusflow.daily_counts({raw}) return #t, g or ''"
            ))
            .eval()
            .unwrap_or_else(|e| panic!("daily_counts({raw}) 调不动: {e}"));
        assert!(
            !gap.contains("不合法的天数"),
            "合法天数 {raw} 被当成不合法拒了，实得: {gap}"
        );
        assert_eq!(rows, want, "问 {want} 天就该交回 {want} 行，实得 {rows} 行");
    }
}

/// 注册宿主 API 必须**无副作用**：三个附属库都要等到首次调用才建。
///
/// 早前 register_host_api 在注册时就跑 `init_db`（日程还会 spawn 常驻线程），
/// 于是只要启用任意一个插件，番茄钟/日程/记账的库就全被建出来 ——
/// 表现是：插件明明停用了，数据目录里却躺着它的空库。
#[test]
fn registering_host_api_creates_no_aux_databases() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("host_lazy");
    // 并行用例可能已经把番茄钟单例建在它自己的目录里了；这一条要问的是
    // "当前这一份目录里该建什么"，不是"上一个用例留下了什么"。
    reset_pomodoro_for_test();

    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "lazy_test")
        .expect("注册宿主 API");

    for (name, path) in [
        ("pomodoro", crate::pomodoro::db_path()),
        ("scheduler", crate::scheduler::db_path()),
        ("accounting", crate::accounting::db_path()),
    ] {
        assert!(
            !path.exists(),
            "注册 API 不应创建 {name} 库: {}",
            path.display()
        );
    }

    // 调用番茄钟 API 之后，只应有番茄钟库被建出来
    lua.load("return focusflow.pomodoro_state()")
        .eval::<mlua::Table>()
        .expect("调用番茄钟 API");
    assert!(
        crate::pomodoro::db_path().exists(),
        "调用番茄钟 API 后应建库"
    );
    assert!(
        !crate::scheduler::db_path().exists(),
        "日程库必须等日程 API 被调用才建"
    );
    assert!(
        !crate::accounting::db_path().exists(),
        "记账库必须等记账 API 被调用才建"
    );
}

/// 换了数据目录之后，番茄钟库必须在新路径上重新建 schema。
///
/// 这条盯的是两个进程级缓存的合成症状：单例里还坐着上一个目录的 timer、
/// 建库闩又记得"建过了" ⇒ 新目录那份库永远没人建表。并行跑用例时正是这个形状
/// （每条一套临时目录），而症状会红在隔壁那条"调用 API 后应建库"上。
#[test]
fn the_pomodoro_db_follows_a_data_dir_switch() {
    let _lock = crate::paths::test_app_dir_lock();
    {
        let _a = crate::paths::test_app_dir("pomo_dir_a");
        let lua = Lua::new();
        let database = db::Database::init_readonly();
        register_host_api(&lua, crate::config::instance(), database, "pomo_dir_a")
            .expect("注册宿主 API");
        lua.load("return focusflow.pomodoro_state()")
            .eval::<mlua::Table>()
            .expect("调用番茄钟 API");
        assert!(crate::pomodoro::db_path().exists(), "第一份目录要先建出来");
    }
    // 上一份的 Drop 把 app_dir 撤到了哨兵；这里换到第二份。
    let _b = crate::paths::test_app_dir("pomo_dir_b");
    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "pomo_dir_b")
        .expect("注册宿主 API");
    lua.load("return focusflow.pomodoro_state()")
        .eval::<mlua::Table>()
        .expect("调用番茄钟 API");
    assert!(
        crate::pomodoro::db_path().exists(),
        "换了数据目录，当前这一份也要有自己的库（单例还活着不等于库还在）"
    );
    reset_pomodoro_for_test();
}

/// 番茄钟那两条读数要把"没读全"的话交到 Lua 手上，而随包面板也确实接住了那一位。
///
/// 只改 core 不够：宿主从前交回的是 `(count, keys, secs)` 与一张表，面板拿它们直接印
/// 「今日完成 0 个」和一张空的「历史记录（最近 20 条）」——库打不开与"今天真没做过"
/// 在屏上是同一句话。这一条钉两件事：多出来的那一位**是字符串而不是 nil**（面板写的是
/// `gap ~= ""`，nil 时那个判断永不成立，等于白改），以及随包
/// `crates/core/plugins/pomodoro_plugin.lua` 真的读了那两位并念"没读全"。
/// 「库好时它是空串」那条腿住在 `pomodoro.rs` 的用例里——那里的临时目录是真隔离的。
#[test]
fn the_pomodoro_host_api_hands_the_missing_reading_to_the_panel() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("host_pomo_gap");
    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "pomo_gap_test")
        .expect("注册宿主 API");

    for (src, which) in [
        (
            "local _, _, _, g = focusflow.pomodoro_summary() return g",
            "今日汇总",
        ),
        (
            "local _, g = focusflow.pomodoro_sessions(5) return g",
            "历史记录",
        ),
    ] {
        let got: mlua::Result<String> = lua.load(src).eval();
        match got {
            // 「库好时它是空串」那条腿住在 core 的用例里（那里 per-test 目录是真的隔离）。
            // 这一头不能那么断：`ensure_pomodoro_db` 的闩是进程级 OnceCell，
            // 同进程里先跑过的那条用例已经把闩落下、它那份临时目录又被删了
            // ⇒ 这里读不到库是**执行顺序**决定的，不是缺陷（顺序依赖的断言会翻脸）。
            // 这一支只钉两件事：那一位是字符串（不是 nil），以及非空时它得是一句原因。
            Ok(g) => assert!(
                g.is_empty()
                    || g.contains("打不开")
                    || g.contains("读不出来")
                    || g.contains("读不动"),
                "{which} 交回的那一位要么是空串、要么得是一句能给人看的原因，实得: {g}"
            ),
            Err(e) => panic!(
                "{which} 多交回的那一位必须是字符串（拿到 nil 说明宿主没把它交出去，\
                 面板那句 ~= 空串 的判断就永远不成立）: {e}"
            ),
        }
    }

    let panel = include_str!("../../../plugins/pomodoro_plugin.lua").replace("\r\n", "\n");
    assert!(
        panel.contains("summary_gap") && panel.contains("hist_gap") && panel.contains("没读全"),
        "面板没接住宿主多交回的那两位：读不出来时它照样只念 0 与一张空表"
    );
}

/// 番茄钟的同一条链在日程这一头：宿主 `scheduler_tasks` 只回清单 ⇒ 库读不出来时
/// 插件页拿到一张空表，渲染成「他一条任务都没建过」，而那些定时任务其实再也不触发了。
/// 这里钉三件事：多交回的那一位**是字符串而不是 nil**（nil 的话面板那句
/// `gap ~= ""` 永远不成立甚至直接报错）、坏库里它得是一句能给人看的原因、
/// 以及随包的那份面板真的读了它。
#[test]
fn the_scheduler_host_api_hands_the_missing_reading_to_the_panel() {
    let _lock = crate::paths::test_app_dir_lock();
    let _tmp = crate::paths::test_app_dir("host_sched_gap");
    let lua = Lua::new();
    let database = db::Database::init_readonly();
    register_host_api(&lua, crate::config::instance(), database, "sched_gap_test")
        .expect("注册宿主 API");
    // 表要建在**本用例自己的**临时目录里：调度线程那份建表闩可能已经被隔壁用例的
    // 目录落下了（进程级），不补这一步，"健康那一支的原因必须是空串"就成了顺序依赖。
    crate::scheduler::init_db().expect("建表");

    let read = "local t, g = focusflow.scheduler_tasks() return t, g, #t";

    // ① 库好好的：原因必须是空串（永远挂一句「没读全」也是缺陷）
    let (_, gap, n): (mlua::Table, String, usize) = lua
        .load(read)
        .eval()
        .expect("scheduler_tasks 该回（表, 字符串, 行数）");
    assert_eq!(n, 0, "全新库里没有任务");
    assert_eq!(gap, "", "这一轮读全了不许有话，实得: {gap}");

    // ② 库整个打不开：清单还是空的，但那一位必须写成一句能给人看的原因。
    //    用的是"同名目录"而不是 DROP TABLE —— 调度线程会自愈建表，删表这条夹具
    //    撞上一次自愈就永远绿（等于没测）。
    {
        let _: mlua::Result<()> = lua.load("focusflow.scheduler_shutdown()").eval();
        let p = crate::scheduler::db_path();
        // 连接池现在也握着这份文件：不清掉本线程那一份，下面 20 次重试照样删不动
        crate::db::connection::clear_aux_cache();
        // 把文件挪开要让调度线程一次（它每 30 秒开一次库，可能正握在那一瞬）：
        // 不让就是只有连跑才红的随机红。
        let mut moved = false;
        for _ in 0..20 {
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    moved = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    moved = true;
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        assert!(moved, "库文件一直被人握着，夹具摆不出来");
        std::fs::create_dir(&p).unwrap();
        let got: mlua::Result<(mlua::Table, String, usize)> = lua.load(read).eval();
        let (_, gap, n) = match got {
            Ok(v) => v,
            Err(e) => panic!(
                "读不出来时多交回的那一位也必须还是字符串（拿到 nil 说明宿主没把它\
                 交出去，面板那句 ~= 空串 的判断就永远不成立）: {e}"
            ),
        };
        assert_eq!(n, 0, "读不出来时清单是空的，这正是症状的源头");
        assert!(
            gap.contains("没读出来") && gap.contains("库打不开"),
            "要说清是读不出来、败在哪一步，实得: {gap}"
        );
        std::fs::remove_dir(&p).ok();
        let _ = crate::scheduler::init_db();
    }

    // 收尾必须把调度线程的登记还回去：`scheduler_tasks` 每次调用都按 owner 登记，
    // 而那张表是进程级的。留着不还，隔壁那批「owner 数」用例（`a_failed_first_load_
    // does_not_leave_an_orphan_scheduler_owner` 等四条）就在我这份目录删掉之后读到
    // 一个多出来的用户 —— 单跑绿、连跑红。
    let _: mlua::Result<()> = lua.load("focusflow.scheduler_shutdown()").eval();

    // ③ 面板接住它：只改宿主不改面板，屏上念的还是那张空表
    let panel = include_str!("../../../plugins/scheduler_plugin.lua").replace("\r\n", "\n");
    assert!(
        panel.contains("local tasks, gap = focusflow.scheduler_tasks()")
            && panel.contains("这份清单这次没读全：")
            && panel.contains("_not_in_list(tid, gap)"),
        "日程面板没接住宿主多交回的那一位：读不出来时它照样只念一张空表"
    );
}

/// 番茄钟按**主人**归还：不是主人的那个插件出错，不许把别人正在跑的会话拆掉；
/// 是主人就拆，并且登记要一起清掉（否则下次同名出错时第二次"拆"会假报成动过手）。
#[test]
fn the_pomodoro_is_returned_only_to_its_owner() {
    use super::{claim_pomodoro, pomodoro_owner_for_test, shutdown_pomodoro_if_owned_by};
    claim_pomodoro("甲");
    assert_eq!(pomodoro_owner_for_test().as_deref(), Some("甲"));
    assert!(
        !shutdown_pomodoro_if_owned_by("乙"),
        "乙 不是主人，不该动手"
    );
    assert_eq!(
        pomodoro_owner_for_test().as_deref(),
        Some("甲"),
        "乙 出错不能把主人的登记抹掉"
    );
    assert!(shutdown_pomodoro_if_owned_by("甲"), "甲 是自己会话的主人");
    assert_eq!(pomodoro_owner_for_test(), None, "归还后登记要清掉");
    assert!(
        !shutdown_pomodoro_if_owned_by("甲"),
        "没持有归还第二次是无操作，不能假报动过手"
    );
}

/// 把插件那一头的环境搭起来（存储用的是**这个** config，不是进程全局那一份）。
///
/// 配额写在传进来的那份 config.ini 里，所以这条路径能测到"超限那一句在 Lua 侧长什么样"，
/// 而不必依赖哪个用例先初始化了 `config::instance()`。
fn lua_with_store(cfg_path: &std::path::Path, owner: &str) -> Lua {
    let config: &'static FocusFlowConfig = Box::leak(Box::new(
        FocusFlowConfig::load(cfg_path).expect("临时配置应能载入"),
    ));
    let lua = Lua::new();
    register_host_api(&lua, config, db::Database::init_readonly(), owner).expect("注册宿主 API");
    lua
}

/// 值的形状要按插件给的样子回来：数组是数组、对象是对象，嵌套也在。
///
/// 这条盯的是适配器（`lua_to_json` / `json_to_lua`）而不是存储本体：
/// 折叠成"一切都是对象"或"一切都是数组"在这种写法上都能过一遍，
/// 症状却是插件下次读回 `#x == 0`（数组没了）—— 上面存储本体的用例摸不到这一层。
#[test]
fn store_values_come_back_in_the_shape_they_went_in() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("host_store_shapes");
    std::fs::write(tmp.path().join("config.ini"), "[plugins]\n").unwrap();
    let lua = lua_with_store(&tmp.path().join("config.ini"), "shape_lua");
    let got: String = lua
        .load(
            r#"
            focusflow.store.set("s", "文本")
            focusflow.store.set("n", 42)
            focusflow.store.set("f", 1.5)
            focusflow.store.set("b", true)
            focusflow.store.set("arr", { "一", "二", "三" })
            focusflow.store.set("obj", { k = "v", deep = { 1, 2 } })
            local wrote = focusflow.store.flush()
            local parts = {}
            parts[#parts + 1] = tostring(wrote)
            parts[#parts + 1] = tostring(focusflow.store.get("s"))
            parts[#parts + 1] = tostring(#focusflow.store.get("arr"))
            parts[#parts + 1] = tostring(focusflow.store.get("obj").k)
            parts[#parts + 1] = tostring(focusflow.store.get("obj").deep[2])
            parts[#parts + 1] = tostring(focusflow.store.get("f"))
            return table.concat(parts, "|")
            "#,
        )
        .eval()
        .expect("这一段 Lua 跑不通");
    assert_eq!(
        got, "true|文本|3|v|2|1.5",
        "盘上那份与读回来的形状不对（写出结局|字符串|数组长度|对象取值|嵌套|小数）"
    );
    // 盘上那份是 JSON，键名照原样
    let on_disk =
        std::fs::read_to_string(crate::paths::plugin_state_dir("shape_lua").join("state.json"))
            .expect("state.json 该在插件自己的那一格里");
    assert!(
        on_disk.contains("\"arr\":[\"一\",\"二\",\"三\"]"),
        "{on_disk}"
    );
    // 对象键的顺序不写死：serde_json 开了 preserve_order，Lua 表的迭代顺序才是盘上顺序。
    let disk: serde_json::Value = serde_json::from_str(&on_disk).expect("state.json 应是 JSON");
    assert_eq!(disk["obj"]["k"].as_str(), Some("v"), "{on_disk}");
    assert_eq!(disk["obj"]["deep"][1].as_i64(), Some(2), "{on_disk}");
}

/// 被拒的那一次要说清原因，而且什么都没写进去。
///
/// 三样都从 Lua 那一头问：超容量（config 里把上限压到 200 字节）、自引用的表
/// （不打穿栈）、写 nil（要删就该调 delete）。三条都必须是 `false` + 一句原因，
/// 而不是把 `true` 交回去 —— 恒 `Ok` 的那一类缺陷就是在这里被抓出来的。
#[test]
fn a_refused_write_says_why_and_leaves_the_store_untouched() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("host_store_refused");
    std::fs::write(
        tmp.path().join("config.ini"),
        "[plugins]\nstore_max_bytes = 200\n",
    )
    .unwrap();
    let lua = lua_with_store(&tmp.path().join("config.ini"), "refused_lua");
    let got: String = lua
        .load(
            r#"
            local ok1, why1 = focusflow.store.set("big", string.rep("x", 400))
            local self_t = {}
            self_t.me = self_t
            local ok2, why2 = focusflow.store.set("loop", self_t)
            local ok3, why3 = focusflow.store.set("nada", nil)
            local ok4, why4 = focusflow.store.set("fn", function() end)
            local kept = focusflow.store.set("small", "留下")
            local listed = focusflow.store.list()
            local n = 0
            for _ in pairs(listed) do n = n + 1 end
            return table.concat({
                tostring(ok1), why1 or "", tostring(ok2), why2 or "",
                tostring(ok3), why3 or "", tostring(ok4), why4 or "",
                tostring(kept), tostring(n)
            }, "|")
            "#,
        )
        .eval()
        .expect("这一段 Lua 跑不通");
    let cells: Vec<&str> = got.split('|').collect();
    assert_eq!(cells.len(), 10, "读数形状变了: {got}");
    assert_eq!(cells[0], "false", "超容量的那一次没被挡下");
    assert!(cells[1].contains("容量超限"), "要说清是容量: {}", cells[1]);
    assert_eq!(cells[2], "false", "自引用的表把栈打穿了（该按层数拒绝）");
    assert!(cells[3].contains("嵌套"), "要说清是嵌套: {}", cells[3]);
    assert_eq!(cells[4], "false", "写 nil 被当成了成功");
    assert!(cells[5].contains("delete"), "要指路 delete: {}", cells[5]);
    assert_eq!(cells[6], "false", "写函数被当成了成功");
    assert!(
        cells[7].contains("函数"),
        "函数那一问也要说一句: {}",
        cells[7]
    );
    assert_eq!(cells[8], "true", "被拒的那些不该顺手把合法的也拒了");
    assert_eq!(cells[9], "1", "只有那一条写进去了: {got}");
}

/// 「这个键没写过」与「这一份读不出来」在 Lua 侧必须是两个答案。
///
/// 这是本仓修过两轮的那一族（把"读不出来"印成"没有"）：`get` 只回一个 nil 时，
/// 插件面板只能两句都说成"你从没存过东西"。三态各问一次。
#[test]
fn a_missing_key_and_an_unreadable_store_are_two_different_answers() {
    let _lock = crate::paths::test_app_dir_lock();
    let tmp = crate::paths::test_app_dir("host_store_three_states");
    std::fs::write(tmp.path().join("config.ini"), "[plugins]\n").unwrap();
    let cfg = tmp.path().join("config.ini");
    let lua = lua_with_store(&cfg, "three_states");
    let ask = |lua: &Lua, src: &str| -> String {
        lua.load(src).eval::<String>().expect("这一段 Lua 跑不通")
    };
    // 第一态：文件不在 = 读全了而这个键没写过 ⇒ nil + 空原因
    assert_eq!(
        ask(
            &lua,
            "local v, why = focusflow.store.get('从没写过') return tostring(v) .. '|' .. (why or '')"
        ),
        "nil|",
        "没写过的那一问该是 nil 加一句空原因"
    );
    // 第二态：写过 ⇒ 值 + 空原因
    lua.load("focusflow.store.set('有', 1)")
        .eval::<()>()
        .unwrap();
    assert_eq!(
        ask(
            &lua,
            "local v, why = focusflow.store.get('有') return tostring(v) .. '|' .. (why or '')"
        ),
        "1|",
        "写了的那一问该读得到值"
    );
    // 第三态：这一份读不出来 ⇒ nil + 一句原因，而且 list 也要说同一句
    std::fs::write(
        crate::paths::plugin_state_dir("corrupt_lua").join("state.json"),
        "{ 这不是 JSON",
    )
    .unwrap();
    let lua2 = lua_with_store(&cfg, "corrupt_lua");
    let third = ask(
        &lua2,
        "local v, why = focusflow.store.get('k') return tostring(v) .. '|' .. (why or '')",
    );
    assert!(
        third.starts_with("nil|") && third.contains("读不出来"),
        "读不出来必须与「没写过」分开，实得: {third}"
    );
    let listed = ask(
        &lua2,
        "local t, why = focusflow.store.list() return (#t == 0 and '空' or '有货') .. '|' .. (why or '')",
    );
    assert!(
        listed.contains("读不出来"),
        "列全表那一问也得把同一句原因交回来，实得: {listed}"
    );
    // 写的一侧同样不许假装成功
    let wrote = ask(
        &lua2,
        "local ok, why = focusflow.store.set('k', 1) return tostring(ok) .. '|' .. (why or '')",
    );
    assert!(
        wrote.starts_with("false|"),
        "读不出来的那一份不许被悄悄改写: {wrote}"
    );
}
