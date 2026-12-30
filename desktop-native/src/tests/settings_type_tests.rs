/// 设置页一行的"亮"与"点"必须是同一个矩形：悬停从前只判 `y`，指针压在左边的
/// 分类导航上也会点亮正文那一行（点导航只是切分类，不会打开那一行）。
#[test]
fn the_settings_hover_band_matches_the_click_band() {
    use super::{hit, settings_geom, settings_row_rect};
    let w = 960.0;
    let g = settings_geom(w, 860.0);
    let r = settings_row_rect(&g, w, g.list_top);
    assert_eq!(r.left, g.body_left);
    assert_eq!(r.right, w - 32.0);
    assert!(hit(r, g.body_left + 10.0, g.list_top + 5.0), "行内要命中");
    assert!(
        !hit(r, g.nav_x + 5.0, g.list_top + 5.0),
        "压着分类导航时正文那一行不该亮"
    );
    assert!(!hit(r, 20.0, g.list_top + 5.0), "卡片左边距里不该亮");
    // 画 / 悬停 / 点击三处读同一个函数。
    // 画那一行已经搬到 `ui/views/settings.rs`（O1.1）：扫生产码要用 `prod_src()`。
    let prod = crate::src_scan_util::prod_src();
    // 画那一行仍读同一个矩形；悬停与点击共用 `settings_row_at`（两处，少一处就是又分家）。
    assert!(
        prod.contains("let r = settings_row_rect(&g, w, y);"),
        "画那一行没有读 settings_row_rect"
    );
    assert!(
        prod.contains("if hit(settings_row_rect(g, w, y0), x, y) {"),
        "命中函数没有读画那一份矩形"
    );
    assert_eq!(
        prod.matches("settings_row_at(&items").count(),
        2,
        "悬停（control_at）与点击（on_click）都该走 settings_row_at，各留一份就是又各数一遍"
    );
    assert!(
        prod.contains("Some(Ctl::SetRow(i))"),
        "悬停没有从 control_at 那一个命中口径推导"
    );
}

/// 说明那一列必须停在值框/按钮之前：从前几行"基础项"写死 560 / 640，而 960 宽时
/// 真实空位只有 `value_x - (body_left + 12) - 18 ≈ 450`，一条常见的数据目录路径
/// 就会整句画到「打开」按钮身上。
#[test]
fn the_settings_note_column_stops_before_the_value_box() {
    use super::{settings_geom, settings_note_w, settings_row_rect, value_box};
    let w = 960.0;
    let g = settings_geom(w, 860.0);
    let r = settings_row_rect(&g, w, g.list_top);
    let vb = value_box(&g, g.list_top, g.value_w);
    let note_w = settings_note_w(r, vb.left);
    assert_eq!(note_w, vb.left - (r.left + 12.0) - 18.0);
    assert!(
        r.left + 12.0 + note_w <= vb.left,
        "说明画到值框/按钮底下了：{} > {}",
        r.left + 12.0 + note_w,
        vb.left
    );
    assert!(note_w < 560.0, "960 宽时这一列本来就没 560：实得 {note_w}");
    // 反向腿：窗口再窄，这一列也不许缩成负的或看不见。
    let narrow = settings_geom(480.0, 640.0);
    let nr = settings_row_rect(&narrow, 480.0, narrow.list_top);
    assert!(settings_note_w(nr, value_box(&narrow, narrow.list_top, 80.0).left) >= 120.0);
}

/// 清理那一句要把"执行前快照没兜住"一起带上屏（那是删完才发现没有退路的那一半）。
///
/// 三条腿：①`snapshot_warning` 为空 ⇒ 屏上就是 core 那一句话，一个字都不许多
/// （把那句写死成"总在"就红在这儿）；②有 ⇒ core 的原话仍在前面、快照那半句跟着到场；
/// ③生产段确实走这条出口 —— 旧的 `cleanup_line(30, &r)` 那种把快照结局丢掉的写法必须为零。
#[test]
fn the_cleanup_line_on_screen_carries_the_missing_safety_net() {
    use super::cleanup_status_line;
    use focusflow_core::db::maintenance::{cleanup_line, MaintenanceReport};
    let clean = MaintenanceReport::default();
    let base = cleanup_status_line(30, &clean);
    assert_eq!(
        base,
        cleanup_line(30, &clean),
        "快照兜住了就不许多说一个字: {base}"
    );

    let r = MaintenanceReport {
        snapshot_warning: Some("执行前快照只兜住了 1 份".to_string()),
        ..MaintenanceReport::default()
    };
    let said = cleanup_status_line(30, &r);
    assert!(
        said.starts_with(base.as_str()) && said.contains("只兜住了 1 份"),
        "core 的原话在前、快照那半句也要到场: {said}"
    );

    // O1.1：`cleanup_status_line` 已拆到 `settings_page.rs`。
    let src = crate::src_scan_util::prod_src_without_ui();
    let flat: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(
        flat.matches("cleanup_line(30,&r)").count(),
        0,
        "又一处把执行前快照的结局丢掉：清理那一句要走带快照的那条出口"
    );
    assert_eq!(
        flat.matches("cleanup_status_line(").count(),
        2,
        "定义一颗 + 那颗钮一处，实得 {}",
        flat.matches("cleanup_status_line(").count()
    );
}

/// 十一颗「执行」每颗要有自己那句"正在…"，不许借「正在清理」那句话。
///
/// 病状在屏上：从前 `run_action` 自己 match `which`，只写了 `0`/`1` 两支，其余六支
/// （清理、三种导出、导入、换数据文件夹）全落进 `_ => "正在清理 30 天前的数据…"`。
/// 点「导出 CSV」的人于是看到"正在删 30 天以前的明细"——这张表里唯一标着「不可撤销」
/// 那一档的话；同时三颗钮被 busy 灰掉、存盘对话框还开在后台线程上，人就在这时候强关。
///
/// 三条腿：①每颗钮交回的就是表里自己那一栏（把 busy 话收回 match 里就红）；
/// ②除「清理」那一支以外，任何一颗都不许说"清理"（这一条是缺陷的正身）；
/// ③表里每栏都得写成"正在…"起头且非空（新加一颗却漏写第三栏 ⇒ 编译先不过，
///   这条腿钉的是"第三栏不许是空串"那种绕过）。
#[test]
fn each_action_button_names_its_own_busy_line() {
    use super::{action_busy_line, ACTIONS};
    assert_eq!(ACTIONS.len(), 11, "动作表的本场现量是十一颗");
    for (i, (title, _, busy)) in ACTIONS.iter().enumerate() {
        let line = action_busy_line(i);
        assert_eq!(
            line, *busy,
            "第 {i} 颗（{title}）交回的不是表里那一栏: {line}"
        );
        assert!(
            line.starts_with("正在") && line.chars().count() > 3,
            "忙时那句要按这一族的写法说清在做什么，不许是空串或一个词: {title} → {line}"
        );
        if i != 2 {
            assert!(
                !line.contains("清理"),
                "「{title}」点下去不许说成在删明细（那是不可撤销那一档的话）: {line}"
            );
        }
    }
    assert!(
        ACTIONS[2].0.contains("清理"),
        "第 2 颗必须还是那颗清理钮，否则上面那条判据就成了恒真: {}",
        ACTIONS[2].0
    );
    // 第 9 颗只能追加在末尾（`SHOT_CLEANUP_ACTION` 按位置读）：插到中间会把
    // 三份导出/导入/换目录的下标整体挪一位，而屏上的按钮文字又全对得上 —— 最难查。
    assert_eq!(
        ACTIONS[8].0, "清理 90 天前截图…",
        "第 9 颗必须还是那颗截图清理钮（追加在末尾）"
    );
    assert_eq!(
        ACTIONS[9].0, "从备份恢复…",
        "第 10 颗必须还是那颗恢复钮（追加在末尾）"
    );
    assert_eq!(
        ACTIONS[10].0, "清空应用归类…",
        "第 11 颗必须还是清空归类钮（F-3，追加在末尾）"
    );
    assert_eq!(
        action_busy_line(ACTIONS.len()),
        "正在执行…",
        "越界那一支不许冒充任何一个具体动作"
    );
}

/// 设置页这一整套字号是照旧 WebView `desktop/ui/styles.css` 逐项量出来的（见 `Formats`
/// 上那段注释）。这里守的不是像素，而是"别再借全局那两档"：以前整页画的是 `body`
/// 12.5/400 与 `small` 11/400，比旧版小一号又细一号——借档在源码里不留任何痕迹，
/// 只在屏上看得见，所以拿源码范围钉住。
#[test]
fn the_settings_page_draws_with_its_own_scale() {
    // 整页已搬到 `ui/views/settings.rs`（O1.1）：扫这个文件本身，别再拿 `main.rs`
    // 的范围按"下一个 fn"去切 —— 那里的下一个函数已经是别人了。
    let src = include_str!("../ui/views/settings.rs").replace("\r\n", "\n");
    let from = src
        .find("fn draw_settings(")
        .expect("设置页的绘制入口找不到了");
    let page = &src[from..];
    for slot in ["settings_h", "row_name", "text12", "text13_em", "center13"] {
        let wired = ["&p.fmt.", slot].concat();
        assert!(page.contains(wired.as_str()), "这一档没接上：{wired}");
    }
    for borrowed in ["&p.fmt.body", "&p.fmt.center_small"] {
        assert!(
            !page.contains(borrowed),
            "设置页又借了全局那一档 {borrowed}：那一档比旧版小一号，主界面也在用，不该跟着动"
        );
    }
}

/// 同一个字体栈要两处一起改。D2D 那几档打头是 Segoe UI（中文由 DirectWrite 回退到雅黑），
/// 而叠在设置页上的原生 EDIT（搜索框、值框）走的是 GDI，得单独喂一把 HFONT：
/// 它原先直接写雅黑，于是同一行里框外的数字与框里敲进去的数字是两种字重。
#[test]
fn the_edit_font_shares_the_directwrite_family() {
    // O1.1：这把字体随渲染域搬到了 `app_paint.rs`，扫「main.rs + 已拆原生模块」那份夹具。
    let src = crate::src_scan_util::prod_src_without_ui();
    let from = src
        .find("fn make_ui_font(")
        .expect("主窗口那把 EDIT 字体的构造点找不到了");
    let rest = &src[from..];
    let to = rest.find("\n}").expect("那把字体的构造没收尾");
    let block = &rest[..to];
    assert!(
        block.contains("Segoe UI"),
        "EDIT 要用与 D2D 同一开头的字体栈"
    );
    assert!(
        !block.contains("Microsoft YaHei UI"),
        "EDIT 又退回整段雅黑了：数字与拉丁字母会比框外的同档字粗一号"
    );
}

/// GDI 那一把字体不跟着渲染目标走：换屏后必须在 `WM_DPICHANGED` 里重建，
/// 并给三个已经建出来的 EDIT 重发 `WM_SETFONT`。
#[test]
fn the_edit_font_is_rebuilt_when_the_monitor_dpi_changes() {
    let prod = crate::src_scan_util::prod_src();
    let start = prod.find("WM_DPICHANGED =>").expect("WM_DPICHANGED 不见了");
    let end = prod[start..]
        .find("WM_GETMINMAXINFO =>")
        .map(|n| n + start)
        .expect("WM_GETMINMAXINFO 不见了");
    let body = &prod[start..end];
    assert!(body.contains("make_ui_font("), "换屏后没有重建 EDIT 字体");
    assert!(body.contains("WM_SETFONT"), "重建后没有给 EDIT 重发字体");
    for field in ["search_edit", "clip_search_edit", "edit"] {
        assert!(body.contains(field), "换屏后 {field} 没有重发字体");
    }
}

#[test]
fn pt_to_px_scales_with_dpi() {
    use super::pt_to_px;
    assert_eq!(pt_to_px(14.0, 96.0), -14);
    assert_eq!(pt_to_px(14.0, 120.0), -18);
    assert_eq!(pt_to_px(14.0, 144.0), -21);
    assert_eq!(pt_to_px(14.0, 192.0), -28);
    // 0 是 GetDpiForWindow 的失败值：退回 96，不许把字号算成 0。
    assert_eq!(pt_to_px(14.0, 0.0), -14);
}

/// `WM_DPICHANGED` 的 wParam 低 16 位才是本次的新 DPI：拿它重建字体，
/// 不依赖 `GetDpiForWindow` 在这条消息里是否已经切档。
#[test]
fn dpi_changed_reads_the_new_dpi_from_the_message() {
    assert_eq!(crate::ui::wndproc::dpi_from_wparam(144 | (144 << 16)), 144);
    assert_eq!(crate::ui::wndproc::dpi_from_wparam(120), 120);
    assert_eq!(
        crate::ui::wndproc::dpi_from_wparam(0),
        0,
        "0 表示消息没带，调用方要回退问窗口"
    );
}

/// 「清空应用归类…」必须连点同一颗钮两下才执行：中间点了别处（切页签、改设置、开弹窗）
/// 就把待确认撤掉，不能隔很久回来只点一下就清空全部归类。
#[test]
fn clearing_app_categories_needs_two_consecutive_clicks_on_the_same_button() {
    use crate::app_click::clear_cats_click;
    assert_eq!(
        clear_cats_click(false, false),
        (false, false),
        "没在等待确认时点别处：既不清，也不置待确认"
    );
    assert_eq!(
        clear_cats_click(true, false),
        (false, false),
        "点别的控件/切页签必须撤销待确认，不能顺手执行"
    );
    assert_eq!(
        clear_cats_click(false, true),
        (true, false),
        "第一下点清空钮：只置待确认并给提示"
    );
    assert_eq!(
        clear_cats_click(true, true),
        (false, true),
        "紧接着再点同一颗钮：执行并清掉待确认"
    );

    let prod = crate::src_scan_util::prod_src_without_ui();
    let start = prod
        .find("pub(crate) fn on_click(")
        .expect("on_click 不见了");
    let body = &prod[start..start + prod[start..].find("\n    }\n").expect("on_click 没收尾")];
    assert!(
        body.contains("let cats_clear_was_armed = self.cats_clear_armed;")
            && body.contains("self.cats_clear_armed = false;"),
        "on_click 入口没有先把「清空归类」的待确认撤掉"
    );
    assert!(
        body.contains("clear_cats_click(cats_clear_was_armed, true)"),
        "清空归类那一支没有用点击前的待确认状态做裁决"
    );
}

/// 不只鼠标左键：键盘导航、滚轮、改搜索词、右键/非客户区点击与拖滚动条也离开
/// 那颗待确认的按钮；否则「先点一次清空归类→按方向键/滚一下→再单击一次」会直接执行。
#[test]
fn other_inputs_cancel_the_clear_categories_arming() {
    // 按键/滚轮/右键/非客户区点击都在 `ui/wndproc.rs`：必须扫含 `ui/` 的全集。
    let prod = crate::src_scan_util::prod_src();

    let at = prod
        .find("pub(crate) fn switch_view(&mut self, hwnd: HWND, i: usize)")
        .expect("switch_view 不见了");
    let body = &prod[at..at + prod[at..].find("\n    }").expect("switch_view 没收尾")];
    assert!(
        body.contains("self.cats_clear_armed = false;"),
        "切视图（方向键/点页签/看板跳转）没有撤掉清空归类的待确认"
    );

    let at = prod
        .find("pub(crate) fn begin_scroll_drag(&mut self, hwnd: HWND, px: f32, py: f32)")
        .expect("begin_scroll_drag 不见了");
    let body = &prod[at..at
        + prod[at..]
            .find("\n    }")
            .expect("begin_scroll_drag 没收尾")];
    assert!(
        body.contains("self.cats_clear_armed = false;"),
        "拖滚动条不走 on_click，必须自己撤掉清空归类待确认"
    );

    for (start, end, why) in [
        (
            "WM_KEYDOWN | WM_SYSKEYDOWN =>",
            "WM_CLOSE =>",
            "键盘导航（除 Enter 激活）",
        ),
        ("WM_MOUSEWHEEL =>", "WM_KILLFOCUS =>", "滚轮"),
        ("WM_EDIT_CHANGED =>", "WM_SNIP_START =>", "改搜索框/输入框"),
        ("WM_RBUTTONDOWN =>", "WM_CTLCOLOREDIT =>", "右键"),
        (
            "WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN =>",
            "WM_DESTROY =>",
            "标题栏/边框点击",
        ),
    ] {
        let at = prod
            .find(start)
            .unwrap_or_else(|| panic!("{why} 分支不见了"));
        let tail = &prod[at..];
        let end_at = tail.find(end).unwrap_or_else(|| panic!("{why} 分支没收尾"));
        let body = &tail[..end_at];
        assert!(
            body.contains("app.cats_clear_armed = false;"),
            "{why} 没有撤掉清空归类的待确认"
        );
    }
}

/// 改搜索词会换掉整个设置列表：按旧列表下标记的选中行、悬停行与键盘焦点都必须清掉，
/// 否则高亮落到新列表另一条设置上，回车还会改到用户没选中的那一项。
#[test]
fn changing_the_settings_search_clears_row_selection_and_keyboard_focus() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("EditChangedRoute::SettingsSearch =>")
        .expect("设置搜索分支不见了");
    let tail = &prod[at..];
    let end = tail
        .find("EditChangedRoute::ClipSearch =>")
        .expect("剪贴板搜索分支不见了");
    let body = &tail[..end];
    let changed = body
        .find("if app.search != text {")
        .expect("搜索词没有变化检测");
    let updates = &body[changed..];
    for needle in [
        "app.scroll = 0;",
        "app.sel = None;",
        "app.hover = None;",
        "app.kbd_focus = None;",
    ] {
        assert!(
            updates.contains(needle),
            "改搜索词没有清掉按旧下标记的状态：缺 {needle}"
        );
    }
}

/// 剪贴板收藏的“重命名”也是行内 EDIT：滚轮先把列表滚走的话，编辑框会停在旧行上，
/// Enter 却还按原 snippet id 改名。滚轮和滑块拖动都必须先提交并收起这一笔。
#[test]
fn wheel_and_scrollbar_drag_commit_an_open_inline_edit_before_scrolling() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("WM_MOUSEWHEEL =>")
        .expect("WM_MOUSEWHEEL 分支不见了");
    let tail = &prod[at..];
    let end = tail.find("WM_SETFOCUS =>").expect("WM_SETFOCUS 分支不见了");
    let wheel = &tail[..end];
    let clip = wheel
        .find("if app.view == V_CLIPBOARD {")
        .expect("剪贴板页滚轮分支不见了");
    let clip_body = &wheel[clip..];
    let commit = clip_body
        .find("app.finish_edit(hwnd, true);")
        .expect("剪贴板页滚轮前没有收掉行内编辑");
    let scroll = clip_body.find("scroll_by(").expect("剪贴板滚轮不再滚列表");
    assert!(
        commit < scroll,
        "必须先提交并收起收藏行内重命名，再滚动列表"
    );

    let at = prod
        .find("pub(crate) fn begin_scroll_drag(&mut self, hwnd: HWND, px: f32, py: f32)")
        .expect("begin_scroll_drag 不见了");
    let body = &prod[at..at
        + prod[at..]
            .find("\n    }")
            .expect("begin_scroll_drag 没收尾")];
    let commit = body
        .find("self.finish_edit(hwnd, true);")
        .expect("拖滚动条前没有收掉行内编辑");
    let start = body
        .find("self.scroll_drag = Some(")
        .expect("拖动状态没有写入");
    assert!(
        commit < start,
        "拖滑块这一下不走 on_click，必须自己收掉行内编辑"
    );
}

/// 设置页的自绘确认框是模态：滚轮不能透过遮罩滚背后的设置列表。
#[test]
fn settings_confirmation_modal_swallows_mouse_wheel() {
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("WM_MOUSEWHEEL =>")
        .expect("WM_MOUSEWHEEL 分支不见了");
    let tail = &prod[at..];
    let end = tail.find("WM_SETFOCUS =>").expect("WM_SETFOCUS 分支不见了");
    let wheel = &tail[..end];
    let gate = wheel
        .find("if app.detail.is_some()")
        .expect("滚轮的模态闸不见了");
    let gate_tail = &wheel[gate..];
    let gate_end = gate_tail
        .find("return LRESULT(0);")
        .expect("滚轮模态闸没收尾");
    let gate_body = &gate_tail[..gate_end];
    for flag in [
        "app.cleanup_confirm",
        "app.shot_cleanup.is_some()",
        "app.restore_confirm.is_some()",
    ] {
        assert!(
            gate_body.contains(flag),
            "确认框打开时滚轮应被吞掉：缺 {flag}"
        );
    }
}

/// 行内编辑的宿主只在进入编辑时摆一次的话，主窗改尺寸/换 DPI/被外部移动之后就悬在
/// 旧屏幕位置。矩形按 DIP 存、每次按当前缩放重算，四条几何消息都要触发重摆；
/// 重摆不能再把前台抢回编辑宿主。
#[test]
fn inline_edit_host_follows_resize_move_and_dpi_changes() {
    use super::rect;
    let cell = rect(120.0, 200.0, 150.0, 26.0);
    let at_one = crate::app_edit::edit_cell_px(cell, 1.0);
    assert_eq!(at_one.left, 120.0);
    assert_eq!(at_one.top, 200.0);
    assert_eq!(at_one.right - at_one.left, 150.0);
    assert_eq!(at_one.bottom - at_one.top, 26.0);
    let at_one_half = crate::app_edit::edit_cell_px(cell, 1.5);
    assert_eq!(at_one_half.left, 180.0);
    assert_eq!(at_one_half.top, 300.0);
    assert_eq!(at_one_half.right - at_one_half.left, 225.0);
    assert_eq!(at_one_half.bottom - at_one_half.top, 39.0);

    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("self.edit_cell = Some(cell);"),
        "进入行内编辑时要记住 DIP 矩形"
    );
    assert!(
        prod.contains("self.edit_cell = None;"),
        "收起行内编辑时要清掉矩形，之后没在编就不该再重摆"
    );
    assert!(
        prod.contains("self.place_row_edit_at(parent, cell, false);"),
        "重摆路径不能重新激活编辑宿主"
    );
    assert!(
        prod.contains("if show && activate {"),
        "只有进入编辑态才允许 SetForegroundWindow"
    );
    for (name, until) in [
        ("WM_SIZE =>", "WM_ENTERSIZEMOVE =>"),
        ("WM_EXITSIZEMOVE =>", "WM_MOVE =>"),
        ("WM_MOVE =>", "WM_DPICHANGED =>"),
        ("WM_DPICHANGED =>", "WM_GETMINMAXINFO =>"),
    ] {
        let at = prod.find(name).unwrap_or_else(|| panic!("{name} 不见了"));
        let end = prod[at..]
            .find(until)
            .map(|n| n + at)
            .unwrap_or_else(|| panic!("{until} 不见了"));
        let body = &prod[at..end];
        assert!(
            body.contains("app.reposition_edit_cell(hwnd)"),
            "{name} 没有重摆仍在编辑的行内宿主"
        );
    }
}

/// 行内编辑框只靠 Enter/Esc/点击外部收尾（宿主失焦不提交）。右键、标题栏点击和
/// 从别的窗口切回主窗都会把焦点从编辑宿主拿走；这三条路必须像左键一样先提交并收起，
/// 否则 EDIT 留在屏上却收不到键盘输入，Esc/Enter 也被 edit_target 挡住。
#[test]
fn right_click_title_bar_and_refocus_finish_an_open_inline_edit() {
    let prod = crate::src_scan_util::prod_src();
    for (start, end, why) in [
        ("WM_RBUTTONDOWN =>", "WM_CTLCOLOREDIT =>", "右键"),
        (
            "WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN =>",
            "WM_DESTROY =>",
            "标题栏/边框点击",
        ),
    ] {
        let at = prod
            .find(start)
            .unwrap_or_else(|| panic!("{why} 分支不见了"));
        let tail = &prod[at..];
        let end_at = tail.find(end).unwrap_or_else(|| panic!("{why} 分支没收尾"));
        let body = &tail[..end_at];
        assert!(
            body.contains("app.finish_edit(hwnd, true);"),
            "{why} 会夺走编辑框焦点，却没有先提交并收起行内编辑"
        );
    }
    let at = prod
        .find("WM_SETFOCUS =>")
        .expect("主窗重新拿到焦点的分支不见了");
    let tail = &prod[at..];
    let end_at = tail
        .find("WM_KILLFOCUS =>")
        .expect("WM_SETFOCUS 分支没收尾");
    assert!(
        tail[..end_at].contains("app.finish_edit(hwnd, true);"),
        "切回主窗时必须收掉失焦的行内编辑"
    );
}

/// 设置页数值项「清空＝恢复默认」：空串不能再先被数字校验挡成「不是数字」。
///
/// `finish_edit` 对 kind=1（整数，如 goal.daily_keys）与 kind=2（浮点，如 rest.after_minutes）
/// 原先先拿空串 parse，必然失败 ⇒ 永远到不了 `(true, _) => default` 那一支，清空提交只报
/// 「设置没有改："" 不是数字」。这里把换算抽成 `committed_setting_value` 并用用例钉住：
/// 空串写该行 default；非空垃圾仍拒绝；热键空串仍是「不注册」写空。
#[test]
fn clearing_a_numeric_setting_writes_its_default_not_a_parse_error() {
    use crate::app_edit::committed_setting_value;

    // kind=1 整数与 kind=2 浮点的空串都回落到该行默认值。
    assert_eq!(
        committed_setting_value(1, "goal", "", "20000"),
        Ok("20000".to_string()),
        "清空每日目标要恢复默认 20000，而不是解析空串报错"
    );
    assert_eq!(
        committed_setting_value(2, "rest", "", "50"),
        Ok("50".to_string()),
        "清空久坐分钟要恢复默认"
    );
    assert_eq!(
        committed_setting_value(2, "listener", "", "0.25"),
        Ok("0.25".to_string())
    );

    // 非空有效数字照常写；非空垃圾仍必须拒绝（别把校验整块绕过去）。
    assert_eq!(
        committed_setting_value(1, "goal", "30000", "20000"),
        Ok("30000".to_string())
    );
    assert_eq!(
        committed_setting_value(2, "rest", "1.5", "50"),
        Ok("1.5".to_string())
    );
    assert!(
        committed_setting_value(1, "goal", "12abc", "20000").is_err(),
        "整数项的垃圾文本必须仍报不是数字"
    );
    assert!(
        committed_setting_value(2, "rest", "abc", "50").is_err(),
        "浮点项的垃圾文本必须仍报不是数字"
    );
    for text in ["NaN", "nan", "inf", "-inf", "infinity"] {
        assert!(
            committed_setting_value(2, "listener", text, "0.25").is_err(),
            "浮点项不能把 {text:?} 当有效数字写进配置：界面会显示 NaN/inf，运行侧还只能另兜底"
        );
    }
    assert_eq!(
        committed_setting_value(2, "listener", "1e300", "0.25"),
        Ok("1e300".to_string()),
        "有限的大数仍是可解析的浮点，不该被 NaN/inf 的判据误伤"
    );

    // 热键空串是「这条不注册」，写空而不是写回默认组合。
    assert_eq!(
        committed_setting_value(3, "hotkey", "", "Ctrl+K"),
        Ok(String::new())
    );
    // 文本项空串仍按既有手势恢复默认。
    assert_eq!(
        committed_setting_value(0, "gui", "", "light"),
        Ok("light".to_string())
    );

    // 接线：finish_edit 必须走这份换算（别只把用例挂在没人读的 helper 上）。
    let prod = crate::src_scan_util::prod_src();
    assert!(
        prod.contains("committed_setting_value(kind, section, &value, &default)"),
        "设置行内提交没有接线到 committed_setting_value"
    );
}

/// 行内改设备别名保存失败：界面必须显示原因，不能只进日志、静默回到旧名。
#[test]
fn a_failed_inline_device_alias_save_is_shown_in_the_status_bar() {
    use crate::app_edit::device_alias_failure_status;
    let msg = device_alias_failure_status("设备别名文件此刻读不出来（被占用），已取消本次改动");
    assert!(
        msg.contains("设备别名没有改") && msg.contains("读不出来"),
        "状态栏文案要说清没有改并原样带上 core 的原因: {msg}"
    );
    let prod = crate::src_scan_util::prod_src();
    let at = prod
        .find("EditTarget::Device(key)")
        .expect("Device 编辑分支不见了");
    let rest = &prod[at..];
    let end = rest
        .find("EditTarget::Setting(idx)")
        .expect("Device 分支收尾不见了");
    let branch: String = rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        branch.contains("self.status = Some(msg)"),
        "设备别名保存失败只记日志没赋 self.status，界面会静默回到旧名"
    );
}
