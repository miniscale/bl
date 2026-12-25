//! Room detail duration logic and opt-in real GPUI interaction regression.
use super::{
    current_room_snapshot, medal_room_snapshot, room_live_duration, room_live_duration_in,
};
use gpui_kit::{Bounds, FocusHandle, Pixels, ScrollHandle};
use std::cell::RefCell;

thread_local! {
    pub(super) static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static INFO: RefCell<Vec<(u64, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
    pub(super) static DETAIL_LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    pub(super) static DETAIL_ACTIONS: RefCell<Vec<(String, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
    pub(super) static DETAIL_COLUMNS: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
    pub(super) static INFO_KEY_EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    pub(super) static NOTICE: std::cell::Cell<Option<Bounds<Pixels>>> = const { std::cell::Cell::new(None) };
    pub(super) static CLOSE: std::cell::Cell<Option<Bounds<Pixels>>> = const { std::cell::Cell::new(None) };
    pub(super) static SCROLL: std::cell::Cell<Option<ScrollHandle>> = const { std::cell::Cell::new(None) };
}

#[test]
fn detail_live_uses_newest_online_observation_without_reusing_previous_session() {
    use super::reconcile_detail_live;
    let now = std::time::Instant::now();
    let mut wall = crate::medal::Medal {
        anchor: 9,
        room: 77,
        live: Some(0),
        ..Default::default()
    };
    let mut row = crate::model::RoomSnapshot {
        id: 77,
        anchor: 9,
        live: Some(1),
        live_time: Some("旧时间".into()),
        title: "旧标题".into(),
        ..Default::default()
    };
    reconcile_detail_live(&mut row, &wall, None);
    assert_eq!(row.live, Some(1));
    wall.live_at = Some(now);
    let mut read = crate::api::RoomRead {
        room: 77,
        anchor: 9,
        live: 1,
        at: now - std::time::Duration::from_secs(1),
    };
    reconcile_detail_live(&mut row, &wall, Some(read));
    assert_eq!(row.live, Some(0));
    assert!(row.live_time.is_none() && row.title.is_empty());
    read.at = now + std::time::Duration::from_secs(1);
    reconcile_detail_live(&mut row, &wall, Some(read));
    assert_eq!(row.live, Some(1));
    assert!(row.live_time.is_none());
}

#[test]
fn medal_room_resolution_preserves_short_sources_and_refuses_ambiguous_owners() {
    use super::resolve_medal_room;
    use crate::model::RoomSnapshot;
    let mut medal = crate::medal::Medal {
        anchor: 9,
        room: 7,
        ..Default::default()
    };
    let recent = crate::api::RoomRead {
        anchor: 9,
        room: 777,
        live: 1,
        at: std::time::Instant::now(),
    };
    assert_eq!(
        resolve_medal_room(&medal, Some(recent), &[7], &[]).unwrap(),
        (7, 777)
    );
    assert_eq!(
        resolve_medal_room(&medal, Some(recent), &[], &[]).unwrap(),
        (777, 777)
    );
    medal.room = 777;
    let rows = [
        RoomSnapshot {
            source: 7,
            id: 777,
            anchor: 9,
            ..Default::default()
        },
        RoomSnapshot {
            source: 8,
            id: 777,
            anchor: 10,
            ..Default::default()
        },
    ];
    assert_eq!(
        resolve_medal_room(&medal, None, &[7], &rows).unwrap(),
        (7, 777)
    );
    assert!(resolve_medal_room(&medal, None, &[7, 8], &rows).is_err());
    medal.room = 0;
    assert_eq!(
        resolve_medal_room(&medal, None, &[7], &rows).unwrap(),
        (7, 777)
    );
    assert_eq!(
        resolve_medal_room(&medal, None, &[], &rows).unwrap(),
        (0, 0)
    );
}

#[test]
fn room_detail_resolves_the_latest_shared_snapshot_by_anchor_after_page_cache_is_stale() {
    let seed = crate::model::RoomSnapshot {
        source: 10001,
        id: 10001,
        anchor: 77,
        name: "旧主播名".into(),
        title: "旧标题".into(),
        live: Some(0),
        ..Default::default()
    };
    let current = crate::model::RoomSnapshot {
        source: 10001,
        id: 20001,
        anchor: 77,
        name: "当前主播名".into(),
        title: "当前标题".into(),
        live: Some(1),
        ..Default::default()
    };
    let unrelated = crate::model::RoomSnapshot {
        source: 10001,
        id: 20001,
        anchor: 88,
        name: "其他主播".into(),
        ..Default::default()
    };
    let configured = [10001];
    let resolved =
        current_room_snapshot(&seed, &[unrelated.clone(), current.clone()], &configured).unwrap();
    assert_eq!(
        resolved, current,
        "confirmed anchor wins over a stale rendered row and room alias"
    );
    assert!(
        current_room_snapshot(&seed, &[], &configured).is_none(),
        "released render cache does not invent a current snapshot"
    );
    assert!(
        current_room_snapshot(&seed, &[unrelated], &[]).is_none(),
        "removed config entries are excluded from the shared snapshot"
    );
}

#[test]
fn medal_detail_uses_medal_values_when_room_snapshot_is_absent_or_incomplete() {
    let seed = crate::model::RoomSnapshot {
        source: 10001,
        id: 20001,
        anchor: 77,
        name: "勋章墙主播".into(),
        title: "勋章墙标题".into(),
        live: Some(1),
        ..Default::default()
    };
    let absent = medal_room_snapshot(&seed, &[], &[10001]);
    assert_eq!(
        absent, seed,
        "offline detail is built from the medal seed without live monitor snapshots"
    );

    let incomplete = crate::model::RoomSnapshot {
        source: 10001,
        id: 20001,
        anchor: 77,
        ..Default::default()
    };
    let resolved = medal_room_snapshot(&seed, &[incomplete], &[10001]);
    assert_eq!(resolved.name, "勋章墙主播");
    assert_eq!(resolved.title, "勋章墙标题");
    assert_eq!(resolved.live, Some(1));

    let explicit_offline = crate::model::RoomSnapshot {
        live: Some(0),
        ..resolved.clone()
    };
    let resolved = medal_room_snapshot(&seed, &[explicit_offline], &[10001]);
    assert_eq!(
        resolved.live,
        Some(0),
        "a known snapshot state must win over older medal data"
    );
}

#[test]
fn medal_detail_does_not_borrow_another_anchors_or_removed_rooms_snapshot() {
    let seed = crate::model::RoomSnapshot {
        source: 20001,
        id: 20001,
        anchor: 77,
        name: "未开播勋章主播".into(),
        live: Some(0),
        ..Default::default()
    };
    let foreign = crate::model::RoomSnapshot {
        source: 10001,
        id: 20001,
        anchor: 88,
        name: "另一位主播".into(),
        live: Some(1),
        connected: true,
        ..Default::default()
    };
    assert_eq!(medal_room_snapshot(&seed, &[foreign], &[10001]), seed);
    let removed = crate::model::RoomSnapshot {
        source: 10001,
        live: Some(1),
        ..seed.clone()
    };
    assert_eq!(medal_room_snapshot(&seed, &[removed], &[]), seed);
}

#[test]
fn live_duration_requires_streaming_valid_local_time_and_non_future_instant() {
    let zone = jiff::tz::TimeZone::try_system().unwrap();
    let start = jiff::Timestamp::from_second(1_704_067_200).unwrap();
    let local = zone
        .to_datetime(start)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    let now = start.as_second() as u64 + 90_061;
    assert_eq!(
        room_live_duration_in(Some(1), Some(&local), now, &zone).as_deref(),
        Some("1 天 1 小时 1 分钟")
    );
    assert_eq!(room_live_duration_in(None, Some(&local), now, &zone), None);
    assert_eq!(
        room_live_duration_in(Some(0), Some(&local), now, &zone),
        None
    );
    assert_eq!(
        room_live_duration_in(Some(2), Some(&local), now, &zone),
        None
    );
    assert_eq!(
        room_live_duration_in(Some(1), Some("2024-01-01 00:00:00"), 1, &zone),
        None
    );
    assert_eq!(
        room_live_duration_in(Some(1), Some("not a timestamp"), now, &zone),
        None
    );
    assert_eq!(room_live_duration_in(Some(1), None, now, &zone), None);
}

#[test]
fn live_duration_rejects_dst_gap_and_overlap_instead_of_guessing() {
    let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
    assert_eq!(
        room_live_duration_in(Some(1), Some("2024-03-10 02:30:00"), 1_800_000_000, &zone),
        None,
        "a civil time inside the spring-forward gap has no instant"
    );
    assert_eq!(
        room_live_duration_in(Some(1), Some("2024-11-03 01:30:00"), 1_800_000_000, &zone),
        None,
        "a repeated fall-back civil time has two instants and must remain unknown"
    );
}

#[test]
fn production_duration_uses_the_operating_system_zone() {
    assert!(room_live_duration(Some(0), Some("2024-01-01 08:00:00"), u64::MAX).is_none());
}

// This UI test intentionally requires a Windows graphical environment and is run separately.
#[test]
#[ignore = "needs Windows graphics; run individually with --ignored --test-threads=1 --nocapture"]
fn hidden_room_detail_real_click_scroll_escape_and_close() {
    use super::{preview, LotteryApp, Page};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        point, px, size, App, AppContext, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, Window,
        WindowBounds, WindowOptions,
    };
    use std::{cell::Cell, rc::Rc, time::Duration};
    fn draw(window: &mut Window, cx: &mut App) {
        for _ in 0..2 {
            window.refresh();
            window.draw(cx).clear(cx);
        }
    }
    fn click(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let position = bounds.center();
        assert_visible(bounds, window);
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
    fn click_setting(label: &str, window: &mut Window, cx: &mut App) {
        let scroll = SCROLL.take().unwrap();
        SCROLL.set(Some(scroll.clone()));
        let viewport = scroll.bounds();
        let bounds = || {
            DETAIL_ACTIONS
                .with_borrow(|items| {
                    items
                        .iter()
                        .rev()
                        .find(|(name, _)| name == label)
                        .map(|(_, bounds)| *bounds)
                })
                .expect(label)
        };
        scroll
            .set_offset(scroll.offset() + point(px(0.), viewport.center().y - bounds().center().y));
        draw(window, cx);
        let button = bounds();
        assert!(
            viewport.contains(&button.center()),
            "{label}: {button:?} outside {viewport:?}"
        );
        click(button, window, cx);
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
    let _reset = struct_reset::Reset;
    ACTIVE.set(true);
    let completed = Rc::new(Cell::new(false));
    let done = completed.clone();
    let error = Rc::new(RefCell::new(None::<String>));
    let report = error.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.spawn(async move |cx| {
            let mut opened = None;
            let result: anyhow::Result<()> = async {
                let options = WindowOptions { show: false, focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(480.))))), ..Default::default() };
                let (handle, app) = cx.update(|cx| gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
                    let (mut config, shared, _) = preview::sample();
                    config.rooms = vec![10001]; config.auto_start_monitor = false;
                    config.live_notice_rooms = vec![10001];
                    shared.lock().unwrap().rooms = vec![crate::model::RoomSnapshot { source: 10001, id: 20001, anchor: 0,
                        name: "离线验证主播".into(), title: "短标题".into(), live_time: Some("2024-01-01 08:00:00".into()),
                        live: Some(1), connected: true }];
                    let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                    ui.ui_preferences
                        .room_labels.insert(10001, crate::ui_layout::RoomLabel {
                        group: "常看分组".into(), note: "本地备注信息用于展示".into(), pinned: false,
                    });
                    // Give the room grid its collapsed-sidebar width so every existing inline
                    // operation button is in the synthetic mouse viewport.
                    ui.ui_preferences.sidebar_collapsed = true;
                    ui.native = None; ui.footer = Default::default(); ui
                }))).await?;
                opened = Some(handle);
                handle.update(cx, |_, window, cx| {
                    window.resize(size(px(1200.), px(480.)));
                    window.bounds_changed(cx);
                })?;
                // Match the other real-window harnesses: wait for native bounds/events to settle
                // before prepaint sampling and synthetic hit testing.
                cx.background_executor().timer(Duration::from_millis(80)).await;
                handle.update(cx, |_, window, cx| {
                    app.update(cx, |ui, cx| { ui.navigate(Page::Dashboard, window, cx); ui.refresh(window, cx); });
                    draw(window, cx);
                    // No mouse event or previously closed dialog may be required to activate a row.
                    focus_room_info(window, cx);
                    for (key, is_held, opens) in [("ctrl-enter", false, false), ("space", true, false), ("space", false, true), ("escape", false, false)] {
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke::parse(key).unwrap(), is_held, prefer_character_input: false,
                        }), cx);
                        draw(window, cx);
                        assert_eq!(window.has_active_dialog(cx), opens, "initial focus: {key} held={is_held}");
                    }
                    let info = INFO.with_borrow(|items| items.last().filter(|(room, _)| *room == 10001).map(|(_, bounds)| *bounds)).expect("latest room info must be painted");
                    let start = point(info.left() + px(2.), info.center().y);
                    let end = point(start.x + px(53.), start.y);
                    for event in [
                        PlatformInput::MouseMove(MouseMoveEvent { position: start, ..Default::default() }),
                        PlatformInput::MouseDown(MouseDownEvent { position: start, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                        PlatformInput::MouseMove(MouseMoveEvent { position: end, pressed_button: Some(MouseButton::Left), ..Default::default() }),
                        PlatformInput::MouseUp(MouseUpEvent { position: end, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                    ] { window.dispatch_event(event, cx); draw(window, cx); }
                    assert!(!window.has_active_dialog(cx), "dragging across the host must not open detail");
                    assert!(gpui_kit::base::TextSelection::has_selection(window, cx), "host remains selectable");
                    click(info, window, cx);
                    assert!(window.has_active_dialog(cx), "clicking host/title opens detail");
                    match window.debug_a11y_tree_json() {
                        Some(raw) => {
                            let tree: serde_json::Value = serde_json::from_str(&raw).expect("detail accessibility tree should be valid JSON");
                            let values = tree["nodes"].as_object().into_iter().flat_map(|nodes| nodes.values())
                                .filter_map(|node| node["aria"]["value"].as_str()).collect::<Vec<_>>();
                            for required in ["20001", "离线验证主播", "短标题", "常看分组", "本地备注信息用于展示", "已开启"] {
                                assert!(values.contains(&required), "detail accessibility tree should expose {required:?}; values={values:?}");
                            }
                        }
                        None => eprintln!("ROOM_DETAIL_A11Y_UNAVAILABLE debug_a11y_tree_json returned None; accessibility-tree validation not executed"),
                    }
                    let lines = DETAIL_LINES.with_borrow(Clone::clone);
                    let columns = DETAIL_COLUMNS.with_borrow(Clone::clone);
                    assert_eq!(columns.len(), 2, "room details render a left detail column and a right history column: {columns:?}");
                    assert!(columns[0].right() < columns[1].left(), "history belongs to the right of room details: {columns:?}");
                    for required in ["房间号=20001", "开播时间=2024-01-01 08:00:00", "置顶=未置顶", "直播状态=直播中", "连接状态=监听中", "分组=常看分组", "备注=本地备注信息用于展示", "开播提醒=已开启"] {
                        assert!(lines.iter().any(|line| line == required), "detail should paint {required:?}; lines={lines:?}");
                    }
                    assert!(!lines.iter().any(|line| line.starts_with("原始房间号=") || line.starts_with("规范房间号=")),
                        "details expose exactly one canonical room number, not the configuration alias: {lines:?}");
                    let actions = DETAIL_ACTIONS.with_borrow(Clone::clone);
                    for required in ["关闭开播提醒", "快速置顶", "编辑分组和备注"] {
                        assert!(actions.iter().any(|(label, _)| label == required),
                            "details must expose the shared setting action {required:?}: {actions:?}");
                    }
                    assert!(lines.iter().any(|line| line.starts_with("开播时长=") && line != "开播时长=未知"),
                        "a live room with a valid past server start time should paint its duration: {lines:?}");
                    assert!(lines.iter().any(|line| line == "完整标题=短标题"), "detail must paint the complete, untruncated title: lines={lines:?}");
                    let scroll = SCROLL.take().unwrap();
                    let viewport = scroll.bounds();
                    let before = scroll.offset().y;
                    window.dispatch_event(PlatformInput::Scroll(ScrollEvent { position: viewport.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-90.))), ..Default::default() }), cx);
                    draw(window, cx);
                    assert!(viewport.size.width > px(0.) && viewport.size.height > px(0.));
                    assert!(scroll.offset().y < before, "long detail body must actually scroll: before={before:?}, after={:?}", scroll.offset().y);
                    SCROLL.set(Some(scroll));
                    for (action, next, state) in [("快速置顶", "取消置顶", "置顶=已置顶"), ("取消置顶", "快速置顶", "置顶=未置顶")] {
                        click_setting(action, window, cx);
                        DETAIL_LINES.with_borrow_mut(Vec::clear);
                        DETAIL_ACTIONS.with_borrow_mut(Vec::clear);
                        draw(window, cx);
                        assert!(DETAIL_ACTIONS.with_borrow(|items| items.iter().any(|(name, _)| name == next)));
                        for expected in [state, "分组=常看分组", "备注=本地备注信息用于展示"] {
                            assert!(DETAIL_LINES.with_borrow(|lines| lines.iter().any(|line| line == expected)), "{expected}");
                        }
                    }
                    app.update(cx, |ui, _| ui.save_room_label(10001, "", "", false).unwrap());
                    DETAIL_LINES.with_borrow_mut(Vec::clear);
                    draw(window, cx);
                    for expected in ["分组=—", "备注=—"] {
                        assert!(DETAIL_LINES.with_borrow(|lines| lines.iter().any(|line| line == expected)), "{expected}");
                    }
                    let close = CLOSE.get().expect("close button must be painted");
                    assert_visible(close, window);
                    click(close, window, cx);
                    assert!(!window.has_active_dialog(cx), "close button closes detail");
                    app.update(cx, |ui, cx| ui.refresh(window, cx)); draw(window, cx);
                    let info = INFO.with_borrow(|items| items.last().filter(|(room, _)| *room == 10001).map(|(_, bounds)| *bounds)).unwrap();
                    click(info, window, cx);
                    assert!(window.has_active_dialog(cx), "second info click opens detail before Escape check");
                    window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent { keystroke: Keystroke::parse("escape").unwrap(), is_held: false, prefer_character_input: false }), cx);
                    draw(window, cx);
                    assert!(!window.has_active_dialog(cx), "Escape closes detail");
                    app.update(cx, |ui, cx| ui.refresh(window, cx)); draw(window, cx);
                    let notice = NOTICE.get().expect("inline reminder button must be painted");
                    click(notice, window, cx);
                    assert!(!window.has_active_dialog(cx), "inline reminder button must not bubble into room details");
                    click(notice, window, cx);
                    assert!(!window.has_active_dialog(cx), "inline reminder remains independent after restoring its setting");
                    app.update(cx, |ui, cx| ui.refresh(window, cx)); draw(window, cx);
                    // 详情行不再导出显式 FocusHandle：按真实 tab 遍历定位 room-info 行，
                    // 用无关键 f9 探测 INFO_KEY_EVENTS 增长确认 handler 焦点，再验证激活。
                    fn focus_room_info(window: &mut Window, cx: &mut App) -> FocusHandle {
                        let mut handle = None;
                        for step in 0..80 {
                            if step > 0 { window.focus_next(cx); }
                            draw(window, cx);
                            let Some(focused) = window.focused(cx) else { continue };
                            let events_before = INFO_KEY_EVENTS.with_borrow(Vec::len);
                            window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                                keystroke: Keystroke::parse("f9").unwrap(), is_held: false, prefer_character_input: false,
                            }), cx);
                            draw(window, cx);
                            if INFO_KEY_EVENTS.with_borrow(|events| events.len() > events_before) {
                                assert!(focused.is_focused(window), "room info focus must survive redraw at step {step}");
                                handle = Some(focused);
                                break;
                            }
                        }
                        let handle = handle.expect("focus_next must reach the room info key handler within 80 tab stops");
                        draw(window, cx);
                        assert!(handle.is_focused(window), "room info focus must persist across the pre-dispatch draw");
                        handle
                    }
                    for key in ["enter", "space"] {
                        app.update(cx, |ui, cx| ui.refresh(window, cx));
                        draw(window, cx);
                        focus_room_info(window, cx);
                        let events_before = INFO_KEY_EVENTS.with_borrow(Vec::len);
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke::parse(key).unwrap(), is_held: false, prefer_character_input: false,
                        }), cx);
                        draw(window, cx);
                        let key_events = INFO_KEY_EVENTS.with_borrow(|events| events[events_before..].to_vec());
                        assert!(!key_events.is_empty(), "room info key handler must receive {key}; events={key_events:?}");
                        assert!(window.has_active_dialog(cx), "{key} opens focused room details");
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke::parse("escape").unwrap(), is_held: false, prefer_character_input: false,
                        }), cx);
                        draw(window, cx);
                        assert!(!window.has_active_dialog(cx), "Escape closes keyboard-opened details");
                    }
                    // The detail settings entry must open the existing label editor, not merely
                    // advertise an inert button. Cancel with Escape so the preview never persists.
                    app.update(cx, |ui, cx| ui.refresh(window, cx));
                    draw(window, cx);
                    let info = INFO.with_borrow(|items| items.last().filter(|(room, _)| *room == 10001).map(|(_, bounds)| *bounds)).unwrap();
                    DETAIL_ACTIONS.with_borrow_mut(Vec::clear);
                    click(info, window, cx);
                    click_setting("编辑分组和备注", window, cx);
                    assert!(window.has_active_dialog(cx), "detail settings entry opens the shared label editor");
                    if let Some(raw) = window.debug_a11y_tree_json() {
                        for required in ["房间分组", "房间备注", "在直播间列表中置顶"] {
                            assert!(raw.contains(required), "shared editor must expose {required:?}: {raw}");
                        }
                    } else {
                        eprintln!("ROOM_DETAIL_EDITOR_A11Y_UNAVAILABLE editor field validation not executed");
                    }
                    window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse("escape").unwrap(), is_held: false, prefer_character_input: false,
                    }), cx);
                    draw(window, cx);
                    window.remove_window();
                })?;
                Ok(())
            }.await;
            if let Err(err) = result { *report.borrow_mut() = Some(format!("{err:#}")); }
            done.set(true); cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(
        completed.get(),
        "event loop must finish the hidden-window task"
    );
    let error = error.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
}

mod struct_reset {
    pub(super) struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            super::ACTIVE.set(false);
            super::INFO.with_borrow_mut(Vec::clear);
            super::DETAIL_LINES.with_borrow_mut(Vec::clear);
            super::DETAIL_ACTIONS.with_borrow_mut(Vec::clear);
            super::DETAIL_COLUMNS.with_borrow_mut(Vec::clear);
            super::INFO_KEY_EVENTS.with_borrow_mut(Vec::clear);
            super::NOTICE.set(None);
            super::CLOSE.set(None);
            super::SCROLL.set(None);
        }
    }
}
