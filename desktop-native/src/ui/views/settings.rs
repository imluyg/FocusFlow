//! 设置页视图（O1.1 从 `main.rs` 拆出，纯搬家不改逻辑）。
//!
//! 页面的几何、行模型与命中测试都留在 `main.rs`：这里只负责按 `ViewState` 把一屏画出来。
use crate::collect;
use crate::data::Snapshot;
use crate::ui::widgets::rect;
use crate::{
    basic_label, content_card, content_top, draw_vscroll, hotkey_btn_rect, hotkey_slot,
    search_box_rect, settings_geom, settings_items, settings_note_w, settings_row_rect,
    snap_setting, status_is_warning, value_box, Basic, Ctl, SItem, ViewState, ACTIONS, P, R_CARD,
    R_CONTROL, R_MICRO, SEARCH_CUE, SETTINGS_CATS, V_SETTINGS,
};

#[allow(clippy::too_many_arguments)] // 一屏要画的东西就是这些参数；打包成结构体只会让调用点多抄一遍
pub(crate) fn draw_settings(
    p: &P<'_>,
    w: f32,
    h: f32,
    snap: &Snapshot,
    vs: ViewState,
    status: Option<&str>,
    busy: bool,
    filter: &str,
) {
    let card = content_card(w, h, content_top(V_SETTINGS));
    p.card(card, R_CARD);
    p.text(
        "设置",
        rect(card.left + 16.0, card.top + 10.0, 160.0, 24.0),
        &p.fmt.settings_h,
        &p.br.fg,
    );
    // 这句是标题旁边的说明：顶边比 15/700 的标题低 3 像素，两行才在同一条基线上。
    p.text(
        "左侧分类；改动写进 config.ini，标「重启」的项要重启程序",
        rect(card.left + 66.0, card.top + 13.0, 620.0, 18.0),
        &p.fmt.text12,
        &p.br.muted,
    );

    // 搜索框：底框由这里画，输入由叠在上面的原生 EDIT 负责。提示文案只在**框里没字、
    // 且控件没拿到焦点**时写：那块矩形归子窗口，焦点一进框，父窗再往上写字就是两块表面
    // 抢同一批像素 —— 看得见提示、看不见光标，重绘交替时正是"没有用户输入的字时字体闪烁"
    // 那条报告（2026-11-01 现量：空框连拍 200 帧只有一种画面，打了字之后同一处出现两种，
    // 说明有焦点时那一层该让给控件）。
    let sbox = search_box_rect(w);
    p.round(sbox, R_CONTROL, &p.br.header, Some(&p.br.border));
    if filter.is_empty() && !vs.search_focused {
        p.text(
            SEARCH_CUE,
            rect(
                sbox.left + 10.0,
                sbox.top + 4.0,
                sbox.right - sbox.left - 20.0,
                18.0,
            ),
            &p.fmt.text13,
            &p.br.muted,
        );
    }

    let g = settings_geom(w, h);
    let items = settings_items(snap, filter, vs.settings_cat);
    let count = items.len();
    let scroll = vs.scroll.min(count.saturating_sub(g.max_rows));

    // 左侧分类导航。
    for (i, (label, desc)) in SETTINGS_CATS.iter().enumerate() {
        let nr = rect(
            g.nav_x,
            g.nav_y + i as f32 * g.cat_h,
            g.nav_w,
            g.cat_h - 4.0,
        );
        let active = i == vs.settings_cat;
        if active {
            p.round(nr, R_CONTROL, &p.br.accent_soft, None);
        } else if vs.ctl == Some(Ctl::SetNav(i as u8)) {
            p.round(nr, R_CONTROL, &p.br.row_hover, None);
        }
        p.text(
            label,
            rect(
                nr.left + 12.0,
                nr.top + 4.0,
                nr.right - nr.left - 20.0,
                18.0,
            ),
            // 选中的分类加一档字重（旧版 `.ff-nav button.on { font-weight: 600 }`），
            // 未选中的与正文同档 13/400 —— 以前两者都是 12.5/400，只能靠底色区分。
            if active {
                &p.fmt.text13_em
            } else {
                &p.fmt.nav_item
            },
            if active { &p.br.accent } else { &p.br.fg },
        );
        let nav_desc_w = nr.right - nr.left - 20.0;
        p.text(
            &p.clip(desc, &p.fmt.caption, nav_desc_w),
            rect(nr.left + 12.0, nr.top + 23.0, nav_desc_w, 15.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
    p.line(
        g.body_left - 14.0,
        g.list_top,
        g.body_left - 14.0,
        card.bottom - 40.0,
        &p.br.grid,
        1.0,
    );

    if count == 0 {
        // 搜索没有命中时从前是一块空白：看不出"没匹配"还是"这一页坏了"。
        let x = g.body_left + 12.0;
        let width = (w - 32.0 - x - 12.0).max(120.0);
        let msg = if filter.trim().is_empty() {
            "这一分类没有可显示的设置项".to_string()
        } else {
            format!("没有匹配「{}」的设置项", filter.trim())
        };
        p.text(
            &p.clip(&msg, &p.fmt.text13_em, width),
            rect(x, g.list_top + 8.0, width, 20.0),
            &p.fmt.text13_em,
            &p.br.muted,
        );
        p.text(
            &p.clip("搜索的是名称、说明、配置键与当前值", &p.fmt.text12, width),
            rect(x, g.list_top + 32.0, width, 18.0),
            &p.fmt.text12,
            &p.br.muted,
        );
    }

    for vis in 0..g.max_rows {
        let idx = scroll + vis;
        if idx >= count {
            break;
        }
        let y = g.list_top + vis as f32 * g.row_h;
        let r = settings_row_rect(&g, w, y);
        // 值控件右沿统一，宽度按行类型；说明列按它自己的左沿算，宽窄只有一份来源。
        let vb_w = match items[idx] {
            SItem::Setting(_) => g.value_w,
            _ => 80.0,
        };
        let vb = value_box(&g, y, vb_w);
        let note_w = settings_note_w(r, vb.left);
        if vs.sel == Some(idx) {
            p.round(r, R_CONTROL, &p.br.accent_soft, None);
        } else if vs.hover == Some(idx) {
            p.fill(r, &p.br.row_hover);
        }
        match items[idx] {
            SItem::Setting(i) => {
                let row = &snap.settings[i];
                // 第一行中文名：分组标题已经在上方，说明行里不再重复「剪贴板 ·」这类前缀。
                let label_w = (vb.left - (r.left + 12.0) - 20.0).max(160.0);
                p.text(
                    &p.clip(row.label, &p.fmt.row_name, label_w),
                    rect(r.left + 12.0, y + 2.0, label_w, 20.0),
                    &p.fmt.row_name,
                    &p.br.fg,
                );
                p.text(
                    &p.clip(row.help, &p.fmt.text12, note_w),
                    rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                    &p.fmt.text12,
                    &p.br.muted,
                );

                if row.kind == 0 {
                    let on = row.value == "true";
                    p.round(
                        vb,
                        R_CONTROL,
                        if on { &p.br.success } else { &p.br.grid },
                        None,
                    );
                    p.text(
                        if on { "开" } else { "关" },
                        vb,
                        &p.fmt.center13,
                        if on { &p.br.white } else { &p.br.muted },
                    );
                } else {
                    let editing = vs.editing == Some(idx);
                    let capturing = vs.capturing == Some(i);
                    p.round(
                        vb,
                        R_CONTROL,
                        &p.br.card,
                        Some(if editing || capturing {
                            &p.br.accent
                        } else {
                            &p.br.border
                        }),
                    );
                    // 热键那几行在值框右沿挂一颗小钮：有值时是「✕」（清空＝这条不注册），
                    // 空着时是「默认」（把默认组合写回去）。一颗钮两种样子，是因为这两个
                    // 动作永远不会同时需要。
                    let btn = hotkey_slot(row.section, row.key).map(|_| hotkey_btn_rect(vb));
                    let off = row.value.trim().is_empty();
                    if !editing {
                        let shown: &str = if capturing {
                            "请按下组合…"
                        } else if off {
                            "（未启用）"
                        } else {
                            &row.value
                        };
                        // 值框是定宽（150 DIP 再减按钮那一颗），而里面吃的是 config.ini 里
                        // 那一行的原文：`[app_stats] exclude` 就是"进程名逗号分隔"，五个进程
                        // 名 ~380 px 压进 ~96-134 px 的格子，越出去的字直接盖到右边那句说明上。
                        let val_w = vb.right - vb.left - if btn.is_some() { 54.0 } else { 16.0 };
                        p.text(
                            &p.clip(shown, &p.fmt.text13, val_w),
                            rect(vb.left + 8.0, vb.top, val_w, vb.bottom - vb.top),
                            &p.fmt.text13,
                            if capturing {
                                &p.br.accent
                            } else if off {
                                &p.br.muted
                            } else {
                                &p.br.fg
                            },
                        );
                    }
                    if let Some(b) = btn {
                        p.round(
                            b,
                            R_MICRO,
                            if off { &p.br.accent } else { &p.br.header },
                            Some(&p.br.border),
                        );
                        p.text(
                            if off { "默认" } else { "✕" },
                            b,
                            &p.fmt.center13,
                            if off { &p.br.white } else { &p.br.fg },
                        );
                    }
                }
                // 热键那行还要说清"配了但没挂上"：值框里只有他配的那一串，看不出被谁占了。
                let hk_note = hotkey_slot(row.section, row.key)
                    .filter(|slot| !row.value.trim().is_empty() && !vs.hotkey_live[*slot])
                    .map(|_| "这条没注册上");
                let (note, warn) = hk_note.map(|n| (n, true)).unwrap_or((
                    if row.live == "改完立即生效" {
                        ""
                    } else {
                        row.live
                    },
                    false,
                ));
                if !note.is_empty() {
                    // 这一句放在值框左边、按实测宽度右对齐：从前画在 `vb.right + 14`，
                    // 960/1200 宽下都伸到窗口外，等于白写。
                    let cap = (vb.left - (r.left + 12.0) - 16.0).max(60.0);
                    let shown = p.clip(note, &p.fmt.caption, cap);
                    let tw = p.measure(&shown, &p.fmt.caption).unwrap_or(cap).min(cap);
                    p.text(
                        &shown,
                        rect(vb.left - 12.0 - tw, y + 13.0, tw, 16.0),
                        &p.fmt.caption,
                        if warn { &p.br.danger } else { &p.br.muted },
                    );
                }
            }
            SItem::Header(title) => {
                // 分组小标题：以前借 11/400 的灰字，跟它下面那些行的说明几乎分不出来，
                // 扫一眼看不出这里是分组的起点。
                p.text(
                    title,
                    rect(r.left + 12.0, y + 12.0, 360.0, 18.0),
                    &p.fmt.text12_em,
                    &p.br.muted,
                );
                p.line(
                    r.left + 12.0,
                    y + g.row_h - 1.0,
                    r.right - 12.0,
                    y + g.row_h - 1.0,
                    &p.br.grid,
                    1.0,
                );
            }
            SItem::Basic(b) => {
                p.text(
                    basic_label(b),
                    rect(r.left + 12.0, y + 2.0, 240.0, 20.0),
                    &p.fmt.row_name,
                    &p.br.fg,
                );
                match b {
                    Basic::Autostart => {
                        let on = snap.autostart;
                        p.round(
                            vb,
                            R_CONTROL,
                            if on { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if on { "开" } else { "关" },
                            vb,
                            &p.fmt.center13,
                            if on { &p.br.white } else { &p.br.muted },
                        );
                        p.text(
                            &p.clip("改完立即生效（现读启动文件夹）", &p.fmt.text12, note_w),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    // 采集：默认关；打开就是全局键鼠监听（设置页那一行是唯一的入口）。
                    Basic::Collector => {
                        let on = vs.collector_on;
                        let legacy = on && collect::legacy_running();
                        p.round(
                            vb,
                            R_CONTROL,
                            if on { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if on { "已启用" } else { "未启用" },
                            vb,
                            &p.fmt.center13,
                            if on { &p.br.white } else { &p.br.muted },
                        );
                        p.text(
                            &p.clip(
                                if legacy {
                                    // 双计是"数字会悄悄翻倍"的那种错，必须钉在这一行上；
                                    // 底部状态行会被别的操作覆盖掉。
                                    "检测到旧版 FocusFlow.exe 也在采集：两处相加会让数字翻倍，只留一个"
                                } else if on {
                                    "全局键鼠监听已开；停用后要重启才彻底退出（[collector] enabled）"
                                } else {
                                    "已关闭；点一下开始采集（全局键鼠，只存本机）"
                                },
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            if legacy { &p.br.danger } else { &p.br.muted },
                        );
                    }
                    Basic::Pause => {
                        let (label, bg, fg) = if !vs.collector_on {
                            ("—", &p.br.grid, &p.br.muted)
                        } else if vs.collector_paused {
                            ("已暂停", &p.br.accent, &p.br.white)
                        } else {
                            ("采集中", &p.br.success, &p.br.white)
                        };
                        p.round(vb, R_CONTROL, bg, None);
                        p.text(label, vb, &p.fmt.center13, fg);
                        p.text(
                            &p.clip(
                                if !vs.collector_on {
                                    "采集没启用，暂停无从谈起"
                                } else if vs.collector_paused {
                                    "已暂停；点一下继续（键鼠与设备计数一起恢复）"
                                } else {
                                    "点一下暂停：键鼠与设备计数一起停，不写配置、重启即恢复"
                                },
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::Hotkey => {
                        let on = vs.hotkey_on;
                        p.round(
                            vb,
                            R_CONTROL,
                            if on { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if on { "开" } else { "关" },
                            vb,
                            &p.fmt.center13,
                            if on { &p.br.white } else { &p.br.muted },
                        );
                        // 三个组合名不在这儿再摆一遍：下面各条就是它们，字号变大后这条
                        // 会顶到右边那颗「开」按钮上。
                        p.text(
                            &p.clip(
                                "总开关：开 = 注册下面各条；关 = 一条都不占用",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::Snip => {
                        p.round(vb, R_CONTROL, &p.br.accent, None);
                        p.text("进标注", vb, &p.fmt.center13, &p.br.white);
                        let annotate = snap_setting(snap, "hotkey", "snip_annotate");
                        p.text(
                            // 组合键是 config.ini 里那一行的原文（手改成什么样都收），
                            // 而这一句的尾巴"框好之后 Enter 或 Ctrl+S 出图"才是要点。
                            &p.clip(
                                &format!("等于按热键 {annotate}；框好之后 Enter 或 Ctrl+S 出图"),
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::SnipQuick => {
                        p.round(vb, R_CONTROL, &p.br.accent, None);
                        p.text("松手即存", vb, &p.fmt.center13, &p.br.white);
                        let snip = snap_setting(snap, "hotkey", "snip");
                        p.text(
                            &p.clip(
                                &format!(
                                    "等于按热键 {snip}；PNG 存 data/screenshots，同时复制到剪贴板"
                                ),
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::SnipPin => {
                        p.round(vb, R_CONTROL, &p.br.accent, None);
                        p.text("并贴图", vb, &p.fmt.center13, &p.br.white);
                        let snip_pin = snap_setting(snap, "hotkey", "snip_pin");
                        p.text(
                            &p.clip(
                                &format!(
                                    "等于按热键 {snip_pin}；框选松手即贴到桌面（同时存 PNG、进剪贴板），不能标注"
                                ),
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::ClosePins => {
                        let n = vs.pin_count;
                        p.round(
                            vb,
                            R_CONTROL,
                            if n == 0 { &p.br.grid } else { &p.br.accent },
                            None,
                        );
                        p.text(
                            if n == 0 { "没有贴图" } else { "关掉" },
                            vb,
                            &p.fmt.center13,
                            if n == 0 { &p.br.muted } else { &p.br.white },
                        );
                        p.text(
                            &p.clip(
                                &format!(
                                    "现在开着 {n} 张；拖动挪位、滚轮缩放、Esc/右键关单张（不另存）"
                                ),
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::Floating => {
                        let on = vs.floating_on;
                        p.round(
                            vb,
                            R_CONTROL,
                            if on { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if on { "显示" } else { "隐藏" },
                            vb,
                            &p.fmt.center13,
                            if on { &p.br.white } else { &p.br.muted },
                        );
                        p.text(
                            &p.clip(
                                "拖到哪记哪；双击卡片叫回主窗口（[floating] 段）",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::Board => {
                        let on = vs.board_on;
                        p.round(
                            vb,
                            R_CONTROL,
                            if on { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if on { "显示" } else { "隐藏" },
                            vb,
                            &p.fmt.center13,
                            if on { &p.br.white } else { &p.br.muted },
                        );
                        p.text(
                            &p.clip(
                                "关＝顶部少这一页，启动落在键鼠排行（[gui] show_board）",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::Theme => {
                        let dark = vs.dark;
                        p.round(
                            vb,
                            R_CONTROL,
                            if dark { &p.br.header } else { &p.br.accent },
                            Some(&p.br.border),
                        );
                        p.text(
                            if dark { "深色" } else { "浅色" },
                            vb,
                            &p.fmt.center13,
                            &p.br.fg,
                        );
                        p.text(
                            &p.clip(
                                "点一下切换；配色照 tokens.css 的两套令牌（[gui] theme）",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::RenderDevice => {
                        // 值直接读配置：`render_device` 是隐藏键，不在快照的设置行里
                        // （不塞进去是为了不让它在「高级」页再出现一遍）。
                        let warp = focusflow_core::config::instance()
                            .get_or("gui", "render_device", "hardware")
                            .trim()
                            .eq_ignore_ascii_case("warp");
                        p.round(
                            vb,
                            R_CONTROL,
                            if warp { &p.br.success } else { &p.br.grid },
                            None,
                        );
                        p.text(
                            if warp { "省内存" } else { "硬件" },
                            vb,
                            &p.fmt.center13,
                            if warp { &p.br.white } else { &p.br.muted },
                        );
                        p.text(
                            &p.clip(
                                "点一下切换：省内存＝面板可见约 14 MB（走 CPU），硬件约 48 MB；当场换设备",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::WeeklyReport => {
                        p.round(vb, R_CONTROL, &p.br.accent, None);
                        p.text("生成", vb, &p.fmt.center13, &p.br.white);
                        p.text(
                            &p.clip(
                                "汇总上周一~周日写到 data/reports/weekly-YYYY-MM-DD.md，缺了启动时补",
                                &p.fmt.text12,
                                note_w,
                            ),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                    Basic::DataDir => {
                        p.round(vb, R_CONTROL, &p.br.header, Some(&p.br.border));
                        p.text("打开", vb, &p.fmt.center13, &p.br.fg);
                        let dir_line = if snap.pending_move.is_empty() {
                            format!(
                                "{}（改目录要用下面的「更改数据文件夹」，重启后生效）",
                                snap.data_home
                            )
                        } else {
                            // 安排过但还没重启：这句话就是"为什么现在还在旧目录"的读数。
                            format!(
                                "现在：{}｜已安排搬到：{}（重启后执行，重启前请留着旧目录）",
                                snap.data_home, snap.pending_move
                            )
                        };
                        p.text(
                            &p.clip(&dir_line, &p.fmt.text12, note_w),
                            rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                            &p.fmt.text12,
                            &p.br.muted,
                        );
                    }
                }
            }
            SItem::Action(a) => {
                // 数据操作行：左边是名字，右边一颗「执行」按钮，再右边一句后果说明。
                let (label, desc, _) = ACTIONS[a];
                p.text(
                    label,
                    rect(r.left + 12.0, y + 2.0, 240.0, 20.0),
                    &p.fmt.row_name,
                    &p.br.fg,
                );
                let enabled = !busy;
                p.round(
                    vb,
                    6.0,
                    if enabled { &p.br.accent } else { &p.br.grid },
                    None,
                );
                p.text(
                    if busy { "…" } else { "执行" },
                    vb,
                    &p.fmt.center13,
                    if enabled { &p.br.white } else { &p.br.muted },
                );
                p.text(
                    &p.clip(desc, &p.fmt.text12, note_w),
                    rect(r.left + 12.0, y + 23.0, note_w, 17.0),
                    &p.fmt.text12,
                    &p.br.muted,
                );
            }
        }
    }

    // 状态行
    if let Some(line) = status {
        // 哪些行算"要人处理"只写在 `status_is_warning` 一处，这里不抄第二份判据
        let warn = status_is_warning(line);
        // 预算按**这一格有多宽**算：搬迁没成那一句里有两个完整路径，实测能一路画到窗口
        // 外面（DrawText 不按矩形裁切），而句尾恰恰是"搬到哪"这件事本身。
        let status_w = card.right - card.left - 32.0;
        // "要人处理"那一句除了换颜色，还加一档字重：底部这一行平时是背景信息，
        // 红字加粗才是"现在就得看一眼"。夹取问的也是这一档自己：加粗比常规宽，
        // 按常规档量会放行屏上真装不下的字。
        let status_fmt = if warn {
            &p.fmt.text12_em
        } else {
            &p.fmt.text12
        };
        let line = p.clip(line, status_fmt, status_w);
        p.text(
            &line,
            rect(card.left + 16.0, card.bottom - 26.0, status_w, 18.0),
            status_fmt,
            if warn { &p.br.danger } else { &p.br.muted },
        );
    }

    draw_vscroll(
        p,
        rect(
            card.right - 11.0,
            g.list_top,
            6.0,
            g.max_rows as f32 * g.row_h,
        ),
        count,
        g.max_rows,
        scroll,
    );
}
