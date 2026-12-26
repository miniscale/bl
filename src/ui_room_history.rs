//! 房间范围的本机抽奖记录摘要与开下播观测历史；只在详情打开时异步读库。
use super::*;
use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

const STREAM_PAGE_SIZE: usize = 12;

#[derive(Clone, Debug, Default)]
enum SummaryState {
    #[default]
    Loading,
    Ready {
        total: usize,
        wins: usize,
        battery: u64,
        legacy: usize,
    },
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
    summary: SummaryState,
    stream: StreamState,
    stream_generation: u64,
    times: Option<crate::model::StreamTimes>,
}

impl RoomHistoryState {
    fn begin_stream_page(&mut self, page: usize) -> Option<u64> {
        let (current, total, loading) = self.stream.pagination();
        // 重绘前仍可能收到上一帧的点击，不能只依赖按钮禁用状态。
        if loading || current.abs_diff(page) != 1 || page >= total.div_ceil(STREAM_PAGE_SIZE) {
            return None;
        }
        self.stream_generation += 1;
        self.stream = StreamState::Loading { page, total };
        Some(self.stream_generation)
    }

    fn finish_stream_page(
        &mut self,
        generation: u64,
        history: Option<crate::database::StreamHistory>,
    ) -> bool {
        let StreamState::Loading { page, total } = self.stream else {
            return false;
        };
        if self.stream_generation != generation {
            return false;
        }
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
        current.summary = SummaryState::Ready {
            total: 0,
            wins: 0,
            battery: 0,
            legacy: 0,
        };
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
        let summary = (|| {
            let mut reader = crate::database::HistoryReader::default();
            reader.page(
                &dir,
                &crate::database::Query {
                    room: NonZeroU64::new(room),
                    limit: 1,
                    ..Default::default()
                },
                crate::model::now(),
            )
        })();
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
                    Ok(h) => SummaryState::Ready {
                        total: h.total,
                        wins: h.wins,
                        battery: h.battery,
                        legacy: h.legacy_battery_count,
                    },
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
    window.refresh();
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
        SummaryState::Ready {
            total,
            wins,
            battery,
            legacy,
        } => {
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
    let mut chronological: std::collections::VecDeque<_> = rows.into_iter().collect();
    while let Some(event) = chronological.pop_back() {
        if event.live {
            sessions.push((Some(event.observed_at), None, event.seq));
        } else if let Some(session) = sessions
            .iter_mut()
            .rev()
            .find(|session| session.1.is_none())
        {
            session.1 = Some(event.observed_at);
        } else {
            sessions.push((None, Some(event.observed_at), event.seq));
        }
    }
    sessions.reverse();
    sessions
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
                format!("共 {} 条本机观测记录", history.total)
            },
            (history.total == 0).then(|| "暂无已记录的开下播状态变化".to_owned()),
            history.rows,
            false,
        ),
    };
    let page_count = total.div_ceil(STREAM_PAGE_SIZE).max(1);
    let list = col()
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
        })
        .when(!rows.is_empty(), |list| {
            list.children(pair_sessions(rows).into_iter().map(|(live, offline, seq)| {
                let stamp = |value| crate::model::local_timestamp(value).to_string();
                row()
                    .id(("room-stream-event", u64::try_from(seq).unwrap_or_default()))
                    .gap_2()
                    .pl_2()
                    .pr_4()
                    .py_2()
                    .hover(|style| style.bg(p.soft))
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        text(format!(
                            "开播 {}",
                            if live.is_some() {
                                stamp(live)
                            } else {
                                "—".into()
                            }
                        ))
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        text(format!(
                            "下播 {}",
                            if offline.is_some() {
                                stamp(offline)
                            } else {
                                "进行中/未记录".into()
                            }
                        ))
                        .flex_1()
                        .min_w_0(),
                    )
            }))
        });
    let recent = times.map(|times| {
        let live = crate::model::local_timestamp(times.last_live).to_string();
        let offline = crate::model::local_timestamp(times.last_offline).to_string();
        let value = |value: String| {
            if value.is_empty() {
                "尚未记录".to_owned()
            } else {
                value
            }
        };
        (value(live), value(offline))
    });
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
                .p_3()
                .rounded_lg()
                .bg(p.soft)
                .child(icon(IconName::Clock).text_color(p.amber))
                .child(
                    text("开播 / 下播历史")
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(badge(
                    status,
                    if error {
                        p.danger
                    } else if !loading && total > 0 {
                        p.green
                    } else {
                        p.muted
                    },
                    p,
                )),
        )
        .when_some(recent, |panel, (live, offline)| {
            panel.child(
                row()
                    .id("room-stream-recent")
                    .gap_2()
                    .border_b_1()
                    .border_color(p.line)
                    .hover(|style| style.bg(p.soft).rounded_lg())
                    .p_2()
                    .text_xs()
                    .child(text("最近开播").text_color(p.muted))
                    .child(text(live).min_w_0().flex_1())
                    .child(text("最近下播").text_color(p.muted))
                    .child(text(offline).min_w_0().flex_1()),
            )
        })
        .child(
            scroll_area("room-stream-history", scroll, list)
                .child(crate::ui_scroll::viewport_corners(None))
                .flex_1()
                .min_h_0(),
        );
    if total > 0 {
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
                .pt_2()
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
    fn stream_paging_keeps_total_blocks_reentry_and_rejects_stale_results() {
        let mut state = RoomHistoryState::default();
        let total = 2 * STREAM_PAGE_SIZE + 1;
        let first = crate::database::StreamHistory {
            total,
            ..Default::default()
        };
        assert!(state.finish_stream_page(0, Some(first.clone())));
        let second = state.begin_stream_page(1).unwrap();
        assert_eq!(state.stream.pagination(), (1, total, true));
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
    fn summary_uses_shared_battery_units() {
        let body = summary(&SummaryState::Ready {
            total: 3,
            wins: 2,
            battery: 705,
            legacy: 0,
        });
        assert!(body.contains("本机全部账号：3 条抽奖记录，中奖 2 条"));
        assert!(body.contains("已知所得 7.05 电池"));
        assert!(!body.contains("估计所得"));
    }

    #[test]
    fn legacy_income_is_explicitly_an_estimate() {
        let body = summary(&SummaryState::Ready {
            total: 3,
            wins: 2,
            battery: 710,
            legacy: 1,
        });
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
