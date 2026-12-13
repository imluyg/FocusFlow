//! 排行/应用/设备共用的大表视图（O1.1 从 main.rs 拆出）。
use crate::collect::pending_today;
use crate::data::Snapshot;
use crate::floating_render::fmt_duration as duration_text;
use crate::ui::widgets::{rect, share_text, thousands};
use crate::{
    device_name_width, device_name_x, draw_vscroll, empty_board_line, hit, left_rows,
    name_col_width, note_tooltip, period_text, rank_pill_captions, rank_pills, rank_summary_box,
    rename_button, restore_button, table_footer_text, table_geom, CatMenu, Ctl, ViewState,
    CAT_MENU_ITEMS, KIND_CHIP_W, NUM_COL_W, P, R_CARD, R_CONTROL, R_MICRO, SHARE_COL_W, V_KEYS,
};
use focusflow_core::db::queries;
use windows::Win32::Graphics::Direct2D::Common::*;

pub(crate) fn draw_table(
    p: &P<'_>,
    r: D2D_RECT_F,
    snap: &Snapshot,
    vs: ViewState,
    tip: &mut Option<(String, D2D_RECT_F)>,
) {
    p.card(r, R_CARD);
    let g = table_geom(r);
    let tab = vs.view.saturating_sub(V_KEYS);
    // 这一屏该显示哪几行（键鼠那一屏会随「分组」与筛选换内容），命中测试读的是同一份。
    let rows = left_rows(snap, vs.view, vs.rank_tab, vs.rank_filter);
    let (title, total, count) = match tab {
        1 => ("应用排行", snap.app_total, rows.len()),
        2 => ("设备排行", snap.device_total, rows.len()),
        _ => ("键鼠排行", snap.period_total, rows.len()),
    };
    // 滚动位置按当前页签的行数夹一次：数据变少时别停在空白处。
    let scroll = vs.scroll.min(count.saturating_sub(g.max_rows));

    // 标题行比原来高 2px 起步：它下面还有一行鼠标/键盘（见下），那一行要落在表头上面。
    p.text(
        title,
        rect(r.left + g.pad, r.top + 8.0, 120.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    let lane = match tab {
        1 => queries::DOMAIN_APPS,
        2 => queries::DOMAIN_DEVICES,
        _ => queries::DOMAIN_KEYS,
    };
    let summary = if tab == 1 {
        format!("共 {}", duration_text(total))
    } else {
        format!("共 {} 次", thousands(total.max(0) as u64))
    };
    // 键鼠那一屏多两个数：鼠标侧与键盘侧。写「其中」而不是把它们并成总数 ——
    // 未落库的那截（`pending`）还没归到任何一侧，折进键盘侧就是把没证的数报成实测。
    //
    // 这一句**单独一行**摆：它是三个数，比上面那句长得多，而下面那条判据说的是"摘要这一格
    // 按胶囊原点收窄" —— 把「其中」也塞进同一格，窄窗口里它才是先顶出去的那个。
    let split = if tab == 0 && !snap.rank.is_empty() {
        format!(
            "其中 鼠标 {} · 键盘 {}",
            thousands(snap.mouse_total.max(0) as u64),
            thousands(snap.keyboard_total.max(0) as u64)
        )
    } else {
        String::new()
    };
    // 本栏那句"没读全"不写在这里：这一格窄窗口下只剩几十像素，一条年度库的缺读理由就把它撑满，
    // 挤掉的是刚补的鼠标/键盘两个数。挪到同一张卡底下那条页脚去说（它宽得多，而且句子短了）。
    //
    // 预算按**这一格实际用的那档字**（`p.fmt.caption`）取，不是设置页说明行那一档：拿错档位
    // 时算出来的字数与屏上像素不是一把尺子，窄窗口下放行、照样画到胶囊底下。
    let sb = rank_summary_box(r, g.pad);
    let summary_text = p.clip(&summary, &p.fmt.caption, sb.right - sb.left);
    p.text(&summary_text, sb, &p.fmt.caption, &p.br.muted);
    if !split.is_empty() {
        p.text(
            &split,
            rect(
                r.left + g.pad,
                r.top + 28.0,
                r.right - r.left - g.pad * 2.0,
                14.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
    if tab == 0 {
        let pills = rank_pills(r);
        let (cap1, cap2) = rank_pill_captions(r);
        p.text("视图", cap1, &p.fmt.caption, &p.br.muted);
        for (i, label) in ["排行", "分组"].iter().enumerate() {
            let active = vs.rank_tab == i;
            p.round(
                pills[i],
                R_CONTROL,
                if active { &p.br.accent } else { &p.br.card },
                if active { None } else { Some(&p.br.border) },
            );
            if !active && vs.ctl == Some(Ctl::RankPill(i as u8)) {
                p.round(pills[i], R_CONTROL, &p.br.hover, None);
            }
            p.text(
                label,
                pills[i],
                &p.fmt.center_small,
                if active { &p.br.white } else { &p.br.muted },
            );
        }
        // 分组那一屏读的是整份分组榜，筛选对它没有意义 ⇒ 连格子一起撤掉（旧版同做法）。
        if vs.rank_tab == 0 {
            p.text("筛选", cap2, &p.fmt.caption, &p.br.muted);
            for (i, label) in ["全部", "键盘", "鼠标"].iter().enumerate() {
                let active = vs.rank_filter == i;
                p.round(
                    pills[i + 2],
                    R_CONTROL,
                    if active { &p.br.accent } else { &p.br.card },
                    if active { None } else { Some(&p.br.border) },
                );
                if !active && vs.ctl == Some(Ctl::RankPill((i + 2) as u8)) {
                    p.round(pills[i + 2], R_CONTROL, &p.br.hover, None);
                }
                p.text(
                    label,
                    pills[i + 2],
                    &p.fmt.center_small,
                    if active { &p.br.white } else { &p.br.muted },
                );
            }
        }
    }

    // 表头
    p.fill(
        rect(
            r.left + g.pad,
            g.head_y,
            r.right - r.left - g.pad * 2.0,
            22.0,
        ),
        &p.br.header,
    );
    // 表头下面补一条分隔线：表头与斑马纹改用两个色之后，光靠底色已经分得开，
    // 但列表一长、眼睛从中间进来时，这条线才是"上面是表头"的那个锚。
    p.line(
        r.left + g.pad,
        g.head_y + 22.0,
        r.right - g.pad,
        g.head_y + 22.0,
        &p.br.border,
        1.0,
    );
    let heads: [&str; 4] = match (tab, vs.rank_tab) {
        (1, _) => ["排名", "应用", "时长", "占比"],
        (2, _) => ["排名", "设备名", "次数", "操作"],
        (0, 1) => ["序", "分组", "次数", "占比"],
        _ => ["排名", "键名", "次数", "占比"],
    };
    // 表头跟着数字那一列**右对齐**：列宽是定数，表头还从左沿摆的话会离自己那列远一截。
    let count_right = if tab == 2 {
        g.x_count_right_ops
    } else {
        g.x_count_right
    };
    p.text(
        heads[0],
        rect(g.x_rank, g.head_y + 3.0, 40.0, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    // 设备页的类型标签占在名字前面，两个表头各压各的格：标签上是「类型」，名字从标签之后起。
    let name_head_x = if tab == 2 {
        device_name_x(&g)
    } else {
        g.x_name
    };
    p.text(
        heads[1],
        rect(
            name_head_x,
            g.head_y + 3.0,
            count_right - NUM_COL_W - name_head_x,
            18.0,
        ),
        &p.fmt.caption,
        &p.br.muted,
    );
    if tab == 2 {
        p.text(
            "类型",
            rect(g.x_name, g.head_y + 3.0, KIND_CHIP_W, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
    p.text(
        heads[2],
        rect(count_right - NUM_COL_W, g.head_y + 3.0, NUM_COL_W, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    if tab == 2 {
        // 「操作」盖住那两颗按钮（还原 + 改名），而不是只盖住「改名」那一格。
        p.text(
            heads[3],
            rect(g.x_last - 64.0, g.head_y + 3.0, 58.0 + 6.0 + 58.0, 18.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    } else {
        p.text(
            heads[3],
            rect(g.x_share_left, g.head_y + 3.0, SHARE_COL_W, 18.0),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }

    if count == 0 {
        // 采集开着时列表会先空一段：排行读的是**已落库**的聚合表，而写线程按
        // `[database] flush_interval`（默认 10 秒）才落一次。这不是"没记上"，
        // 所以这里要说清楚还差哪一步 —— 不然"今日 5 次 + 空列表"看着像 bug。
        let pending = pending_today();
        // 筛选把榜筛空时，别让他去翻数据目录：这条只可能是"换一下筛选"能解开的。
        let filtered_empty = tab == 0
            && vs.rank_tab == 0
            && vs.rank_filter != 0
            && !left_rows(snap, V_KEYS, vs.rank_tab, 0).is_empty();
        let empty = if filtered_empty {
            "当前筛选下没有记录（只键盘 / 只鼠标）——切回「全部」看看".to_string()
        } else {
            empty_board_line(
                tab,
                &period_text(snap.period),
                pending,
                focusflow_core::config::instance()
                    .get_int("database", "flush_interval", 10)
                    .max(1),
                &snap.gaps,
                lane,
            )
        };
        p.text(
            &empty,
            rect(
                r.left + g.pad + 10.0,
                g.list_top + 8.0,
                r.right - r.left - g.pad * 2.0,
                20.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    for vis in 0..g.max_rows {
        let shown = scroll + vis;
        if shown >= count {
            break;
        }
        // `shown` 是屏上行号（选中、悬停、序号都按它），`idx` 是榜里的下标（筛选会跳过几条）。
        let idx = rows[shown];
        let y = g.list_top + vis as f32 * g.row_h;
        let row = rect(
            r.left + g.pad,
            y,
            r.right - r.left - g.pad * 2.0,
            g.row_h - 1.0,
        );
        if vs.sel == Some(shown) {
            p.round(row, R_MICRO, &p.br.accent_soft, None);
        } else if vs.hover == Some(shown) {
            // 悬停与斑马纹分开：以前两者共用 `header`，奇数行悬停时一点变化都看不出来。
            p.fill(row, &p.br.row_hover);
        } else if vis % 2 == 1 {
            p.fill(row, &p.br.zebra);
        }
        p.text(
            &format!("{}", shown + 1),
            rect(g.x_rank, y + 4.0, 40.0, 18.0),
            &p.fmt.caption,
            if shown < 3 { &p.br.accent } else { &p.br.muted },
        );

        match tab {
            2 => {
                let d = &snap.devices[idx];
                // 次数格从「次数列右沿」往回推，免得名字列一改宽、这一格还按旧数摆。
                let count_x = g.x_count_right_ops - NUM_COL_W;
                // 类型标签钉在行首、左对齐：扫榜时类型都落在同一列，按块分得开。
                // （以前挂在名字右端且右对齐，名字一长就飘，按类型看榜只能一行一行读。）
                let kind = match d.kind.as_str() {
                    "mouse" => "鼠标",
                    "keyboard" => "键盘",
                    "hybrid" => "键鼠",
                    _ => "未知",
                };
                let chip = rect(g.x_name, y + 3.0, KIND_CHIP_W, 18.0);
                p.round(chip, R_MICRO, &p.br.header, None);
                p.text(kind, chip, &p.fmt.center_small, &p.br.muted);
                if vs.editing == Some(idx) {
                    // 编辑中：名字这一格由原生 EDIT 盖着，这里只画一圈边框。
                    p.round(
                        rect(
                            device_name_x(&g) - 4.0,
                            y + 1.0,
                            device_name_width(&g) + 4.0,
                            g.row_h - 3.0,
                        ),
                        R_MICRO,
                        &p.br.card,
                        Some(&p.br.accent),
                    );
                } else {
                    let cell = rect(device_name_x(&g), y + 3.0, device_name_width(&g), 18.0);
                    let clipped = p.clip(&d.name, &p.fmt.table_name, device_name_width(&g));
                    note_tooltip(tip, vs, cell, &d.name, clipped != d.name);
                    p.text(&clipped, cell, &p.fmt.table_name, &p.br.fg);
                }
                p.text(
                    &thousands(d.count.max(0) as u64),
                    rect(count_x, y + 4.0, NUM_COL_W, 18.0),
                    &p.fmt.right,
                    &p.br.fg,
                );
                if d.has_alias {
                    let rb = restore_button(&g, y);
                    p.round(rb, R_MICRO, &p.br.accent_soft, None);
                    p.text("还原", rb, &p.fmt.center_small, &p.br.muted);
                }
                let btn = rename_button(&g, y);
                let hot = vs.hover == Some(idx) || vs.sel == Some(idx);
                p.round(
                    btn,
                    R_MICRO,
                    if hot { &p.br.accent } else { &p.br.accent_soft },
                    None,
                );
                p.text(
                    "改名",
                    btn,
                    &p.fmt.center_small,
                    if hot { &p.br.white } else { &p.br.accent },
                );
            }
            1 => {
                let (app, secs) = &snap.apps[idx];
                let share = share_text(*secs, snap.app_total);
                // 应用名是库里原样存的，长度没有上限；这一格不夹就会一路画进右边的时长列
                // （设备详情那一列已经这么夹了，看板卡片也是）。
                // 归了类的行在名字右边挂一个小标签（2 个汉字）；没归类的不留空位 ——
                // "没归类"是正常状态，不是少画了一块。
                let cat = snap.app_cats.get(app);
                let tag_w = if cat.is_some() { 30.0 } else { 0.0 };
                let name_w = (name_col_width(&g) - tag_w).max(40.0);
                let cell = rect(g.x_name, y + 3.0, name_w, 18.0);
                let clipped = p.clip(app, &p.fmt.table_name, name_w);
                note_tooltip(tip, vs, cell, app, clipped != app.as_str());
                p.text(&clipped, cell, &p.fmt.table_name, &p.br.fg);
                if let Some(cat) = cat {
                    let tag = rect(g.x_name + name_col_width(&g) - tag_w, y + 4.0, tag_w, 18.0);
                    let color = match cat {
                        focusflow_core::app_categories::Category::Productive => &p.br.accent,
                        focusflow_core::app_categories::Category::Neutral => &p.br.muted,
                        focusflow_core::app_categories::Category::Distracting => &p.br.danger,
                    };
                    p.text(cat.label(), tag, &p.fmt.caption_right, color);
                }
                p.text(
                    &duration_text(*secs),
                    rect(g.x_count_right - NUM_COL_W, y + 4.0, NUM_COL_W, 18.0),
                    &p.fmt.right,
                    &p.br.fg,
                );
                p.text(
                    &share,
                    rect(g.x_share_left, y + 4.0, SHARE_COL_W, 18.0),
                    &p.fmt.caption_right,
                    &p.br.muted,
                );
            }
            _ if vs.rank_tab == 1 => {
                // 「分组」那一屏：八组的固定顺序，占比按**这一轮读回来的键鼠总数**
                // （榜里那些行的同一个出处）。这八组盖住全部键名，所以它们加起来正好 100%；
                // 分母一旦换成卡片那个含未落库增量的数，八组就只到 97% 而没人说得清为什么。
                let (name, n) = &snap.group[idx];
                let share = share_text(*n, snap.rank_share_base());
                p.text(
                    name,
                    rect(g.x_name, y + 3.0, name_col_width(&g), 18.0),
                    &p.fmt.table_name,
                    &p.br.fg,
                );
                p.text(
                    &thousands((*n).max(0) as u64),
                    rect(g.x_count_right - NUM_COL_W, y + 4.0, NUM_COL_W, 18.0),
                    &p.fmt.right,
                    &p.br.fg,
                );
                p.text(
                    &share,
                    rect(g.x_share_left, y + 4.0, SHARE_COL_W, 18.0),
                    &p.fmt.caption_right,
                    &p.br.muted,
                );
            }
            _ => {
                let (key, n) = &snap.rank[idx];
                let share = share_text(*n, snap.rank_share_base());
                // 键名与设备名同一条：旧库导入进来的名字可以很长，夹到这一列里。
                let cell = rect(g.x_name, y + 3.0, name_col_width(&g), 18.0);
                let clipped = p.clip(key, &p.fmt.table_name, name_col_width(&g));
                note_tooltip(tip, vs, cell, key, clipped != key.as_str());
                p.text(&clipped, cell, &p.fmt.table_name, &p.br.fg);
                p.text(
                    &thousands((*n).max(0) as u64),
                    rect(g.x_count_right - NUM_COL_W, y + 4.0, NUM_COL_W, 18.0),
                    &p.fmt.right,
                    &p.br.fg,
                );
                p.text(
                    &share,
                    rect(g.x_share_left, y + 4.0, SHARE_COL_W, 18.0),
                    &p.fmt.caption_right,
                    &p.br.muted,
                );
            }
        }
    }

    // 滚动条只在装不下时出现；拖动见 `begin_scroll_drag`（只拖滑块，不做点轨道翻页）。
    draw_vscroll(
        p,
        rect(r.right - 11.0, g.list_top, 6.0, g.max_rows as f32 * g.row_h),
        count,
        g.max_rows,
        scroll,
    );

    let foot_y = r.bottom - 26.0 + 4.0;
    p.line(
        r.left + g.pad,
        foot_y - 6.0,
        r.right - g.pad,
        foot_y - 6.0,
        &p.br.border,
        1.0,
    );
    p.text(
        // 同一句 `data_home` 在设置页那格是夹过的，这一格从前没有：警告那半句本身就吃掉
        // 大半行，路径一长就越过卡片边、压到右边那张趋势卡上。夹取留头也留尾 —— 尾巴是路径。
        &p.clip(
            &table_footer_text(snap, lane, tab),
            &p.fmt.caption,
            r.right - r.left - g.pad * 2.0,
        ),
        rect(r.left + g.pad, foot_y, r.right - r.left - g.pad * 2.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
}

/// 归类菜单的几何（菜单矩形 + 每一项）：画与命中读同一份。
pub(crate) fn cat_menu_geom(menu: &CatMenu, w: f32, h: f32) -> (D2D_RECT_F, Vec<D2D_RECT_F>) {
    let (m, items, _) =
        crate::plugin_view::select_menu_geom(menu.anchor, CAT_MENU_ITEMS.len(), 0, w, h);
    (m, items)
}

/// 指针压着菜单里哪一项（`None` = 点在菜单外）。
pub(crate) fn cat_menu_item_at(menu: &CatMenu, w: f32, h: f32, x: f32, y: f32) -> Option<usize> {
    let (_, items) = cat_menu_geom(menu, w, h);
    items.iter().position(|r| hit(*r, x, y))
}

/// 画在正文最上层：归类菜单（F-3）。与插件下拉同一套观感（overlay_card + 悬停底色）。
pub(crate) fn draw_cat_menu(p: &P<'_>, w: f32, h: f32, menu: &CatMenu) {
    let (m, items) = cat_menu_geom(menu, w, h);
    p.overlay_card(m, R_CONTROL);
    for (i, ir) in items.iter().enumerate() {
        if menu.hover == Some(i) {
            p.fill(*ir, &p.br.accent_soft);
        }
        p.text(
            CAT_MENU_ITEMS[i],
            rect(ir.left + 8.0, ir.top + 3.0, ir.right - ir.left - 16.0, 18.0),
            &p.fmt.caption,
            &p.br.fg,
        );
    }
}
