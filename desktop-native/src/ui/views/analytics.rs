//! 分析页视图：周期药丸下的四档（趋势 / 小时 / 星期 / 热力）分发与四张图的绘制
//! （O1.1 从 main.rs 拆出，纯搬家不改逻辑）。
use crate::data::{self, Snapshot};
use crate::ui::theme::with_alpha;
use crate::ui::widgets::{
    axis_top, gap_note, heat_geom, hourly_bar_slot, hourly_plot, line_grid_y, line_point_x,
    line_point_y, line_tick_value, plot_height, plot_width, rect, share_text, thousands,
    weekday_bar_height,
};
use crate::{
    analytics_content, atab_tabs, chart_card, chart_tip, goal_dot_states, goal_strip_rect,
    heat_keys, line_plot, period_text, Ctl, ViewState, ATABS, P, R_CARD, R_CONTROL, R_MICRO,
    WEEKDAY_VALUE_HEADROOM,
};
use focusflow_core::db::queries;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows_numerics::Vector2;

pub(crate) fn draw_analytics(p: &P<'_>, w: f32, h: f32, snap: &Snapshot, vs: ViewState) {
    draw_goal_strip(p, goal_strip_rect(w), snap);
    let m = 16.0;
    for (i, label) in ATABS.iter().enumerate() {
        let r = atab_tabs()[i];
        let active = vs.atab == i;
        if active {
            p.round(r, R_CONTROL, &p.br.accent, None);
        } else {
            p.round(r, R_CONTROL, &p.br.card, Some(&p.br.border));
            if vs.ctl == Some(Ctl::ATab(i as u8)) {
                p.round(r, R_CONTROL, &p.br.hover, None);
            }
        }
        p.text(
            label,
            rect(r.left, r.top, r.right - r.left, r.bottom - r.top),
            &p.fmt.tab,
            if active { &p.br.white } else { &p.br.muted },
        );
    }

    let content = analytics_content(w, h);
    // 四张图读**同一个**矩形（`chart_card`）。热力板从前自己拿整块 `content`，
    // 与另外三张各走各的 ⇒ 默认窗口下切子页签时卡片高度从 300 跳到 552。
    let card = chart_card(content);
    match vs.atab {
        0 => {
            // 趋势图：与排行页右侧那张同一个画函数，这里只是给它整块宽度。
            draw_line_chart(p, card, snap, vs.chart_hover);
        }
        1 => {
            draw_hourly(p, card, snap, vs.chart_hover);
        }
        2 => {
            // 星期分布不接悬停：那七根的数本来就已经印在每根柱顶上了，压上去再读一遍
            // 是装饰，不是读数。
            draw_weekday(p, card, snap);
        }
        _ => {
            draw_heat(p, card, snap, vs.heat_hover);
        }
    }
    let _ = m;
}

/// 星期分布。
pub(crate) fn draw_weekday(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot) {
    p.card(r, R_CARD);
    let pad = 16.0;
    p.text(
        "星期分布",
        rect(r.left + pad, r.top + 14.0, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &format!("按{}统计", data::window_text(snap.period)),
        rect(r.right - pad - 140.0, r.top + 16.0, 140.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    // 星期分布是从每日序列聚合出来的 ⇒ 它认领的是每日趋势那一句。
    let weekday_gaps = gap_note(&snap.gaps, queries::DOMAIN_DAILY);
    if !weekday_gaps.is_empty() {
        p.text(
            &weekday_gaps,
            rect(
                r.left + pad,
                r.top + 36.0,
                (r.right - r.left) - pad * 2.0,
                14.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    let plot = rect(
        r.left + pad,
        r.top + 54.0,
        (r.right - r.left) - pad * 2.0,
        (r.bottom - r.top) - 96.0,
    );
    let max = snap.weekday.iter().cloned().max().unwrap_or(0).max(1) as f32;
    let n = 7;
    let gap = 12.0;
    let bw = ((plot_width(plot) - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
    let labels = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
    for (i, (&label, &count)) in labels.iter().zip(snap.weekday.iter()).enumerate() {
        let v = count as f32;
        let hh = weekday_bar_height(v, max, plot_height(plot));
        let x = plot.left + i as f32 * (bw + gap);
        let bar = rect(x, plot.bottom - hh, bw, hh);
        // 周末用绿色、工作日用强调色 —— 两套主题里都是这两个令牌。
        let base_c = if i >= 5 { p.pal.success } else { p.pal.accent };
        if let Some(b) = p.brush(with_alpha(base_c, 0.85)) {
            p.round(bar, R_MICRO, &b, None);
        }
        p.text(
            label,
            rect(x, plot.bottom + 6.0, bw, 16.0),
            &p.fmt.caption_center,
            &p.br.muted,
        );
        p.text(
            // 居中的一档越界是两头都跑，七位数字在窄窗口就会与邻柱的数字叠在一起。
            &p.clip(&thousands(count.max(0) as u64), &p.fmt.center_small, bw),
            rect(x, plot.bottom - hh - WEEKDAY_VALUE_HEADROOM, bw, 16.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
}

pub(crate) fn draw_heat(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot, hover: Option<usize>) {
    p.card(r, R_CARD);
    p.text(
        "键盘热力",
        rect(r.left + 16.0, r.top + 14.0, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &format!(
            "按{}统计 · 前 {} 键",
            period_text(snap.period),
            data::RANK_DISPLAY_MAX
        ),
        rect(r.right - 16.0 - 260.0, r.top + 16.0, 260.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    // 次数：AltGr 与「右Alt」是同一个物理键，合并（charts.js 里的 KH_ALIASES）。
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for (k, v) in &snap.rank {
        let name: &str = if k == "AltGr" { "右Alt" } else { k.as_str() };
        *counts.entry(name).or_insert(0) += *v;
    }
    let keys = heat_keys();
    let max = keys
        .iter()
        .map(|k| counts.get(k.name).copied().unwrap_or(0))
        .max()
        .unwrap_or(0)
        .max(1) as f32;
    let (u, ox, oy) = heat_geom(r);
    // 悬停那格的占比分母：与板上这些格子同一个出处（`snap.rank` 那一趟读回来的键鼠总数）。
    // 卡片那个 `period_total` 里还含着没落库的增量，而榜里的行不含 —— 拿它当分母，
    // 每个键帽的占比都按那批增量的比例偏小，且屏上不会说为什么。
    let total = snap.rank_share_base().max(0);

    for (i, k) in keys.iter().enumerate() {
        let count = counts.get(k.name).copied().unwrap_or(0);
        let base = rect(ox + k.x * u, oy + k.y * u, k.w * u - 2.0, k.h * u - 2.0);
        p.round(base, R_MICRO, &p.br.card, Some(&p.br.grid));
        if count > 0 {
            let heat = 0.06 + 0.8 * (count as f32 / max).min(1.0);
            if let Some(b) = p.brush(with_alpha(p.pal.accent, heat)) {
                p.round(base, R_MICRO, &b, None);
            }
        }
        if hover == Some(i) {
            p.round(base, R_MICRO, &p.br.card, Some(&p.br.accent));
        }
        // 键帽窄（鼠标簇、方向键）就换小一号字。
        let fmt = if base.right - base.left < 34.0 {
            &p.fmt.center_tiny
        } else {
            &p.fmt.center_small
        };
        // 换了小一号字还装不下就**不画标签**，只留颜色。
        //
        // 这一档的 `DrawText` 是 `NO_WRAP` 且不按矩形裁切，字放不下不是被截断而是照画到
        // 隔壁键帽上。矮窗口下热力板被压得很小（960×480 时内容区只有 172 高，扣掉标题与
        // 图例那 104 px 只剩 68 px 给整块键盘，一个键帽不到 8 px 宽），从前这里就是一片
        // 互相压住的字 —— 颜色本来就把"按得多不多"说清了，读不出键名时不画比画成一团强。
        // 判据走 `p.fits`：居中档直接量回来是 0，拿它比永远是"装得下"。
        let cap_w = base.right - base.left;
        if p.fits(k.label, fmt, cap_w) {
            p.text(
                k.label,
                base,
                fmt,
                if count > 0 { &p.br.fg } else { &p.br.muted },
            );
        }
    }

    // 图例
    let ly = r.bottom - 40.0;
    p.text(
        "次数",
        rect(r.left + 16.0, ly + 4.0, 34.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    for i in 0..5 {
        let t = i as f32 / 4.0;
        if let Some(b) = p.brush(with_alpha(p.pal.accent, 0.06 + 0.8 * t)) {
            p.round(
                rect(r.left + 54.0 + i as f32 * 18.0, ly + 4.0, 14.0, 14.0),
                R_MICRO,
                &b,
                None,
            );
        }
    }
    p.text(
        "少",
        rect(r.left + 54.0 + 5.0 * 18.0 + 2.0, ly + 4.0, 20.0, 14.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    // 板上没摆的键汇总成一句：这一句的范围是**榜上那些行**（面板标题写的"前 N 键"就是它），
    // 榜外那些种类不在这里 —— 它们既进不了板上的格子，也不进这一句的个数与次数。
    // 原先这句注释写的是"不静默丢数据"，那是许愿：拿截断后的榜算"其它按键"本身就是丢。
    let board: std::collections::HashSet<&str> = keys.iter().map(|k| k.name).collect();
    let (mut other_n, mut other_c) = (0usize, 0i64);
    for (k, v) in &snap.rank {
        let name: &str = if k == "AltGr" { "右Alt" } else { k.as_str() };
        if !board.contains(name) {
            other_n += 1;
            other_c += *v;
        }
    }
    let line = hover
        .and_then(|i| {
            keys.get(i)
                .map(|k| (k, counts.get(k.name).copied().unwrap_or(0)))
        })
        .map(|(k, c)| {
            format!(
                "{} · {} 次 · {}",
                k.name,
                thousands(c.max(0) as u64),
                share_text(c, total)
            )
        })
        .unwrap_or_else(|| format!("其它按键：{other_n} 个 · {other_c} 次（板上没摆的键）"));
    p.text(
        &line,
        rect(r.left + 170.0, ly + 4.0, r.right - r.left - 194.0, 16.0),
        &p.fmt.small,
        &p.br.muted,
    );
}

pub(crate) fn draw_line_chart(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot, hover: Option<usize>) {
    p.card(r, R_CARD);
    let pad = 12.0;
    p.text(
        "每日活跃趋势",
        rect(r.left + pad, r.top + pad, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &data::window_text(snap.period),
        rect(r.right - pad - 90.0, r.top + pad + 2.0, 90.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    let daily_gaps = gap_note(&snap.gaps, queries::DOMAIN_DAILY);
    if !daily_gaps.is_empty() {
        p.text(
            &daily_gaps,
            rect(
                r.left + pad,
                r.top + 32.0,
                (r.right - r.left) - pad * 2.0,
                14.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    let plot = line_plot(r);
    // 网格压到 55% 透明：四条同样的线一起抢，折线反而不显眼。
    let grid_weak = p.brush(with_alpha(p.pal.grid, 0.55));
    for i in 0..=4 {
        let y = line_grid_y(plot, i);
        if let Some(g) = &grid_weak {
            p.line(plot.left, y, plot.right, y, g, 1.0);
        }
    }

    let series = &snap.daily;
    let peak = series.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1);
    // 点高与纵轴刻度共用这一个顶格：以前点高按 `峰 × 1.12`、刻度按 `峰 × 分数` 念，
    // 于是顶格那条线写着峰值、实际对应的是 1.12 倍 —— 整条纵轴每一档都少报约 12%，
    // 而"峰刚好贴着顶格"看着像对的，只有拿刻度反推高度才看得出来。
    let top = axis_top(peak);
    let n = series.len();
    let pt = |i: usize| {
        let v = series.get(i).map(|(_, v)| *v).unwrap_or(0);
        Vector2 {
            X: line_point_x(plot, n, i),
            Y: line_point_y(plot, top, v),
        }
    };
    let pts: Vec<Vector2> = (0..n).map(pt).collect();
    p.area(&pts, plot);
    for i in 1..n {
        let a = pt(i - 1);
        let b = pt(i);
        unsafe {
            p.rt.DrawLine(a, b, &p.br.accent, 2.0, None);
        }
    }
    // 「今日」那一档窗口只有一天：线画不出来，点必须画 —— 否则这一档整张图是空的，
    // 看着像"没数据"而不是"一天看不出趋势"。
    if n == 1 {
        let c = pt(0);
        p.round(
            rect(c.X - 4.0, c.Y - 4.0, 8.0, 8.0),
            R_MICRO,
            &p.br.accent,
            None,
        );
    }
    // 纵轴：从上往下是顶格 → 0，四等分。刻度与网格线走同一个 `line_grid_y`。
    for i in 0..=4 {
        let y = line_grid_y(plot, i);
        p.text(
            &thousands(line_tick_value(top, i).max(0) as u64),
            rect(plot.left - 48.0, y - 7.0, 44.0, 14.0),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
    if let Some((first, _)) = series.first() {
        // 窗口起点就是序列第一项交回的那串日期，不在这儿按长度反推。
        let left = first.chars().skip(5).collect::<String>();
        p.text(
            // 这一格只有 60 px，而串是库里交回的那一项日期：不是 `YYYY-MM-DD` 形状时
            // （导入的旧库、带时间的日期）整串会画进第一根柱子里。
            &p.clip(&left, &p.fmt.caption, 60.0),
            rect(plot.left, plot.bottom + 4.0, 60.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
    p.text(
        "今天",
        rect(plot.right - 30.0, plot.bottom + 4.0, 30.0, 14.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    // 光标压在哪一天：把那一点圈出来，读数贴着它画（旧 WebView 三张图都有这枚 tip，
    // 换原生时只留了热力板那一处）。
    if let Some(i) = hover {
        if let Some((d, v)) = series.get(i) {
            let c = pt(i);
            p.round(
                rect(c.X - 5.0, c.Y - 5.0, 10.0, 10.0),
                R_MICRO,
                &p.br.accent,
                None,
            );
            chart_tip(
                p,
                r,
                c,
                &format!("{} · {} 次", d, thousands((*v).max(0) as u64)),
            );
        }
    }
}

pub(crate) fn draw_hourly(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot, hover: Option<usize>) {
    p.card(r, R_CARD);
    let pad = 12.0;
    p.text(
        "小时分布",
        rect(r.left + pad, r.top + pad, 120.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &data::window_text(snap.period),
        rect(r.right - pad - 90.0, r.top + pad + 2.0, 90.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    let hourly_gaps = gap_note(&snap.gaps, queries::DOMAIN_HOURLY);
    if !hourly_gaps.is_empty() {
        p.text(
            &hourly_gaps,
            rect(
                r.left + pad,
                r.top + 30.0,
                (r.right - r.left) - pad * 2.0,
                14.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    let plot = hourly_plot(r);
    let values = &snap.hourly;
    let max = values.iter().cloned().fold(0_i64, i64::max).max(1) as f32;
    let n = values.len().max(1);
    for (i, v) in values.iter().enumerate() {
        let hp = (*v as f32 / max) * plot_height(plot);
        let (x, bw) = hourly_bar_slot(plot, n, i);
        let bar = rect(x, plot.bottom - hp, bw, hp);
        if let Some(b) = p.brush(p.pal.accent) {
            p.round(bar, R_MICRO, &b, None);
        }
        // 压住的那一根：**只描一圈，不重填**。以前照抄热力板那套"填卡片底色 + 描边"，
        // 键帽本来就是空的所以没事，柱状图里这一填就比邻柱更淡，一眼像"这一小时没数据"。
        if hover == Some(i) {
            if let Some(ghost) = p.brush(with_alpha(p.pal.accent, 0.0)) {
                p.round(
                    rect(x - 2.0, plot.bottom - hp - 2.0, bw + 4.0, hp + 4.0),
                    R_MICRO,
                    &ghost,
                    Some(&p.br.accent),
                );
            }
        }
    }
    if let Some(i) = hover {
        if let Some(v) = values.get(i) {
            let (x, bw) = hourly_bar_slot(plot, n, i);
            let hp = (*v as f32 / max) * plot_height(plot);
            chart_tip(
                p,
                r,
                Vector2 {
                    X: x + bw / 2.0,
                    Y: plot.bottom - hp,
                },
                &format!("{i}时 · {} 次", thousands((*v).max(0) as u64)),
            );
        }
    }
    for i in (0..n).step_by(4) {
        let (x, bw) = hourly_bar_slot(plot, n, i);
        p.text(
            &format!("{i}"),
            rect(x + bw / 2.0 - 12.0, plot.bottom + 2.0, 24.0, 14.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
}

/// 每日目标条：今日进度 / 连续打卡 / 。
pub(crate) fn draw_goal_strip(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot) {
    p.card(r, R_CARD);
    let pad = 14.0;
    let Some(g) = &snap.goal else {
        p.text(
            "每日目标读不出来（这一轮统计没答上来）",
            rect(
                r.left + pad,
                r.top + 14.0,
                r.right - r.left - pad * 2.0,
                18.0,
            ),
            &p.fmt.caption,
            &p.br.muted,
        );
        return;
    };
    let goal = g.goal.max(1);
    let today = snap.today.max(0);
    let met = today >= goal;

    p.text(
        // 这一句只给 150 DIP，进度条从 r.left + pad + 158 起画 —— 七位今日 + 七位目标
        // 就 ~170 px，数字会压在条子上。夹取留头也留尾，尾巴是那个目标值。
        &p.clip(
            &format!(
                "今日 {} / {}",
                thousands(today as u64),
                thousands(goal as u64)
            ),
            &p.fmt.body,
            150.0,
        ),
        rect(r.left + pad, r.top + 14.0, 150.0, 18.0),
        &p.fmt.body,
        &p.br.fg,
    );

    let dots_w = 7.0 * 14.0 + 6.0 * 3.0;
    let dots_x = r.right - pad - dots_w;
    let bar_x = r.left + pad + 158.0;
    // 右边留给「连续打。
    let bar = rect(bar_x, r.top + 19.0, (dots_x - bar_x - 214.0).max(40.0), 8.0);
    p.round(bar, R_MICRO, &p.br.grid, None);
    let pct = (today as f32 / goal as f32).clamp(0.0, 1.0);
    if pct > 0.0 {
        p.round(
            rect(bar.left, bar.top, (bar.right - bar.left) * pct, 8.0),
            R_MICRO,
            if met { &p.br.success } else { &p.br.accent },
            None,
        );
    }

    p.text(
        // 右对齐 ⇒ 越界是往左跑，而左边 8 px 就是进度条：五位数打卡 + 五位数最长就顶到条上。
        &p.clip(
            &format!("连续打卡 {} 天 · 近一年最长 {} 天", g.streak, g.best),
            &p.fmt.caption_right,
            198.0,
        ),
        rect(dots_x - 206.0, r.top + 14.0, 198.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    // 今天那一格跟着进度条那份读数走（理由见 `goal_dot_states`）：绿条配灰点是屏上自相矛盾。
    // 今天那一格跟着进度条那份读数走（理由见 `goal_dot_states`）：绿条配灰点是屏上自相矛盾。
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    for (i, dmet) in goal_dot_states(g, &today_str, met)
        .iter()
        .enumerate()
        .take(7)
    {
        let dot = rect(dots_x + i as f32 * 17.0, r.top + 16.0, 14.0, 14.0);
        p.round(
            dot,
            R_MICRO,
            if *dmet { &p.br.success } else { &p.br.grid },
            None,
        );
    }
}
