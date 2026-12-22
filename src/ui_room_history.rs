//! 房间范围的本机抽奖记录摘要；读库只在详情打开时异步触发。
use super::*;
use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

#[derive(Clone, Debug, Default)]
pub(super) enum RoomHistoryState {
    #[default]
    Loading,
    Ready {
        total: usize,
        wins: usize,
        /// 与 History::battery 相同：百分之一电池，不是电池个数。
        battery: u64,
        legacy: usize,
    },
    Failed,
}

// 准入由持有 LotteryApp 的调用方同步完成，不能在 Context 上重新借用同一个实体。
// 租约覆盖后台 reader 的完整生命周期，即使弹窗已关闭也不会提前允许恢复数据目录。
pub(super) fn load_room_history(
    room: u64,
    lease: Option<crate::ui::data_reads::Lease>,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) -> Rc<RefCell<RoomHistoryState>> {
    let state = Rc::new(RefCell::new(RoomHistoryState::Loading));
    let Some(room) = NonZeroU64::new(room) else {
        *state.borrow_mut() = RoomHistoryState::Ready { total: 0, wins: 0, battery: 0, legacy: 0 };
        return state;
    };
    let Some(lease) = lease else {
        *state.borrow_mut() = RoomHistoryState::Failed;
        return state;
    };
    let dir = store::dir();
    let task = cx.background_executor().spawn(async move {
        let result = {
            let mut reader = crate::database::HistoryReader::default();
            // 不带关键词、账号、类型、状态或日期限制；limit 只限制行，不限制汇总。
            reader.page(
                &dir,
                &crate::database::Query { room: Some(room), limit: 1, ..Default::default() },
                crate::model::now(),
            )
        };
        drop(lease);
        result
    });
    // 每次打开单独保存结果；关闭后不向新的详情写入或刷新迟到的数据。
    let target = Rc::downgrade(&state);
    cx.spawn_in(window, async move |_, cx| {
        let result = task.await;
        if let Some(target) = target.upgrade() {
            *target.borrow_mut() = match result {
                Ok(h) => RoomHistoryState::Ready {
                    total: h.total,
                    wins: h.wins,
                    battery: h.battery,
                    legacy: h.legacy_battery_count,
                },
                Err(_) => RoomHistoryState::Failed,
            };
            let _ = cx.update(|window, _| window.refresh());
        }
    }).detach();
    state
}

fn summary(state: &RoomHistoryState) -> String {
    match state {
        RoomHistoryState::Loading => "正在读取本机抽奖记录…".to_owned(),
        RoomHistoryState::Failed => "本机记录暂不可读，请稍后重新打开详情。".to_owned(),
        RoomHistoryState::Ready { total, wins, battery, legacy } => {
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

pub(super) fn panel(
    state: &Rc<RefCell<RoomHistoryState>>,
    owner: Option<WeakEntity<LotteryApp>>,
    room: u64,
    cx: &App,
) -> Div {
    let p = Palette::new(cx);
    let body = summary(&state.borrow());
    let mut result = col().gap_1()
        .child(text("房间抽奖记录摘要").font_weight(FontWeight::SEMIBOLD))
        .child(text(body).text_sm().text_color(p.muted));
    if let (Some(owner), Some(room)) = (owner, NonZeroU64::new(room)) {
        result = result.child(Button::new("room-history-all").small()
            .label("查看该房间全部记录")
            .tooltip(format!("按房间号 {room} 精确查询本机所有账号、类型、状态和日期的抽奖记录"))
            .on_click(move |_, window, cx| {
                let _ = owner.update(cx, |ui, cx| ui.search_room_records(room, window, cx));
            }));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{summary, RoomHistoryState};

    #[test]
    fn summary_uses_shared_battery_units() {
        let body = summary(&RoomHistoryState::Ready { total: 3, wins: 2, battery: 705, legacy: 0 });
        assert!(body.contains("本机全部账号：3 条抽奖记录，中奖 2 条"));
        assert!(body.contains("已知所得 7.05 电池"));
        assert!(!body.contains("估计所得"));
    }

    #[test]
    fn legacy_income_is_explicitly_an_estimate() {
        let body = summary(&RoomHistoryState::Ready { total: 3, wins: 2, battery: 710, legacy: 1 });
        assert!(body.contains("估计所得 7.1 电池"));
        assert!(body.contains("1 条旧记录按文案折算，单位未核实"));
        assert!(!body.contains("已知所得"));
    }
}
