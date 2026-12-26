//! 今日获取显示的边界与真实隐藏窗口鼠标回归；只使用预览数据，不发网络请求。
use super::{
    feed_display, progress_ratio, MedalPanel, CHECKBOX_TEST_BOUNDS, DETAIL_TEST_EVENTS,
    FEED_TEST_BOUNDS, FEED_TEST_VALUES,
};
use crate::{
    account::Account,
    medal::{self, Medal},
    model::Shared,
    ui_layout::{self, ViewMode},
};
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, Entity, KeyDownEvent, KeyUpEvent, Keystroke,
    ListOffset, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput,
    Point, Window, WindowBounds, WindowOptions,
};
use std::{cell::Cell, rc::Rc, time::Duration};

#[test]
fn feed_display_uses_100_through_boundary_and_preserves_unknown_limit() {
    for feed in [0, 77, 100] {
        let (text, ratio) = feed_display(feed, 750_000, true, false);
        assert_eq!(text, format!("{feed}/100"));
        assert_eq!(ratio, feed as f32 / 100.);
        let (text, ratio) = feed_display(feed, 750_000, true, true);
        assert_eq!(text, format!("{feed}/750000"));
        assert!((ratio - feed as f32 / 750_000.).abs() < 0.000001);
    }
    assert_eq!(feed_display(101, 750_000, true, false).0, "101/750000");
    assert_eq!(
        feed_display(0, 750_000, false, false),
        ("0/100 · 待刷新".into(), 0.)
    );
    assert_eq!(
        feed_display(0, 750_000, false, true),
        ("0/750000 · 待刷新".into(), 0.)
    );
    assert_eq!(feed_display(77, 0, true, false), ("77/100".into(), 0.77));
    for feed in [0, 77, 101, u64::MAX] {
        let (text, ratio) = feed_display(feed, 0, true, true);
        assert_eq!(text, format!("{feed}/0 · 上限未知"));
        assert!(ratio.is_finite());
        assert_eq!(ratio, 0.);
    }
    assert_eq!(feed_display(u64::MAX, 1, true, false).1, 1.);
}

fn draw(window: &mut Window, cx: &mut App) {
    for _ in 0..3 {
        FEED_TEST_BOUNDS.with_borrow_mut(|bounds| bounds.clear());
        FEED_TEST_VALUES.with_borrow_mut(|values| values.clear());
        window.refresh();
        window.draw(cx).clear(cx);
    }
}

fn move_pointer(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }),
        cx,
    );
    draw(window, cx);
}

fn click_at(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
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

fn visible_center(bounds: Bounds<Pixels>, viewport: Bounds<Pixels>) -> Option<Point<Pixels>> {
    let left = bounds.left().max(viewport.left());
    let right = bounds.right().min(viewport.right());
    let top = bounds.top().max(viewport.top());
    let bottom = bounds.bottom().min(viewport.bottom());
    (right > left && bottom > top).then(|| point((left + right) / 2., (top + bottom) / 2.))
}

fn assert_feed(expected: &str, ratio: f32) {
    let (text, actual) = FEED_TEST_VALUES
        .with_borrow(|values| values.get(&1).cloned())
        .expect("首个主播应实际绘制今日获取");
    assert_eq!(text, expected);
    assert!(actual.is_finite());
    assert!(
        (actual - ratio).abs() < 0.000001,
        "{text}: {actual} != {ratio}"
    );
}

fn check_case(
    panel: &Entity<MedalPanel>,
    feed: u64,
    limit: u64,
    stale: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let day = medal::beijing_day(crate::model::now());
    let before = panel.update(cx, |panel, cx| {
        panel.feed_hovered.set(None);
        {
            let mut state = panel.state.lock().unwrap();
            let row = &mut state.medals[0];
            row.today_feed = feed;
            row.day_limit = limit;
            row.wall_day = if stale { day.saturating_sub(1) } else { day };
            row.feed_day = if !stale && feed > 0 { day } else { 0 };
            state.rows_changed();
        }
        panel.tick(window, cx, true);
        panel.scroll.state.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(0.),
        });
        panel.state.lock().unwrap().medals[0].clone()
    });
    move_pointer(point(px(1.), px(1.)), window, cx);
    let displayed = if stale { 0 } else { feed };
    let suffix = if stale { " · 待刷新" } else { "" };
    let default_limit = if displayed > 100 { limit } else { 100 };
    let unknown_default = if default_limit == 0 {
        " · 上限未知"
    } else {
        ""
    };
    let normal = format!("{displayed}/{default_limit}{unknown_default}{suffix}");
    assert_feed(&normal, progress_ratio(displayed, default_limit));
    let target = FEED_TEST_BOUNDS
        .with_borrow(|bounds| bounds.get(&1).copied())
        .expect("今日获取行应有真实绘制边界");
    let viewport = panel.read(cx).scroll.state.viewport_bounds();
    let position = target.center();
    assert!(
        viewport.contains(&position)
            && position.x >= px(0.)
            && position.y >= px(0.)
            && position.x < window.viewport_size().width
            && position.y < window.viewport_size().height,
        "今日获取鼠标目标必须位于窗口与滚动视口内：{target:?} / {viewport:?}"
    );
    move_pointer(position, window, cx);
    assert_eq!(
        panel.read(cx).feed_hovered.get(),
        Some(1),
        "真实鼠标进入必须触发悬浮"
    );
    let unknown = if limit == 0 { " · 上限未知" } else { "" };
    assert_feed(
        &format!("{displayed}/{limit}{unknown}{suffix}"),
        progress_ratio(displayed, limit),
    );
    move_pointer(point(px(1.), px(1.)), window, cx);
    assert_eq!(
        panel.read(cx).feed_hovered.get(),
        None,
        "鼠标离开后必须恢复默认"
    );
    assert_feed(&normal, progress_ratio(displayed, default_limit));
    assert_eq!(
        panel.read(cx).state.lock().unwrap().medals[0],
        before,
        "悬浮不可改写接口数据或任务状态"
    );
}

#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture；预览数据，无网络"]
fn hidden_medal_feed_hover_switches_same_line() {
    use gpui_kit::component::{Theme, ThemeMode};
    let completed = Rc::new(Cell::new(0usize));
    let samples = completed.clone();
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let open = gpui_kit::open_window(WindowOptions {
            show: false, focus: false,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(960.), px(640.))))),
            ..Default::default()
        }, cx, |window, cx| cx.new(|cx| {
            let config = crate::model::Config::default();
            MedalPanel::new(Shared::default(), Rc::new(Account::new(true, &config)), true,
                &ui_layout::Preferences::default(), &crate::room_open::RoomOpener::default(), window, cx)
        }));
        cx.spawn(async move |cx| {
            let (handle, panel) = open.await.expect("创建独立隐藏勋章测试窗口");
            for theme in [ThemeMode::Light, ThemeMode::Dark] {
                for (mode, width, height, font) in [
                    (ViewMode::Cards, 960., 640., 18.),
                    (ViewMode::List, 960., 640., 18.),
                    (ViewMode::List, 1510., 1000., 14.),
                ] {
                    handle.update(cx, |_, window, _| window.resize(size(px(width), px(height)))).unwrap();
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        Theme::change(theme, Some(window), cx);
                        window.set_rem_size(px(font * 16. / 14.));
                        panel.update(cx, |panel, cx| {
                            panel.view_mode = mode;
                            panel.feed_hovered.set(None);
                            let mut state = panel.state.lock().unwrap();
                            let template = state.medals[0].clone();
                            state.medals = (1..=20).map(|anchor| Medal { anchor, ..template.clone() }).collect();
                            state.rows_changed();
                            drop(state);
                            panel.search_cache = Default::default();
                            panel.tick(window, cx, true);
                        });
                        draw(window, cx);
                        for (feed, limit, stale) in [
                            (77, 750_000, false), (0, 750_000, false), (100, 750_000, false),
                            (101, 750_000, false), (77, 750_000, true), (77, 0, false), (101, 0, false),
                        ] {
                            check_case(&panel, feed, limit, stale, window, cx);
                        }
                        let scroll = panel.read(cx).scroll.state.clone();
                        let count = scroll.item_count();
                        scroll.scroll_to(ListOffset { item_ix: count - 1, offset_in_item: px(0.) });
                        draw(window, cx);
                        assert!(scroll.bounds_for_item(count - 1).is_some(), "勋章页尾必须可滚达");
                        panel.update(cx, |panel, cx| {
                            panel.feed_hovered.set(Some(1));
                            panel.suspend_ui(window, cx);
                            assert_eq!(panel.feed_hovered.get(), None, "隐藏页面后悬浮状态必须清空");
                        });
                        eprintln!("feed hover {theme:?} {mode:?} {width}x{height} font{font}: 7边界场景、同一行进入离开、原值不变与页尾通过");
                    }).unwrap();
                    samples.set(samples.get() + 1);
                }
            }
            handle.update(cx, |_, window, _| window.remove_window()).unwrap();
            done.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(finished.get(), "事件循环提前退出，今日获取测试未完成");
    assert_eq!(completed.get(), 6, "浅深主题的卡片、宽窄列表必须全部完成");
}

#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --test-threads=1 --nocapture；只用离线样例数据"]
fn hidden_medal_card_click_checkbox_and_drag_do_not_conflict() {
    use gpui_kit::component::{Theme, ThemeMode};
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let open = gpui_kit::open_window(WindowOptions {
            show: false, focus: false,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(960.), px(640.))))),
            ..Default::default()
        }, cx, |window, cx| cx.new(|cx| {
            let config = crate::model::Config::default();
            MedalPanel::new(Shared::default(), Rc::new(Account::new(true, &config)), true,
                &ui_layout::Preferences::default(), &crate::room_open::RoomOpener::default(), window, cx)
        }));
        cx.spawn(async move |cx| {
            let (handle, panel) = open.await.expect("创建独立隐藏勋章测试窗口");
            // Windows 的隐藏窗口初始客户区可能保持 0×0；先向最大测试尺寸 resize 并等待原生尺寸事件。
            handle.update(cx, |_, window, _| window.resize(size(px(1510.), px(1000.)))).unwrap();
            cx.background_executor().timer(Duration::from_millis(50)).await;
            handle.update(cx, |_, window, cx| window.bounds_changed(cx)).unwrap();
            for (theme, mode, width, height, font) in [
                (ThemeMode::Light, ViewMode::Cards, 960., 640., 18.),
                (ThemeMode::Dark, ViewMode::List, 1510., 1000., 14.),
            ] {
                handle.update(cx, |_, window, cx| {
                    window.resize(size(px(width), px(height)));
                    window.bounds_changed(cx);
                    Theme::change(theme, Some(window), cx);
                    window.set_rem_size(px(font * 16. / 14.));
                    panel.update(cx, |panel, cx| {
                        let now = crate::model::now();
                        {
                            let mut state = panel.state.lock().unwrap();
                            state.uid = 7;
                            state.refreshed_at = now;
                            state.medals = (1..=3).map(|anchor| Medal {
                                anchor,
                                room: 0,
                                name: format!("离线交互测试主播{anchor}"),
                                ..Default::default()
                            }).collect();
                            state.selected.clear();
                            state.rows_changed();
                            panel.view = state.clone();
                        }
                        panel.preview = false;
                        panel.suspended = false;
                        panel.view_mode = mode;
                        panel.selection = Default::default();
                        panel.search_cache = Default::default();
                        panel.scroll.top();
                        DETAIL_TEST_EVENTS.with_borrow_mut(Vec::clear);
                        CHECKBOX_TEST_BOUNDS.with_borrow_mut(|bounds| bounds.clear());
                        cx.notify();
                    });
                    draw(window, cx);

                    // item 0 is the full wall controls/header and can fill the initial viewport.
                    // Scroll item 1 into view before asking the virtual list for its measured bounds.
                    panel.update(cx, |panel, _| {
                        panel.scroll.state.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(0.) });
                    });
                    draw(window, cx);
                    let scroll = panel.read(cx).scroll.state.clone();
                    CHECKBOX_TEST_BOUNDS.with_borrow_mut(|bounds| bounds.clear());
                    DETAIL_TEST_EVENTS.with_borrow_mut(Vec::clear);
                    let scroll_position = scroll.scroll_px_offset_for_scrollbar();
                    let row = scroll.bounds_for_item(1)
                        .expect("主播卡片/列表行应有真实绘制边界");
                    let viewport = scroll.viewport_bounds();
                    let click_position = point(row.left() + px(18.), row.top() + px(18.));
                    assert!(viewport.contains(&click_position),
                        "主播首张卡片的左上内边距应在视口内：row={row:?} viewport={viewport:?} scroll={scroll_position:?}");
                    click_at(click_position, window, cx);
                    assert_eq!(DETAIL_TEST_EVENTS.with_borrow(Clone::clone), vec![(7, 1, 0)],
                        "卡片/列表行空白处单击应打开 room=0 的详情，不应改变勾选");
                    // 先点击第一位，再只移动鼠标到另一位；不靠坐标猜卡片的列数。
                    let second_box = CHECKBOX_TEST_BOUNDS.with_borrow(|bounds| bounds.get(&2).copied())
                        .expect("第二位主播也应可见");
                    let second_position = point(second_box.left() - px(6.), second_box.center().y);
                    assert!(viewport.contains(&second_position), "第二位主播的内边距应在视口内");
                    for (key, position, anchor) in [("enter", second_position, 2), ("space", click_position, 1), ("ctrl-enter", click_position, 1)] {
                        DETAIL_TEST_EVENTS.with_borrow_mut(Vec::clear);
                        move_pointer(position, window, cx);
                        let keystroke = Keystroke::parse(key).unwrap();
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: keystroke.clone(), is_held: false, prefer_character_input: false,
                        }), cx);
                        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                        draw(window, cx);
                        let expected = if key == "ctrl-enter" { vec![] } else { vec![(7, anchor, 0)] };
                        assert_eq!(DETAIL_TEST_EVENTS.with_borrow(Clone::clone), expected, "聚焦卡片/行：{key}");
                    }
                    assert!(panel.read(cx).state.lock().unwrap().selected.is_empty());

                    let checkbox = CHECKBOX_TEST_BOUNDS.with_borrow(|bounds| bounds.get(&1).copied())
                        .expect("复选框应有真实绘制边界");
                    assert!(visible_center(checkbox, viewport).is_some(), "复选框应处于视口内：checkbox={checkbox:?}, viewport={viewport:?}");
                    panel.update(cx, |panel, _| {
                        panel.scroll.state.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(0.) });
                    });
                    click_at(checkbox.center(), window, cx);
                    assert!(DETAIL_TEST_EVENTS.with_borrow(|events| events.is_empty()),
                        "Checkbox 点击不应冒泡为详情点击");
                    assert!(panel.read(cx).state.lock().unwrap().selected.contains(&1),
                        "Checkbox 点击仍应更改选择状态");

                    if mode == ViewMode::List {
                        let last = scroll.bounds_for_item(3).expect("末行应有虚拟列表边界");
                        let viewport = scroll.viewport_bounds();
                        let drag_end = visible_center(last, viewport).expect("末行应处于视口内");
                        // Test data makes the third row visible by scrolling its upper edge into the viewport.
                        assert!(viewport.contains(&drag_end), "拖拽终点应在视口内");
                        panel.update(cx, |panel, cx| {
                            let mut state = panel.state.lock().unwrap();
                            state.selected.clear();
                            state.revision += 1;
                            panel.view = state.clone();
                            panel.selection.cancel_drag();
                            cx.notify();
                        });
                        DETAIL_TEST_EVENTS.with_borrow_mut(Vec::clear);
                        draw(window, cx);
                        let first = scroll.bounds_for_item(1).expect("首行应有虚拟列表边界");
                        let start = visible_center(first, viewport).expect("首行应处于视口内");
                        let end = drag_end;
                        for event in [
                            PlatformInput::MouseMove(MouseMoveEvent { position: start, ..Default::default() }),
                            PlatformInput::MouseDown(MouseDownEvent { position: start, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                            PlatformInput::MouseMove(MouseMoveEvent { position: end, pressed_button: Some(MouseButton::Left), ..Default::default() }),
                            PlatformInput::MouseUp(MouseUpEvent { position: end, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                        ] {
                            window.dispatch_event(event, cx);
                            draw(window, cx);
                        }
                        let selected = &panel.read(cx).state.lock().unwrap().selected;
                        assert!(selected.contains(&1) && selected.contains(&2) && selected.contains(&3),
                            "列表框选应选择相交行：{selected:?}");
                        assert!(DETAIL_TEST_EVENTS.with_borrow(|events| events.is_empty()),
                            "真正拖动框选不可冒泡为详情点击");
                    }
                    eprintln!("medal detail/checkbox interaction {theme:?} {mode:?}: single-click, checkbox isolation, drag isolation verified");
                }).unwrap();
            }
            handle.update(cx, |_, window, _| window.remove_window()).unwrap();
            done.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(finished.get(), "事件循环提前退出，勋章交互测试未完成");
}
