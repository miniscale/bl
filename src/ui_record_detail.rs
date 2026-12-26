//! 名单只在打开详情时从本机读取。每个弹窗独立保存加载状态和滚动位置。
use super::*;
use crate::lottery_result::winner_list::{self, winner_fields, Winners};
use crate::ui_scroll::{with_vertical_scrollbar, LazyRows};
use std::num::NonZeroU64;

pub(super) fn show_record(
    item: Rc<RecordRow>,
    shared: &Shared,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) {
    // 仅当尚无最终状态且开奖时间未到时显示等待页。到点后即使结果还待核对，也可查看本地名单。
    let pending = !item.record.terminal() && item.record.end > crate::model::now();
    let result = Rc::new(RefCell::new(None));
    if !pending {
        // 后台只持有此弹窗结果槽的弱引用。弹窗关闭后，迟到的读取结果不会刷新另一个弹窗。
        let target = Rc::downgrade(&result);
        let record = item.record.clone();
        let shared = shared.clone();
        let task = cx
            .background_executor()
            .spawn(async move { winner_list::load(&record, &shared) });
        cx.spawn_in(window, async move |_, cx| {
            let data = task.await;
            if let Some(target) = target.upgrade() {
                target.replace(Some(Rc::new(data)));
                let _ = cx.update(|window, _| window.refresh());
            }
        })
        .detach();
    }
    open_detail_with_owner(item, pending, result, Some(cx.weak_entity()), window, cx);
}

// 独立的名单布局测试只提供 App，没有可供导航的主窗口实体。
#[cfg(test)]
fn open_detail(
    item: Rc<RecordRow>,
    pending: bool,
    result: Rc<RefCell<Option<Rc<Winners>>>>,
    window: &mut Window,
    cx: &mut App,
) -> Rc<RefCell<LazyRows>> {
    open_detail_with_owner(item, pending, result, None, window, cx)
}

fn log_links(record: &crate::ledger::Record) -> impl Iterator<Item = (&'static str, NonZeroU64)> {
    [("抽奖编号", record.id), ("房间号", record.room)]
        .into_iter()
        .filter_map(|(label, value)| NonZeroU64::new(value).map(|id| (label, id)))
}

impl LotteryApp {
    pub(super) fn search_room_records(
        &mut self,
        room: NonZeroU64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preview
            || self.exiting
            || self.ui_suspended
            || self.data_directory_gate(cx).restore_pending_or_busy()
        {
            return;
        }
        window.close_dialog(cx);
        self.navigate_with_history(
            Page::History,
            Some(crate::database::Query {
                room: Some(room),
                ..Default::default()
            }),
            window,
            cx,
        );
    }
}

fn open_detail_with_owner(
    item: Rc<RecordRow>,
    pending: bool,
    result: Rc<RefCell<Option<Rc<Winners>>>>,
    owner: Option<WeakEntity<LotteryApp>>,
    window: &mut Window,
    cx: &mut App,
) -> Rc<RefCell<LazyRows>> {
    let scroll = ScrollHandle::new();
    #[cfg(all(test, feature = "room-records-ui-test"))]
    room_record_tests::DETAIL_SCROLL.set(Some(scroll.clone()));
    let list = Rc::new(RefCell::new(LazyRows::default()));
    let rows = list.clone();
    let content_focus = detail_content_focus();
    window.open_dialog(cx, move |dialog, window, cx| {
        let focus = content_focus(window, cx);
        let p = Palette::new(cx);
        let font = cx.theme().font_size;
        let height = (window.viewport_size().height * 0.65).min(font * 26.);
        let details = div().track_focus(&focus).child(detail_body(&item, p));
        let mut dialog = dialog.title(format!("{}详情", item.kind_label));
        #[cfg(test)]
        { dialog = dialog.entrance(gpui_kit::component::dialog::DialogEntrance::None); }
        if let Some(app) = owner.as_ref().and_then(|owner| owner.upgrade()) {
            let busy = app.read(cx).log_center.busy();
            let mut links = log_links(&item.record).peekable();
            if links.peek().is_some() {
                let label = if busy {
                    "历史日志处理中，请稍后再查"
                } else {
                    "历史日志 · 关键词查询"
                };
                let actions = row()
                    .gap_2()
                    .flex_wrap()
                    .child(text(label).text_xs().text_color(p.muted))
                    .children(links.enumerate().map(|(i, (label, id))| {
                        let owner = app.downgrade();
                        Button::new(("record-log-search", i))
                            .small()
                            .icon(IconName::Search)
                            .label(format!("按{label}查"))
                            .tooltip(format!(
                                "在全部历史日志中搜索包含「{id}」的文本，可能匹配其他记录"
                            ))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |ui, cx| {
                                    ui.search_record_logs(id, window, cx);
                                });
                            })
                    }));
                let actions = actions.when_some(NonZeroU64::new(item.record.room), |r, room| {
                    let owner = app.downgrade();
                    let ui = app.read(cx);
                    r.child(Button::new("record-room-history").small().label("查该房间全部记录")
                        .tooltip(if ui.preview { "示例预览不查询本地记录".to_owned() } else {
                            format!("按房间号 {room} 精确查询本机所有账号、类型、状态和日期的抽奖记录")
                        })
                        .disabled(ui.preview || ui.exiting || ui.ui_suspended || ui.data_directory_gate(cx).restore_pending_or_busy())
                        .on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |ui, cx| ui.search_room_records(room, window, cx));
                        }))
                });
        #[cfg(all(test, feature = "room-records-ui-test"))]
        let actions = actions.on_children_prepainted(|cells, _, _| room_record_tests::DETAIL_ACTIONS.set(cells));
                let actions = actions.when(crate::database::claims::eligible(&item.record), |r| {
                    let owner = app.downgrade();
                    let ui = app.read(cx);
                    let record = item.record.clone();
                    r.child(Button::new("claim-this-win").small().primary().label("中奖跟进")
                        .disabled(ui.preview || ui.exiting || ui.restore.pending() || ui.claim_saving)
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |ui, cx| ui.show_claim_for(&record, w, cx));
                        }))
                });
                dialog = dialog.footer(actions);
            }
        }
        if pending {
            return dialog
                .width((font * 32.).min(window.viewport_size().width * 0.9))
                .child(dialog_scroll_area(
                    "record-detail-scroll",
                    &scroll,
                    height,
                    details.child(
                        div()
                            .mt_2()
                            .rounded_lg().bg(p.soft).p_3()
                            .text_sm()
                            .text_color(p.muted)
                            .child(row().gap_2().child(icon(IconName::Clock)).child(text("等待开奖，开奖后可在这里查看名单"))),
                    ),
                ));
        }
        let width = (font * 62.).min(window.viewport_size().width * 0.92);
        dialog.width(width).child(
            row()
                .items_stretch()
                .w_full()
                .h(height)
                .child(
                    scroll_area("record-detail-scroll", &scroll, details)
                        .w_0()
                        .child(crate::ui_scroll::viewport_corners(None).right_3())
                        .min_w_0(),
                )
                .child(
                    winner_panel(
                        result.borrow().clone(),
                        &mut rows.borrow_mut(),
                        item.record.kind == "red",
                        font,
                        p,
                    )
                    .w(width * 0.44)
                    .flex_none(),
                ),
        )
    });
    list
}

// UI Automation harness expands a much larger GPUI future than normal unit tests.
// Keep it opt-in so database/unit test builds do not hit test-harness recursion limits.
#[cfg(all(test, feature = "room-records-ui-test"))]
#[path = "ui_room_record_tests.rs"]
pub(super) mod room_record_tests;

fn winner_panel(
    data: Option<Rc<Winners>>,
    rows: &mut LazyRows,
    red: bool,
    font: Pixels,
    p: Palette,
) -> Div {
    let mut heading = row()
        .flex_shrink_0()
        .gap_2()
        .p_3()
        .bg(p.soft)
        .rounded_lg()
        .child(icon(IconName::Trophy).text_color(p.amber))
        .child(
            div()
                .flex_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text("获奖名单")),
        );
    let panel = col().flex_1().min_w_0().gap_1().text_sm().text_color(p.ink);
    let Some(data) = data else {
        return panel
            .child(heading)
            .child(div().p_3().text_color(p.muted).child(text("正在读取名单…")));
    };
    let count = data.entries.len();
    if count == 0 {
        let message = if data.read_failed {
            "读取开奖日志失败，请重新打开详情重试。"
        } else {
            "本机暂无这场抽奖的名单。名单可能尚未返回、未记录或已清理。"
        };
        return panel.child(heading).child(
            div()
                .p_3()
                .text_color(if data.read_failed { p.danger } else { p.muted })
                .child(text(message)),
        );
    }
    // 历史读取失败时仍可能有内存名单。完整性由读取层判断，不能仅凭当前行数或读取是否报错推断。
    let (quality, color) = if data.complete {
        ("完整名单", p.green)
    } else {
        ("部分名单", p.amber)
    };
    heading = heading.child(badge(format!("{quality} · {count} 人"), color, p));
    let row_height = font * 3.25;
    rows.prepare(count, 1, row_height, false);
    let panel = panel.child(heading).when(data.read_failed, |panel| {
        panel.child(
            div()
                .px_2()
                .text_xs()
                .text_color(p.amber)
                .child(text("历史日志读取失败，仅显示当前保留的名单。")),
        )
    });
    let list = rows.render(move |i, _, _| {
        let (id, name, prize) = winner_fields(&data.entries[i], red);
        let mine = id == "本人";
        let identity = col()
            .gap_0()
            .flex_1()
            .min_w_0()
            .when(mine, |d| d.text_color(p.green))
            .child(
                text(if name.is_empty() { id } else { name }.to_owned())
                    .font_weight(FontWeight::MEDIUM),
            )
            .when(!name.is_empty(), |d| {
                d.child(text(id.to_owned()).text_xs().text_color(if mine {
                    p.green
                } else {
                    p.muted
                }))
            });
        let line = row()
            .w_full()
            .min_w_0()
            .min_h(row_height)
            .gap_2()
            .pl_2()
            .pr_1()
            .py_1()
            .when(i + 1 < count, |d| d.border_b_1().border_color(p.line))
            .when(mine, |d| d.bg(p.wash(p.green)))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .w(rems(if count >= 1000 { 2.25 } else { 1.75 }))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(p.muted)
                    .child(text((i + 1).to_string())),
            )
            .child(identity)
            .when_some(prize, |d, prize| {
                d.child(
                    div()
                        .max_w(relative(0.36))
                        .flex_shrink_0()
                        .text_color(if mine { p.green } else { p.blue })
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text(prize.to_owned())),
                )
            });
        #[cfg(test)]
        let line = line.on_children_prepainted(move |cells, _, _| {
            if i < 2 {
                WINNER_CELLS.with_borrow_mut(|rows| rows[i] = cells);
            }
        });
        line.id(("winner", i))
            .when(!mine, |d| d.hover(|style| style.bg(p.soft)))
            .into_any_element()
    });
    panel.child(
        with_vertical_scrollbar("winner-list", "winner-scrollbar", &rows.state, list)
            .child(crate::ui_scroll::viewport_corners(None).right_3()),
    )
}

#[cfg(test)]
mod tests {
    use super::winner_fields;

    #[test]
    fn log_links_use_record_numbers_and_skip_missing_ids() {
        let (_, shared, _) = super::preview::sample();
        let mut record = shared.lock().unwrap().records[0].clone();
        let links = |record: &crate::ledger::Record| {
            super::log_links(record)
                .map(|(label, id)| (label, id.get()))
                .collect::<Vec<_>>()
        };
        record.id = u64::MAX;
        record.room = 12345;
        assert_eq!(links(&record), [("抽奖编号", u64::MAX), ("房间号", 12345)]);
        record.id = 0;
        assert_eq!(links(&record), [("房间号", 12345)]);
        record.room = 0;
        assert!(links(&record).is_empty());
    }

    #[test]
    fn winner_fields_keep_names_and_missing_values() {
        assert_eq!(
            winner_fields("本人 ·  · 棒棒糖 ×3", true),
            ("本人", "", Some("棒棒糖 ×3"))
        );
        assert_eq!(
            winner_fields("UID 1 · 春 · 秋 · 48 电池", true),
            ("UID 1", "春 · 秋", Some("48 电池"))
        );
        assert_eq!(
            winner_fields("本人 · 小明 · 棒棒糖 ×3", true),
            ("本人", "小明", Some("棒棒糖 ×3"))
        );
        assert_eq!(
            winner_fields("UID 2 · 1.05 电池", true),
            ("UID 2", "", Some("1.05 电池"))
        );
        assert_eq!(
            winner_fields("本人 · 30亲密度", true),
            ("本人", "", Some("30亲密度"))
        );
        assert_eq!(winner_fields("UID 3", true), ("UID 3", "", None));
        assert_eq!(
            winner_fields("UID 未提供 · 小红", true),
            ("UID 未提供", "小红", None)
        );
        assert_eq!(
            winner_fields("UID 4 · 春 · 秋", false),
            ("UID 4", "春 · 秋", None)
        );
    }
}

#[cfg(test)]
thread_local! {
    static WINNER_CELLS: RefCell<[Vec<Bounds<Pixels>>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) };
}

#[cfg(test)]
pub(super) fn check_winner_scroll(window: &mut Window, cx: &mut App) {
    let (_, shared, _) = preview::sample();
    let record = shared.lock().unwrap().records[1].clone();
    let item = Rc::new(crate::lottery_display::record_row(
        &record,
        crate::model::now(),
    ));
    let mut users = (1..=44)
        .map(|uid| serde_json::json!({"uid":uid,"uname":format!("观众{uid}"),"gift_name":"棒棒糖"}))
        .collect::<Vec<_>>();
    users[0] = serde_json::json!({"uid":record.uid,"uname":"小明","gift_name":"电池","num":4800});
    users[1] = serde_json::json!({"uid":1056997306,"uname":"长昵称测试".repeat(6),"gift_name":"电池","num":120});
    crate::lottery_result::log_draw(
        &record,
        &serde_json::json!({"award_num":44,"winners":users}),
        &shared,
    );
    let data = Rc::new(winner_list::load(&record, &shared));
    for (mode, width) in [(ThemeMode::Light, None), (ThemeMode::Dark, Some(px(280.)))] {
        Theme::change(mode, Some(window), cx);
        crate::ui_scroll::TEST_WIDTH.set(width);
        let result = Rc::new(RefCell::new(None));
        let rows = open_detail(item.clone(), false, result.clone(), window, cx);
        window.refresh();
        window.draw(cx).clear(cx);
        result.replace(Some(data.clone()));
        // 首帧根据实际列宽补齐虚拟列表的行高估计，下一帧读取可见项布局。
        window.refresh();
        window.draw(cx).clear(cx);
        window.refresh();
        window.draw(cx).clear(cx);
        let state = rows.borrow().state.clone();
        assert_eq!(state.item_count(), 44);
        eprintln!(
            "winner list {mode:?} viewport={:?}, window={:?}",
            state.viewport_bounds(),
            window.viewport_size()
        );
        assert!(state.viewport_bounds().size.width > px(200.));
        assert!(state.viewport_bounds().size.height > px(100.));
        let [short, long] = WINNER_CELLS.take();
        let viewport = state.viewport_bounds();
        for cells in [&short, &long] {
            assert_eq!(cells.len(), 3);
            assert!(cells[0].right() < cells[1].left());
            assert!(cells[1].right() < cells[2].left());
            // 奖品列到外沿的间距包含正文内边距和正文外独立的滚动条区。
            let gutter = window.rem_size() * crate::ui_scroll::GUTTER_REM;
            assert!(cells[2].right() < viewport.right());
            let inset = viewport.right() + gutter - cells[2].right();
            assert!(
                (px(10.)..=px(20.)).contains(&inset),
                "{viewport:?} {cells:?}"
            );
        }
        // 非整数缩放时，位置与宽度相加可能产生微小的浮点误差。
        assert!((short[1].left() - long[1].left()).abs() < px(0.01));
        assert!((short[2].right() - long[2].right()).abs() < px(0.01));
        assert!(long[1].size.height > short[1].size.height);
        state.scroll_to(ListOffset {
            item_ix: 43,
            offset_in_item: px(0.),
        });
        window.refresh();
        window.draw(cx).clear(cx);
        let last = state.bounds_for_item(43).unwrap();
        assert!(last.bottom() <= state.viewport_bounds().bottom() + px(1.));
        assert!(last.top() >= state.viewport_bounds().top());
        window.close_dialog(cx);
        crate::ui_scroll::TEST_WIDTH.set(None);
    }
}
