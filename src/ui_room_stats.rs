//! 房间统计页：周期切换只改变当前弹窗中的切片与滚动位置。
use super::*;
use crate::database::room_stats::Stats;
use std::{cell::Cell, rc::Rc};

fn percent(count: usize, base: usize) -> String {
    if base == 0 {
        "—".into()
    } else {
        format!("{:.1}%", 100. * count as f64 / base as f64)
    }
}

fn bar(value: usize, peak: usize, color: Hsla, p: Palette) -> Div {
    row()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div().flex_1().h(px(5.)).rounded_full().bg(p.line).child(
                div()
                    .rounded_full()
                    .h_full()
                    .w(relative(value as f32 / peak.max(1) as f32))
                    .bg(color),
            ),
        )
        .child(text(value.to_string()).text_color(color))
}

pub(super) fn panel(stats: &Stats, days: &Rc<Cell<usize>>, scroll: &ScrollHandle, cx: &App) -> Div {
    let p = Palette::new(cx);
    let period = if days.get() == 30 { 30 } else { 7 };
    let switch = |n: usize| {
        let days = days.clone();
        let scroll = scroll.clone();
        Button::new(("room-stats-period", n))
            .small()
            .label(format!("近 {n} 天"))
            .when(n == period, |button| button.primary())
            .on_click(move |_, window, _| {
                if days.replace(n) != n {
                    scroll.set_offset(point(px(0.), px(0.)));
                    window.refresh();
                }
            })
    };
    let slice = &stats.days[stats.days.len().saturating_sub(period)..];
    let mut totals = crate::database::room_stats::Day::default();
    let mut peak = 0;
    for d in slice {
        totals.starts += d.starts;
        totals.total += d.total;
        totals.red += d.red;
        totals.anchor += d.anchor;
        totals.participated += d.participated;
        totals.wins += d.wins;
        totals.losses += d.losses;
        peak = peak.max(d.starts).max(d.total);
    }
    let other = totals.total - totals.red - totals.anchor;
    let mut types = format!(
        "红包 {} · 天选 {}",
        percent(totals.red, totals.total),
        percent(totals.anchor, totals.total)
    );
    if other > 0 {
        types.push_str(&format!(" · 其他 {}", percent(other, totals.total)));
    }
    let latest = match stats.latest_win {
        Some(at) => crate::model::local_timestamp(Some(at)),
        None if stats.wins > 0 => "时间未知".to_owned(),
        None => "暂无".to_owned(),
    };
    let heading = row()
        .flex_shrink_0()
        .gap_2()
        .flex_wrap()
        .child(switch(7))
        .child(switch(30))
        .child(
            text(format!(
                "中奖率 {}",
                percent(totals.wins, totals.wins + totals.losses)
            ))
            .text_color(p.green)
            .font_weight(FontWeight::SEMIBOLD),
        );
    let summary = col()
        .gap_1()
        .p_2()
        .rounded_lg()
        .bg(p.soft)
        .child(text(format!(
            "开播 {} · 抽奖 {} · 参与 {} · 中奖 {}",
            totals.starts, totals.total, totals.participated, totals.wins
        )))
        .child(text(types).text_color(p.muted))
        .child(text(format!("最近中奖更新（全部历史） {latest}")).text_color(p.muted));
    let labels = row()
        .gap_2()
        .px_1()
        .child(text("日期").w(rems(3.)))
        .child(text("开播次数").flex_1().text_color(p.green))
        .child(text("抽奖记录").flex_1().text_color(p.blue));
    let body = col().pr_3().gap_1().child(summary)
        .child(text("本机全部账号，含今天。开播按观测时间，抽奖按最后更新时间；中奖率仅计已知开奖结果。").text_color(p.muted))
        .when(peak == 0,|body| body.child(text("这段时间暂无开播或抽奖记录").p_2().text_color(p.muted)))
        .when(peak > 0,|body| body.child(labels).children(slice.iter().rev().map(|d| {
            row().gap_2().p_1().rounded_md().hover(|s| s.bg(p.soft))
                .child(text(d.date.clone()).w(rems(3.)).text_color(p.muted))
                .child(bar(d.starts,peak,p.green,p))
                .child(bar(d.total,peak,p.blue,p))
        })));
    col()
        .h_full()
        .min_h_0()
        .min_w_0()
        .gap_2()
        .text_xs()
        .text_color(p.ink)
        .child(heading)
        .child(
            scroll_area("room-stats-scroll", scroll, body)
                .min_h_0()
                .flex_1(),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn ratios_distinguish_unknown_from_zero() {
        assert_eq!(super::percent(0, 0), "—");
        assert_eq!(super::percent(0, 2), "0.0%");
        assert_eq!(super::percent(2, 3), "66.7%");
    }
}
