//! Windows 隐藏窗口实际绘制/输入验收；单独运行，LOCALAPPDATA 仅指向离线临时库。
// Do not glob-import the parent: gpui_kit's `test` attribute is re-exported there
// and would shadow Rust's built-in #[test], recursively expanding this harness.
use super::{open_detail_with_owner, Winners};
use crate::database::Query;
use crate::store;
use crate::ui::{preview, LotteryApp, Page};
use gpui_kit::component::{Theme, ThemeMode, WindowExt as _};
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, Entity, KeyDownEvent, Keystroke, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, ScrollDelta, ScrollEvent,
    ScrollHandle, Window, WindowBounds, WindowOptions,
};
use std::{
    cell::{Cell, RefCell},
    env, fs,
    num::NonZeroU64,
    rc::Rc,
    time::Duration,
};

thread_local! {
    pub(in crate::ui::view) static ACTUAL_VIEWPORT: Cell<bool> = const { Cell::new(false) };
    pub(in crate::ui::view) static DETAIL_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(in crate::ui::view) static HISTORY_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(in crate::ui::view) static SEARCH_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(in crate::ui::view) static PAGER_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static DETAIL_SCROLL: Cell<Option<ScrollHandle>> = const { Cell::new(None) };
}

fn draw(window: &mut Window, cx: &mut App) {
    for _ in 0..2 {
        window.refresh();
        window.draw(cx).clear(cx);
    }
}

fn click(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    assert_visible(bounds, window);
    let position = bounds.center();
    for event in [
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }),
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
    ] {
        window.dispatch_event(event, cx);
        draw(window, cx);
    }
}

fn assert_visible(bounds: Bounds<Pixels>, window: &Window) {
    assert!(
        bounds.size.width > px(1.) && bounds.size.height > px(1.),
        "空点击区域 {bounds:?}"
    );
    assert!(
        bounds.left() >= px(0.)
            && bounds.top() >= px(0.)
            && bounds.right() <= window.viewport_size().width + px(1.)
            && bounds.bottom() <= window.viewport_size().height + px(1.),
        "控件超出实际视口 {:?}: {bounds:?}",
        window.viewport_size()
    );
}

// 在同一 UI 回调中点击并强制绘制，此时后台回包还不能更新窗口。
// 既检查等待帧的布局，也验证外观保持启用的按钮不能重复派发请求。
fn click_history_pager(app: &Entity<LotteryApp>, forward: bool, window: &mut Window, cx: &mut App) {
    draw(window, cx);
    let pager = PAGER_ACTIONS.take();
    let actions = HISTORY_ACTIONS.take();
    let search = SEARCH_ACTIONS.take();
    let ui = app.read(cx);
    let first = LotteryApp::page_entries(&ui.panels, ui.page, ui.pending_filter).0[0].clone();
    let page = ui.history_result.page;
    let top = ui.record_scroll.state.logical_scroll_top();
    let viewport = ui.record_scroll.state.viewport_bounds();
    let button = pager[if forward { 2 } else { 0 }];
    click(button, window, cx);
    assert!(app.read(cx).history_busy);
    let reads = app.read(cx).data_reads.active();
    click(button, window, cx);
    click(search[1], window, cx);
    click(*actions.last().unwrap(), window, cx);
    for slow in [false, true] {
        if slow {
            app.update(cx, |ui, cx| {
                ui.history_slow = true;
                cx.notify();
            });
            draw(window, cx);
        }
        let ui = app.read(cx);
        assert!(ui.history_busy && !ui.history_controls_busy() && !ui.history_exporting);
        assert_eq!(ui.data_reads.active(), reads, "重复点击不得重复派发");
        assert_eq!(
            (ui.history_query.page, ui.history_result.page),
            (page, page)
        );
        let rows = LotteryApp::page_entries(&ui.panels, ui.page, ui.pending_filter).0;
        assert!(Rc::ptr_eq(&first, &rows[0]));
        assert_eq!(ui.record_scroll.state.logical_scroll_top(), top);
        assert_eq!(ui.record_scroll.state.viewport_bounds(), viewport);
        assert_eq!(SEARCH_ACTIONS.take(), search);
        assert_eq!(PAGER_ACTIONS.take(), pager);
        assert_eq!(HISTORY_ACTIONS.take(), actions);
    }
}

fn open_record(
    app: &Entity<LotteryApp>,
    record: &crate::ledger::Record,
    window: &mut Window,
    cx: &mut App,
) {
    open_record_state(app, record, false, window, cx);
}

fn open_record_state(
    app: &Entity<LotteryApp>,
    record: &crate::ledger::Record,
    pending: bool,
    window: &mut Window,
    cx: &mut App,
) {
    DETAIL_ACTIONS.set(Vec::new());
    let item = Rc::new(crate::lottery_display::record_row(
        record,
        crate::model::now(),
    ));
    // 使用已加载的空名单绕开日志查询，点击仍调用生产的所有导航/读库代码。
    open_detail_with_owner(
        item,
        pending,
        Rc::new(RefCell::new(Some(Rc::new(Winners::default())))),
        Some(app.downgrade()),
        window,
        cx,
    );
    draw(window, cx);
    assert!(window.has_active_dialog(cx));
}

#[test]
#[ignore = "需 Windows 图形环境；隔离本地目录，单独 --ignored --test-threads=1 --nocapture"]
fn hidden_room_records_navigate_filter_export_and_clear() {
    let previous = env::var_os("LOCALAPPDATA");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("bili-room-records-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    env::set_var("LOCALAPPDATA", &root);
    let data = store::dir();
    let mut db = crate::database::open(&data).unwrap();
    let at = crate::model::now();
    let records: Vec<_> = (0..28)
        .map(|i| crate::ledger::Record {
            uid: i % 3 + 1,
            room: if i < 26 { 12345 } else { 123456 },
            id: i + 1,
            kind: if i % 2 == 0 { "red" } else { "anchor" }.into(),
            title: "隔离房间记录".into(),
            status: if i % 3 == 0 { "lose" } else { "joined" }.into(),
            updated: if i == 0 { 1 } else { at },
            end: if i < 3 { at + 600 } else { at - 60 },
            detail: "详情长说明用于实际滚动。".repeat(160),
            info: Default::default(),
        })
        .collect();
    crate::database::save(&mut db, &records).unwrap();
    drop(db);
    let completed = Rc::new(Cell::new(0));
    let done = completed.clone();
    let error = Rc::new(RefCell::new(None::<String>));
    let outcome = error.clone();
    ACTUAL_VIEWPORT.set(true);
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.spawn(async move |cx| {
            let result: anyhow::Result<()> = async {
                let options = WindowOptions { show: false, focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(960.), px(640.))))),
                    ..Default::default() };
                let shared_records = records.clone();
                let (handle, app) = cx.update(|cx| gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
                    let (mut config, shared, _) = preview::sample();
                    config.ui_font_size = 18;
                    config.history_display_limit = 20;
                    config.auto_start_monitor = false;
                    config.notifications_enabled = false;
                    config.log_persist = false;
                    shared.lock().unwrap().records = shared_records;
                    let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                    ui.native = None;
                    ui.preview = false;
                    ui.ui_preferences.sidebar_collapsed = true;
                    ui
                }))).await?;
                handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))?;
                cx.background_executor().timer(Duration::from_millis(80)).await;
                for theme in [ThemeMode::Light, ThemeMode::Dark] {
                    for (source, index) in [(Page::Active, 0), (Page::Ended, 1), (Page::History, 2)] {
                        handle.update(cx, |_, window, cx| {
                            window.bounds_changed(cx);
                            assert!(window.viewport_size().width >= px(950.) && window.viewport_size().height >= px(630.),
                                "必须使用实际960x640视口: {:?}", window.viewport_size());
                            Theme::change(theme, Some(window), cx);
                            app.update(cx, |ui, cx| {
                                ui.navigate(source, window, cx);
                                ui.ui_preferences.history = if index == 1 {
                                    crate::ui_layout::ViewMode::List
                                } else {
                                    crate::ui_layout::ViewMode::Cards
                                };
                                ui.history_query = Query { wins: true, days: 7, kind: Some("red"), status: Some("lose"),
                                    room: NonZeroU64::new(77), search: "旧关键词".into(), page: 99, ..Default::default() };
                                ui.history_search.update(cx, |s, cx| s.set_value("旧草稿", window, cx));
                                ui.saved_history[0] = (ui.history_query.clone(), "更旧草稿".into(), Default::default());
                                ui.log_center.room_test_drafts(true, window, cx);
                            });
                            open_record_state(&app, &records[index], source == Page::Active, window, cx);
                            let cells = DETAIL_ACTIONS.take();
                            assert_eq!(cells.len(), 4, "应保留两个日志按钮并新增独立入口");
                            for b in &cells { assert_visible(*b, window); }
                            let before = app.read(cx).history_generation;
                            click(cells[3], window, cx);
                            assert!(!window.has_active_dialog(cx));
                            let ui = app.read(cx);
                            assert!(ui.page == Page::History && ui.history_busy);
                            assert_eq!(ui.history_query, Query { room: NonZeroU64::new(12345), limit: 20, ..Default::default() });
                            assert!(ui.history_search.read(cx).value().is_empty());
                            // 跨页一次清页、一次定向清页；同页只有一次，不允许先查旧条件再发第二个任务。
                            assert_eq!(ui.history_generation - before, if source == Page::History { 1 } else { 2 });
                        })?;
                        for _ in 0..400 {
                            if cx.update(|cx| !app.read(cx).history_busy) { break; }
                            cx.background_executor().timer(Duration::from_millis(20)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            draw(window, cx);
                            let ui = app.read(cx);
                            assert!(!ui.history_error && !ui.history_busy);
                            assert_eq!((ui.history_result.total, ui.panels.history.len()), (26, 20));
                            assert!(ui.panels.history.iter().all(|r| r.record.room == 12345));
                            let viewport = ui.record_scroll.state.viewport_bounds();
                            eprintln!("room history {theme:?} source={} record viewport={viewport:?}, actual={:?}", source.title(), window.viewport_size());
                            assert_visible(viewport, window);
                            assert!(viewport.size.height > px(60.) && viewport.size.width > px(400.));
                            let actions = HISTORY_ACTIONS.take();
                            assert_eq!(actions.len(), 8);
                            for b in &actions { assert_visible(*b, window); }
                            app.update(cx, |ui, cx| {
                                assert_eq!(ui.log_center.room_test_drafts(false, window, cx),
                                    vec!["运行日志未提交草稿|参与|false||", "历史日志未提交草稿|中奖|true||"]);
                            });
                            app.read(cx).record_scroll.state.scroll_to(gpui_kit::ListOffset {
                                item_ix: 2, ..Default::default()
                            });
                        })?;
                        for forward in [true, false, true] {
                            handle.update(cx, |_, window, cx| click_history_pager(&app, forward, window, cx))?;
                            for _ in 0..400 {
                                if cx.update(|cx| !app.read(cx).history_busy) { break; }
                                cx.background_executor().timer(Duration::from_millis(20)).await;
                            }
                            handle.update(cx, |_, window, cx| {
                                draw(window, cx);
                                let ui = app.read(cx);
                                assert!(!ui.history_busy && !ui.history_slow && !ui.history_error);
                                assert_eq!(ui.history_result.page, usize::from(forward));
                                assert_eq!(ui.panels.history.len(), if forward { 6 } else { 20 });
                                assert_eq!(ui.record_scroll.state.logical_scroll_top(), Default::default());
                            })?;
                        }
                        handle.update(cx, |_, window, cx| {
                            draw(window, cx);
                            assert_eq!((app.read(cx).history_query.page, app.read(cx).panels.history.len()), (1, 6));
                            let actions = HISTORY_ACTIONS.take();
                            click(actions[7], window, cx);
                            assert!(app.read(cx).history_exporting);
                        })?;
                        for _ in 0..400 {
                            if cx.update(|cx| !app.read(cx).history_exporting) { break; }
                            cx.background_executor().timer(Duration::from_millis(20)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            assert!(!app.read(cx).history_exporting, "导出任务必须已返回");
                            let mut paths = fs::read_dir(store::dir().join("exports")).unwrap()
                                .map(|e| e.unwrap().path()).collect::<Vec<_>>();
                            paths.sort();
                            assert_eq!(paths.len(), done.get() + 1, "每轮实际点击必须新增一个CSV");
                            let last = paths.last().expect("必须有新导出文件");
                            assert_eq!(last.extension().and_then(|s| s.to_str()), Some("csv"));
                            let csv = fs::read_to_string(last).unwrap();
                            assert_eq!(csv.lines().count(), 27);
                            assert!(csv.lines().skip(1).all(|s| s.split(',').nth(2) == Some("12345")));
                            app.update(cx, |ui, cx| ui.history_search.update(cx, |s, cx| s.set_value("隔离房间", window, cx)));
                            draw(window, cx);
                            let actions = HISTORY_ACTIONS.take();
                            click(actions[0], window, cx);
                            assert!(app.read(cx).history_query.room.is_none());
                            assert_eq!(app.read(cx).history_query.search, "隔离房间");
                        })?;
                        for _ in 0..400 {
                            if cx.update(|cx| !app.read(cx).history_busy) { break; }
                            cx.background_executor().timer(Duration::from_millis(20)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            draw(window, cx);
                            assert_eq!(app.read(cx).history_result.total, 28);
                            assert_eq!(app.read(cx).history_query.page, 0);
                            // 再从当前History点击入口，随后点重置，验证room与旧草稿一并清除。
                            open_record(&app, &records[index], window, cx);
                            let cells = DETAIL_ACTIONS.take();
                            click(cells[3], window, cx);
                            draw(window, cx);
                            let actions = HISTORY_ACTIONS.take();
                            click(actions[4], window, cx);
                            assert!(app.read(cx).history_query.room.is_none());
                            assert!(!app.read(cx).history_query.filtered());
                            assert!(app.read(cx).history_search.read(cx).value().is_empty());
                        })?;
                        for _ in 0..400 {
                            if cx.update(|cx| app.read(cx).data_reads.active() == 0) { break; }
                            cx.background_executor().timer(Duration::from_millis(20)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            draw(window, cx);
                            assert_eq!(app.read(cx).history_result.total, 28);
                            // 真实滚轮与Escape关闭详情；每种来源和主题都走一次。
                            open_record(&app, &records[index], window, cx);
                            let scroll = DETAIL_SCROLL.take().unwrap();
                            let viewport = scroll.bounds();
                            assert_visible(viewport, window);
                            window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                                position: viewport.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
                                ..Default::default()
                            }), cx);
                            draw(window, cx);
                            assert!(scroll.offset().y < px(0.), "详情滚轮必须实际移动正文");
                            window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                                keystroke: Keystroke::parse("escape").unwrap(), is_held: false, prefer_character_input: false,
                            }), cx);
                            draw(window, cx);
                            assert!(!window.has_active_dialog(cx));
                        })?;
                        done.set(done.get() + 1);
                    }
                    // 「已结束」复用同一套工具栏，但可见记录保存在独立面板中。
                    handle.update(cx, |_, window, cx| {
                        app.update(cx, |ui, cx| {
                            ui.navigate_with_history(Page::Ended, Some(Query::default()), window, cx);
                        });
                    })?;
                    for forward in [true, false] {
                        for _ in 0..400 {
                            if cx.update(|cx| !app.read(cx).history_busy) { break; }
                            cx.background_executor().timer(Duration::from_millis(20)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            let ui = app.read(cx);
                            assert!(ui.page == Page::Ended && !ui.history_busy && !ui.history_error);
                            assert_eq!(ui.history_result.page, usize::from(!forward));
                            assert_eq!(ui.panels.ended.len(), if forward { 20 } else { ui.history_result.total - 20 });
                            click_history_pager(&app, forward, window, cx);
                        })?;
                    }
                    for _ in 0..400 {
                        if cx.update(|cx| !app.read(cx).history_busy) { break; }
                        cx.background_executor().timer(Duration::from_millis(20)).await;
                    }
                    assert!(cx.update(|cx| app.read(cx).history_result.page == 0 && app.read(cx).panels.ended.len() == 20));
                }
                handle.update(cx, |_, window, cx| {
                    // 门禁复核覆盖迟到回调：拒绝时不得关详情或更改查询。
                    open_record(&app, &records[0], window, cx);
                    for gate in 0..5 {
                        app.update(cx, |ui, cx| {
                            let old = ui.history_query.clone();
                            ui.exiting = gate == 0;
                            ui.ui_suspended = gate == 1;
                            ui.restore_busy = gate == 2;
                            ui.preview = gate == 3;
                            ui.restore = if gate == 4 { crate::ui::LedgerRestore::StayPaused } else { crate::ui::LedgerRestore::Done };
                            ui.search_room_records(NonZeroU64::new(12345).unwrap(), window, cx);
                            assert_eq!(ui.history_query, old);
                            assert!(window.has_active_dialog(cx));
                            ui.exiting = false; ui.ui_suspended = false; ui.restore_busy = false; ui.preview = false;
                            ui.restore = crate::ui::LedgerRestore::Done;
                        });
                    }
                    window.close_dialog(cx);
                    let mut missing = records[0].clone(); missing.room = 0;
                    open_record(&app, &missing, window, cx);
                    assert_eq!(DETAIL_ACTIONS.take().len(), 2, "零房间只保留抽奖编号日志入口");
                    window.close_dialog(cx);
                    window.remove_window();
                })?;
                done.set(done.get() + 1);
                Ok(())
            }.await;
            if let Err(e) = result { *outcome.borrow_mut() = Some(format!("{e:#}")); }
            cx.update(|cx| cx.quit());
        }).detach();
    });
    ACTUAL_VIEWPORT.set(false);
    if let Some(previous) = previous {
        env::set_var("LOCALAPPDATA", previous);
    } else {
        env::remove_var("LOCALAPPDATA");
    }
    // reader连接随窗口释放；仅清理测试创建的目录。
    let _ = fs::remove_dir_all(&root);
    let error = error.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
    assert_eq!(
        completed.get(),
        7,
        "图形事件循环提前退出，必须完成六组路径及门禁"
    );
}
