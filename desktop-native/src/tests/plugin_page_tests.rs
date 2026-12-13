use super::*;

fn row(stem: &str, builtin: bool) -> PluginRow {
    PluginRow {
        name: stem.to_string(),
        desc: "简介".to_string(),
        version: "1.0".to_string(),
        author: "某人".to_string(),
        stem: stem.to_string(),
        enabled: true,
        loaded: true,
        error: None,
        builtin,
        resident: false,
        api: 1,
        permissions: 0,
        permission_names: Vec::new(),
        grant_note: "已授权".to_string(),
        needs_grant: false,
        slow: false,
        note: None,
        refresh_ms: 0,
        min_app: String::new(),
        store_bytes: None,
        store_error: None,
        health: None,
    }
}

/// 台账那一句话要真进得了这一行，而 `None`（什么都没跑过）不许在屏上留下痕迹。
///
/// core 那边"汇总句拼得出来"是另一条判据；这一条盯的是**页面读了它** —— 少了读者，
/// 落盘的 `health.json` 就是本仓普查点过的那一类"写了没人读"。
#[test]
fn the_row_prints_the_ledger_line_only_when_it_exists() {
    let quiet = row("health_row", false);
    let before = quiet.declaration();
    assert!(
        !before.contains("p95") && !before.contains("还没有记录"),
        "全新的格子不该带耗时那一句，也不该占一格：{before}"
    );

    let mut loud = row("health_row", false);
    loud.health = Some("失败记录 2 条 · 视图重建超预算 2 次（p95 3.0 ms）".to_string());
    let after = loud.declaration();
    assert!(
        after.contains("视图重建超预算 2 次"),
        "页面上没读到台账那一句：{after}"
    );
    assert!(
        after.ends_with("失败记录 2 条 · 视图重建超预算 2 次（p95 3.0 ms）"),
        "台账那一句排在既有那几格之后（配置在前、跑起来怎么样在后）：{after}"
    );
}

/// 「需要授权」那句必须点名**要点同意的到底是哪几项**，而且排在"已启用尚未加载"之前。
///
/// 三条臂：新增权限那一句要看得见新增了什么；更硬的消息（加载失败）仍然排最前；
/// 已授权的插件那一格不许冒出这句（否则每一行都写着要授权，用户就会一路点同意 ——
/// 方案 3.3 写的正是这个下场）。
#[test]
fn a_row_needing_a_grant_names_the_permissions_before_anything_less_actionable() {
    let mut r = row("my_tool", false);
    r.needs_grant = true;
    r.grant_note = "权限变了，需要重新授权（新增了 storage.write）".to_string();
    r.permission_names = vec!["stats.read".to_string(), "storage.write".to_string()];
    let (line, bad) = r.second_line();
    assert!(bad, "需要授权是坏消息，得画 danger");
    assert!(
        line.contains("stats.read") && line.contains("storage.write"),
        "要点同意的哪几项必须看得见: {line}"
    );
    assert!(line.contains("新增"), "新增了哪一项要在句子里: {line}");
    // 更硬的一条消息仍然在前
    r.error = Some("语法错".to_string());
    let (worse, _) = r.second_line();
    assert!(worse.starts_with("加载失败"), "{worse}");
    // 已经授权过的不许插进来
    let ok = row("quiet_tool", false);
    let (quiet, quiet_bad) = ok.second_line();
    assert!(
        !quiet_bad && quiet == "简介",
        "已授权那一档不该自称坏消息: {quiet}"
    );
}

/// 按钮的几何只有一份：画它的这一头与点它的那一头共用同一个函数（命中条件也是同一句）。
#[test]
fn the_grant_button_geometry_is_not_copied() {
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    assert_eq!(
        prod.matches("fn plugin_grant_rect(").count(),
        1,
        "那颗按钮的几何函数应当只有一个定义"
    );
    assert_eq!(
        prod.matches("plugin_grant_rect(").count(),
        3,
        "定义一处 + 画一处 + 命中一处，多出来的一处就是手抄了第二遍坐标"
    );
    assert!(
        prod.contains("grantable && hit(plugin_grant_rect"),
        "命中的条件必须与画它的条件同一句（needs_grant），否则会出现点不动的按钮"
    );
}

/// 「详情」那颗按钮：画它的这一头与点它的那一头共用同一个表达式。
///
/// 与授权那颗同一条纪律 —— 两处各写一遍坐标，症状是屏上有一颗看得见的按钮点不动。
/// 计数固定成 3（定义 + 画 + 命中），多出来的一处就是有人抄了第二份几何。
#[test]
fn the_detail_button_is_drawn_and_hit_from_one_expression() {
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    assert_eq!(
        prod.matches("fn plugin_detail_rect(").count(),
        1,
        "详情那颗按钮的几何函数应当只有一个定义"
    );
    assert_eq!(
        prod.matches("plugin_detail_rect(").count(),
        3,
        "定义一处 + 画一处 + 命中一处，多出来的一处就是手抄了第二遍坐标"
    );
    assert!(
        prod.contains("hit(plugin_detail_rect(row_rect.right, y0), x, y)"),
        "命中读的必须是画它的那一份几何与同一个 y"
    );
}

/// 三颗按钮不许叠在一起：开关 / 授权 / 详情 各占一段，且留出 8px 的缝。
///
/// 叠了也不会 panic —— 症状是"点开关点到了详情"或"授权那颗只有半边点得动"，
/// 这种错在截图上看不出来，所以用一次算术把它钉住。
#[test]
fn the_row_buttons_do_not_overlap() {
    let right = 1000.0;
    let y = 0.0;
    let switch = rect(right - 76.0, y + 9.0, 60.0, 24.0);
    let grant = plugin_grant_rect(right, y);
    let detail = plugin_detail_rect(right, y);
    assert!(
        detail.right <= grant.left - 8.0,
        "详情与授权之间要留一条缝：详情右沿 {} / 授权左沿 {}",
        detail.right,
        grant.left
    );
    assert!(
        grant.right <= switch.left - 8.0,
        "授权与开关之间要留一条缝：授权右沿 {} / 开关左沿 {}",
        grant.right,
        switch.left
    );
}

/// 这一页的纵向次序：四行表格必须整段落在错误历史标题上面。
///
/// 「最后一行压到下一段标题上」只在像素层看得出来，而这一页的字体不裁切 ——
/// 两段叠在一起就是两句字画在同一行上。
#[test]
fn the_hook_table_ends_before_the_error_history_begins() {
    let table_bottom = DETAIL_TABLE_HEAD_Y + 20.0 + 4.0 * DETAIL_ROW_H;
    assert!(
        DETAIL_ERRORS_TITLE_Y >= table_bottom + 6.0,
        "错误历史的标题压在表格最后一行上：表到 {table_bottom}，标题在 {DETAIL_ERRORS_TITLE_Y}"
    );
    const {
        assert!(
            DETAIL_ERRORS_TOP >= DETAIL_ERRORS_TITLE_Y + 18.0,
            "the first error line must start below its heading"
        )
    };
}

/// 顶上那句只报数得清的两样：**已加载**的常驻个数与每格配置上限。
///
/// 反方向也钉住：不许出现"合计占用"那一截 —— mlua 没有每 VM 的分配读数，摊出来的数
/// 会把估算印成测量（方案 ADR-10）。"常驻但这一轮没装上"不算已加载。
#[test]
fn the_heading_reports_resident_count_and_the_cap_but_no_fabricated_total() {
    let mut resident_ok = row("resident_ok", false);
    resident_ok.resident = true;
    resident_ok.loaded = true;
    let mut resident_waiting = row("resident_waiting", false);
    resident_waiting.resident = true;
    resident_waiting.loaded = false;
    let panel_tool = row("panel_tool", false);

    let line = plugin_heading(
        &[resident_ok, resident_waiting, panel_tool],
        16,
        "/x/plugins",
    );
    assert!(line.starts_with("3 个"), "{line}");
    assert!(line.contains("已加载 1 个常驻"), "只数真装上的：{line}");
    assert!(line.contains("每格内存上限 16 MB"), "{line}");
    assert!(line.contains("/x/plugins"), "目录那一截要跟着：{line}");
    assert!(
        !line.contains("合计"),
        "合计占用是摊出来的数，不许印成读数：{line}"
    );
}

/// 安装 / 卸载 / 确认框三处的几何各只有一份：画与命中读同一个表达式。
///
/// 与「详情」「授权」那两颗同一条纪律。确认框那三颗尤其要紧 —— 画错了顺序，
/// 用户点「取消」落到的可能是「卸载并删除设置」。
#[test]
fn the_install_and_uninstall_buttons_have_one_geometry() {
    // 画那一处已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    for (name, head, want) in [
        ("plugin_install_rect", "fn plugin_install_rect(", 4),
        ("detail_uninstall_rect", "fn detail_uninstall_rect(", 4),
        (
            "uninstall_prompt_geometry",
            "fn uninstall_prompt_geometry(",
            3,
        ),
    ] {
        assert_eq!(prod.matches(head).count(), 1, "{name} 应当只有一个定义");
        assert_eq!(
            prod.matches(&format!("{name}(")).count(),
            want,
            "{name}：定义一处 + 画一处 + 命中一处（可点的还多一处光标），\
                 多出来的一处就是手抄了第二遍坐标"
        );
    }
}

/// 确认框那三颗按钮要整颗落在框里，且相互不重叠。
#[test]
fn the_uninstall_prompt_buttons_sit_inside_their_box_and_do_not_overlap() {
    let (b, buttons) = uninstall_prompt_geometry(1200.0, 860.0);
    for (i, btn) in buttons.iter().enumerate() {
        assert!(
            btn.left >= b.left
                && btn.right <= b.right
                && btn.top >= b.top
                && btn.bottom <= b.bottom,
            "第 {i} 颗按钮跑出框外了：{btn:?} / {b:?}"
        );
    }
    for pair in buttons.windows(2) {
        assert!(
            pair[0].right <= pair[1].left,
            "两颗按钮叠在一起了：{:?} / {:?}",
            pair[0],
            pair[1]
        );
    }
}

/// 安装/卸载的回执各说各的结局（更新 vs 新装、保留 vs 删除 vs 没存过）。
#[test]
fn the_install_and_uninstall_lines_name_the_outcome() {
    use focusflow_core::plugins::install::{Installed, StateAfter, Uninstalled};
    let base = Installed {
        stem: "demo".to_string(),
        path: PathBuf::from("/x/demo.zip"),
        replaced: false,
        entries: 2,
        bytes: 256,
        problems: 0,
    };
    let fresh = install_line(Ok(base.clone()));
    assert!(
        fresh.contains("已安装") && fresh.contains("demo") && fresh.contains("2 个文件"),
        "{fresh}"
    );
    assert!(!fresh.contains("问题"), "干净的包不许提示问题：{fresh}");
    let updated = install_line(Ok(Installed {
        replaced: true,
        problems: 3,
        ..base
    }));
    assert!(
        updated.contains("已更新") && updated.contains("3 条问题"),
        "{updated}"
    );
    assert!(install_line(Err("包坏了".into())).contains("安装失败"));

    let gone = |state: StateAfter| Uninstalled {
        stem: "demo".to_string(),
        removed_package: PathBuf::from("/x/demo.zip"),
        state,
    };
    assert!(
        uninstall_line(Ok(gone(StateAfter::Kept(PathBuf::from("/s/demo"))))).contains("设置还在")
    );
    assert!(uninstall_line(Ok(gone(StateAfter::Purged))).contains("都删了"));
    assert!(uninstall_line(Ok(gone(StateAfter::NeverExisted))).contains("没有留下设置"));
    // 第四种结局：包删了、设置没删干净。折成"卸载失败"会让用户以为插件还在。
    let partial = uninstall_line(Ok(gone(StateAfter::PurgeFailed {
        path: PathBuf::from("/s/demo"),
        why: "另一个程序正在使用此文件".to_string(),
    })));
    assert!(
        partial.contains("已卸载") && partial.contains("包已删除"),
        "包确实删掉了，得先说这件事：{partial}"
    );
    assert!(
        partial.contains("设置目录删不干净") && partial.contains("还留在原处"),
        "没删干净的那一半也要说：{partial}"
    );
    // 第五种：问不出来。既不许念成"没留过"，也不许念成"删干净了"。
    let unknown = uninstall_line(Ok(gone(StateAfter::Unreadable {
        path: PathBuf::from("/s/demo"),
        why: "拒绝访问".to_string(),
    })));
    assert!(
        unknown.contains("问不出来") && unknown.contains("包已删除"),
        "包确实删了，设置那一格只该说「问不出来」：{unknown}"
    );
    assert!(
        !unknown.contains("没有留下设置") && !unknown.contains("都删了"),
        "问不出来不是「没有」也不是「删掉了」：{unknown}"
    );
    assert!(uninstall_line(Err("不在".into())).contains("卸载失败"));
}

/// 详情页的「卸载」只在**有安装记录**时出现：那个布尔值必须由安装记录算出来。
#[test]
fn the_uninstall_button_follows_the_install_record() {
    // O1.1：详情页那一支搬到了 `app_plugins.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod
        .find("fn open_plugin_detail(")
        .expect("打开详情那一支不见了");
    let rest = &prod[start..];
    // 下一支方法的起点：拆出的模块里方法都带 `pub(crate)` 前缀，两种写法都要认。
    let end = ["\n    fn ", "\n    pub(crate) fn "]
        .iter()
        .filter_map(|p| rest.find(p))
        .min()
        .expect("详情那一支后面没有别的函数了");
    let body = &rest[..end];
    assert!(
        body.contains("install::meta_for(") && body.contains("install::is_installed("),
        "「有没有包可卸」必须由安装记录算出来，不许按扩展名或猜"
    );
}

/// 三张页的先后：视图 > 详情 > 清单；详情那一格不在清单里就退回清单。
///
/// 最后一条不是防御性代码：文件被删/改名之后清单会重扫，而 `plugin_detail_open`
/// 还停在那个 stem 上 —— 不退回清单，屏上就是一张退不出去的页（「返回」只画在详情
/// 那一张上，而清单已经找不到那一格，点哪儿都不动）。
#[test]
fn the_fourth_tab_picks_the_view_then_the_detail_then_the_list() {
    let rows = vec![row("alpha", false), row("beta", true)];
    let view = focusflow_core::ui_model::PluginView {
        title: String::new(),
        widgets: Vec::new(),
    };
    match plugin_page_of(Some(("alpha", &view)), Some("beta"), &rows) {
        PluginPage::View(name, _) => assert_eq!(name, "alpha", "视图压过详情"),
        other => panic!("应当画视图，实得 {other:?}"),
    }
    match plugin_page_of(None, Some("beta"), &rows) {
        PluginPage::Detail(r) => assert_eq!(r.stem, "beta"),
        other => panic!("应当画详情，实得 {other:?}"),
    }
    assert!(
        matches!(plugin_page_of(None, Some("gone"), &rows), PluginPage::List),
        "那一格已经从清单里消失了，就画清单（详情页的「返回」没有落点）"
    );
    assert!(matches!(
        plugin_page_of(None, None, &rows),
        PluginPage::List
    ));
}

/// 详情页**不加载插件**：它读的是台账与清单。
///
/// 这一条决定了"停用的、装不起来的格子也能点进详情"。哪天有人顺手在打开那一支里
/// 加一句 `ensure_loaded`，这里会先红 —— 而不是等用户发现"点一下详情把一个插件装活了"。
#[test]
fn opening_the_detail_page_does_not_load_the_plugin() {
    // O1.1：详情页那一支搬到了 `app_plugins.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod
        .find("fn open_plugin_detail(")
        .expect("打开详情那一支不见了");
    let rest = &prod[start..];
    // 下一支方法的起点：拆出的模块里方法都带 `pub(crate)` 前缀，两种写法都要认。
    let end = ["\n    fn ", "\n    pub(crate) fn "]
        .iter()
        .filter_map(|p| rest.find(p))
        .min()
        .expect("详情那一支后面没有别的函数了");
    let body = &rest[..end];
    for forbidden in ["ensure_loaded", "refresh_view", "pump_timers"] {
        assert!(
            !body.contains(forbidden),
            "打开详情不许碰 VM（含 {forbidden}）：这一页对停用/加载失败的格子也要成立"
        );
    }
}

/// 慢熔断那一档要在页面那一格说出来，而没进熔断的不许标。
///
/// 两条臂：`row()` 那个夹具默认是"没被降频"的，所以第一句钉的是"不许乱标"；
/// 第二句钉的是"降了频要看得见" —— 少任何一句，另一边的缺陷都能悄悄活着。
#[test]
fn a_throttled_panel_says_so_in_the_declaration_cell() {
    let plain = row("quiet_tool", false);
    assert!(
        !plain.declaration().contains("较慢"),
        "没进熔断的不许标: {:?}",
        plain.declaration()
    );
    let mut slow = row("slow_tool", false);
    slow.slow = true;
    assert!(
        slow.declaration().contains("该插件较慢"),
        "降频之后页面上要看得见: {:?}",
        slow.declaration()
    );
}

/// 刷新节奏这一条链两头都在生产里：判断住在 core，那一拍只问一次、跑完只记一次。
///
/// 与看板页 `should_refresh`、热重载那条链同一把尺子：规则写在 UI 里就没人问得到，
/// 而"写死 1 秒"那种回退不会让任何一条用例红 —— 除非这里钉住它。
#[test]
fn the_refresh_cadence_chain_has_both_ends_in_production() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prod.contains("pm.view_due(&name, std::time::Instant::now())"),
        "那一拍不再问 core 的节奏 ⇒ 「缺省 0 = 只在动作后刷」这条声明又变成装饰"
    );
    assert!(
        prod.contains("pm.note_view_refreshed("),
        "跑完不记耗时 ⇒ 慢熔断永远攒不出样本，「该插件较慢」那句就没人能触发"
    );
    assert!(
        !prod.contains("last_pv_refresh"),
        "写死一秒的那份旧时钟还挂在生产里：节奏判断又回到 UI 这一头了"
    );
}

/// 定时器这一条链两头都在生产里：core 那侧排得进程序，GUI 那一拍真的去取。
///
/// 少了投递那一行，症状是"插件排了定时器、页面什么都不说、也永远不跑" —— 与热重载
/// 那条链同形（检测线程整晚在扫而没人处理），所以照同一把尺子钉。
#[test]
fn the_timer_chain_has_both_ends_in_production() {
    // 生产码要从 prod_src() 取：这段用例原先驻在 main.rs 内部，include_str!("main.rs") 读到的
    // 是含本用例自身的整份文件，断言里的字面量把判据自己喂饱了（恒真）。测试段搬出 main.rs
    // 之后这条才露出来：方法在 app_plugins.rs、调用点在 ui/wndproc.rs。
    let code = crate::src_scan_util::prod_src();
    assert!(
        code.contains("fn pump_plugin_timers(&mut self)"),
        "投递那一步没写成方法"
    );
    let at = code
        .find("WM_TIMER if w.0 == TIMER_EVENTS")
        .expect("100ms 那一拍的起点找不到了");
    // 按**字符**取窗口：按字节切会在中文注释的多字节边界上 panic（本条用例第一版就是这么红的）
    let window: String = code[at..].chars().take(4_000).collect();
    // 注释掉的调用不算接线：留着 `// app.pump_plugin_timers();` 也过，等于给"改回不投递"
    // 留了一条无声的路（同一族缺陷在 manager 那道闸上被抓过一次）
    let prod: String = window
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prod.contains("app.pump_plugin_timers();"),
        "那一拍里没有真的调用（被注释掉与从来没写都算没接上）= 排程永远没人跑"
    );
}

/// 「故意没加载」那句排在"已启用，尚未加载"之后，且不许画成坏消息。
///
/// 顺序错的症状是页面上每一行 `panel` 档的插件都长得像出过错：那句"面板打开时才加载"
/// 本来是解释，跟着 danger 色就变成指控。两边都钉，反向那条也一起：真失败时不许被说明盖掉。
#[test]
fn a_deliberately_unloaded_row_explains_itself_without_becoming_an_error() {
    let mut r = row("paneled_tool", false);
    r.loaded = false;
    r.note = Some("面板打开时才加载".to_string());
    let (line, bad) = r.second_line();
    assert!(line.contains("面板打开时才加载"), "{line}");
    assert!(!bad, "设计如此的没加载不许画成 danger 色");
    assert!(
        !line.contains("已启用，尚未加载"),
        "同一格不许同时说两句话: {line}"
    );
    r.error = Some("顶层就炸".to_string());
    let (worse, worse_bad) = r.second_line();
    assert!(
        worse.starts_with("加载失败") && worse_bad && !worse.contains("面板打开"),
        "真失败的原因不许被那句解释盖住: {worse}"
    );
}

/// 面板装卸这一条链两头都在生产里：打开那一格会装，关掉那一拍会卸。
///
/// 少任何一头，`PLUGIN_LIFECYCLE` 就只是页面上那个「面板 / 常驻」标签：
/// 只装不卸是一份 VM 永远不回来，只卸不装是点开一张空卡。
#[test]
fn the_panel_lifecycle_chain_has_both_ends_in_production() {
    let prod: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prod.contains("pm.ensure_loaded(name)"),
        "打开面板不再装那一格 ⇒ `panel` 档永远打不开（清单上还会写着「面板打开时才加载」）"
    );
    assert_eq!(
        prod.matches("pm.release_panel_of(&was)").count(),
        1,
        "卸那一格只该有一个调用点：多个出口各写一遍，迟早有一处漏掉"
    );
    // 同一拍还要给插件收尾：`always` 档不卸 VM，Lua 里的提示/草稿只在
    // `__panel_closed` 这一下清。原先只有测试手动发它，生产侧从没发过。
    assert_eq!(
        prod.matches("pm.notify_panel_closed(&was)").count(),
        1,
        "关掉/切走面板时必须给插件一次收尾，否则上次的提示会挂到重开之后"
    );
    let notify = prod
        .find("pm.notify_panel_closed(&was)")
        .expect("上面刚断言过它在");
    let release = prod
        .find("pm.release_panel_of(&was)")
        .expect("上面刚断言过它在");
    assert!(notify < release, "先通知插件收尾，再决定卸不卸那一格");
    assert!(
        prod.contains("plugin_panel_was: None"),
        "上一拍开着哪一页没被记住 ⇒ 关掉与切换的那个转变认不出来"
    );
}

/// 两栏分组的格子表：表头在前、行在后，`Row` 里的下标仍是 `rows` 的行号。
///
/// 这条钉三件事，都是"分组"这一步才会出现的形状：
/// ① 顺序 = 内置栏在前（与 core 交出清单的那一序同一含义，同名的以随包那份为准）；
/// ② 行号不重编（命中与开关都按它走，重编了就是"点开关关到隔壁那个插件"）；
/// ③ 空栏不画表头（只有一栏有东西时，屏上不该出现一句孤零零的「扩展插件」）。
#[test]
fn the_two_columns_carry_headers_and_keep_the_row_numbers() {
    let mut rows = vec![row("pomodoro_plugin", true), row("stats_overview", true)];
    rows.push(row("my_tool", false));
    let slots = plugin_slots(&rows, &[]);
    assert_eq!(
        slots,
        vec![
            PluginSlot::Header("内置模块"),
            PluginSlot::Row(0),
            PluginSlot::Row(1),
            PluginSlot::Header("扩展插件"),
            PluginSlot::Row(2),
        ],
        "两栏的格子表长这样，行号必须还是原表的下标"
    );

    // 只有内置那一栏有东西 ⇒ 不画第二句表头
    let only_builtin = plugin_slots(&rows[..2], &[]);
    assert_eq!(
        only_builtin
            .iter()
            .filter(|s| matches!(s, PluginSlot::Header(_)))
            .count(),
        1,
        "空的那一栏不该有表头: {only_builtin:?}"
    );
    // 只有用户装的 ⇒ 也不画「内置模块」
    let only_user = plugin_slots(&rows[2..], &[]);
    assert_eq!(
        only_user[0],
        PluginSlot::Header("扩展插件"),
        "{only_user:?}"
    );
    assert!(
        plugin_slots(&[], &[]).is_empty(),
        "一份插件都没有 ⇒ 一格都不该画"
    );
}

/// 三个消费点必须读同一份格子表（画 / 悬停命中 / 点击命中 / 滚轮上限）。
///
/// 这条是本仓那条老教训的形状版：分组这件事一改，"一屏能装几行"就跟着变，
/// 任何一处还按 `rows.len()` 数 ⇒ 屏上画的是这一行、点下去命中的是那一行。
/// 判据数的是**调用形态**（`plugin_slots(` 出现的次数与那一句滚轮上限的写法），
/// 只查函数名在不在会被注释顶班。
#[test]
fn every_plugin_page_consumer_reads_the_same_slot_table() {
    // 画这一页已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let uses = code.matches("plugin_slots(").count();
    assert!(
        uses >= 5,
        "格子表的读者从 5 处（定义 1 + 画 1 + 悬停 1 + 点击 1 + 滚轮 1）掉到 {uses} 处了"
    );
    assert!(
        code.contains("V_PLUGINS => plugin_slots(&app.plugin_rows, &app.panel_entries).len()"),
        "滚轮上限不再按格子数了 ⇒ 到底那一屏还能不能再滚取决于表头被不算一行"
    );
    assert!(
        code.matches("let slots = plugin_slots(&self.plugin_rows, &self.panel_entries);")
            .count()
            >= 2,
        "两处命中（悬停与点击）不再读同一份表了 ⇒ 亮的是一行、点的是另一行"
    );
    assert!(
        code.contains("let slots = plugin_slots(rows, pages);"),
        "画这一页时读的不是这份表"
    );
    // 反向腿：旧的那把尺子不许还留在插件页的任何一个消费点上
    assert!(
        !code.contains("let count = self.plugin_rows.len();"),
        "命中那一头还在按行数（不算表头）夹滚动 ⇒ 最后两行会被表头挤掉"
    );
}

/// 一行"亮起来"的区域必须与"点得到"的区域是同一个：悬停从前只判 `y`，
/// 指针落在卡片左右 16px 的边距里也会亮起那一行（而点下去什么都不发生）。
#[test]
fn the_hover_band_is_the_same_rect_as_the_click_band() {
    let w = 960.0;
    let row_h = 46.0;
    let r = plugin_row_rect(w, 300.0, row_h);
    assert_eq!((r.left, r.right), (32.0, w - 32.0));
    assert!(hit(r, 100.0, 310.0), "行中间要命中");
    assert!(!hit(r, 20.0, 310.0), "左边距里不该亮（点也点不到）");
    assert!(!hit(r, w - 20.0, 310.0), "右边距里不该亮（点也点不到）");
    assert!(!hit(r, 100.0, 300.0 + row_h - 3.0), "行间空档不归这一行");

    // 画 / 悬停 / 点击三处读同一个函数，不是各写一套坐标。
    // 画这一页已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    for needle in [
        "let r = plugin_row_rect(w, y, row_h);",
        "let row_rect = plugin_row_rect(w, y0, row_h);",
        "if hit(plugin_row_rect(w, y0, row_h), x, y) {",
    ] {
        assert!(
            prod.contains(needle),
            "画/悬停/点击又各写一套行矩形：缺 {needle}"
        );
    }
}

/// 声明那一格只说**与缺省不同**的东西，随包那五个一字未改的脚本不该有字。
#[test]
fn the_declaration_cell_only_shows_what_differs_from_the_defaults() {
    let quiet = row("stats_overview", true);
    assert_eq!(
        quiet.declaration(),
        "",
        "全是缺省值时这一格该是空的: {quiet:?}"
    );

    let mut loud = row("my_tool", false);
    loud.resident = true;
    loud.api = 2;
    loud.permissions = 3;
    loud.refresh_ms = 1500;
    loud.min_app = "1.6.0".to_string();
    loud.store_bytes = Some(4096);
    let text = loud.declaration();
    for want in [
        "常驻",
        "API 2",
        "权限 3 项",
        "1500ms 自刷",
        "需 1.6.0",
        "占用 4 KB",
    ] {
        assert!(text.contains(want), "声明里少了「{want}」: {text}");
    }
    // 占用小于 1 KB 时说字节，不显示"0 KB"（那是"没有"的读法）
    let mut tiny = row("tiny", false);
    tiny.store_bytes = Some(512);
    assert!(
        tiny.declaration().contains("占用 512 B"),
        "{:?}",
        tiny.declaration()
    );
    let mut none_yet = row("fresh", false);
    none_yet.store_bytes = Some(0);
    assert_eq!(none_yet.declaration(), "", "还没写过东西不该报一个 0");
}

/// 第二格那句话的四条臂，各自要有各自的话。
///
/// `store_error` 这一条最容易被漏：写盘失败发生在去抖之后的另一个线程上，
/// 屏上不说，用户就只能等重启那天才发现那一份没落盘。
#[test]
fn the_second_line_names_whichever_thing_actually_went_wrong() {
    let mut r = row("t", false);
    assert_eq!(
        r.second_line(),
        ("简介".to_string(), false),
        "正常就报那个插件是什么"
    );

    r.enabled = true;
    r.loaded = false;
    let (text, bad) = r.second_line();
    assert!(text.contains("已启用，尚未加载") && !bad, "{text}");

    r.store_error = Some("写盘失败（X）：os error 5".to_string());
    let (text, bad) = r.second_line();
    assert!(
        text.contains("存储写不进去") && text.contains("os error 5"),
        "{text}"
    );
    assert!(bad, "存储没落盘是一句坏消息，不该画成灰色");

    r.error = Some("attempt to call a nil value".to_string());
    let (text, bad) = r.second_line();
    assert!(
        text.starts_with("加载失败：") && bad,
        "加载失败比存储失败更要紧，两样都在时先说前者: {text}"
    );
    assert!(
        !text.contains("存储写不进去"),
        "一句话里不该同时挤进两件事: {text}"
    );
}

/// 接线腿：`plugin_store::flush_all` 必须真被两个读者用到，而且顺序对。
///
/// 摘掉退出前那一次 ⇒ 最后 300ms 的改动停在内存里，而随后那次退出备份收走的是盘上
/// 旧的一份（症状是"刚存的一条没了"）；摘掉进插件页那一次 ⇒ 这一页的"占用"与
/// "存储写不进去"说的都是上一次的值。判据数的是调用形态与先后，
/// 只查函数名在不在会被注释与文档顶班。
#[test]
fn the_pending_store_writes_are_asked_before_the_page_and_before_exit() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("plugin_store::flush_all").count(),
        2,
        "两个读者（退出前 / 进插件页）少了一个 —— 去抖那一头从此没人问了"
    );
    let at = code
        .find("fn quit_app(hwnd: HWND)")
        .expect("quit_app 不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let rest = &code[at..];
    let body = &rest[..rest.find("\n}").expect("quit_app 的函数体切不出来")];
    let asked = body.find("plugin_store::flush_all");
    assert!(
        asked.is_some(),
        "退出前不再问一次插件存储的结局 ⇒ 最后那 300ms 的改动永远不落盘"
    );
    assert!(
        asked.unwrap() < body.find("save_main_geometry(hwnd)").unwrap(),
        "落盘那一问排到了后面几步之后 ⇒ 退出备份收走的还是旧的一份"
    );
}

/// 台账那一份也要在退出前落一次：常驻插件退出时不会走卸载那条路。
///
/// 少了这一问，只有面板插件与出错停用过的格子能跨过重启；常驻那一族这一场的
/// 耗时、错误历史与降频次数在退出那一刻清零（而 health.json 存在的理由正是这个）。
#[test]
fn the_health_ledger_is_flushed_before_the_exit_backup() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let at = code
        .find("fn quit_app(hwnd: HWND)")
        .expect("quit_app 不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let rest = &code[at..];
    let body = &rest[..rest.find("\n}").expect("quit_app 的函数体切不出来")];
    let asked = body
        .find("plugin_health::flush_all")
        .expect("退出前不问一次台账 ⇒ 常驻插件这一场的账清零");
    let backup = body
        .find("collect::shutdown")
        .expect("退出备份那一步找不到了");
    assert!(
        asked < backup,
        "台账要在退出备份之前落盘（plugins/state/ 会被一起收进备份包）"
    );
}

/// 插件页顶上那句「每格内存上限 N MB」要读 core 那个夹过的数。
///
/// 页面自己 parse 原始字符串时不夹：config 写 999999 就会说"999999 MB"，而 VM
/// 实际只有 4096；写 0 时说 0、VM 是 1 —— 两处各说一套。
#[test]
fn the_plugin_page_takes_the_memory_cap_from_core() {
    // 画这一页已经搬到 `ui/views/plugins.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("plugins::manager::memory_limit_mb("),
        "页面没读 core 那个上限（自己 parse 一份就是两套账）"
    );
    assert!(
        !prod.contains("get_or(\"plugins\", \"memory_limit_mb\""),
        "页面还在自己读原始值"
    );
}

/// 热重载之后"要不要重扫这一页 / 要不要留一行"的四档判定。
///
/// 这两半各钉一个症状，缺任何一半都是假绿：只断"在页 ⇒ 重扫"照不出"不在页也每 2 秒
/// 全量重扫"（白读两遍目录、逐格问一次存储）；只断"有变更 ⇒ 出声"照不出"每拍都留一行"
/// —— 通道空着是本分的常态，那种日志一秒钟就有十条废话。
#[test]
fn the_reload_followup_decides_rescan_and_notice_separately() {
    let one = vec!["pomodoro".to_string()];
    let (rescan, note) = reload_followup(true, &one);
    assert!(
        rescan,
        "就在插件页却换了东西 ⇒ 清单得跟着重扫，否则屏上停在改之前那一行"
    );
    let note = note.expect("真换上来了就该留一行可对账的痕迹");
    assert!(note.contains("pomodoro"), "那行要说清是哪一格: {note}");
    assert!(
        note.contains("重扫了清单"),
        "在页那一档的措辞要写明已经重扫: {note}"
    );
    // 验收脚本靠这一段 ASCII 数（中文主体在 shell/PowerShell 里匹配不稳）
    assert!(note.contains("hotreload=1"), "少了 ASCII 那截计数: {note}");

    let (rescan, note) = reload_followup(false, &one);
    assert!(
        !rescan,
        "不在这一页时别全量重扫 ⇒ 每 2 秒白读目录、逐格问存储"
    );
    let note = note.expect("没在看也要留痕迹：作者关心的正是'存盘到底进没进去'");
    assert!(
        note.contains("下次进来"),
        "这一档要老实说清单还没重扫: {note}"
    );

    let (rescan, note) = reload_followup(true, &[]);
    assert!(!rescan && note.is_none(), "一次也没换 ⇒ 既不重扫也不出声");

    let both = vec!["a".to_string(), "b".to_string()];
    let (_, note) = reload_followup(true, &both);
    let note = note.expect("两格都换了");
    assert!(
        note.contains("a、b"),
        "一轮里多格变更要一次说完，不是只提第一个: {note}"
    );
    assert!(note.contains("hotreload=2"), "计数要说几格: {note}");
}

/// 接线腿：那条检测线程必须两头都接上，只接一头等于没接。
///
/// 摘掉头一头 ⇒ 线程根本不跑（改 `.lua` 照旧要重启，而 core 那边用例全绿，
/// 病状只在屏上）；摘掉头二头 ⇒ 线程整晚在扫目录、发请求，而没人处理，屏上还是旧代码。
/// 判据钉的是调用形态与所在函数，只查函数名会被注释与文档顶班。
#[test]
fn the_hot_reload_chain_has_both_ends_in_production() {
    let code: String = crate::src_scan_util::prod_src()
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    let at = code
        .find("fn ensure_plugin_manager(&mut self)")
        .expect("懒创建那个函数不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let rest = &code[at..];
    let body = &rest[..rest.find("\n    }").expect("懒创建的函数体切不出来")];
    assert!(
        body.contains("pm.enable_hot_reload()"),
        "管理器建起来时不再起检测线程 ⇒ 「改一行 Lua 要重启」回来了"
    );

    let at = code
        .find("fn pump_plugin_reloads(&mut self, on_plugin_page: bool)")
        .expect("GUI 线程那一问不见了");
    let rest = &code[at..];
    let body = &rest[..rest.find("\n    }").expect("那一问的函数体切不出来")];
    assert!(
        body.contains("pm.poll_reload_requests()"),
        "接了线程却不问通道 ⇒ 请求在里头堆着，屏上永远停在旧代码"
    );
    assert!(
        body.contains("if rescan {") && body.contains("self.reload_plugins()"),
        "重扫那一支不再走判定 ⇒ 回到两头各数各的"
    );

    assert!(
        code.contains("app.pump_plugin_reloads(on_plugin_page);"),
        "那一拍不再问通道了（被摘掉、或搬去了别的非 UI 线程 —— 后者更糟：`Lua` 不是 Send）"
    );
    assert!(
        code.contains("let on_plugin_page = app.view == V_PLUGINS;"),
        "在不在这一页不再现量当前页签 ⇒ 判定吃的是一条猜出来的输入"
    );
}

/// 退出时不许 join 那条检测线程：它一轮 sleep 两秒，join 会把"点了退出"拖成两秒没反应。
///
/// 这条是反向腿（钉一个**不该存在**的调用）：线程不参与落盘 —— 存储那一步在
/// `quit_app` 开头已经问过了 —— 所以没有任何一致性理由为它等这两秒。
#[test]
fn quitting_does_not_wait_for_the_watcher_thread() {
    let src = crate::src_scan_util::prod_src_without_ui();
    let prod = &src[..];
    let at = prod
        .find("fn quit_app(hwnd: HWND)")
        .expect("quit_app 不见了（改名或换了写法，这条守卫的锚要跟着改）");
    let rest = &prod[at..];
    let body = &rest[..rest.find("\n}").expect("quit_app 的函数体切不出来")];
    assert!(
        !body.contains("disable_hot_reload"),
        "退出时 join 了检测线程 ⇒ 那一轮 sleep 是 2 秒，用户看到的是点了没反应"
    );
}
/// 已经原生的页面顶掉同名 .lua：清单里只留一格（在内置页面里），.lua 那一行不再重复。
#[test]
fn a_native_page_hides_the_lua_row_it_replaces() {
    let entries = vec![focusflow_core::panels::PanelEntry {
        id: "pomodoro",
        title: "番茄工作法",
        lua_stem: Some("pomodoro_plugin"),
    }];
    let rows = vec![
        row("pomodoro_plugin", true),
        row("stats_overview", true),
        row("my_tool", false),
    ];
    let slots = plugin_slots(&rows, &entries);
    assert_eq!(
        slots,
        vec![
            PluginSlot::Header("内置模块"),
            PluginSlot::Row(1),
            PluginSlot::Header("扩展插件"),
            PluginSlot::Row(2),
        ],
        "被顶掉的那一行必须消失，其余行号不许重编"
    );
}

/// 内置页面那一段占的高度：没有页面时是 0（不留空），有页面时正好把表格往下推那么多。
#[test]
fn the_pages_section_pushes_the_table_down_by_its_own_height() {
    assert_eq!(panels_section_h(0), 0.0, "一个内置页面都没有时不许留空");
    let plain = plugin_geom(1200.0, 900.0, 0.0);
    let shifted = plugin_geom(1200.0, 900.0, panels_section_h(2));
    assert!((shifted.0 - plain.0 - panels_section_h(2)).abs() < 0.01);
    assert!(shifted.2 < plain.2, "推下去之后一屏能装的格子要跟着变少");
}
/// 视图的取法只有一份：画 / 命中 / 点击 / 滚轮都走 `open_view()`。
///
/// 2026-12-14 在真窗口里抓到过这一条：打开的是原生页（`panel_view` 有、`pm` 里没有），
/// 点击那一支还按"从管理器取视图"判活，于是点一下按钮就弹一句「插件 pomodoro 的视图已经
/// 没了」并退回清单。四处各查各的就是这种形状 —— 判断只有一份才不会走岔。
#[test]
fn every_plugin_view_reader_goes_through_open_view() {
    let prod = crate::src_scan_util::prod_src();
    let code: String = prod
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("pub(crate) fn open_view(&self)"),
        "取视图的那一份没了"
    );
    let callers = code.matches("open_view()").count();
    assert!(
        callers >= 6,
        "走 open_view() 的地方只剩 {callers} 处：画/命中/点击/滚轮有一头又回去自己查了"
    );
}
