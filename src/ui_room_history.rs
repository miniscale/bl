//! 房间范围的本机抽奖记录摘要与开下播观测历史；只在详情打开时异步读库。
use super::*;
use crate::database::room_stats::Stats;
use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

const STREAM_PAGE_SIZE: usize = 12;

#[derive(Clone, Debug, Default)]
pub(super) enum SummaryState {
    #[default]
    Loading,
    Ready(Rc<Stats>),
    Failed,
}

#[derive(Clone, Debug)]
enum StreamState {
    Loading { page: usize, total: usize },
    Ready(crate::database::StreamHistory),
    Failed { page: usize, total: usize },
}
impl Default for StreamState {
    fn default() -> Self {
        Self::Loading { page: 0, total: 0 }
    }
}

impl StreamState {
    fn pagination(&self) -> (usize, usize, bool) {
        match self {
            Self::Loading { page, total } => (*page, *total, true),
            Self::Ready(history) => (history.page, history.total, false),
            Self::Failed { page, total } => (*page, *total, false),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct RoomHistoryState {
    pub(super) summary: SummaryState,
    stream: StreamState,
    stream_generation: u64,
    stream_pending: Option<usize>,
    times: Option<crate::model::StreamTimes>,
}

impl RoomHistoryState {
    fn begin_stream_page(&mut self, page: usize) -> Option<u64> {
        let (current, total, loading) = self.stream.pagination();
        // 翻页期间沿用当前页和按钮样式，在请求入口拦截重复点击。
        if loading
            || self.stream_pending.is_some()
            || current.abs_diff(page) != 1
            || page >= total.div_ceil(STREAM_PAGE_SIZE)
        {
            return None;
        }
        self.stream_generation += 1;
        if matches!(self.stream, StreamState::Ready(_)) {
            self.stream_pending = Some(page);
        } else {
            self.stream = StreamState::Loading { page, total };
        }
        Some(self.stream_generation)
    }

    fn finish_stream_page(
        &mut self,
        generation: u64,
        history: Option<crate::database::StreamHistory>,
    ) -> bool {
        if self.stream_generation != generation {
            return false;
        }
        let (page, total) = match (&self.stream, self.stream_pending.take()) {
            (StreamState::Loading { page, total }, None) => (*page, *total),
            (StreamState::Ready(current), Some(page)) => (page, current.total),
            _ => return false,
        };
        // 读库时记录数可能缩减，以同一快照返回的实际页码为准。
        self.stream = match history {
            Some(history) => StreamState::Ready(history),
            None => StreamState::Failed { page, total },
        };
        true
    }
}

// The lease covers both reads and is released only after the database work has finished.
pub(super) fn load_room_history(
    room: u64,
    anchor: Option<u64>,
    lease: Option<crate::ui::data_reads::Lease>,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) -> Rc<RefCell<RoomHistoryState>> {
    let state = Rc::new(RefCell::new(RoomHistoryState::default()));
    if room == 0 {
        let mut current = state.borrow_mut();
        current.summary = SummaryState::Failed;
        current.stream = StreamState::Ready(crate::database::StreamHistory::default());
        drop(current);
        return state;
    }
    let Some(lease) = lease else {
        let mut current = state.borrow_mut();
        current.summary = SummaryState::Failed;
        current.stream = StreamState::Failed { page: 0, total: 0 };
        drop(current);
        return state;
    };
    let dir = store::dir();
    let task = cx.background_executor().spawn(async move {
        let summary = crate::database::room_stats::load(&dir, room, anchor, crate::model::now());
        let stream = crate::database::stream_history(&dir, room, anchor, 0, STREAM_PAGE_SIZE);
        let times = anchor
            .and_then(|anchor| crate::database::stream_times_for_anchor(&dir, anchor).ok())
            .flatten();
        drop(lease);
        (summary, stream, times)
    });
    let generation = state.borrow().stream_generation;
    let target = Rc::downgrade(&state);
    window
        .spawn(cx, async move |cx| {
            let (summary, stream, times) = task.await;
            if let Some(target) = target.upgrade() {
                let mut current = target.borrow_mut();
                if !current.finish_stream_page(generation, stream.ok()) {
                    return;
                }
                current.summary = match summary {
                    Ok(h) => SummaryState::Ready(Rc::new(h)),
                    Err(_) => SummaryState::Failed,
                };
                current.times = times;
                drop(current);
                let _ = cx.update(|window, _| window.refresh());
            }
        })
        .detach();
    state
}

fn load_stream_page(
    state: Rc<RefCell<RoomHistoryState>>,
    room: u64,
    anchor: Option<u64>,
    page: usize,
    lease: Option<crate::ui::data_reads::Lease>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(generation) = state.borrow_mut().begin_stream_page(page) else {
        return;
    };
    let Some(lease) = lease else {
        state.borrow_mut().finish_stream_page(generation, None);
        window.refresh();
        return;
    };
    if matches!(state.borrow().stream, StreamState::Loading { .. }) {
        window.refresh();
    }
    let dir = store::dir();
    let task = cx.background_executor().spawn(async move {
        let result = crate::database::stream_history(&dir, room, anchor, page, STREAM_PAGE_SIZE);
        drop(lease);
        result
    });
    let target = Rc::downgrade(&state);
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            if let Some(target) = target.upgrade() {
                if target
                    .borrow_mut()
                    .finish_stream_page(generation, result.ok())
                {
                    let _ = cx.update(|window, _| window.refresh());
                }
            }
        })
        .detach();
}

fn summary(state: &SummaryState) -> String {
    match state {
        SummaryState::Loading => "正在读取本机抽奖记录…".to_owned(),
        SummaryState::Failed => "本机抽奖记录暂不可读，请稍后重新打开详情。".to_owned(),
        SummaryState::Ready(stats) => {
            let Stats {
                total,
                wins,
                battery,
                legacy,
                ..
            } = stats.as_ref();
            let value = crate::lottery_info::battery_value(*battery);
            let income = if *legacy > 0 {
                format!("估计所得 {value}（{legacy} 条旧记录按文案折算，单位未核实）")
            } else {
                format!("已知所得 {value}")
            };
            format!("本机全部账号：{total} 条抽奖记录，中奖 {wins} 条，{income}")
        }
    }
}

fn merge_times(
    current: Option<crate::model::StreamTimes>,
    stored: Option<crate::model::StreamTimes>,
) -> Option<crate::model::StreamTimes> {
    match (current, stored) {
        (Some(mut current), Some(stored)) => {
            current.merge(stored);
            Some(current)
        }
        (current, stored) => current.or(stored),
    }
}

fn pair_sessions(
    rows: impl IntoIterator<Item = crate::model::StreamEvent>,
) -> Vec<(Option<u64>, Option<u64>, i64)> {
    let mut sessions: Vec<(Option<u64>, Option<u64>, i64)> = Vec::new();
    // 查询按观测时间、序号倒序分页。只合并本页相邻且身份一致的下播和开播。
    let mut events = rows.into_iter().peekable();
    while let Some(event) = events.next() {
        if event.live {
            sessions.push((Some(event.observed_at), None, event.seq));
        } else if let Some(start) = events.next_if(|start| {
            start.live
                && start.anchor == event.anchor
                && start.room == event.room
                && start.observed_at <= event.observed_at
        }) {
            sessions.push((Some(start.observed_at), Some(event.observed_at), start.seq));
        } else {
            sessions.push((None, Some(event.observed_at), event.seq));
        }
    }
    sessions
}

fn current_start(
    page: usize,
    is_live: bool,
    times: Option<crate::model::StreamTimes>,
    now: u64,
) -> Option<u64> {
    let times = times?;
    times.last_live.filter(|&start| {
        page == 0
            && is_live
            && start > 0
            && start <= now
            && times.last_offline.is_none_or(|end| end < start)
    })
}

fn local_time(zone: &jiff::tz::TimeZone, seconds: u64) -> Option<jiff::civil::DateTime> {
    if seconds == 0 {
        return None;
    }
    let stamp = jiff::Timestamp::from_second(seconds.try_into().ok()?).ok()?;
    Some(zone.to_datetime(stamp))
}

fn date_label(day: Option<jiff::civil::Date>, today: Option<jiff::civil::Date>) -> String {
    match day {
        None => "日期未知".into(),
        Some(d) if Some(d) == today => format!("今天 · {d}"),
        Some(d) if Some(d) == today.and_then(|t| t.yesterday().ok()) => format!("昨天 · {d}"),
        Some(d) => d.to_string(),
    }
}

fn duration_label(start: Option<u64>, end: Option<u64>) -> String {
    let Some(seconds) = start.filter(|&t| t > 0).and_then(|t| end?.checked_sub(t)) else {
        return "—".into();
    };
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn session_range(
    start: Option<jiff::civil::DateTime>,
    end: Option<jiff::civil::DateTime>,
    active: bool,
) -> String {
    let from = start
        .map(|t| t.strftime("%H:%M:%S").to_string())
        .unwrap_or_else(|| "开播未记录".into());
    let to = match end {
        Some(t) if start.is_some_and(|s| s.date() != t.date()) => {
            t.strftime("%Y-%m-%d %H:%M:%S").to_string()
        }
        Some(t) => t.strftime("%H:%M:%S").to_string(),
        None if active => "直播中".into(),
        None => "下播未记录".into(),
    };
    format!("{from}  →  {to}")
}

pub(super) fn summary_panel(
    state: &Rc<RefCell<RoomHistoryState>>,
    owner: Option<WeakEntity<LotteryApp>>,
    room: u64,
    cx: &App,
) -> Div {
    let p = Palette::new(cx);
    let body = summary(&state.borrow().summary);
    let mut result = col()
        .gap_1()
        .p_2()
        .rounded_lg()
        .bg(p.soft)
        .child(text("房间抽奖记录摘要").font_weight(FontWeight::SEMIBOLD))
        .child(text(body).text_sm().text_color(p.muted));
    if let (Some(owner), Some(room)) = (owner, NonZeroU64::new(room)) {
        result = result.child(
            Button::new("room-history-all")
                .small()
                .label("查看该房间全部记录")
                .tooltip(format!(
                    "按房间号 {room} 精确查询本机所有账号、类型、状态和日期的抽奖记录"
                ))
                .on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |ui, cx| ui.search_room_records(room, window, cx));
                }),
        );
    }
    result
}

pub(super) fn panel(
    state: &Rc<RefCell<RoomHistoryState>>,
    owner: Option<WeakEntity<LotteryApp>>,
    room: u64,
    anchor: Option<u64>,
    times: Option<crate::model::StreamTimes>,
    scroll: &ScrollHandle,
    is_live: bool,
    cx: &App,
) -> Div {
    let p = Palette::new(cx);
    let (current, stored_times) = {
        let state = state.borrow();
        (state.stream.clone(), state.times)
    };
    let times = merge_times(times, stored_times);
    let (page, total, loading) = current.pagination();
    let (status, empty_message, rows, error) = match current {
        StreamState::Loading { .. } => (
            "正在读取".to_owned(),
            Some("正在读取开下播历史…".to_owned()),
            Vec::new(),
            false,
        ),
        StreamState::Failed { .. } => (
            "读取失败".to_owned(),
            Some("本机开下播历史暂不可读，请稍后重新打开详情。".to_owned()),
            Vec::new(),
            true,
        ),
        StreamState::Ready(history) => (
            if history.total == 0 {
                "暂无历史".to_owned()
            } else {
                format!("本机观测 {} 条", history.total)
            },
            (history.total == 0).then(|| "暂无已记录的开下播状态变化".to_owned()),
            history.rows,
            false,
        ),
    };
    let page_count = total.div_ceil(STREAM_PAGE_SIZE).max(1);
    let mut list = col()
        .gap_0()
        .min_h_0()
        .flex_1()
        .when_some(empty_message, |list, message| {
            list.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(if error { p.danger } else { p.muted })
                    .child(text(message)),
            )
        });
    let now = crate::model::now();
    let zone = jiff::tz::TimeZone::try_system().ok();
    let local = |seconds| local_time(zone.as_ref()?, seconds);
    let today = local(now).map(|t| t.date());
    let latest = current_start(page, is_live, times, now);
    let mut previous_day = None;
    for (i, (live, offline, seq)) in pair_sessions(rows).into_iter().enumerate() {
        let start = live.and_then(local);
        let end = offline.and_then(local);
        let day = start.or(end).map(|t| t.date());
        if i == 0 || previous_day != day {
            previous_day = day;
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(p.muted)
                    .child(text(date_label(day, today))),
            );
        }
        let active = i == 0 && start.is_some() && live == latest && offline.is_none();
        let elapsed = duration_label(
            live.filter(|_| start.is_some()),
            if active {
                Some(now)
            } else {
                offline.filter(|_| end.is_some())
            },
        );
        list = list.child(
            row()
                .id(("room-stream-event", seq as u64))
                .flex_shrink_0()
                .gap_2()
                .pl_2()
                .pr_1()
                .py_1()
                .border_b_1()
                .border_color(p.line)
                .when(active, |d| d.bg(p.wash(p.green)).text_color(p.green))
                .hover(|s| s.bg(if active { p.wash(p.blue) } else { p.soft }))
                .child(text(session_range(start, end, active)).flex_1().min_w_0())
                .child(
                    text(elapsed)
                        .flex_shrink_0()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active { p.green } else { p.blue }),
                ),
        );
    }
    if let Some(times) = times.filter(|_| page == 0 && !loading && !error) {
        let recent = |seconds: Option<u64>| {
            seconds
                .and_then(local)
                .map(|t| t.strftime("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "尚未记录".into())
        };
        list = list.child(
            col()
                .gap_0()
                .p_2()
                .text_xs()
                .text_color(p.muted)
                .flex_shrink_0()
                .child(text(format!("最近开播  {}", recent(times.last_live))))
                .child(text(format!("最近下播  {}", recent(times.last_offline)))),
        );
    }
    let mut panel = col()
        .h_full()
        .min_h_0()
        .gap_1()
        .text_sm()
        .text_color(p.ink)
        .child(
            row()
                .flex_shrink_0()
                .gap_2()
                .px_2()
                .py_1()
                .text_xs()
                .rounded_md()
                .bg(p.soft)
                .child(
                    text(status)
                        .text_color(if error { p.danger } else { p.muted })
                        .flex_1(),
                )
                .child(text("观测时长").text_color(p.muted).pr_2()),
        )
        .child(
            scroll_area("room-stream-history", scroll, list)
                .child(crate::ui_scroll::viewport_corners(None).right_3())
                .flex_1()
                .min_h_0(),
        );
    if page_count > 1 {
        let previous_owner = owner.clone();
        let next_owner = owner;
        let previous_state = state.clone();
        let next_state = state.clone();
        let previous_page = page.saturating_sub(1);
        let next_page = page.saturating_add(1);
        panel = panel.child(
            row()
                .justify_between()
                .gap_2()
                .flex_shrink_0()
                .child(
                    Button::new("room-stream-previous")
                        .small()
                        .label("上一页")
                        .disabled(loading || page == 0)
                        .on_click(move |_, window, cx| {
                            if let Some(owner) =
                                previous_owner.as_ref().and_then(|owner| owner.upgrade())
                            {
                                let lease = owner.read(cx).begin_data_read(cx, false);
                                load_stream_page(
                                    previous_state.clone(),
                                    room,
                                    anchor,
                                    previous_page,
                                    lease,
                                    window,
                                    cx,
                                );
                            }
                        }),
                )
                .child(
                    text(format!("第 {} / {} 页", page + 1, page_count))
                        .text_xs()
                        .text_color(p.muted),
                )
                .child(
                    Button::new("room-stream-next")
                        .small()
                        .label("下一页")
                        .disabled(loading || page + 1 >= page_count)
                        .on_click(move |_, window, cx| {
                            if let Some(owner) =
                                next_owner.as_ref().and_then(|owner| owner.upgrade())
                            {
                                let lease = owner.read(cx).begin_data_read(cx, false);
                                load_stream_page(
                                    next_state.clone(),
                                    room,
                                    anchor,
                                    next_page,
                                    lease,
                                    window,
                                    cx,
                                );
                            }
                        }),
                ),
        );
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::{
        merge_times, pair_sessions, summary, RoomHistoryState, SummaryState, STREAM_PAGE_SIZE,
    };

    #[test]
    fn stream_paging_keeps_visible_page_blocks_reentry_and_rejects_stale_results() {
        let mut state = RoomHistoryState::default();
        let total = 2 * STREAM_PAGE_SIZE + 1;
        let first = crate::database::StreamHistory {
            total,
            rows: vec![crate::model::StreamEvent {
                seq: 1,
                anchor: 9,
                room: 8,
                live: true,
                observed_at: 100,
            }],
            ..Default::default()
        };
        assert!(state.finish_stream_page(0, Some(first.clone())));
        let second = state.begin_stream_page(1).unwrap();
        assert_eq!(state.stream.pagination(), (0, total, false));
        assert!(matches!(&state.stream, super::StreamState::Ready(h) if h.rows.len() == 1));
        assert_eq!(state.stream_pending, Some(1));
        assert!(!state.finish_stream_page(0, None));
        assert!(state.begin_stream_page(1).is_none());
        assert!(state.begin_stream_page(0).is_none());
        assert!(state.begin_stream_page(2).is_none());
        assert!(state.finish_stream_page(second, None));
        assert_eq!(state.stream.pagination(), (1, total, false));
        let back = state.begin_stream_page(0).unwrap();
        assert!(!state.finish_stream_page(0, Some(first.clone())));
        assert!(!state.finish_stream_page(second, None));
        assert_eq!(state.stream.pagination(), (0, total, true));
        assert!(state.finish_stream_page(back, Some(first)));
        assert!(!state.finish_stream_page(back, None));
        assert_eq!(state.stream.pagination(), (0, total, false));
        assert_eq!(state.stream_pending, None);
    }

    #[test]
    fn pairs_each_offline_event_with_its_preceding_live_session() {
        let e = |seq, live, observed_at| crate::model::StreamEvent {
            seq,
            anchor: 9,
            room: 8,
            live,
            observed_at,
        };
        // 最新场次在前；行标识跟随开播事件，不是展示序号。
        assert_eq!(
            pair_sessions([
                e(41, false, 400),
                e(32, true, 300),
                e(24, false, 200),
                e(17, true, 100)
            ]),
            vec![(Some(300), Some(400), 32), (Some(100), Some(200), 17)]
        );
    }

    #[test]
    fn missing_transitions_do_not_bridge_sessions_or_anchors() {
        let e = |seq, live, anchor| crate::model::StreamEvent {
            seq,
            anchor,
            room: 8,
            live,
            observed_at: seq as u64,
        };
        assert_eq!(
            pair_sessions([
                e(6, false, 9),
                e(5, false, 9),
                e(4, true, 9),
                e(3, true, 9),
                e(2, false, 9),
                e(1, true, 8),
            ]),
            vec![
                (None, Some(6), 6),
                (Some(4), Some(5), 4),
                (Some(3), None, 3),
                (None, Some(2), 2),
                (Some(1), None, 1)
            ]
        );
    }

    #[test]
    fn active_session_requires_confirmed_latest_live_transition() {
        use super::current_start;
        let mut times = crate::model::StreamTimes {
            last_live: Some(100),
            last_offline: Some(99),
        };
        assert_eq!(current_start(0, true, Some(times), 101), Some(100));
        assert_eq!(current_start(0, false, Some(times), 101), None);
        assert_eq!(current_start(1, true, Some(times), 101), None);
        assert_eq!(current_start(0, true, None, 101), None);
        assert_eq!(current_start(0, true, Some(times), 99), None);
        times.last_offline = Some(100);
        assert_eq!(current_start(0, true, Some(times), 101), None);
    }

    #[test]
    fn dates_and_elapsed_handle_midnight_year_change_and_incomplete_rows() {
        use super::{date_label, duration_label, local_time, session_range};
        use jiff::tz::TimeZone;
        let start = local_time(&TimeZone::UTC, 31_536_000 - 30).unwrap();
        let end = local_time(&TimeZone::UTC, 31_536_000 + 30).unwrap();
        assert_eq!(
            date_label(Some(start.date()), Some(end.date())),
            "昨天 · 1970-12-31"
        );
        assert_eq!(
            session_range(Some(start), Some(end), false),
            "23:59:30  →  1971-01-01 00:00:30"
        );
        assert_eq!(
            session_range(Some(start), None, false),
            "23:59:30  →  下播未记录"
        );
        assert_eq!(
            session_range(None, Some(end), false),
            "开播未记录  →  00:00:30"
        );
        assert_eq!(duration_label(Some(1), Some(90_063)), "25:01:02");
        assert_eq!(duration_label(Some(2), Some(1)), "—");
        assert_eq!(duration_label(Some(1), None), "—");
        assert_eq!(duration_label(None, Some(1)), "—");
        assert_eq!(local_time(&TimeZone::UTC, u64::MAX), None);
    }

    #[test]
    fn summary_uses_shared_battery_units() {
        let body = summary(&SummaryState::Ready(
            super::Stats {
                total: 3,
                wins: 2,
                battery: 705,
                legacy: 0,
                ..Default::default()
            }
            .into(),
        ));
        assert!(body.contains("本机全部账号：3 条抽奖记录，中奖 2 条"));
        assert!(body.contains("已知所得 7.05 电池"));
        assert!(!body.contains("估计所得"));
    }

    #[test]
    fn legacy_income_is_explicitly_an_estimate() {
        let body = summary(&SummaryState::Ready(
            super::Stats {
                total: 3,
                wins: 2,
                battery: 710,
                legacy: 1,
                ..Default::default()
            }
            .into(),
        ));
        assert!(body.contains("估计所得 7.1 电池"));
        assert!(body.contains("1 条旧记录按文案折算，单位未核实"));
        assert!(!body.contains("已知所得"));
    }

    #[test]
    fn recent_observation_merges_memory_and_persisted_values_without_backfilling_history() {
        let current = crate::model::StreamTimes {
            last_live: Some(200),
            last_offline: None,
        };
        let stored = crate::model::StreamTimes {
            last_live: Some(100),
            last_offline: Some(150),
        };
        assert_eq!(
            merge_times(Some(current), Some(stored)),
            Some(crate::model::StreamTimes {
                last_live: Some(200),
                last_offline: Some(150),
            })
        );
    }
}
