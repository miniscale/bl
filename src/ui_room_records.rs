//! 直播间详情中的本机抽奖和中奖记录。每个标签独占一页快照和滚动位置。
use super::*;
use crate::database::{HistoryReader, Query};
use crate::lottery_info::{battery_value, PersonalAmount};
use std::num::NonZeroU64;

const PAGE_SIZE: usize = 10;

#[derive(Default)]
pub(super) struct Records {
    phase: Phase,
    pending: Option<usize>,
    scroll: ScrollHandle,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Loading,
    Failed(usize),
    Ready {
        page: usize,
        total: usize,
        entries: Vec<Entry>,
    },
}

struct Entry {
    item: RecordRow,
    title: String,
    time: String,
    amount: Option<String>,
}

impl Entry {
    fn new(record: &crate::ledger::Record, now: u64) -> Self {
        let item = crate::lottery_display::record_row(record, now);
        let time = [("开奖", record.end), ("更新", record.updated)]
            .into_iter()
            .find_map(|(label, seconds)| {
                let stamp = crate::model::local_timestamp(Some(seconds));
                (!stamp.is_empty()).then(|| format!("{label} {stamp}"))
            })
            .unwrap_or_else(|| "时间未知".to_owned());
        let title = item.headline();
        // 中奖行只展示本人奖项；旧记录保留原说明，不能拿整个奖池补齐个人金额。
        let amount = if record.status == "win" {
            match record.info.personal_amount {
                Some(PersonalAmount::Battery(value)) => {
                    Some(format!("获得 {}", battery_value(value)))
                }
                Some(PersonalAmount::Intimacy(value)) => Some(format!("获得 {value} 亲密度")),
                Some(PersonalAmount::Gift(count)) if record.detail.trim().is_empty() => {
                    Some(format!("获得礼物 ×{count}"))
                }
                _ => item.visible_detail().map(str::to_owned),
            }
        } else {
            item.prize_summary()
        };
        Self {
            item,
            title,
            time,
            amount,
        }
    }
}

impl Records {
    fn begin_page(&mut self, page: usize) -> bool {
        if self.pending.is_some() {
            return false;
        }
        // 保留已有快照；用请求页拦截连点，不让分页按钮随读库短暂变灰。
        if let Phase::Ready {
            page: current,
            total,
            ..
        } = self.phase
        {
            if current.abs_diff(page) != 1 || page >= total.div_ceil(PAGE_SIZE) {
                return false;
            }
        } else {
            self.phase = Phase::Loading;
        }
        self.pending = Some(page);
        true
    }

    fn finish_page(&mut self, page: usize, phase: Phase) -> bool {
        if self.pending != Some(page) {
            return false;
        }
        *self = Self {
            phase,
            ..Default::default()
        };
        true
    }
}

fn query(room: u64, wins: bool, page: usize) -> Option<Query> {
    Some(Query {
        room: Some(NonZeroU64::new(room)?),
        wins,
        page,
        limit: PAGE_SIZE,
        ..Default::default()
    })
}

pub(super) fn load(
    state: &Rc<RefCell<Records>>,
    owner: WeakEntity<LotteryApp>,
    room: u64,
    wins: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let page = match state.borrow().phase {
        Phase::Idle => 0,
        Phase::Failed(page) => page,
        _ => return,
    };
    load_page(state, owner, room, wins, page, window, cx);
}

fn load_page(
    state: &Rc<RefCell<Records>>,
    owner: WeakEntity<LotteryApp>,
    room: u64,
    wins: bool,
    page: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(query) = query(room, wins, page) else {
        return;
    };
    if !state.borrow_mut().begin_page(page) {
        return;
    }
    let Some(lease) = owner
        .upgrade()
        .and_then(|app| app.read(cx).begin_data_read(cx, false))
    else {
        state.borrow_mut().finish_page(page, Phase::Failed(page));
        window.refresh();
        return;
    };
    if matches!(state.borrow().phase, Phase::Loading) {
        window.refresh();
    }
    let dir = store::dir();
    let task = cx.background_executor().spawn(async move {
        let result = HistoryReader::default().page(&dir, &query, crate::model::now());
        drop(lease);
        result
            .map(|history| Phase::Ready {
                page: history.page,
                total: history.total,
                entries: history
                    .rows
                    .iter()
                    .map(|record| Entry::new(record, history.queried_at))
                    .collect(),
            })
            .unwrap_or(Phase::Failed(page))
    });
    let target = Rc::downgrade(state);
    window
        .spawn(cx, async move |cx| {
            let phase = task.await;
            if let Some(target) = target.upgrade() {
                if target.borrow_mut().finish_page(page, phase) {
                    let _ = cx.update(|window, _| window.refresh());
                }
            }
        })
        .detach();
}

fn line(entry: &Entry, p: Palette) -> impl IntoElement {
    let item = &entry.item;
    let won = item.record.status == "win";
    let kind = if item.record.kind == "red" {
        p.danger
    } else {
        p.blue
    };
    col()
        .id(format!("room-record-{}", item.record.key()))
        .gap_1()
        .pl_2()
        .pr_4()
        .py_2()
        .border_b_1()
        .border_color(p.line)
        .hover(|style| style.bg(p.soft))
        .child(
            row()
                .gap_2()
                .child(badge(item.kind_label.clone(), kind, p))
                .child(
                    text(entry.title.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(badge(
                    item.short_status(),
                    LotteryApp::record_color(item, p),
                    p,
                )),
        )
        .child(
            row()
                .gap_2()
                .text_xs()
                .text_color(p.muted)
                .child(text(entry.time.clone()).flex_shrink_0())
                .when_some(entry.amount.clone(), |r, amount| {
                    r.child(
                        text(amount)
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(if won { p.green } else { p.muted }),
                    )
                }),
        )
        .tooltip({
            let info = format!(
                "{} · {} · 编号 {}\n{}",
                entry.title,
                entry.time,
                item.record.id,
                entry.amount.as_deref().unwrap_or(item.short_status())
            );
            move |window, cx| Tooltip::new(info.clone()).build(window, cx)
        })
}

pub(super) fn panel(
    state: &Rc<RefCell<Records>>,
    owner: WeakEntity<LotteryApp>,
    room: u64,
    wins: bool,
    cx: &App,
) -> Div {
    let p = Palette::new(cx);
    let panel = col()
        .h_full()
        .min_h_0()
        .min_w_0()
        .gap_1()
        .text_sm()
        .text_color(p.ink);
    let message = |label: &'static str| div().p_3().text_color(p.muted).child(text(label));
    if room == 0 {
        return panel.child(message("房间号未知，无法查询本机记录"));
    }
    let button = |id: &'static str, label: &'static str, page: usize| {
        let state = state.clone();
        let owner = owner.clone();
        Button::new(id)
            .small()
            .label(label)
            .on_click(move |_, window, cx| {
                load_page(&state, owner.clone(), room, wins, page, window, cx);
            })
    };
    let current = state.borrow();
    match &current.phase {
        Phase::Idle | Phase::Loading => panel.child(message("正在读取本机记录…")),
        Phase::Failed(page) => panel.child(
            row()
                .p_2()
                .child(text("本机记录暂不可读").text_color(p.danger))
                .child(button("room-record-retry", "重试", *page)),
        ),
        Phase::Ready { entries, .. } if entries.is_empty() => panel.child(message(if wins {
            "本机暂无该房间的中奖记录"
        } else {
            "本机暂无该房间的抽奖记录"
        })),
        Phase::Ready {
            page,
            total,
            entries,
        } => {
            let pages = total.div_ceil(PAGE_SIZE).max(1);
            let id = if wins {
                "room-win-list"
            } else {
                "room-record-list"
            };
            let list = col()
                .gap_0()
                .children(entries.iter().map(|entry| line(entry, p)));
            panel
                .child(scroll_area(id, &current.scroll, list).flex_1().min_h_0())
                .child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .justify_between()
                        .pt_1()
                        .child(
                            button("room-record-prev", "上一页", page.saturating_sub(1))
                                .disabled(*page == 0),
                        )
                        .child(
                            text(format!(
                                "本机全部账号 · {total} 条 · {} / {pages}",
                                page + 1
                            ))
                            .text_xs()
                            .text_color(p.muted),
                        )
                        .child(
                            button("room-record-next", "下一页", page + 1)
                                .disabled(page + 1 >= pages),
                        ),
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn room_scope_cannot_fall_back_to_all_rooms() {
        assert!(query(0, true, 0).is_none());
        for wins in [false, true] {
            let filter = query(123, wins, 2).unwrap();
            assert_eq!(filter.room.unwrap().get(), 123);
            assert_eq!(filter.wins, wins);
            assert_eq!((filter.page, filter.limit), (2, PAGE_SIZE));
        }
    }

    #[test]
    fn paging_keeps_ready_snapshot_blocks_reentry_and_rejects_stale_results() {
        let ready = |page| Phase::Ready {
            page,
            total: 25,
            entries: vec![Entry::new(&red_record(), 1)],
        };
        let mut state = Records::default();
        assert!(state.begin_page(0));
        assert!(matches!(state.phase, Phase::Loading));
        assert!(!state.begin_page(0));
        assert!(!state.finish_page(1, Phase::Failed(1)));
        assert!(state.finish_page(0, ready(0)));
        assert!(state.begin_page(1));
        assert!(state.finish_page(1, ready(1)));
        assert!(state.begin_page(2));
        assert!(!state.begin_page(2));
        assert!(!state.begin_page(0));
        assert!(!state.finish_page(1, Phase::Failed(1)));
        assert!(matches!(
            &state.phase,
            Phase::Ready { page: 1, total: 25, entries } if entries.len() == 1
        ));
        assert!(state.finish_page(2, Phase::Failed(2)));
        assert!(matches!(state.phase, Phase::Failed(2)));
        assert!(state.begin_page(2));
        assert!(matches!(state.phase, Phase::Loading));
        assert!(state.finish_page(2, ready(2)));
        assert!(matches!(state.phase, Phase::Ready { page: 2, .. }));
        assert!(!state.begin_page(2));
        assert!(!state.finish_page(2, Phase::Failed(2)));
    }

    fn red_record() -> crate::ledger::Record {
        crate::ledger::Record {
            uid: 1,
            room: 2,
            kind: "red".into(),
            id: 3,
            title: "电池红包".into(),
            status: "win".into(),
            detail: String::new(),
            end: 0,
            updated: 0,
            info: Default::default(),
        }
    }

    #[test]
    fn personal_prize_is_not_the_pool_and_missing_times_stay_unknown() {
        let mut record = red_record();
        record.info.total_price = Some(52000);
        let entry = Entry::new(&record, 1);
        assert!(entry.amount.is_none());
        assert_eq!(entry.time, "时间未知");
        record.info.personal_amount = Some(PersonalAmount::Battery(125));
        assert_eq!(
            Entry::new(&record, 1).amount.as_deref(),
            Some("获得 1.25 电池")
        );
        record.info.personal_amount = Some(PersonalAmount::Intimacy(20));
        assert_eq!(
            Entry::new(&record, 1).amount.as_deref(),
            Some("获得 20 亲密度")
        );
        record.status = "lose".into();
        assert_eq!(
            Entry::new(&record, 1).amount.as_deref(),
            Some("奖池总值 520 电池")
        );
    }
}
