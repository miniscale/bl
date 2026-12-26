//! 详情窗口独立的标签、滚动位置及计时器。概览与趋势共享同一份只读统计。
use super::*;
use room_history::SummaryState;
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Live,
    Records,
    Wins,
    Stats,
}

#[derive(Default)]
pub(super) struct Center {
    tab: Rc<Cell<Tab>>,
    records: Rc<RefCell<room_records::Records>>,
    wins: Rc<RefCell<room_records::Records>>,
    days: Rc<Cell<usize>>,
    stream_scroll: ScrollHandle,
    stats_scroll: ScrollHandle,
    start: Option<u64>,
}
impl Center {
    pub(super) fn new(
        snapshot: &crate::model::RoomSnapshot,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
    ) -> Self {
        let now = crate::model::now();
        let start = jiff::tz::TimeZone::try_system()
            .ok()
            .and_then(|zone| live_seconds(snapshot.live, snapshot.live_time.as_deref(), now, &zone))
            .map(|elapsed| now - elapsed);
        let center = Self {
            start,
            days: Rc::new(Cell::new(7)),
            ..Default::default()
        };
        if start.is_some() {
            let target = Rc::downgrade(&center.tab);
            let executor = cx.background_executor().clone();
            window
                .spawn(cx, async move |cx| loop {
                    executor.timer(Duration::from_secs(1)).await;
                    if target.upgrade().is_none()
                        || cx.update(|window, _| window.refresh()).is_err()
                    {
                        break;
                    }
                })
                .detach();
        }
        center
    }
    pub(super) fn elapsed(&self, now: u64) -> Option<u64> {
        now.checked_sub(self.start?)
    }

    pub(super) fn panel(
        &self,
        history: &Rc<RefCell<room_history::RoomHistoryState>>,
        owner: WeakEntity<LotteryApp>,
        room: u64,
        anchor: Option<u64>,
        times: Option<crate::model::StreamTimes>,
        live: bool,
        summary: &SummaryState,
        cx: &App,
    ) -> Div {
        let p = Palette::new(cx);
        let selected = self.tab.get();
        #[cfg(test)]
        if room_detail_tests::ACTIVE.get() {
            room_detail_tests::CURRENT_TAB.set(match selected {
                Tab::Live => "直播历史",
                Tab::Records => "抽奖历史",
                Tab::Wins => "中奖记录",
                Tab::Stats => "统计",
            });
        }
        let make_tab = |tab: Tab, label: &'static str| {
            let active = self.tab.clone();
            let owner = owner.clone();
            let records = match tab {
                Tab::Records => Some(self.records.clone()),
                Tab::Wins => Some(self.wins.clone()),
                _ => None,
            };
            let button = Button::new(format!("room-detail-tab-{label}"))
                .small()
                .label(label)
                .when(tab == selected, |b| b.primary())
                .on_click(move |_, window, cx| {
                    active.set(tab);
                    if let Some(state) = &records {
                        room_records::load(
                            state,
                            owner.clone(),
                            room,
                            tab == Tab::Wins,
                            window,
                            cx,
                        );
                    }
                    window.refresh();
                });
            detail_action(label, button)
        };
        let tabs = row()
            .gap_1()
            .flex_shrink_0()
            .flex_wrap()
            .child(make_tab(Tab::Live, "直播历史"))
            .child(make_tab(Tab::Records, "抽奖历史"))
            .child(make_tab(Tab::Wins, "中奖记录"))
            .child(make_tab(Tab::Stats, "统计"));
        let body = match selected {
            Tab::Live => room_history::panel(
                history,
                Some(owner),
                room,
                anchor,
                times,
                &self.stream_scroll,
                live,
                cx,
            ),
            Tab::Records => room_records::panel(&self.records, owner, room, false, cx),
            Tab::Wins => room_records::panel(&self.wins, owner, room, true, cx),
            Tab::Stats => match summary {
                SummaryState::Ready(stats) => {
                    room_stats::panel(stats, &self.days, &self.stats_scroll, cx)
                }
                SummaryState::Loading => div()
                    .p_2()
                    .child(text("正在汇总本机记录…").text_color(p.muted)),
                SummaryState::Failed => div()
                    .p_2()
                    .child(text("本机统计暂不可读，请稍后重新打开详情。").text_color(p.muted)),
            },
        };
        col()
            .h_full()
            .min_h_0()
            .gap_2()
            .text_sm()
            .text_color(p.ink)
            .child(tabs)
            .child(div().flex_1().min_h_0().child(body))
    }
}

pub(super) fn overview(
    elapsed: Option<u64>,
    summary: &SummaryState,
    compact: bool,
    p: Palette,
) -> Div {
    let live = elapsed
        .map(|s| format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
        .unwrap_or_else(|| "—".into());
    let (starts, participated, battery) = match summary {
        SummaryState::Ready(s) => (
            format!("{} 次", s.starts),
            format!("{} 次", s.participated),
            format!(
                "{}{}",
                if s.legacy > 0 { "约 " } else { "" },
                crate::lottery_info::battery_value(s.battery)
            ),
        ),
        _ => {
            let placeholder = if matches!(summary, SummaryState::Loading) {
                "…"
            } else {
                "—"
            };
            (placeholder.into(), placeholder.into(), placeholder.into())
        }
    };
    let metric = |label: &'static str, value: String, color: Hsla, symbol: IconName| {
        col()
            .id(format!("room-metric-{label}"))
            .min_w_0()
            .flex_1()
            .gap_0()
            .px_2()
            .py(if compact { rems(0.2) } else { rems(0.5) })
            .rounded_lg()
            .bg(p.soft)
            .hover(move |s| s.bg(p.wash(color)))
            .child(
                row()
                    .gap_1()
                    .text_xs()
                    .text_color(p.muted)
                    .child(icon(symbol).text_color(color))
                    .child(text(label)),
            )
            .child(
                text(value)
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color),
            )
    };
    row()
        .w_full()
        .gap_2()
        .flex_shrink_0()
        .child(metric("本次直播", live, p.green, IconName::Clock))
        .child(metric("近 7 天观测开播", starts, p.blue, IconName::Radio))
        .child(metric("累计参与", participated, p.accent, IconName::Gift))
        .child(metric("累计所得", battery, p.amber, IconName::Trophy))
}
