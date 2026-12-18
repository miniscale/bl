//! 今日获取显示的边界与真实隐藏窗口鼠标回归；只使用预览数据，不发网络请求。
use super::{feed_display, progress_ratio, MedalPanel, FEED_TEST_BOUNDS, FEED_TEST_VALUES};
use crate::{
    account::Account,
    medal::{self, Medal},
    model::Shared,
    ui_layout::{self, ViewMode},
};
use gpui_kit::{
    App, AppContext, Bounds, Entity, ListOffset, MouseMoveEvent, Pixels, PlatformInput, Point,
    Window, WindowBounds, WindowOptions, point, px, size,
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
    assert_eq!(feed_display(0, 750_000, false, false), ("0/100 · 待刷新".into(), 0.));
    assert_eq!(feed_display(0, 750_000, false, true), ("0/750000 · 待刷新".into(), 0.));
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
    window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
    draw(window, cx);
}

fn assert_feed(expected: &str, ratio: f32) {
    let (text, actual) = FEED_TEST_VALUES.with_borrow(|values| values.get(&1).cloned()).expect("首个主播应实际绘制今日获取");
    assert_eq!(text, expected);
    assert!(actual.is_finite());
    assert!((actual - ratio).abs() < 0.000001, "{text}: {actual} != {ratio}");
}

fn check_case(panel: &Entity<MedalPanel>, feed: u64, limit: u64, stale: bool, window: &mut Window, cx: &mut App) {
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
        panel.scroll.state.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(0.) });
        panel.state.lock().unwrap().medals[0].clone()
    });
    move_pointer(point(px(1.), px(1.)), window, cx);
    let displayed = if stale { 0 } else { feed };
    let suffix = if stale { " · 待刷新" } else { "" };
    let default_limit = if displayed > 100 { limit } else { 100 };
    let unknown_default = if default_limit == 0 { " · 上限未知" } else { "" };
    let normal = format!("{displayed}/{default_limit}{unknown_default}{suffix}");
    assert_feed(&normal, progress_ratio(displayed, default_limit));
    let target = FEED_TEST_BOUNDS.with_borrow(|bounds| bounds.get(&1).copied()).expect("今日获取行应有真实绘制边界");
    let viewport = panel.read(cx).scroll.state.viewport_bounds();
    let position = target.center();
    assert!(viewport.contains(&position) && position.x >= px(0.) && position.y >= px(0.)
        && position.x < window.viewport_size().width && position.y < window.viewport_size().height,
        "今日获取鼠标目标必须位于窗口与滚动视口内：{target:?} / {viewport:?}");
    move_pointer(position, window, cx);
    assert_eq!(panel.read(cx).feed_hovered.get(), Some(1), "真实鼠标进入必须触发悬浮");
    let unknown = if limit == 0 { " · 上限未知" } else { "" };
    assert_feed(&format!("{displayed}/{limit}{unknown}{suffix}"), progress_ratio(displayed, limit));
    move_pointer(point(px(1.), px(1.)), window, cx);
    assert_eq!(panel.read(cx).feed_hovered.get(), None, "鼠标离开后必须恢复默认");
    assert_feed(&normal, progress_ratio(displayed, default_limit));
    assert_eq!(panel.read(cx).state.lock().unwrap().medals[0], before, "悬浮不可改写接口数据或任务状态");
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
