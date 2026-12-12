//! 设备详情弹窗视图（O1.1 从 main.rs 拆出）。
use crate::ui::widgets::{bar_slot, plot_height, plot_width, rect, share_text, thousands};
use crate::{
    app_detail_rects, app_detail_sub, app_duration, day_detail_rects, day_metric_line, day_title,
    detail_rects, key_band, key_rows_that_fit, key_table_plan, period_text, P, R_CONTROL, R_MICRO,
    R_MODAL,
};
use focusflow_core::db::queries::{AppDetail, DayDetail, DeviceDetail};

pub(crate) fn draw_detail(p: &P<'_>, w: f32, h: f32, d: &DeviceDetail) {
    // 遮罩：整屏压暗，点击它等于关闭。
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, close) = detail_rects(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    p.text(
        "设备详情",
        rect(x, dialog.top + 14.0, 160.0, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.round(close, R_CONTROL, &p.br.header, None);
    p.text("✕", close, &p.fmt.center_small, &p.br.muted);

    // 弹窗里名字与副行共用同一个宽度：别名可到 24 个汉字，兜底名截到 40 字符，
    // 而"原名"那一行是把两者拼在一起说的 —— 不夹就越出卡片边、画到那层深色遮罩上。
    let detail_w = dialog.right - x - 20.0;
    p.text(
        &p.clip(&d.name, &p.fmt.body, detail_w),
        rect(x, dialog.top + 40.0, detail_w, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );

    let kind = match d.kind.as_str() {
        "mouse" => "鼠标",
        "keyboard" => "键盘",
        "hybrid" => "键鼠",
        _ => "未知",
    };
    let sub = if d.has_alias {
        format!("{kind} · 原名 {}", d.auto_name)
    } else {
        kind.to_string()
    };
    p.text(
        &p.clip(&sub, &p.fmt.caption, detail_w),
        rect(x, dialog.top + 62.0, detail_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let col2 = x + (dialog.right - dialog.left) * 0.52;
    let row = |label: &str, value: &str, cx: f32, yy: f32| {
        // 标签格 76 px、值格吃到弹窗右边减 100 —— 两格只差 6 px，标签一长就压住值。
        p.text(
            &p.clip(label, &p.fmt.caption, 76.0),
            rect(cx, yy, 76.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        p.text(
            &p.clip(value, &p.fmt.body, dialog.right - cx - 100.0),
            rect(cx + 82.0, yy, dialog.right - cx - 100.0, 18.0),
            &p.fmt.body,
            &p.br.fg,
        );
    };

    let y0 = dialog.top + 96.0;
    let step = 26.0;
    // 分母是 core 在这一趟一起交回的设备侧周期总数（`period_total`），与分子 `period_count`
    // 同一把尺子 —— 它不是屏上那张卡片用的键鼠总数，两回事（见 `data::Snapshot::device_total`
    // 头上那句为什么）。
    let share = share_text(d.period_count, d.period_total);
    row("今日", &thousands(d.today.max(0) as u64), x, y0);
    row("近 7 天", &thousands(d.week.max(0) as u64), x, y0 + step);
    row(
        "近 30 天",
        &thousands(d.month.max(0) as u64),
        x,
        y0 + step * 2.0,
    );
    row("全部", &thousands(d.all.max(0) as u64), x, y0 + step * 3.0);

    row(
        &period_text(d.period),
        &thousands(d.period_count.max(0) as u64),
        col2,
        y0,
    );
    row("占比", &share, col2, y0 + step);
    row(
        "排名",
        &if d.rank > 0 {
            format!("{} / {}", d.rank, d.device_count)
        } else {
            "—".to_string()
        },
        col2,
        y0 + step * 2.0,
    );
    row(
        "同类排名",
        &if d.kind_rank > 0 {
            format!("{} / {}", d.kind_rank, d.kind_count)
        } else {
            "—".to_string()
        },
        col2,
        y0 + step * 3.0,
    );

    row(
        "活跃天数",
        &format!("{} 天", d.active_days),
        x,
        y0 + step * 4.0,
    );
    row(
        "活跃日均",
        &format!("{:.0}", d.avg_per_active_day),
        col2,
        y0 + step * 4.0,
    );
    row(
        "首次使用",
        if d.first_date.is_empty() {
            "—"
        } else {
            &d.first_date
        },
        x,
        y0 + step * 5.0,
    );
    row(
        "最近使用",
        if d.last_date.is_empty() {
            "—"
        } else {
            &d.last_date
        },
        col2,
        y0 + step * 5.0,
    );

    // 键名明细：当前周期里这只设备按过的键。只记键名，不记内容与顺序。
    let (kt, _kb) = key_band(&dialog);
    p.text(
        &format!("键名明细（{}）", period_text(d.period)),
        rect(x, kt, 200.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    p.text(
        &format!(
            "{} 类 / {} 次",
            d.keys.len(),
            thousands(d.key_total.max(0) as u64)
        ),
        rect(dialog.right - 220.0, kt, 200.0, 16.0),
        &p.fmt.caption_right,
        &p.br.muted,
    );
    let (shown, truncated) = key_table_plan(key_rows_that_fit(&dialog), d.keys.len());
    let row_h = 18.0;
    let row_w = detail_w - 90.0;
    for (i, k) in d.keys.iter().take(shown).enumerate() {
        let yy = kt + 20.0 + i as f32 * row_h;
        p.text(
            &p.clip(&k.name, &p.fmt.caption, row_w),
            rect(x, yy, row_w, row_h),
            &p.fmt.caption,
            &p.br.fg,
        );
        p.text(
            &thousands(k.count.max(0) as u64),
            rect(x + detail_w - 88.0, yy, 88.0, row_h),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
    if d.keys.is_empty() {
        p.text(
            "这一周期还没有键名明细（设备统计开启后才有）",
            rect(x, kt + 20.0, detail_w, row_h),
            &p.fmt.caption,
            &p.br.muted,
        );
    } else if truncated {
        let rest: i64 = d.keys.iter().skip(shown).map(|k| k.count).sum();
        p.text(
            &format!(
                "其余 {} 类 / {} 次",
                d.keys.len() - shown,
                thousands(rest.max(0) as u64)
            ),
            rect(x, kt + 20.0 + shown as f32 * row_h, detail_w, row_h),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 近 30 天分布
    let ty = dialog.bottom - 74.0;
    p.text(
        "近 30 天分布",
        rect(x, ty - 20.0, 160.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    let plot = rect(x, ty, dialog.right - dialog.left - 40.0, 54.0);
    let max = d.trend.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1) as f32;
    let n = d.trend.len().max(1);
    let bw = ((plot_width(plot) - (n as f32 - 1.0) * 2.0) / n as f32).max(1.0);
    for (i, (_, v)) in d.trend.iter().enumerate() {
        let hh = (*v as f32 / max) * plot_height(plot);
        let bx = plot.left + i as f32 * (bw + 2.0);
        if let Some(b) = p.brush(p.pal.accent) {
            p.round(rect(bx, plot.bottom - hh, bw, hh), R_MICRO, &b, None);
        }
    }

    if !d.unreadable.is_empty() {
        p.text(
            &format!("有 {} 项没读上来（数字是下界）", d.unreadable.len()),
            rect(
                dialog.left + 120.0,
                dialog.top + 16.0,
                dialog.right - dialog.left - 186.0,
                16.0,
            ),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
}
/// 应用详情弹窗：各周期时长、周期内排名与占比、活跃天数，以及近 30 天分布。
///
/// 与设备详情共用同一套几何口径（标签格 76、值格吃到右边减 100、行距 26）与同一份遮罩，
/// 只是矮一档、且没有键名明细那张表 —— 应用维度没有"按键名"这一层（`app_usage` 只按天
/// 存秒数，采集侧也没有按应用记键名）。
pub(crate) fn draw_app_detail(p: &P<'_>, w: f32, h: f32, d: &AppDetail) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, close) = app_detail_rects(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    p.text(
        "应用详情",
        rect(x, dialog.top + 14.0, 160.0, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.round(close, R_CONTROL, &p.br.header, None);
    p.text("✕", close, &p.fmt.center_small, &p.br.muted);

    let detail_w = dialog.right - x - 20.0;
    p.text(
        &p.clip(&d.name, &p.fmt.body, detail_w),
        rect(x, dialog.top + 40.0, detail_w, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(app_detail_sub(), &p.fmt.caption, detail_w),
        rect(x, dialog.top + 62.0, detail_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );

    let col2 = x + (dialog.right - dialog.left) * 0.52;
    let row = |label: &str, value: &str, cx: f32, yy: f32| {
        // 标签格 76 px、值格吃到弹窗右边减 100：与设备详情同一把尺子（两格只差 6 px，
        // 标签一长就压住值）。
        p.text(
            &p.clip(label, &p.fmt.caption, 76.0),
            rect(cx, yy, 76.0, 18.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        p.text(
            &p.clip(value, &p.fmt.body, dialog.right - cx - 100.0),
            rect(cx + 82.0, yy, dialog.right - cx - 100.0, 18.0),
            &p.fmt.body,
            &p.br.fg,
        );
    };

    let y0 = dialog.top + 96.0;
    let step = 26.0;
    // 分母是 core 在那一趟一起交回的应用侧周期总时长，与分子 `period_seconds` 同一把尺子；
    // 不是卡片上那个键鼠总数 —— 两者口径不同，不能互相除（见 `data::Snapshot::app_total`）。
    let share = share_text(d.period_seconds, d.period_total);
    let rank = if d.rank > 0 {
        format!("{} / {}", d.rank, d.app_count)
    } else {
        "—".to_string()
    };
    row("今日", &app_duration(d.today), x, y0);
    row("近 7 天", &app_duration(d.week), x, y0 + step);
    row("近 30 天", &app_duration(d.month), x, y0 + step * 2.0);
    row("全部", &app_duration(d.all), x, y0 + step * 3.0);
    row(
        "首次使用",
        if d.first_date.is_empty() {
            "—"
        } else {
            &d.first_date
        },
        x,
        y0 + step * 4.0,
    );

    row(
        &period_text(d.period),
        &app_duration(d.period_seconds),
        col2,
        y0,
    );
    row("占比", &share, col2, y0 + step);
    row("排名", &rank, col2, y0 + step * 2.0);
    row(
        "活跃天数",
        &format!("{} 天", d.active_days),
        col2,
        y0 + step * 3.0,
    );
    row(
        "活跃日均",
        &app_duration(d.avg_per_active_day.round() as i64),
        col2,
        y0 + step * 4.0,
    );
    row(
        "最近使用",
        if d.last_date.is_empty() {
            "—"
        } else {
            &d.last_date
        },
        col2,
        y0 + step * 5.0,
    );

    // 近 30 天分布：与设备详情同一套柱（同一份 `trend` 形状：日期 + 秒数），只是高一些 ——
    // 这一页没有键名明细表，底部那块地方本来就空着。
    let ty = dialog.bottom - 134.0;
    p.text(
        "近 30 天时长分布",
        rect(x, ty - 20.0, 200.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    let plot = rect(x, ty, dialog.right - dialog.left - 40.0, 86.0);
    let max = d.trend.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1) as f32;
    let n = d.trend.len().max(1);
    let bw = ((plot_width(plot) - (n as f32 - 1.0) * 2.0) / n as f32).max(1.0);
    for (i, (_, v)) in d.trend.iter().enumerate() {
        // 0 秒的那天不画柱：画一条 0 高的柱等于在屏上留一粒看不清的点。
        if *v <= 0 {
            continue;
        }
        let hh = (*v as f32 / max) * plot_height(plot);
        let bx = plot.left + i as f32 * (bw + 2.0);
        if let Some(b) = p.brush(p.pal.accent) {
            p.round(rect(bx, plot.bottom - hh, bw, hh), R_MICRO, &b, None);
        }
    }

    if !d.unreadable.is_empty() {
        p.text(
            &format!("有 {} 项没读上来（数字是下界）", d.unreadable.len()),
            rect(
                dialog.left + 120.0,
                dialog.top + 16.0,
                dialog.right - dialog.left - 186.0,
                16.0,
            ),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
}

/// 单日详情弹窗：点日历里某一天，看这一天的键鼠/应用/小时读数。
///
/// 与其他两页共用同一份遮罩、同一套“弹窗开着只认弹窗”的判断；这一页只是把
/// core 的四个读数摆成左右两栏 + 底部一条 24 小时分布。
pub(crate) fn draw_day_detail(p: &P<'_>, w: f32, h: f32, d: &DayDetail) {
    p.fill(rect(0.0, 0.0, w, h), &p.br.overlay);
    let (dialog, close) = day_detail_rects(w, h);
    p.overlay_card(dialog, R_MODAL);

    let x = dialog.left + 20.0;
    let right = dialog.right - 20.0;
    p.text(
        "某天详情",
        rect(x, dialog.top + 14.0, 160.0, 22.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.round(close, R_CONTROL, &p.br.header, None);
    p.text("✕", close, &p.fmt.center_small, &p.br.muted);

    let detail_w = right - x;
    p.text(
        &p.clip(&day_title(d), &p.fmt.body, detail_w),
        rect(x, dialog.top + 40.0, detail_w, 20.0),
        &p.fmt.body,
        &p.br.fg,
    );
    p.text(
        &p.clip(&day_metric_line(d), &p.fmt.caption, detail_w),
        rect(x, dialog.top + 62.0, detail_w, 18.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    if !d.unreadable.is_empty() {
        p.text(
            &format!("有 {} 项没读上来（数字是下界）", d.unreadable.len()),
            rect(
                dialog.left + 120.0,
                dialog.top + 14.0,
                detail_w - 120.0,
                16.0,
            ),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }

    // 今天这一页：日历格子并进了未落库增量，分项（键名/应用/小时）只能读库值，
    // 所以这半句必须说出来，不能让读者拿总数去对下面的分项。
    if d.pending > 0 {
        p.text(
            &format!(
                "今日另有 {} 次未落库（只并进上面的总数，不在下面分项里）",
                thousands(d.pending.max(0) as u64)
            ),
            rect(x, dialog.top + 80.0, detail_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    // 左右两栏：左键名榜、右应用榜。栏宽按弹窗宽度分，招牌那一行与表头同一行高。
    let mid = x + detail_w * 0.52;
    let left_w = mid - x - 14.0;
    let rx = mid + 14.0;
    let right_w = right - rx;
    let list_top = dialog.top + 100.0;
    let row_h = 18.0;

    // 底部那条 24 小时分布固定占 88 px（标题 + 图 + 刻度）；表能占多少行由它反推。
    let chart_top = dialog.bottom - 88.0;
    let fit = (((chart_top - 8.0) - (list_top + 20.0)) / row_h)
        .floor()
        .clamp(0.0, 16.0) as usize;

    p.text(
        &format!(
            "按键 Top（{} 类 / {} 次）",
            d.keys.len(),
            thousands(d.key_total.max(0) as u64)
        ),
        rect(x, list_top, left_w, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    if d.keys.is_empty() {
        p.text(
            "这一天没有键名记录",
            rect(x, list_top + 20.0, left_w, row_h),
            &p.fmt.caption,
            &p.br.muted,
        );
    } else if fit > 0 {
        let truncated = d.keys.len() > fit;
        let shown = if truncated { fit - 1 } else { fit };
        for (i, (name, count)) in d.keys.iter().take(shown).enumerate() {
            let yy = list_top + 20.0 + i as f32 * row_h;
            p.text(
                &p.clip(name, &p.fmt.caption, left_w - 86.0),
                rect(x, yy, left_w - 86.0, row_h),
                &p.fmt.caption,
                &p.br.fg,
            );
            p.text(
                &thousands((*count).max(0) as u64),
                rect(x, yy, left_w, row_h),
                &p.fmt.caption_right,
                &p.br.muted,
            );
        }
        if truncated {
            let rest: i64 = d.keys.iter().skip(shown).map(|(_, c)| c).sum();
            p.text(
                &format!(
                    "其余 {} 类 / {} 次",
                    d.keys.len() - shown,
                    thousands(rest.max(0) as u64)
                ),
                rect(x, list_top + 20.0 + shown as f32 * row_h, left_w, row_h),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    p.text(
        &format!(
            "应用 Top（{} 个 / {}）",
            d.apps.len(),
            app_duration(d.app_total)
        ),
        rect(rx, list_top, right_w, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    if d.apps.is_empty() {
        p.text(
            "这一天没有应用时长记录",
            rect(rx, list_top + 20.0, right_w, row_h),
            &p.fmt.caption,
            &p.br.muted,
        );
    } else if fit > 0 {
        let truncated = d.apps.len() > fit;
        let shown = if truncated { fit - 1 } else { fit };
        for (i, (name, sec)) in d.apps.iter().take(shown).enumerate() {
            let yy = list_top + 20.0 + i as f32 * row_h;
            p.text(
                &p.clip(name, &p.fmt.caption, right_w - 74.0),
                rect(rx, yy, right_w - 74.0, row_h),
                &p.fmt.caption,
                &p.br.fg,
            );
            p.text(
                &app_duration(*sec),
                rect(rx, yy, right_w, row_h),
                &p.fmt.caption_right,
                &p.br.muted,
            );
        }
        if truncated {
            let rest: i64 = d.apps.iter().skip(shown).map(|(_, s)| s).sum();
            p.text(
                &format!(
                    "其余 {} 个 / {}",
                    d.apps.len() - shown,
                    app_duration(rest.max(0))
                ),
                rect(rx, list_top + 20.0 + shown as f32 * row_h, right_w, row_h),
                &p.fmt.caption,
                &p.br.muted,
            );
        }
    }

    // 24 小时分布：24 根柱，刻度只标 0/6/12/18（24 个刻度在 640 宽的弹窗里挤不下）。
    p.text(
        "24 小时分布",
        rect(x, chart_top, 120.0, 16.0),
        &p.fmt.caption,
        &p.br.muted,
    );
    if let Some((hour, count)) = d
        .hourly
        .iter()
        .enumerate()
        .max_by_key(|(_, count)| **count)
        .filter(|(_, count)| **count > 0)
    {
        p.text(
            &format!("最忙 {hour} 点 · {} 次", thousands((*count).max(0) as u64)),
            rect(right - 180.0, chart_top, 180.0, 16.0),
            &p.fmt.caption_right,
            &p.br.muted,
        );
    }
    let plot = rect(x, chart_top + 18.0, detail_w, 40.0);
    let max = d.hourly.iter().copied().max().unwrap_or(0).max(1) as f32;
    for (i, count) in d.hourly.iter().take(24).enumerate() {
        if *count <= 0 {
            continue;
        }
        let (bx, bw) = bar_slot(plot, 24, i, 2.0);
        let hh = (*count as f32 / max) * plot_height(plot);
        if let Some(b) = p.brush(p.pal.accent) {
            p.round(rect(bx, plot.bottom - hh, bw, hh), R_MICRO, &b, None);
        }
    }
    for hour in [0usize, 6, 12, 18] {
        let (bx, bw) = bar_slot(plot, 24, hour, 2.0);
        p.text(
            &format!("{hour}"),
            rect(bx - 8.0, plot.bottom + 2.0, bw + 16.0, 14.0),
            &p.fmt.caption,
            &p.br.muted,
        );
    }
}
