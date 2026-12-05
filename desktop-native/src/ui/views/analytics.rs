//! 分析页视图：周期药丸下的四档（趋势 / 小时 / 星期 / 热力）分发（O1.1 从 main.rs 拆出）。
use crate::data::Snapshot;
use crate::ui::widgets::rect;
use crate::{
    analytics_content, atab_tabs, chart_card, draw_goal_strip, draw_heat, draw_hourly,
    draw_line_chart, draw_weekday, goal_strip_rect, Ctl, ViewState, ATABS, P, R_CONTROL,
};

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
    match vs.atab {
        0 => {
            // 趋势图：与排行页右侧那张同一个画函数，这里只是给它整块宽度。
            draw_line_chart(p, chart_card(content), snap, vs.chart_hover);
        }
        1 => {
            draw_hourly(p, chart_card(content), snap, vs.chart_hover);
        }
        2 => {
            // 星期分布不接悬停：那七根的数本来就已经印在每根柱顶上了，压上去再读一遍
            // 是装饰，不是读数。
            draw_weekday(p, chart_card(content), snap);
        }
        _ => {
            draw_heat(p, content, snap, vs.heat_hover);
        }
    }
    let _ = m;
}
