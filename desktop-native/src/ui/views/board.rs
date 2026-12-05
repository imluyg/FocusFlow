//! 看板落地页视图：四格 KPI、一句结论、两列 Top 3（O1.1 从 main.rs 拆出）。
use crate::data::Snapshot;
use crate::ui::widgets::rect;
use crate::{board, period_text, Ctl, ViewState, P, R_CARD};

pub(crate) fn draw_board_page(p: &P<'_>, w: f32, h: f32, snap: &Snapshot, vs: ViewState) {
    let view = board::board_view(snap, &period_text(snap.period));
    let l = board::layout(w, h);

    for ((name, value), r) in view.kpis.iter().zip(l.kpi.iter()) {
        p.card(*r, R_CARD);
        let label_w = r.right - r.left - 24.0;
        p.text(
            &p.clip(name, &p.fmt.caption, label_w),
            rect(r.left + 12.0, r.top + 10.0, label_w, 16.0),
            &p.fmt.caption,
            &p.br.muted,
        );
        p.text(
            &p.clip(value, &p.fmt.value, label_w),
            rect(r.left + 12.0, r.top + 30.0, label_w, 30.0),
            &p.fmt.value,
            &p.br.fg,
        );
    }

    let line_w = l.line.right - l.line.left;
    p.text(
        &p.clip(&view.sentence, &p.fmt.body, line_w),
        l.line,
        &p.fmt.body,
        &p.br.fg,
    );
    if let Some(gaps) = view.gaps.as_deref() {
        let note = format!("这份读数这次没读全：{gaps}");
        p.text(
            &p.clip(&note, &p.fmt.caption, line_w),
            l.gaps,
            &p.fmt.caption,
            &p.br.muted,
        );
    }

    for (c, card) in l.cards.iter().enumerate() {
        p.card(*card, R_CARD);
        let (title, rows) = if c == 0 {
            ("Top 应用（时长）", &view.top_apps)
        } else {
            ("Top 按键（次数）", &view.top_keys)
        };
        p.text(
            title,
            rect(
                card.left + 12.0,
                card.top + 10.0,
                card.right - card.left - 120.0,
                18.0,
            ),
            &p.fmt.body,
            &p.br.fg,
        );
        let hot = vs.ctl == Some(Ctl::BoardLink(c as u8));
        p.text(
            "查看排行 →",
            l.links[c],
            &p.fmt.center_small,
            if hot { &p.br.accent } else { &p.br.muted },
        );
        if rows.is_empty() {
            p.text(
                "暂无数据",
                rect(
                    card.left + 28.0,
                    card.top + 40.0,
                    card.right - card.left - 36.0,
                    20.0,
                ),
                &p.fmt.caption,
                &p.br.muted,
            );
            continue;
        }
        for (r, (name, value)) in rows.iter().enumerate() {
            let row = l.rows[c][r];
            if vs.ctl == Some(Ctl::BoardRow(c as u8, r as u8)) {
                p.fill(row, &p.br.row_hover);
            }
            p.text(
                &format!("{}", r + 1),
                rect(row.left + 4.0, row.top + 5.0, 20.0, 18.0),
                &p.fmt.caption,
                &p.br.muted,
            );
            let name_w = (row.right - row.left - 28.0 - 76.0).max(40.0);
            p.text(
                &p.clip(name, &p.fmt.body, name_w),
                rect(row.left + 28.0, row.top + 4.0, name_w, 20.0),
                &p.fmt.body,
                &p.br.fg,
            );
            p.text(
                &p.clip(value, &p.fmt.caption_right, 70.0),
                rect(row.right - 70.0, row.top + 5.0, 70.0, 18.0),
                &p.fmt.caption_right,
                &p.br.muted,
            );
        }
    }
}
