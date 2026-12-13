//! 分析页视图：周期药丸下的七档（趋势 / 小时 / 星期 / 热力 / 日历 / 节奏 / 专注）分发
//! 与各张图的绘制（O1.1 从 main.rs 拆出，纯搬家不改逻辑）。
use crate::data::{self, Snapshot};
use crate::ui::theme::with_alpha;
use crate::ui::widgets::{
    axis_top, bar_slot, calendar_cell, calendar_first_offset, calendar_geom, calendar_level,
    calendar_weekday, gap_note, heat_geom, hourly_bar_slot, hourly_plot, line_grid_y, line_point_x,
    line_point_y, line_tick_value, local_weekday, plot_height, plot_width, rect, rhythm_cell,
    rhythm_geom, rhythm_peak, rhythm_tip_text, rhythm_top, rhythm_total, rhythm_weekend,
    rhythm_work_hours, share_text, thousands, weekday_bar_height, CALENDAR_MONTH_MIN_H, WEEKDAY_CN,
};
use crate::{
    analytics_content, atab_tabs, chart_card, chart_tip, chart_tip_w, goal_dot_states,
    goal_strip_rect, heat_keys, line_plot, period_text, Ctl, ViewState, ATABS, P, R_CARD,
    R_CONTROL, R_MICRO, WEEKDAY_VALUE_HEADROOM,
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
        // 热力板读的是「键位」，日历读的是「日期」，节奏读的是「星期×小时」：三张图的
        // 悬停下标各走各的字段，所以这里按子页签分开派发，别合并成一个兜底分支。
        3 => {
            draw_heat(p, card, snap, vs.heat_hover);
        }
        4 => {
            draw_calendar(p, card, snap, vs.chart_hover);
        }
        // 「专注」是 F-3 的 V1：只回答当前周期三类怎么分（不画按天趋势）。
        6 => {
            draw_categories(p, card, snap);
        }
        _ => {
            draw_rhythm(p, card, snap, vs.chart_hover);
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

/// 四条占比行的起点：空态那两句提示占着 72..~114，条子必须落在它下面。
///
/// 抽出来只为能被用例钉住 —— 这条是第一次拿真窗口截图验收时撞出来的：
/// 提示文字与「专注」标签叠成一片，编译、单测、门禁都不会红。
pub(crate) fn category_rows_top(any_classified: bool, note_y: f32, card_top: f32) -> f32 {
    let y = (note_y + 10.0).max(card_top + 64.0);
    if any_classified {
        y
    } else {
        y.max(card_top + 122.0)
    }
}

/// 四条占比之和必须正好是 100.0：逐行四舍五入会给出 13.4 + 26.2 + 60.5 = 100.1，
/// 屏上看起来像算错了（时长本身是对的，错的是四个独立取整）。
///
/// 做法：先各自取到一位小数，再把差出来的 0.1 补给最大的那一桶 —— 最大桶的基数大，
/// 0.1 与它的真实占比差不超过 0.05 个百分点；`adds_up()` 钉的是时长，这里钉的是显示。
pub(crate) fn category_shares(parts: [i64; 4], total: i64) -> [f64; 4] {
    if total <= 0 {
        return [0.0; 4];
    }
    let mut out = [0.0f64; 4];
    for (i, part) in parts.iter().enumerate() {
        out[i] = (*part as f64 / total as f64 * 1000.0).round() / 10.0;
    }
    let diff = ((100.0 - out.iter().sum::<f64>()) * 10.0).round() / 10.0;
    if diff.abs() >= 0.05 {
        let biggest = parts
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| **v)
            .map(|(i, _)| i)
            .unwrap_or(0);
        out[biggest] = ((out[biggest] + diff) * 10.0).round() / 10.0;
    }
    out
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

/// 活跃节奏：7 行（周一..周日）× 24 列（0..23 点）的网格，深浅按「占最忙那一格
/// 多少」分四档（与日历同一把 `calendar_level` 尺子）。
///
/// 与「小时」「星期」两张图的分工：那两张各自把另一维加总掉了 —— 小时那一屏说
/// 「10 点总共多忙」，星期那一屏说「周三总共多忙」；只有两维同时留着，才看得出
/// 「周三 10 点」这种真正可以安排的位置。它跟随顶部周期，与小时图同一个窗口。
pub(crate) fn draw_rhythm(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot, hover: Option<usize>) {
    p.card(r, R_CARD);
    p.text(
        "活跃节奏",
        rect(r.left + 16.0, r.top + 14.0, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    let note = format!("{} · 周一至周日 × 小时", data::window_text(snap.period));
    let note_w = 240.0;
    p.text(
        &p.clip(&note, &p.fmt.caption_right, note_w),
        rect(r.right - 16.0 - note_w, r.top + 16.0, note_w, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    // 与小时图同一道缺口：网格与「小时」是同一趟读，有年份没读上来时两边一起是下界。
    let gap = gap_note(&snap.gaps, queries::DOMAIN_HOURLY);
    if !gap.is_empty() {
        p.text(
            &p.clip(
                &format!("这一轮的每小时序列没读全 —— 浅色格子只是没读到：{gap}"),
                &p.fmt.caption,
                (r.right - r.left) - 32.0,
            ),
            rect(r.left + 16.0, r.top + 34.0, (r.right - r.left) - 32.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    let g = rhythm_geom(r);
    let total = rhythm_total(&snap.rhythm);
    let max = snap
        .rhythm
        .iter()
        .flatten()
        .copied()
        .max()
        .unwrap_or(0)
        .max(1);

    // 与日历共用同一张四档 alpha 表：同一份「深一格代表什么」不许在两张图上说两遍。
    const LEVEL_ALPHA: [f32; 5] = [0.0, 0.28, 0.50, 0.72, 1.0];
    for idx in 0..168usize {
        let cell = rhythm_cell(&g, idx);
        let count = snap.rhythm[idx / 24][idx % 24];
        let lvl = calendar_level(count, max) as usize;
        if lvl == 0 {
            p.round(cell, R_MICRO, &p.br.grid, None);
        } else if let Some(b) = p.brush(with_alpha(p.pal.accent, LEVEL_ALPHA[lvl])) {
            p.round(cell, R_MICRO, &b, None);
        }
    }
    // 「我现在在哪」：今天这一行 + 当前这一小时描一圈，与日历那圈同一个理由 ——
    // 168 个格子长得都一样，不标一下很难一眼找到自己。悬停那一圈另用主色，
    // 两者可能落在同一格上。
    let now_wd = local_weekday();
    let now_hour = chrono::Timelike::hour(&chrono::Local::now()) as usize;
    if now_hour < 24 {
        p.outline(
            rhythm_cell(&g, now_wd * 24 + now_hour),
            R_MICRO,
            &p.br.fg,
            1.0,
        );
    }
    if let Some(i) = hover {
        if i < 168 {
            p.outline(rhythm_cell(&g, i), R_MICRO, &p.br.accent, 1.5);
        }
    }

    // 小时刻度画在网格**上方**：底部那两行留给峰值与占比，挤在一起会读成一句话。
    // 24 个刻度在 960 宽下还有 36 px 一格，每 3 小时标一个；再窄就每 6 小时。
    if g.step_x >= 16.0 {
        let every = if g.step_x >= 26.0 { 3 } else { 6 };
        for hour in (0..24).step_by(every) {
            let x = g.plot.left + hour as f32 * g.step_x;
            p.text(
                &format!("{hour}"),
                rect(x - 8.0, g.plot.top - 16.0, 16.0, 14.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    // 星期标签：行高够就七行全标，不够只标一/三/五/日（与日历那条同一个做法）。
    if g.step_y >= 11.0 {
        for (row, label) in WEEKDAY_CN.iter().enumerate() {
            let y = g.plot.top + row as f32 * g.step_y + (g.cell_h - 14.0) / 2.0;
            p.text(
                label,
                rect(g.plot.left - 36.0, y, 32.0, 14.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    } else {
        for (row, label) in [(0usize, "一"), (2, "三"), (4, "五"), (6, "日")] {
            let y = g.plot.top + row as f32 * g.step_y + (g.cell_h - 14.0).max(0.0) / 2.0;
            p.text(
                label,
                rect(g.plot.left - 20.0, y, 16.0, 14.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    let fy = g.plot.bottom + 8.0;
    // 图例（少 → 多）放右边，峰值那句放左边：两段都定宽，不做「谁先占满」的竞争。
    let legend_w = 92.0;
    let lx = r.right - 16.0 - legend_w;
    if fy + 14.0 <= r.bottom - 4.0 {
        p.text("少", rect(lx, fy, 14.0, 14.0), &p.fmt.caption, &p.br.muted);
        for (lvl, alpha) in LEVEL_ALPHA.iter().enumerate().skip(1) {
            let sw = rect(lx + 16.0 + (lvl - 1) as f32 * 14.0, fy + 2.0, 10.0, 10.0);
            if let Some(b) = p.brush(with_alpha(p.pal.accent, *alpha)) {
                p.round(sw, R_MICRO, &b, None);
            }
        }
        p.text(
            "多",
            rect(lx + 16.0 + 4.0 * 14.0 + 2.0, fy, 14.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );

        let peak_text = match rhythm_peak(&snap.rhythm) {
            Some((wd, hour, count)) => format!(
                "峰值：{} {} 点 · {} 次 · {}（占本窗口）",
                WEEKDAY_CN[wd],
                hour,
                thousands(count.max(0) as u64),
                share_text(count, total)
            ),
            None => "暂无数据（这一周期还没有已落库的键鼠记录）".to_string(),
        };
        let peak_w = (lx - 12.0 - g.plot.left).max(80.0);
        p.text(
            &p.clip(&peak_text, &p.fmt.caption, peak_w),
            rect(g.plot.left, fy, peak_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 第二行：工作日 9–18 点与周末各占多少。它回答的是「我的活跃是不是都挤在工作时间」
    // —— 峰值只说明最忙的一格，这一句说明整张图的形状。矮窗口里放不下就整行撤掉。
    let wy = fy + 18.0;
    if wy + 16.0 <= r.bottom - 4.0 {
        let (work, all) = rhythm_work_hours(&snap.rhythm);
        let weekend = rhythm_weekend(&snap.rhythm);
        let line = format!(
            "工作日 9–18 点占 {} · 周末占 {} · 合计 {} 次",
            share_text(work, all),
            share_text(weekend, all),
            thousands(total.max(0) as u64)
        );
        p.text(
            &p.clip(&line, &p.fmt.caption, (r.right - r.left) - 32.0),
            rect(r.left + 16.0, wy, (r.right - r.left) - 32.0, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 再往下：最活跃的三个时段。峰值只给第一名，这一小段把「另外两个值得安排的位置」
    // 也说出来；矮窗口里 4 行放不下就整段撤掉（不画半截）。
    let ty = wy + 20.0;
    if ty + 4.0 * 17.0 <= r.bottom - 8.0 {
        let top = rhythm_top(&snap.rhythm, 3);
        if !top.is_empty() {
            p.text(
                "最活跃的三个时段",
                rect(r.left + 16.0, ty, (r.right - r.left) - 32.0, 16.0),
                &p.fmt.caption,
                &p.br.fg,
            );
            for (i, &(wd, hour, count)) in top.iter().enumerate() {
                let row_y = ty + 17.0 + i as f32 * 17.0;
                let line = format!("{}. {}", i + 1, rhythm_tip_text(wd, hour, count, total));
                p.text(
                    &p.clip(&line, &p.fmt.caption, (r.right - r.left) - 32.0),
                    rect(r.left + 16.0, row_y, (r.right - r.left) - 32.0, 16.0),
                    &p.fmt.caption,
                    &p.br.muted,
                );
            }
        }
    }

    if let Some(i) = hover {
        if let Some(&count) = snap.rhythm.get(i / 24).and_then(|row| row.get(i % 24)) {
            let cell = rhythm_cell(&g, i);
            chart_tip_w(
                p,
                r,
                Vector2 {
                    X: cell.right,
                    Y: cell.top,
                },
                &rhythm_tip_text(i / 24, i % 24, count, total),
                210.0,
            );
        }
    }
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

/// 活跃日历：近一年每天一格，深浅按当天次数占「最忙那天」的比例分四档。
///
/// 这一屏**不跟随顶部周期**（它数的就是近一年），标题右边那半句自己说窗口；
/// 数据来自 `Snapshot::calendar` —— 给打卡条的那一趟宽段查询，没为它多扫一遍库。
/// 所以它与打卡条共用同一道读数闸：宽段有年份没读上来时 `snap.goal` 是 `None`，
/// 这里必须点名「空格只是没读到」，不许把读不来画成「那天没活跃」。
pub(crate) fn draw_calendar(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot, hover: Option<usize>) {
    p.card(r, R_CARD);
    p.text(
        "活跃日历",
        rect(r.left + 16.0, r.top + 14.0, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    let note_w = ((r.right - r.left) - 200.0).max(80.0);
    p.text(
        &p.clip(
            "近一年 · 每格一天（不跟随上方周期）",
            &p.fmt.caption_right,
            note_w,
        ),
        rect(r.right - 16.0 - note_w, r.top + 16.0, note_w, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    if snap.calendar.is_empty() {
        p.text(
            "暂无数据",
            rect(r.left + 16.0, r.top + 54.0, 200.0, 20.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        return;
    }
    if snap.goal.is_none() {
        // 与打卡条同一道闸（`data::goal_reading_blocked`）：宽段有年份没读上来时，
        // 空格只是「没读到」，不许画成「那天没活跃」。
        p.text(
            "这一年的每日序列这一轮没读全 —— 浅色与空格只是没读到的那几天",
            // 高 14 而不是 16：下沿正好停在月份标签那一行之上（卡片顶 +48），
            // 矮窗口里这两句本来就要挤在一起。
            rect(r.left + 16.0, r.top + 34.0, (r.right - r.left) - 32.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    let n = snap.calendar.len();
    let g = calendar_geom(r, n, calendar_first_offset(n, local_weekday()));
    let max = snap
        .calendar
        .iter()
        .map(|(_, c)| *c)
        .max()
        .unwrap_or(0)
        .max(1);

    // 0 档画网格底色（「这天没记录」），1..4 档按强度叠主色。四档的 alpha 与图例那一排
    // 共用下面这张表 —— 图例里深一格、格子里浅一格就是两把尺子。
    const LEVEL_ALPHA: [f32; 5] = [0.0, 0.28, 0.50, 0.72, 1.0];
    for (i, (_, count)) in snap.calendar.iter().enumerate() {
        let cell = calendar_cell(&g, i);
        let lvl = calendar_level(*count, max) as usize;
        if lvl == 0 {
            p.round(cell, R_MICRO, &p.br.grid, None);
        } else if let Some(b) = p.brush(with_alpha(p.pal.accent, LEVEL_ALPHA[lvl])) {
            p.round(cell, R_MICRO, &b, None);
        }
    }
    // 今天那一格固定描一圈：一年的格子长得都一样，不标一下很难找到「我在哪」。
    // 这一圈与悬停那一圈分两个颜色 —— 两者可能同时落在同一格上。
    p.outline(calendar_cell(&g, n - 1), R_MICRO, &p.br.fg, 1.0);
    if let Some(i) = hover {
        // 悬停只描一圈、不重填：重填会把那一格的颜色改掉，读起来像「这天特别多」。
        p.outline(calendar_cell(&g, i), R_MICRO, &p.br.accent, 1.5);
    }

    // 月份标签：每月第一格所在的那一列上标一次；两枚靠太近（< 3 列）就不标，
    // 否则窄窗口下「5 月」「6 月」会叠成一团。格子太小（< 6 px）时整排撤掉。
    if g.cell >= 6.0 {
        let mut last_col: Option<usize> = None;
        let mut last_month = 0u32;
        for col in 0..g.cols {
            // 这一列里第一个"属于这段序列"的日子：第一列前面那几个空格要跳过。
            let first_idx = (col * 7).saturating_sub(g.offset);
            if first_idx >= n {
                break;
            }
            let Ok(d) = chrono::NaiveDate::parse_from_str(&snap.calendar[first_idx].0, "%Y-%m-%d")
            else {
                continue;
            };
            let m = chrono::Datelike::month(&d);
            if m == last_month {
                continue;
            }
            last_month = m;
            if let Some(prev) = last_col {
                if col - prev < 3 {
                    continue;
                }
            }
            last_col = Some(col);
            // 最右那一列贴着卡片边：标签要从右往左收，不然会画出卡片。
            let x = (g.plot.left + col as f32 * g.step).min(r.right - 16.0 - 46.0);
            p.text(
                &format!("{m}月"),
                rect(x, g.plot.top - 18.0, 44.0, 16.0),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    // 星期标签只标一/三/五/日四行：七行全标，在 10 px 高的格子上会挤成一列糊字。
    if g.cell >= 9.0 {
        for (row, label) in [(0usize, "一"), (2, "三"), (4, "五"), (6, "日")] {
            p.text(
                label,
                rect(
                    g.plot.left - 16.0,
                    g.plot.top + row as f32 * g.step + (g.cell - 12.0) / 2.0,
                    14.0,
                    14.0,
                ),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    // 图例：少 ■■■■ 多。矮窗口下没有位置就整条撤掉（画到卡片外比不画更糟）。
    let legend_y = g.plot.bottom + 10.0;
    if legend_y + 14.0 <= r.bottom - 10.0 {
        p.text(
            "少",
            rect(g.plot.left - 20.0, legend_y, 16.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        for (lvl, alpha) in LEVEL_ALPHA.iter().enumerate().skip(1) {
            let sw = rect(
                g.plot.left + (lvl - 1) as f32 * 14.0,
                legend_y + 1.0,
                10.0,
                10.0,
            );
            if let Some(b) = p.brush(with_alpha(p.pal.accent, *alpha)) {
                p.round(sw, R_MICRO, &b, None);
            }
        }
        p.text(
            "多",
            rect(g.plot.left + 4.0 * 14.0 + 2.0, legend_y, 16.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 年度小结：这一年里的四个数。没有这一行，这张卡下半截就是一大片空白 ——
    // 而「活了几天 / 达标几天 / 最长连了几天」正是日历读完之后紧接着要问的三个问题。
    let sum_y = legend_y + 26.0;
    if sum_y + 20.0 <= r.bottom - 10.0 {
        let active_days = snap.calendar.iter().filter(|(_, c)| *c > 0).count();
        let total: i64 = snap.calendar.iter().map(|(_, c)| *c).sum();
        let avg = total / n.max(1) as i64;
        let line = match snap.goal.as_ref() {
            Some(g0) => {
                let goal = g0.goal.max(1);
                let met_days = snap.calendar.iter().filter(|(_, c)| *c >= goal).count();
                // 序列是逐日连续的（core 的宽段查询会把没有记录的那天补成 0），
                // 所以在这一串下标上数连击与在日历上数连击是同一件事。
                let mut run = 0i64;
                let mut best = 0i64;
                for (_, c) in snap.calendar.iter() {
                    if *c >= goal {
                        run += 1;
                        best = best.max(run);
                    } else {
                        run = 0;
                    }
                }
                format!(
                    "活跃 {active_days} 天 · 达标 {met_days} 天 · 最长连续 {best} 天 · 日均 {} 次",
                    thousands(avg.max(0) as u64)
                )
            }
            // 目标读不出来时前三个数照给、后两个不念：那一句「达标 0 天」会把
            // 「没读到目标」说成「一天都没达标」。
            None => format!(
                "活跃 {active_days} 天 · 日均 {} 次（目标这一轮没读出来，达标与连续先不念）",
                thousands(avg.max(0) as u64)
            ),
        };
        p.text(
            &p.clip(&line, &p.fmt.caption, (r.right - r.left) - 32.0),
            rect(r.left + 16.0, sum_y, (r.right - r.left) - 32.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 趋势那一行：近 30 天与前 30 天比。日历回答「哪天练了」，这一句回答「最近是
    // 在往上走还是往下走」—— 一年图上看不出这一点，而它才是读完日历之后的问题。
    let trend_y = sum_y + 18.0;
    if trend_y + 18.0 <= r.bottom - 10.0 {
        p.text(
            &p.clip(
                &period_delta_text(&snap.calendar, 30),
                &p.fmt.caption,
                (r.right - r.left) - 32.0,
            ),
            rect(r.left + 16.0, trend_y, (r.right - r.left) - 32.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 月度柱：日历读的是「哪几天练了」，这一排读的是「这个月一共多少」——
    // 一张卡里两个粒度，正好把卡片剩下的高度用掉（不然大窗口下一整片空白）。
    let chart_top = trend_y + 30.0;
    let chart_h = ((r.bottom - 16.0) - chart_top).min(200.0);
    if chart_h >= CALENDAR_MONTH_MIN_H {
        let chart = rect(r.left + 16.0, chart_top, (r.right - r.left) - 32.0, chart_h);
        draw_month_bars(p, chart, &month_buckets(&snap.calendar));
    }

    if let Some(i) = hover {
        if let Some((date, count)) = snap.calendar.get(i) {
            let cell = calendar_cell(&g, i);
            let wd = calendar_weekday(date).map(|d| WEEKDAY_CN[d]).unwrap_or("—");
            // 宽度单独给：这条读数要一次放下「日期 + 星期几点 + 千分位次数」，
            // 150 那一档会把日期夹成「2026-…」，恰好把读了哪一天吃掉。
            chart_tip_w(
                p,
                r,
                Vector2 {
                    X: cell.right,
                    Y: cell.top,
                },
                &format!("{date} · {wd} · {} 次", thousands((*count).max(0) as u64)),
                210.0,
            );
        }
    }
}

/// 近 `days` 天合计与前 `days` 天合计：`(近段, 前段)`。
///
/// 序列是逐日连续的（宽段查询补零），所以按**行数**切而不是按日期比较：两端若各按
/// 字符串切，跨度不足时会把同一批天数数进两段。
pub(crate) fn period_delta(rows: &[(String, i64)], days: usize) -> (i64, i64) {
    let n = rows.len();
    let recent: i64 = rows[n.saturating_sub(days)..].iter().map(|(_, c)| *c).sum();
    let prior_end = n.saturating_sub(days);
    let prior_start = prior_end.saturating_sub(days);
    let prior: i64 = rows[prior_start..prior_end].iter().map(|(_, c)| *c).sum();
    (recent, prior)
}

/// 涨跌百分比：`(近段 - 前段) / 前段`。
///
/// 单开一条而不是在句子里直接写算式：`share_base_tests` 钉着「占比」的算式全仓只许
/// 出现一次（在 `share_text` 里）—— 那是**占比**，这里是**涨跌**，两者分母不是一回事。
/// 混在一次乘法除法写法里，那条守卫会把它们当成同一件事，而读代码的人也会。
fn change_pct(recent: i64, prior: i64) -> f64 {
    if prior <= 0 {
        return 0.0;
    }
    let ratio = recent as f64 / prior as f64;
    (ratio - 1.0) * 100.0
}

/// 日历底下那句趋势：近 30 天与前 30 天比。
///
/// 前一段是 0 时**不许**印「+100%」：那一段没有记录（换了电脑、库刚建）与"真的一次没按"
/// 在屏幕上不该得出同一个结论 —— 后者是数据，前者是没有数据。
pub(crate) fn period_delta_text(rows: &[(String, i64)], days: usize) -> String {
    let n = rows.len();
    if n < days * 2 || days == 0 {
        return format!("近 {days} 天的对比还凑不齐两段（库里只有 {n} 天）");
    }
    let (recent, prior) = period_delta(rows, days);
    if prior <= 0 {
        return format!(
            "近 {days} 天 {} 次 · 前 {days} 天没有记录，算不出涨跌",
            thousands(recent.max(0) as u64)
        );
    }
    let pct = change_pct(recent, prior);
    if pct.abs() < 0.5 {
        return format!(
            "近 {days} 天 {} 次 · 与前 {days} 天持平",
            thousands(recent.max(0) as u64)
        );
    }
    let arrow = if pct > 0.0 { "↑" } else { "↓" };
    format!(
        "近 {days} 天 {} 次 · 较前 {days} 天 {arrow} {:.0}%",
        thousands(recent.max(0) as u64),
        pct.abs()
    )
}

/// 把逐日序列按自然月合计：`[(YYYY-MM, 次数)]`，升序。
///
/// 序列本身是连续的（core 的宽段查询把没有记录的那天补成 0），所以这里只在**月份变**时
/// 起一格 —— 用 `date[..7]` 当分组键，不做日期换算，也就不会在月末/年界上错一格。
fn month_buckets(rows: &[(String, i64)]) -> Vec<(String, i64)> {
    let mut out: Vec<(String, i64)> = Vec::new();
    for (date, count) in rows {
        // `get(..7)` 而不是 `&date[..7]`：库里那一列被写坏成多字节文本时，按字节切会在
        // 非字符边界上 panic —— release 版 `panic = "abort"`，一次坏数据就让程序消失。
        let Some(key) = date.get(..7) else {
            continue;
        };
        match out.last_mut() {
            Some(last) if last.0.as_str() == key => last.1 += *count,
            _ => out.push((key.to_string(), *count)),
        }
    }
    out
}

/// 日历下面那一排月度柱：每月一根，最后一根是「本月至今」。
///
/// 与小时/星期那两张图同一套画法（`bar_slot`，柱顶念数值、柱底念标签），不接悬停：
/// 每根柱的数已经印在柱顶，压上去再读一遍是装饰。
fn draw_month_bars(p: &P<'_>, r: D2D_RECT_F, buckets: &[(String, i64)]) {
    p.text(
        "每月合计",
        rect(r.left, r.top, 160.0, 18.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            &format!("近 {} 个月 · 次数", buckets.len()),
            &p.fmt.caption_right,
            200.0,
        ),
        rect(r.right - 200.0, r.top + 2.0, 200.0, 16.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    // 上边 28：柱顶那个数字与标题同一档字，24 时最高那根的读数会贴在标题下面。
    let plot = rect(
        r.left,
        r.top + 28.0,
        r.right - r.left,
        (r.bottom - r.top) - 28.0 - 18.0,
    );
    if buckets.is_empty() || plot_height(plot) <= 0.0 {
        return;
    }
    let max = buckets.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1);
    let n = buckets.len();
    p.line(
        plot.left,
        plot.bottom,
        plot.right,
        plot.bottom,
        &p.br.grid,
        1.0,
    );
    for (i, (key, value)) in buckets.iter().enumerate() {
        let (x, bw) = bar_slot(plot, n, i, 10.0);
        let h = plot_height(plot) * (*value as f32 / max as f32);
        // 最后一根是「本月至今」——一个月还没过完，拿它跟整月比大小是必然偏小；
        // 单独给一个颜色，读者才知道那一根不该按同一条线读。
        let color = if i + 1 == n {
            with_alpha(p.pal.success, 0.85)
        } else {
            with_alpha(p.pal.accent, 0.85)
        };
        if *value > 0 {
            if let Some(b) = p.brush(color) {
                p.round(rect(x, plot.bottom - h, bw, h), R_MICRO, &b, None);
            }
        }
        p.text(
            &p.clip(&thousands((*value).max(0) as u64), &p.fmt.center_small, bw),
            rect(x, (plot.bottom - h - 16.0).max(plot.top), bw, 14.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
        let month: u32 = key.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(0);
        p.text(
            &format!("{month}月"),
            rect(x, plot.bottom + 2.0, bw, 14.0),
            &p.fmt.center_small,
            &p.br.muted,
        );
    }
}

/// 「专注」页：当前周期三类占比 + 未归类 + 每类 Top（F-3 V1）。
///
/// 三条口径写在这里：① 三类与未归类**相加必须等于应用总时长**（core `Split::adds_up`）；
/// ② 一个都没归类时说"尚未分类"，绝不印成三个 0%（那看起来像"你不专注"，实际是"没归过类"）；
/// ③ 归类文件损坏/读不出来时把那句话印在标题下面 —— 与"没归类"分开。
fn draw_categories(p: &P<'_>, r: D2D_RECT_F, snap: &Snapshot) {
    use crate::floating_render::fmt_duration;
    use focusflow_core::app_categories::Category;

    p.card(r, R_CARD);
    let pad = 16.0;
    let inner_w = (r.right - r.left) - pad * 2.0;
    p.text(
        "专注分布",
        rect(r.left + pad, r.top + 14.0, 160.0, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(
            &format!(
                "按{} · 已归类 {} 个应用",
                data::window_text(snap.period),
                snap.app_cats.len()
            ),
            &p.fmt.caption,
            260.0,
        ),
        rect(r.right - pad - 260.0, r.top + 16.0, 260.0, 18.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );

    let mut note_y = r.top + 36.0;
    if let Some(note) = &snap.app_cats_note {
        p.text(
            &p.clip(note, &p.fmt.caption, inner_w),
            rect(r.left + pad, note_y, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.danger,
        );
        note_y += 18.0;
    }
    if snap.app_unreadable {
        p.text(
            "应用时长没读全：下面的占比只按这一轮读到的那部分算",
            rect(r.left + pad, note_y, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        note_y += 18.0;
    }

    let split = snap.category_split();
    if split.total_secs <= 0 {
        p.text(
            "这一周期还没有应用时长",
            rect(r.left + pad, r.top + 72.0, inner_w, 20.0),
            &p.fmt.body,
            &p.br.muted,
        );
        return;
    }

    let any_classified = split.by_category.iter().any(|s| *s > 0);
    if !any_classified {
        p.text(
            "尚未分类：在「排行 → 应用」里右键一行即可归类",
            rect(r.left + pad, r.top + 72.0, inner_w, 20.0),
            &p.fmt.body,
            &p.br.fg,
        );
        p.text(
            &format!(
                "当前 {} 全部记为「未归类」，不计入任何一类",
                fmt_duration(split.total_secs)
            ),
            rect(r.left + pad, r.top + 96.0, inner_w, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 四行：三类 + 未归类。每行 = 标签 / 横条 / 时长与占比。
    let row_h = 44.0;
    let mut y = category_rows_top(any_classified, note_y, r.top);
    let bar_x = r.left + pad + 52.0;
    let value_w = 120.0;
    let bar_w = (inner_w - 52.0 - value_w).max(60.0);
    let rows = [
        (
            Category::Productive.label(),
            split.by_category[0],
            &p.br.accent,
        ),
        (Category::Neutral.label(), split.by_category[1], &p.br.muted),
        (
            Category::Distracting.label(),
            split.by_category[2],
            &p.br.danger,
        ),
        ("未归类", split.unclassified, &p.br.border),
    ];
    let shares = category_shares(
        [
            split.by_category[0],
            split.by_category[1],
            split.by_category[2],
            split.unclassified,
        ],
        split.total_secs,
    );
    for (i, (label, secs, color)) in rows.into_iter().enumerate() {
        p.text(
            label,
            rect(r.left + pad, y + 2.0, 44.0, 18.0),
            &p.fmt.caption,
            &p.br.fg,
        );
        let track = rect(bar_x, y + 7.0, bar_w, 10.0);
        p.round(track, R_MICRO, &p.br.header, None);
        let ratio = (secs as f32 / split.total_secs as f32).clamp(0.0, 1.0);
        if ratio > 0.0 {
            p.round(
                rect(bar_x, y + 7.0, (bar_w * ratio).max(2.0), 10.0),
                R_MICRO,
                color,
                None,
            );
        }
        p.text(
            &format!("{}  {:.1}%", fmt_duration(secs), shares[i]),
            rect(r.left + pad + inner_w - value_w, y + 2.0, value_w, 18.0),
            &p.fmt.caption_right,
            &p.br.fg,
        );
        y += row_h;
    }

    // 每类 Top：只列这一周期里真的占时间的应用，最多三个；放不下就不画（不叠字）。
    let mut tip_y = y + 6.0;
    let buckets = [
        (Category::Productive.label(), &split.top[0]),
        (Category::Neutral.label(), &split.top[1]),
        (Category::Distracting.label(), &split.top[2]),
        ("未归类", &split.top_unclassified),
    ];
    for (label, apps) in buckets {
        if apps.is_empty() || tip_y > r.bottom - 24.0 {
            continue;
        }
        let names = apps
            .iter()
            .map(|(a, s)| format!("{a} {}", fmt_duration(*s)))
            .collect::<Vec<_>>()
            .join(" · ");
        let text = format!("{label} Top：{names}");
        p.text(
            &p.clip(&text, &p.fmt.caption, inner_w),
            rect(r.left + pad, tip_y, inner_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        tip_y += 19.0;
    }
}
