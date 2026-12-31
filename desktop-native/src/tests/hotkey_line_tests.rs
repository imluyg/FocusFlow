use super::{
    hotkey_status_line, status_is_warning, topbar_status_line, win_buttons, V_ANALYTICS, V_APPS,
    V_BOARD, V_CLIPBOARD, V_DEVICES, V_HANZI, V_KEYS, V_PLUGINS, V_SETTINGS,
};

fn item(
    label: &'static str,
    raw: &str,
    why: Option<&str>,
) -> (&'static str, String, Option<String>) {
    (label, raw.to_string(), why.map(|w| w.to_string()))
}

#[test]
fn all_three_registered_reads_back_what_is_live() {
    let line = hotkey_status_line(
        &[
            item("唤出窗口热键", "ctrl+f12", None),
            item("区域截图热键", "ctrl+f1", None),
            item("标注截图热键", "ctrl+f2", None),
        ],
        &[],
    );
    assert!(line.contains("已按配置注册"), "{line}");
    // 三条当前组合都要念出来：屏幕上能看见"现在按 ctrl+f1 是截图"才是这条读数的用处
    for raw in ["ctrl+f12", "ctrl+f1", "ctrl+f2"] {
        assert!(line.contains(raw), "少了 {raw}：{line}");
    }
}

#[test]
fn one_failed_combo_is_named_with_its_own_reason() {
    let line = hotkey_status_line(
        &[
            item("唤出窗口热键", "ctrl+f12", None),
            item(
                "区域截图热键",
                "ctrl+f1",
                Some("系统拒了：另一个程序已占用"),
            ),
            item("标注截图热键", "ctrl+f2", None),
        ],
        &[],
    );
    assert!(line.contains("区域截图热键"), "没点名是哪一条：{line}");
    assert!(line.contains("ctrl+f1"), "没说他配的是哪一串：{line}");
    // 原因不许被聚合话术吞掉——旧写法只剩"只注册上 2 条（详见日志）"
    assert!(line.contains("另一个程序已占用"), "原因被吞了：{line}");
    assert!(line.contains("其余 2 条已注册"), "{line}");
    assert!(
        !line.contains("标注截图热键"),
        "没失败的那条别一起报：{line}"
    );
}

#[test]
fn all_failed_says_so_without_counting_the_rest() {
    let line = hotkey_status_line(
        &[
            item("唤出窗口热键", "", Some("这串组合解析不出来")),
            item("区域截图热键", "", Some("拿不到热键管理器")),
            item("标注截图热键", "", Some("拿不到热键管理器")),
        ],
        &[],
    );
    assert!(line.contains("没注册上"), "{line}");
    assert!(!line.contains("其余"), "三条都没成却还说其余：{line}");
}

/// 他主动清空的那一条：要说出来（不然"已注册"那句就成了假话），但不许走
/// "没注册上"那一档 —— 那一档是要人去做点什么的，而这一条正是他刚做完的样子。
#[test]
fn an_emptied_binding_is_reported_as_off_not_as_a_failure() {
    let line = hotkey_status_line(
        &[
            item("唤出窗口热键", "ctrl+f12", None),
            item("区域截图热键", "ctrl+f1", None),
        ],
        &["标注截图热键"],
    );
    assert!(line.contains("未启用 1 条（标注截图热键）"), "{line}");
    assert!(!line.contains("没注册上"), "主动停用被念成了失败：{line}");
    assert!(!status_is_warning(&line), "主动停用不该用红色喊：{line}");
}

/// 全部清空 ⇒ 不许还说"已按配置注册"。全挂着的时候那句是真话，一条都不挂还说
/// 就是凭空给一个"热键都在"的印象。
#[test]
fn all_three_off_says_nothing_is_bound() {
    let line = hotkey_status_line(&[], &["唤出窗口热键", "区域截图热键", "标注截图热键"]);
    assert!(line.contains("五条热键都没挂上"), "{line}");
    assert!(line.contains("未启用 3 条"), "{line}");
    assert!(!line.contains("已按配置注册"), "{line}");
}

#[test]
fn only_the_lines_that_need_action_are_painted_red() {
    // 要人做点什么的才用危险色：历史形状"注意…"（双计、搬迁没成那一类）、
    // 热键一条没注册上、以及截图那句"没存盘 / 图没编出来 / 剪贴板没进去 / 先框一个区域"。
    assert!(status_is_warning("注意：检测到旧版 FocusFlow.exe 在跑"));
    assert!(status_is_warning(
        "没注册上：区域截图热键 ctrl+f1：系统拒了：占用"
    ));
    assert!(status_is_warning(
        "没存盘：建目录失败：os error 5 —— 改好了再按 Enter"
    ));
    assert!(status_is_warning(
        "已存盘，但剪贴板没进去：打开剪贴板失败 —— Enter 再试"
    ));
    assert!(status_is_warning("图没编出来：png 编码失败"));
    assert!(status_is_warning("没有可出的图：先框一个区域，再按 Enter"));
    // 插件页那几条失败：与"没存盘"同属"要人处理"，而它们只在 status 里有一份
    assert!(status_is_warning("安装失败：不是 zip"));
    assert!(status_is_warning("卸载失败：目录被占用"));
    assert!(status_is_warning(
        "插件动作失败：attempt to index a nil value"
    ));
    // 数据页/系统动作的失败：这些回执以前只写 status（灰色），主页面上没人看得见
    assert!(status_is_warning("备份失败：磁盘已满"));
    assert!(status_is_warning("导出失败：没有权限"));
    assert!(status_is_warning("开机自启没改成：拒绝访问"));
    assert!(status_is_warning("开机自启没有生效：启动文件夹对不上"));
    assert!(status_is_warning("设置没有改：\"abc\" 不是数字"));
    assert!(status_is_warning("热键没有改：ctrl+shift+f 已被占用"));
    assert!(status_is_warning(
        "热键 ctrl+shift+f 没写进 config.ini：拒绝访问"
    ));
    // 回执与"一切正常"不能红：满屏红等于没有红，而且会让人以为截图丢了
    assert!(!status_is_warning(
        "截图已存 snip_a.png（300x200），同时复制到剪贴板"
    ));
    assert!(!status_is_warning(
        "三条热键已按配置注册：唤出窗口热键 ctrl+f12 · 区域截图热键 ctrl+f1"
    ));
    assert!(!status_is_warning(
        "数据目录已搬到 E 盘（12 个文件 / 旧目录剩 0 项）"
    ));
}

/// 插件页的回执在顶栏；其余页只把**警告**放到同一格。
///
/// 启动时"某条热键没注册上"、备份/导入失败都只写 `status`，而设置页底部那一行
/// 只有进设置才看得见。设置页自己已有完整一行 ⇒ 不重复。
#[test]
fn the_top_bar_shows_warnings_on_every_page_and_receipts_on_the_plugin_page() {
    let w = 1200.0;
    assert!(
        topbar_status_line(V_SETTINGS, Some("安装失败：不是 zip"), w).is_none(),
        "设置页已有卡片底部那一行，顶栏不再重复"
    );
    assert!(
        topbar_status_line(V_PLUGINS, None, w).is_none(),
        "没有回执时顶栏那一格不许占"
    );
    assert!(
        topbar_status_line(V_PLUGINS, Some("   "), w).is_none(),
        "全空白的回执不算话"
    );
    // 非插件页：警告要看得见，普通成功回执不许占地方。
    for view in [
        V_BOARD,
        V_KEYS,
        V_APPS,
        V_DEVICES,
        V_ANALYTICS,
        V_HANZI,
        V_CLIPBOARD,
    ] {
        let (line, warn, _) =
            topbar_status_line(view, Some("备份失败：磁盘已满"), w).expect("警告要上顶栏");
        assert_eq!(line, "备份失败：磁盘已满");
        assert!(warn, "警告必须用危险色");
        assert!(
            topbar_status_line(view, Some("已安装：demo（2 个文件）"), w).is_none(),
            "普通回执不该在非插件页占顶栏：view={view}"
        );
    }
    let (line, warn, r) =
        topbar_status_line(V_PLUGINS, Some("  安装失败：不是 zip  "), w).expect("插件页要看得见");
    assert_eq!(line, "安装失败：不是 zip", "两端空白要去掉");
    assert!(warn, "失败在顶栏也得是红的");
    assert!(
        r.right <= win_buttons(w)[0].left - 11.9,
        "顶栏那一格压到窗口按钮上：{r:?}"
    );
    assert!(r.left >= 16.0 + 250.0 - 0.01, "压到标题那两个字上：{r:?}");
    let (_, warn_ok, _) =
        topbar_status_line(V_PLUGINS, Some("已安装：demo（2 个文件，128 字节）"), w).unwrap();
    assert!(!warn_ok, "成功回执不该用警告色");
    // 接线：画的那一头真的调了它（函数名单独出现不算 —— 定义与说明里都有）。
    // 拆开拼针，免得这条守卫命中测试文件自己的字面量。
    let needle = ["topbar_status_line(", "vs.view", ", status, w)"].concat();
    assert!(
        crate::src_scan_util::prod_src_without_ui().contains(&needle),
        "顶栏回执没接在 draw_screen 上：插件页的回执还是看不到"
    );
}

/// 导入旧数据有错误时标题必须是「导入未完成」并进警告色；即使错误文本本身
/// 不含「失败」二字（例如「附属库没列全」「问不出」），也不能用正常灰字念成成功。
#[test]
fn an_import_with_errors_is_titled_incomplete_and_painted_as_a_warning() {
    use crate::app_actions::import_status_line;
    use focusflow_core::migration::ImportSummary;
    let base = || ImportSummary {
        year_dbs: vec![2026],
        records_by_year: vec![(2026, 2)],
        copied_aux: Vec::new(),
        backed_up_aux: Vec::new(),
        archived_orphans: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    let ok = import_status_line(&base(), false);
    assert!(ok.starts_with("导入完成：1 个年度库，共 2 条"), "{ok}");
    assert!(!status_is_warning(&ok), "无错误的导入回执不该标红: {ok}");

    // 目标里无主边车被改名留档：完成回执要带上份数，不能把用户旧边车悄悄藏起来。
    let mut archived = base();
    archived
        .archived_orphans
        .push("C:\\data\\focusflow_2026.db-wal.import-orphan-20260101_000000000".to_string());
    let line = import_status_line(&archived, false);
    assert!(line.starts_with("导入完成："), "{line}");
    assert!(
        line.contains("目标里无主边车已留档 1 份"),
        "留档份数要进回执: {line}"
    );
    assert!(!status_is_warning(&line), "留档不是错误，不该标红: {line}");

    for err in [
        "旧目录里的附属库没列全（权限被拒）",
        "focusflow_clipboard.db 问不出大小——本次跳过这一份",
    ] {
        let mut s = base();
        s.errors.push(err.to_string());
        let line = import_status_line(&s, false);
        assert!(
            line.starts_with("导入未完成：已导入 1 个年度库"),
            "有错误却还叫导入完成（错误：{err}）: {line}"
        );
        assert!(
            line.contains("共 1 项错误") && line.contains(err),
            "要说出错误条数并保留原因: {line}"
        );
        assert!(
            status_is_warning(&line),
            "导入未完成的标题要进警告色（不能靠错误文本碰巧含「失败」）: {line}"
        );
    }
    // 一条年度库都没导进来、只有错误：更不能念成完成；重锚未完成那半句仍在。
    let mut none = ImportSummary {
        year_dbs: Vec::new(),
        records_by_year: Vec::new(),
        copied_aux: Vec::new(),
        backed_up_aux: Vec::new(),
        archived_orphans: Vec::new(),
        skipped: Vec::new(),
        errors: vec!["年度库没列全".to_string()],
    };
    let line = import_status_line(&none, true);
    assert!(line.starts_with("导入未完成：已导入 0 个年度库"), "{line}");
    assert!(
        line.contains("今日读数重锚未完成") && line.contains("年度库没列全"),
        "{line}"
    );
    assert!(status_is_warning(&line), "{line}");
    none.errors.clear();
    assert!(import_status_line(&none, false).starts_with("导入完成：0 个年度库"));

    // 接线守卫：后台导入分支必须走这份 helper，不能再自己拼「导入完成」。
    let prod = crate::src_scan_util::prod_src_without_ui();
    let at = prod
        .find("let s = focusflow_core::migration::import_legacy_data(&dir);")
        .expect("后台导入调用不见了");
    let rest = &prod[at..];
    let branch = &rest[..rest.find("7 => {").expect("导入分支收尾不见了")];
    let code: String = branch
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("import_status_line(&s, reanchor_pending)"),
        "后台导入不再走 import_status_line：有错误时界面又会念「导入完成」"
    );
    assert!(
        !code.contains("导入完成："),
        "导入分支又自己写死了「导入完成」标题"
    );
}
