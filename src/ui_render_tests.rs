//! 单独运行，需要 Windows 图形环境。隐藏窗口只使用内存预览数据。
use super::{feature_host, preview, LotteryApp, Page, RecordPage, ViewMode};
use crate::ui_scroll::{BUILT_ITEMS, TEST_HEIGHT, TEST_WIDTH};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, Entity, ListOffset, Pixels, Window, WindowBounds,
    WindowOptions,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

thread_local! {
    pub(super) static PAGE_BOUNDS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static ACCOUNT_TABS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static TOOLS_TABS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static MAINTENANCE_ROWS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static JSON_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static WEBDAV_BOUNDS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static WEBDAV_ACTIONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static WEBDAV_SWITCH: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static NOTICE_BUTTONS: Cell<Vec<Bounds<Pixels>>> = const { Cell::new(Vec::new()) };
    pub(super) static WEBDAV_MINIMUM_VIEWPORT: Cell<bool> = const { Cell::new(false) };
    pub(super) static MEDAL_ACTUAL_VIEWPORT: Cell<bool> = const { Cell::new(false) };
}

// 从刚关闭的详情返回，只移动鼠标到另一行再按键，不借助单击设置焦点。
pub(super) fn activate_another_row(
    position: gpui_kit::Point<Pixels>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke, MouseMoveEvent, PlatformInput};
    let keystroke = Keystroke::parse(key).unwrap();
    for input in [
        PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(), is_held: false, prefer_character_input: false,
        }),
        PlatformInput::KeyUp(KeyUpEvent { keystroke }),
    ] {
        window.dispatch_event(input, cx);
        window.refresh();
        window.draw(cx).clear(cx);
    }
    assert!(window.has_active_dialog(cx), "{key} 应能打开悬停行详情");
}

// 单独挂载正式导航，限制可用高度以稳定触发溢出，不依赖显示器尺寸或短窗口断点。
#[test]
#[ignore = "需要 Windows 图形环境，离线验证侧栏滚动和闲置隐藏"]
fn hidden_sidebar_scrollbar_gutter_drag_and_idle() {
    use crate::ui_layout::{font_scale, rem_size, sidebar_width, Palette};
    use crate::ui_scroll::TRACK_WIDTH;
    use gpui_kit::{
        div, prelude::*, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
        PlatformInput, ScrollDelta, ScrollEvent,
    };

    struct Sidebar(Entity<LotteryApp>);
    impl Render for Sidebar {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let nav = self.0.update(cx, |ui, cx| ui.sidebar(Palette::new(cx), false, 825, cx));
            div().flex().w(px(400.)).h(px(440.)).child(nav)
        }
    }

    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let options = WindowOptions { show: false, focus: false, ..Default::default() };
        let open = gpui_kit::open_window(options, cx, |window, cx| {
            let app = cx.new(|cx| {
                let (config, shared, _) = preview::sample();
                let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                ui.native = None;
                ui
            });
            cx.new(|_| Sidebar(app))
        });
        cx.spawn(async move |cx| {
            let (handle, probe) = open.await.unwrap();
            // Windows 隐窗在第一次尺寸通知之前可能没有可命中的客户区。
            handle.update(cx, |_, window, _| window.resize(size(px(640.), px(520.)))).unwrap();
            cx.background_executor().timer(Duration::from_millis(80)).await;
            let (scroll, edge, motion) = handle.update(cx, |_, window, cx| {
                window.bounds_changed(cx);
                let app = probe.read(cx).0.clone();
                let scroll = app.read(cx).sidebar_scroll.clone();
                let mut edge = px(0.);
                for font in [12, 14, 18] {
                    for collapsed in [true, false] {
                        app.update(cx, |ui, cx| {
                            ui.config.ui_font_size = font;
                            ui.ui_preferences.sidebar_collapsed = collapsed;
                            super::apply_theme(&ui.config, cx);
                            window.set_rem_size(px(rem_size(font)));
                            scroll.set_offset(Default::default());
                            cx.notify();
                        });
                        window.refresh();
                        window.draw(cx).clear(cx);
                        let nav = scroll.bounds();
                        edge = px(sidebar_width(collapsed) * font_scale(font) - 1.);
                        let gap = edge - nav.right();
                        let inset = px(if collapsed { 8. } else { 12. } * font_scale(font));
                        assert!((gap - inset.max(TRACK_WIDTH)).abs() <= px(1.),
                            "字号 {font} 折叠 {collapsed}：右侧间距 {gap:?}，内容 {nav:?}");
                        assert!(scroll.max_offset().y > px(0.) && nav.size.height > px(80.));
                        assert_eq!(scroll.children_count(), 10);
                        for i in 0..scroll.children_count() {
                            assert!(scroll.bounds_for_item(i).unwrap().right() <= edge - TRACK_WIDTH + px(1.));
                        }
                    }
                }
                let bar = gpui_kit::base::Theme::global(cx).scrollbar;
                assert_eq!(bar.mode(), gpui_kit::component::scroll::ScrollbarMode::Hover);
                let position = scroll.bounds().center();
                window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent {
                    position, ..Default::default()
                }), cx);
                window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(-24.))),
                    ..Default::default()
                }), cx);
                window.refresh();
                window.draw(cx).clear(cx);
                assert!(scroll.offset().y < px(0.), "滚轮未移动内容：窗口 {:?} 导航 {:?} 最大偏移 {:?}",
                    window.viewport_size(), scroll.bounds(), scroll.max_offset());
                // 旧轨道会截走按钮最右侧的按下事件。滚动条正在显示时也要能切页。
                let pending = scroll.bounds_for_item(1).unwrap();
                let target = point(pending.right() - px(4.), pending.center().y + scroll.offset().y);
                assert!(scroll.bounds().contains(&target));
                click_at(target, window, cx);
                assert!(app.read(cx).page == Page::Pending, "右侧点击应由导航按钮处理");
                (scroll, edge, bar.motion())
            }).unwrap();
            // 隐窗需要显式绘制淡出开始和结束帧。隐藏后直接按下不能触发跳页。
            for delay in [motion.idle(), motion.exit()] {
                cx.background_executor().timer(delay + Duration::from_millis(50)).await;
                handle.update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                }).unwrap();
            }
            handle.update(cx, |_, window, cx| {
                let nav = scroll.bounds();
                let x = edge - TRACK_WIDTH * 0.5;
                let start = point(x, nav.top() + px(25.));
                let end = point(x, nav.bottom() - px(5.));
                let mut send = |event| {
                    window.dispatch_event(event, cx);
                    window.refresh();
                    window.draw(cx).clear(cx);
                };
                let down = |position| PlatformInput::MouseDown(MouseDownEvent {
                    position, button: MouseButton::Left, click_count: 1, ..Default::default()
                });
                let up = PlatformInput::MouseUp(MouseUpEvent {
                    position: end, button: MouseButton::Left, click_count: 1, ..Default::default()
                });
                let before = scroll.offset();
                send(down(end));
                send(up.clone());
                assert_eq!(scroll.offset(), before, "已淡出的轨道不应拦截按下");
                send(PlatformInput::MouseMove(MouseMoveEvent { position: start, ..Default::default() }));
                send(down(start));
                send(PlatformInput::MouseMove(MouseMoveEvent {
                    position: end, pressed_button: Some(MouseButton::Left), ..Default::default()
                }));
                send(up);
                assert!((scroll.offset().y + scroll.max_offset().y).abs() <= px(1.), "右侧轨道应能拖到底");
                let bottom = scroll.offset().y;
                send(PlatformInput::Scroll(ScrollEvent {
                    position: end, delta: ScrollDelta::Pixels(point(px(0.), px(30.))), ..Default::default()
                }));
                assert!(scroll.offset().y > bottom, "指针停在滑块上时也应响应滚轮");
                assert_eq!(nav, scroll.bounds());
                done.set(true);
            }).unwrap();
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(finished.get());
}

// 通过真实输入分派区分标题拖选与点击，并核实退出确认不会丢弃尚未关闭的详情弹窗。
fn check_record_dialog(
    app: &Entity<LotteryApp>,
    mode: ViewMode,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::{
        base::TextSelection, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
        PlatformInput,
    };
    app.update(cx, |ui, cx| {
        ui.navigate(Page::History, window, cx);
        ui.set_record_view_mode(mode, cx);
    });
    for _ in 0..2 {
        window.refresh();
        window.draw(cx).clear(cx);
    }
    let state = &app.read(cx).record_scroll.state;
    let viewport = state.viewport_bounds();
    let first_row = state
        .bounds_for_item(0)
        .expect("首条记录应已在真实视口中绘制");
    let first_entry = app
        .read(cx)
        .panels
        .history
        .first()
        .expect("测试样例应提供历史记录");
    let record_id = first_entry.record.id.to_string();
    let headline = first_entry.headline();
    let rem = window.rem_size();
    // 以首条实际绘制行和当前字号定位标题区，不依赖固定 viewport 坐标。
    let start = first_row.origin + point(rem * 4.5, rem * 1.5);
    assert!(start.x >= first_row.left() && start.x < first_row.right()
        && start.y >= first_row.top() && start.y < first_row.bottom()
        && start.x >= viewport.left() && start.x < viewport.right()
        && start.y >= viewport.top() && start.y < viewport.bottom(),
        "标题交互起点必须落在首条实际可见记录内：{start:?}, row={first_row:?}, viewport={viewport:?}");
    // 在同一段文字上先拖选再单击，验证行和卡片均能区分这两种操作。
    for drag in [true, false] {
        let end = if drag {
            start + point(px(42.), px(0.))
        } else {
            start
        };
        for event in [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: start,
                ..Default::default()
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                position: start,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: end,
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                position: end,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        ] {
            window.dispatch_event(event, cx);
            if drag {
                assert!(
                    TextSelection::is_selectable_at(window.mouse_position(), window, cx),
                    "{mode:?} 未命中记录标题 {:?}，视口 {viewport:?}",
                    window.mouse_position()
                );
            }
            window.refresh();
            window.draw(cx).clear(cx);
        }
        if drag {
            assert!(TextSelection::has_selection(window, cx));
            let selected = TextSelection::selected_text(window, cx);
            assert!(
                !selected.trim().is_empty() && headline.contains(selected.trim()),
                "{mode:?} 拖选文本 {selected:?} 不属于首条记录标题 {headline:?}"
            );
        }
        assert_eq!(window.has_active_dialog(cx), !drag, "{mode:?} drag={drag}");
        if !drag {
            let raw = window
                .debug_a11y_tree_json()
                .expect("详情弹窗绘制后应有无障碍树");
            let tree: serde_json::Value =
                serde_json::from_str(&raw).expect("详情弹窗无障碍树应为有效 JSON");
            let values: Vec<&str> = tree["nodes"]
                .as_object()
                .into_iter()
                .flat_map(|nodes| nodes.values())
                .filter_map(|node| node["aria"]["value"].as_str())
                .collect();
            assert!(values.iter().any(|value| *value == record_id)
                && values.iter().any(|value| *value == headline),
                "{mode:?} 单击详情未显示首条记录身份：record_id={record_id:?}, headline={headline:?}, aria_values={values:?}");
        }
    }
    eprintln!("{mode:?} 记录拖选与单击详情通过");
    app.update(cx, |ui, cx| {
        ui.confirm_exit(window, cx);
        assert!(!ui.exiting && window.has_active_dialog(cx));
    });
    window.close_dialog(cx);
    // 隐藏窗口没有持续绘制，手动绘制关闭首帧以启动退出动画。
    window.refresh();
    window.draw(cx).clear(cx);
    let ui = app.read(cx);
    let state = &ui.record_scroll.state;
    let columns = ui.panels.history.len().div_ceil(state.item_count());
    let next_id = ui.panels.history[columns].record.id.to_string();
    assert_ne!(next_id, record_id);
    let next = state.bounds_for_item(1).expect("应能看到第二行");
    let position = next.origin + (start - first_row.origin);
    assert!(viewport.contains(&position));
    activate_another_row(position, "space", window, cx);
    let raw = window.debug_a11y_tree_json().unwrap();
    let tree: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(tree["nodes"].as_object().unwrap().values()
        .any(|node| node["aria"]["value"].as_str() == Some(next_id.as_str())),
        "{mode:?} 空格应打开第二行记录 {next_id}，而非 {record_id}");
    window.close_dialog(cx);
    window.refresh();
    window.draw(cx).clear(cx);
}

// 逐帧比较提示出现和消失前后的布局边界，确认悬浮提示不挤压设置表单、房间列表或日志视口。
fn check_page_feedback(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    let draw = |window: &mut Window, cx: &mut App| {
        window.refresh();
        window.draw(cx).clear(cx);
    };
    let logs = app.read(cx).log_scroll.clone();
    let rooms = app.read(cx).room_scroll.0.borrow().base_handle.clone();
    let shared = app.read(cx).shared.clone();
    let count = shared.lock().unwrap().logs.len();
    app.update(cx, |ui, cx| {
        ui.footer = Default::default();
        ui.navigate(Page::Settings, window, cx);
    });
    draw(window, cx);
    let [form, actions]: [_; 2] = PAGE_BOUNDS.take().try_into().unwrap();
    app.update(cx, |ui, cx| ui.save_settings(window, cx));
    draw(window, cx);
    assert!(!app.read(cx).footer.current.as_ref().unwrap().is_error());
    assert_eq!(shared.lock().unwrap().logs.len(), count);
    let [saved_form, notice, saved_actions]: [_; 3] = PAGE_BOUNDS.take().try_into().unwrap();
    assert_eq!(form, saved_form);
    assert_eq!(actions, saved_actions);
    assert!(notice.size.height > px(0.));
    assert!(notice.top() >= form.top() && notice.top() - form.top() < notice.size.height);
    assert!(notice.bottom() < form.bottom());

    app.update(cx, |ui, cx| ui.navigate(Page::Dashboard, window, cx));
    draw(window, cx);
    let with_toast = (rooms.bounds(), logs.viewport_bounds());
    let [body, toast]: [_; 2] = PAGE_BOUNDS.take().try_into().unwrap();
    assert!(with_toast.0.size.height > px(0.) && with_toast.1.size.height > px(0.));
    assert!(toast.top() >= body.top() && toast.bottom() < with_toast.1.top());
    app.update(cx, |ui, cx| {
        assert!(ui.footer.expire(Instant::now() + Duration::from_secs(5)));
        cx.notify();
    });
    draw(window, cx);
    assert_eq!(PAGE_BOUNDS.take(), [body]);
    assert_eq!(with_toast, (rooms.bounds(), logs.viewport_bounds()));
    // 在无原生窗口、无托盘的内存样例中走正式事件路径，点击仅跳转到运行动态。
    app.update(cx, |ui, cx| {
        use crate::notification::{enqueue, Kind, Target};
        let mut view = crate::model::View::default();
        assert!(ui.native.is_none() && ui.tray.is_none() && !ui.config.notifications_enabled);
        let id = ui.shared.lock().unwrap().log_with_id("测试事件");
        enqueue(
            &mut view,
            &ui.config,
            Kind::Stopped(id),
            "监控已停止",
            "测试事件",
        );
        ui.preview = false;
        ui.dispatch_notice(view.notifications.pop_front().unwrap(), None, None, cx);
        assert_eq!(
            ui.footer.current.as_ref().unwrap().target,
            Some(Target::Log(id))
        );
    });
    draw(window, cx);
    let [event_body, event_toast]: [_; 2] = PAGE_BOUNDS.take().try_into().unwrap();
    assert_eq!(event_body, body);
    assert_eq!(with_toast, (rooms.bounds(), logs.viewport_bounds()));
    {
        use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
        let position = event_toast.center();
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
    app.update(cx, |ui, cx| {
        ui.preview = true;
        assert!(ui.page == Page::LogCenter && ui.footer.current.is_none());
        assert_eq!(ui.log_center.live_focus, Some(ui.logs.last().unwrap().id));
        assert!(!ui.log_following);
        ui.navigate(Page::Settings, window, cx);
        ui.footer
            .warn("[2026-12-14 15:21:23] 测试警告".into(), Instant::now());
        ui.footer.hover(true, Instant::now());
        ui.log_following = false;
        ui.open_feedback_logs(window, cx);
        assert!(ui.page == Page::Dashboard && ui.log_following);
        assert!(ui.footer.current.is_none() && ui.footer.hovered_since.is_none());
        assert_eq!(ui.expanded_panel, Some(super::DashboardPanel::Logs));
    });
    draw(window, cx);
    assert!(logs.viewport_bounds().size.height > with_toast.1.size.height);
    app.update(cx, |ui, cx| {
        ui.footer
            .show(super::FeedbackKind::Error, "操作失败", Instant::now());
        ui.open_feedback_logs(window, cx);
        assert_eq!(ui.expanded_panel, Some(super::DashboardPanel::Logs));
        ui.toggle_panel(super::DashboardPanel::Logs, window, cx);
    });
    eprintln!("feedback: rooms/logs={with_toast:?}, log entries={count}");
}

// 最小窗口、最大字号下，工具换行后仍可点击，长内容滚动不会带走导航。
fn check_tools_navigation(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    app.update(cx, |ui, cx| {
        let mut config = ui.config.clone();
        config.ui_font_size = crate::model::MAX_UI_FONT_SIZE;
        config.theme_mode = "dark".into();
        ui.persist(config, window, cx).unwrap();
        ui.ui_preferences.sidebar_collapsed = false;
        ui.tools_tab = 0;
        ui.navigate(Page::Tools, window, cx);
    });
    let scroll = app.read(cx).tools_scroll.clone();
    window.refresh();
    window.draw(cx).clear(cx);
    let tabs = TOOLS_TABS.take();
    assert_eq!(tabs.len(), super::maintenance::TAB + 1);
    let last = tabs[super::maintenance::TAB];
    assert!(last.top() > tabs[0].top(), "大字号下应自动换行");
    let viewport = scroll.bounds();
    assert!(viewport.size.height > px(0.));
    let size = window.viewport_size();
    let right = size.width.min(px(crate::model::MIN_WINDOW_WIDTH as f32));
    for tab in &tabs {
        assert!(
            tab.left() >= viewport.left()
                && tab.right() <= right
                && tab.size.width > px(0.)
                && tab.size.height > px(0.)
                && tab.top() >= px(0.)
                && tab.bottom() <= viewport.top(),
            "工具页签越界：{tab:?}，客户区 {size:?}，正文 {viewport:?}"
        );
    }
    scroll.set_offset(point(px(0.), -scroll.max_offset().y));
    window.refresh();
    window.draw(cx).clear(cx);
    assert!(scroll.offset().y < px(0.), "资源页需可向下滚动");
    assert_eq!(TOOLS_TABS.take(), tabs);
    MAINTENANCE_ROWS.take();
    click_at(last.center(), window, cx);
    assert_eq!(
        app.read(cx).tools_tab,
        super::maintenance::TAB,
        "{last:?} / {size:?}"
    );
    assert_eq!(scroll.offset().y, px(0.));
    let rows = MAINTENANCE_ROWS.take();
    assert_eq!(rows.len(), 5, "维护说明及四个操作行");
    for pair in rows.windows(2) {
        assert!(pair[0].bottom() <= pair[1].top());
        assert_eq!(pair[0].left(), pair[1].left());
        assert_eq!(pair[0].right(), pair[1].right());
    }
    assert_eq!(app.read(cx).data_reads.active(), 0);
}

// 批量选择只作用于当前筛选结果；筛选或直播快照变化后，隐藏房间必须从选择中移除。
// 独立复测批量状态，不依赖记录详情的无障碍树或鼠标命中测试。
#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
fn hidden_room_batch_selection() {
    let checked = Rc::new(Cell::new(false));
    let done = checked.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                show: false,
                focus: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(820.)),
                ))),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    let (config, shared, _) = preview::sample();
                    let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                    ui.native = None;
                    ui
                })
            });
            let done = done.clone();
            cx.spawn(async move |cx| {
                let opened = open.await;
                if let Ok((handle, _)) = &opened {
                    // 等原生客户区同步后，再按实绘按钮的中心点分派鼠标事件。
                    handle
                        .update(cx, |_, window, _| window.resize(size(px(1200.), px(820.))))
                        .unwrap();
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                }
                cx.update(|cx| {
                    if let Ok((handle, app)) = opened {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.bounds_changed(cx);
                            app.update(cx, |ui, cx| ui.refresh(window, cx));
                            check_room_batch_selection(&app, window, cx);
                            app.update(cx, |ui, cx| {
                                ui.navigate(Page::Tools, window, cx);
                                ui.ui_preferences.dashboard.logs = false;
                                ui.ui_preferences.dashboard.summary = false;
                                ui.ui_preferences.dashboard.visible = [false; 5];
                                ui.navigate(Page::Dashboard, window, cx);
                                assert!(ui.logs.is_empty());
                                ui.toggle_panel(super::DashboardPanel::Logs, window, cx);
                                assert!(!ui.logs.is_empty());
                                ui.toggle_panel(super::DashboardPanel::Logs, window, cx);
                                assert!(ui.logs.is_empty());
                            });
                            window.refresh();
                            window.draw(cx).clear(cx);
                            for tab in 0..=super::maintenance::TAB {
                                app.update(cx, |ui, cx| {
                                    ui.tools_tab = tab;
                                    ui.navigate(Page::Tools, window, cx);
                                    ui.tick_automation(cx);
                                    ui.tick_resources(cx);
                                    ui.tick_system(cx);
                                    ui.tick_desktop(window, cx);
                                    ui.tick_connections(cx);
                                    ui.tick_performance();
                                    assert_eq!(ui.in_standby(), tab == 5);
                                    if tab == 5 {
                                        assert!(ui.display_interval() >= 10);
                                        assert!(ui.logs.is_empty() && ui.rooms.is_empty());
                                    }
                                });
                                window.refresh();
                                window.draw(cx).clear(cx);
                                let tabs = TOOLS_TABS.take();
                                assert_eq!(tabs.len(), if tab == 5 { 0 } else { 14 });
                                let ui = app.read(cx);
                                assert!(
                                    ui.page == Page::Tools && ui.preview && ui.runner.is_none()
                                );
                                assert_eq!(ui.data_reads.active(), 0);
                            }
                            check_tools_navigation(&app, window, cx);
                            app.update(cx, |ui, cx| {
                                ui.navigate(Page::Dashboard, window, cx);
                                ui.focus_search(window, cx);
                                assert!(ui.page == Page::Tools && ui.tools_tab == 9);
                                assert!(!ui.inbox.history_busy());
                            });
                            done.set(true);
                        });
                    }
                    cx.quit();
                });
            })
            .detach();
        });
    assert!(checked.get(), "批量选择回归未执行");
}

fn check_room_batch_selection(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    use super::Live;
    app.update(cx, |ui, cx| {
        ui.navigate(Page::Dashboard, window, cx);
        ui.clear_room_filter(window, cx);
        ui.toggle_room_batch(cx);
        ui.ui_preferences.room_filter.live = Some(Live::Streaming);
        ui.room_filter_changed(cx);
        let cached = ui.cached_dashboard_rows();
        assert!(Rc::ptr_eq(&cached, &ui.cached_dashboard_rows()));
        ui.toggle_room_batch_selection(10001, true, cx);
        assert!(ui.room_batch_selection.contains(&10001));
        {
            let mut view = ui.shared.lock().unwrap();
            let room = view
                .rooms
                .iter_mut()
                .find(|room| room.source == 10001)
                .unwrap();
            room.live = Some(0);
            view.rooms_revision += 1;
        }
        ui.refresh(window, cx);
        assert!(!Rc::ptr_eq(&cached, &ui.cached_dashboard_rows()));
        assert!(
            ui.room_batch_selection.is_empty(),
            "直播状态筛选下房间下播后，批量选择必须同步收缩"
        );
        {
            let mut view = ui.shared.lock().unwrap();
            let room = view
                .rooms
                .iter_mut()
                .find(|room| room.source == 10001)
                .unwrap();
            room.live = Some(1);
            view.rooms_revision += 1;
        }
        ui.refresh(window, cx);
        ui.toggle_room_batch_selection(10001, true, cx);
        ui.ui_preferences.room_filter.live = Some(Live::Offline);
        ui.room_filter_changed(cx);
        assert!(
            ui.room_batch_selection.is_empty(),
            "切换直播状态筛选后，不再可见的房间必须从批量选择中移除"
        );
        ui.clear_room_filter(window, cx);
        ui.save_room_label(10001, "批量测试", "", false).unwrap();
        ui.ui_preferences.room_group = Some(crate::ui_layout::RoomGroup::Named("批量测试".into()));
        ui.room_filter_changed(cx);
        ui.set_room_batch_all(&[10001, 10002], true, cx);
        assert_eq!(ui.room_batch_selection.len(), 1);
        assert!(ui.room_batch_selection.contains(&10001));
        ui.save_room_label(10001, "", "", false).unwrap();
        assert!(
            ui.room_batch_selection.is_empty(),
            "移出当前分组后不应保留隐藏选择"
        );
        ui.clear_room_filter(window, cx);
        ui.toggle_room_batch(cx);
    });
}

// 核对房间筛选、草稿保存和面板展开状态，再以两种主题检查小窗口大字号布局。
fn check_dashboard_and_drafts(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    use super::{DashboardPanel, PendingFilter, SettingEditor};
    app.update(cx, |ui, cx| {
        ui.open_metric(Page::Dashboard, window, cx);
        assert_eq!(ui.expanded_panel, Some(DashboardPanel::Rooms));
        ui.toggle_panel(DashboardPanel::Logs, window, cx);
        ui.navigate(Page::LogCenter, window, cx);
        ui.navigate(Page::Dashboard, window, cx);
        assert_eq!(ui.expanded_panel, None);
        ui.ui_preferences.room_filter.live = Some(super::Live::Streaming);
        ui.room_filter_changed(cx);
        ui.open_metric(Page::Pending, window, cx);
        assert!(ui.page == Page::Pending);
        assert!(ui.rooms.is_empty());
        assert_eq!(ui.sidebar_room_count, 8);
        {
            let mut view = ui.shared.lock().unwrap();
            view.rooms[0].live = Some(0);
            view.rooms_revision += 1;
        }
        ui.refresh(window, cx);
        assert_eq!(ui.sidebar_room_count, 7);
        {
            let mut view = ui.shared.lock().unwrap();
            view.rooms[0].live = Some(1);
            view.rooms_revision += 1;
        }
        ui.navigate(Page::Dashboard, window, cx);
        ui.clear_room_filter(window, cx);
        ui.navigate(Page::Pending, window, cx);
        assert_eq!(ui.sidebar_room_count, ui.config.rooms.len());
        ui.pending_filter = PendingFilter::Skipped;
        ui.navigate(Page::Settings, window, cx);
        ui.navigate(Page::Pending, window, cx);
        assert!(ui.pending_filter == PendingFilter::Skipped);
        ui.navigate(Page::Settings, window, cx);
        let index = super::settings::SETTINGS
            .iter()
            .position(|d| d.key == "log_auto_scroll")
            .unwrap();
        let initial = ui.config.log_auto_scroll;
        for state in [initial, !initial, initial] {
            ui.editors[index] = SettingEditor::Bool(state);
            ui.form_changed(cx);
            assert_eq!(ui.dirty, state != initial);
        }
        for state in [false, true] {
            ui.editors[index] = SettingEditor::Bool(state);
            ui.form_changed(cx);
            ui.save_settings(window, cx);
            assert!(!ui.dirty && ui.log_following == state);
        }
        ui.log_following = false;
        ui.save_settings(window, cx);
        assert!(!ui.log_following);
        ui.ui_preferences.room_filter_open = true;
        ui.navigate(Page::Dashboard, window, cx);
    });
    for mode in ["light", "dark"] {
        app.update(cx, |ui, cx| {
            let mut config = ui.config.clone();
            config.theme_mode = mode.into();
            config.ui_font_size = 18;
            ui.persist(config, window, cx).unwrap();
            ui.footer = Default::default();
        });
        window.refresh();
        window.draw(cx).clear(cx);
        let ui = app.read(cx);
        let rooms = ui.room_scroll.0.borrow().base_handle.bounds();
        let logs = ui.log_scroll.viewport_bounds();
        eprintln!("dashboard 960x640 {mode} font18: rooms={rooms:?} logs={logs:?}");
        assert!(rooms.size.height >= window.rem_size() * 3.5 && rooms.bottom() <= logs.top());
        assert!(logs.size.height > px(32.) && logs.bottom() <= px(640.));
        assert!(ui.sidebar_scroll.max_offset().y <= px(1.));
    }
    app.update(cx, |ui, cx| {
        let mut config = ui.config.clone();
        config.ui_font_size = 14;
        config.theme_mode = "system".into();
        ui.persist(config, window, cx).unwrap();
        ui.sync_editors(window, cx);
        ui.ui_preferences.room_filter_open = false;
    });
}

// 独立准备待参与记录，验证通知点击清除冲突筛选并打开对应记录，而不依赖前序滚动样本。
fn check_notice_navigation(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    use super::PendingFilter;
    use crate::notification::{RecordId, Target};
    let target = {
        let ui = app.read(cx);
        let mut state = ui.shared.lock().unwrap();
        let now = crate::model::now();
        state.records = vec![crate::ledger::Record {
            uid: 123456,
            room: 10002,
            kind: "red".into(),
            id: 900002,
            title: "通知跳转测试红包".into(),
            status: "found".into(),
            detail: String::new(),
            info: Default::default(),
            end: now.saturating_add(600),
            updated: now,
        }];
        state.record_total = state.records.len();
        state.records_revision += 1;
        state.revision += 1;
        let row = state
            .records
            .iter()
            .find(|row| row.status == "found")
            .expect("通知跳转测试必须安装未结束的 found 记录");
        RecordId::new(row)
    };
    app.update(cx, |ui, cx| {
        ui.preview = false;
        ui.exiting = false;
        ui.pending_filter = PendingFilter::Skipped;
        cx.notify();
    });
    app.update(cx, |ui, cx| {
        ui.activate_notice(Target::Record(target), window, cx)
    });
    {
        let ui = app.read(cx);
        assert!(ui.page == Page::Pending);
        assert_eq!(ui.pending_filter, PendingFilter::All);
        assert!(ui
            .panels
            .pending
            .iter()
            .any(|row| RecordId::new(&row.record) == target));
        assert!(window.has_active_dialog(cx));
    }
    window.close_dialog(cx);
    app.update(cx, |ui, cx| {
        ui.preview = true;
        ui.pending_filter = PendingFilter::All;
        cx.notify();
    });
    window.refresh();
    window.draw(cx).clear(cx);
    eprintln!("notice navigation: pending filter conflict resolved and record dialog opened");
}

#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
fn hidden_medal_task_details_toggle() {
    use crate::medal_panel::DETAIL_TEST_BOUNDS;
    use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    struct ActualViewportGuard(bool);
    impl Drop for ActualViewportGuard {
        fn drop(&mut self) {
            MEDAL_ACTUAL_VIEWPORT.set(self.0);
        }
    }
    let samples = Rc::new(Cell::new(0));
    let result = samples.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let open = gpui_kit::open_window(WindowOptions {
            show: false, focus: false,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)), size(px(1510.), px(1000.)),
            ))),
            ..Default::default()
        }, cx, |window, cx| cx.new(|cx| {
            let (config, shared, _) = preview::sample();
            let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
            ui.native = None;
            ui
        }));
        cx.spawn(async move |cx| {
            let (handle, app) = open.await.expect("创建隐藏勋章测试窗口");
            for theme in ["light", "dark"] {
                for (mode, width, height, font) in [
                    (ViewMode::Cards, 960., 640., 18),
                    (ViewMode::List, 960., 640., 18),
                    (ViewMode::List, 1510., 1000., 14),
                ] {
                    let _actual_viewport = ActualViewportGuard(MEDAL_ACTUAL_VIEWPORT.replace(true));
                    handle.update(cx, |_, window, _| window.resize(size(px(width), px(height)))).unwrap();
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    let viewport_size = handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        window.viewport_size()
                    }).unwrap();
                    assert!(viewport_size.width > px(0.) && viewport_size.height > px(0.),
                        "hidden medal viewport must have a non-empty customer area: {viewport_size:?}");
                    let state = handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        app.update(cx, |ui, cx| {
                            let mut config = ui.config.clone();
                            config.theme_mode = theme.into();
                            config.ui_font_size = font;
                            ui.persist(config, window, cx).unwrap();
                            ui.navigate(Page::Medals, window, cx);
                            ui.medal_panel.update(cx, |panel, cx| panel.render_details_fixture(mode, cx))
                        })
                    }).unwrap();
                    let draw = |window: &mut Window, cx: &mut App| {
                        for _ in 0..2 {
                            DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| bounds.clear());
                            window.refresh();
                            window.draw(cx).clear(cx);
                        }
                    };
                    let measure = |window: &mut Window, cx: &mut App, shown: bool| {
                        draw(window, cx);
                        state.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(0.) });
                        draw(window, cx);
                        let bounds = DETAIL_TEST_BOUNDS.with_borrow(|bounds| bounds.clone());
                        let item = &bounds[if mode == ViewMode::Cards { "card" } else { "list" }];
                        assert_eq!(item.len(), if mode == ViewMode::Cards {
                            if shown { 5 } else { 3 }
                        } else if shown { 2 } else { 1 }, "{theme} {mode:?} shown={shown}");
                        if mode == ViewMode::List {
                            let content = &bounds["list-content"];
                            let actual_width = window.viewport_size().width;
                            assert_eq!(content.len(), if actual_width > px(1000.) && shown { 3 } else { 2 });
                            if !shown && actual_width > px(1000.) {
                                // 隐藏任务列后，亲密度列扩展到右侧，不留下第三列。
                                let viewport_width = window.viewport_size().width;
                                let list_right_inset = viewport_width - state.viewport_bounds().right();
                                let content_right_gap = viewport_width - content[1].right();
                                assert!(content_right_gap < list_right_inset + px(48.));
                            }
                        }
                        let row = state.bounds_for_item(1).unwrap();
                        // 所有内容消失后行高应只含实际内容及卡片/列表的上下内边距。
                        let padding = row.bottom() - item.last().unwrap().bottom();
                        assert!(padding > px(0.) && padding < window.rem_size() * 2.5,
                            "{theme} {mode:?} shown={shown} padding={padding:?}");
                        row.size.height
                    };
                    let click_toggle = |window: &mut Window, cx: &mut App| {
                        state.scroll_to(ListOffset::default());
                        draw(window, cx);
                        let check_groups = |keys: &[&str], window: &Window| {
                            DETAIL_TEST_BOUNDS.with_borrow(|bounds| {
                                for key in keys {
                                    let items = bounds.get(*key).unwrap_or_else(|| panic!("缺少实绘分组 {key}"));
                                    assert!(!items.is_empty());
                                    for item in items {
                                        assert!(item.left() >= px(0.) && item.right() <= window.viewport_size().width,
                                            "{theme} {mode:?} {key} 水平越界: {item:?}");
                                    }
                                }
                                let summary = &bounds["header-summary"];
                                assert_eq!(summary.len(), 6, "账号及五项指标均应保留");
                                assert!(summary.iter().all(|b| bounds["header-actions"][0].top() >= b.bottom()),
                                    "常用操作应与统计分组分行");
                                if width > 1000. {
                                    let scope_shares_row = bounds["header-scope"].iter().any(|a|
                                        bounds["header-danmaku"].iter().any(|b| a.top() < b.bottom() && b.top() < a.bottom()));
                                    assert!(scope_shares_row, "{theme} 宽屏下手动任务范围与任务弹幕应同排");
                                    let auto = &bounds["header-auto"];
                                    assert_eq!(auto.len(), 4, "自动设置标签、自动点赞、同步明细与自动弹幕设置组均应保留");
                                    assert!(auto[0].top() < auto[1].bottom() && auto[1].top() < auto[0].bottom(),
                                        "{theme} 宽屏下自动任务设置标签与开关应同排");
                                }
                            });
                        };
                        check_groups(&["header-summary", "header-actions", "header-scope", "header-danmaku", "header-auto"], window);
                        let target = DETAIL_TEST_BOUNDS.with_borrow(|bounds| bounds["toggle"][0]);
                        let position = target.origin + point(px(8.), target.size.height / 2.);
                        assert!(position.x >= px(0.) && position.y >= px(0.)
                            && position.x < window.viewport_size().width && position.y < window.viewport_size().height,
                            "顶部开关超出窗口客户区：{target:?} / {:?}", window.viewport_size());
                        for event in [
                            PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
                            PlatformInput::MouseDown(MouseDownEvent { position, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                            PlatformInput::MouseUp(MouseUpEvent { position, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                        ] {
                            window.dispatch_event(event, cx);
                            draw(window, cx);
                        }
                    };
                    let shown_height = handle.update(cx, |_, window, cx| {
                        let measured = measure(window, cx, true);
                        click_toggle(window, cx);
                        measured
                    }).unwrap();
                    handle.update(cx, |_, window, cx| {
                        assert!(!app.read(cx).ui_preferences.medal_filters.show_task_details,
                            "真实点击未发布偏好事件");
                        let hidden_height = measure(window, cx, false);
                        assert!(hidden_height < shown_height, "隐藏后行高未收紧");
                        app.update(cx, |ui, cx| {
                            ui.navigate(Page::Settings, window, cx);
                            ui.navigate(Page::Medals, window, cx);
                        });
                        assert_eq!(measure(window, cx, false), hidden_height);
                        eprintln!("medal details {theme} {mode:?} {width}x{height} font{font}: shown={shown_height:?}, hidden={hidden_height:?}; click/event/navigation passed");
                        click_toggle(window, cx);
                    }).unwrap();
                    handle.update(cx, |_, window, cx| {
                        assert!(app.read(cx).ui_preferences.medal_filters.show_task_details);
                        assert_eq!(measure(window, cx, true), shown_height);
                        state.scroll_to(ListOffset { item_ix: state.item_count() - 1, offset_in_item: px(0.) });
                        draw(window, cx);
                        assert!(state.bounds_for_item(state.item_count() - 1).is_some(), "页尾不可滚达");
                    }).unwrap();
                    result.set(result.get() + 1);
                }
            }
            handle.update(cx, |_, window, _| window.remove_window()).unwrap();
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert_eq!(samples.get(), 6);
}

#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
// 使用隐藏 GPUI 窗口实际绘制，滚动性能取构建条目数而非墙钟耗时，避免机器负载影响断言。
fn hidden_viewport_builds_only_visible_items() {
    let result = Rc::new(RefCell::new(Vec::new()));
    let samples = result.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            show: false,
            focus: false,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)), size(px(1510.), px(1200.)),
            ))),
            ..Default::default()
        };
        let open = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| {
            let (mut config, shared, _) = preview::sample();
            config.ui_font_size = 14;
            config.history_display_limit = 1000;
            {
                let mut view = shared.lock().unwrap();
                let sample = view.records.iter().find(|row| row.kind == "red").unwrap().clone();
                view.records = (1..=1000).map(|id| crate::ledger::Record { id, ..sample.clone() }).collect();
                view.record_total = 1000;
            }
            let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
            // 测试窗口有意隐藏。移除原生可见性探测，避免主窗口进入挂起状态而只绘制空树。
            ui.native = None;
            ui
        }));
        cx.spawn(async move |cx| {
            let opened = open.await;
            // Windows 隐藏窗口首次布局时可能还没有有效客户区，等待尺寸变更后再测量弹窗。
            if let Ok((handle, app)) = &opened {
                handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.)))).unwrap();
                cx.background_executor().timer(Duration::from_millis(50)).await;
                for mode in [ViewMode::Cards, ViewMode::List] {
                    handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        check_record_dialog(app, mode, window, cx);
                    }).unwrap();
                    // 等待弹窗退出动画结束，避免下一次点击被遮罩拦截。
                    cx.background_executor().timer(Duration::from_millis(300)).await;
                }
            }
            cx.update(|cx| {
                if let Ok((handle, app)) = opened {
                    let _ = handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        check_page_feedback(&app, window, cx);
                        check_dashboard_and_drafts(&app, window, cx);
                        check_room_batch_selection(&app, window, cx);
                        super::presets::check_display_presets(&app, window, cx);
                        TEST_WIDTH.set(Some(px(1280.)));
                        for wall in [false, true] {
                            for mode in [ViewMode::List, ViewMode::Cards] {
                                let state = app.update(cx, |ui, cx| {
                                    ui.navigate(if wall { Page::Medals } else { Page::History }, window, cx);
                                    if wall {
                                        ui.medal_panel.update(cx, |panel, cx| panel.render_fixture(mode, false, cx))
                                    } else {
                                        ui.set_record_view_mode(mode, cx);
                                        ui.record_scroll.state.clone()
                                    }
                                });
                                let draw = |window: &mut Window, cx: &mut App| {
                                    BUILT_ITEMS.set(0);
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                    BUILT_ITEMS.get()
                                };
                                TEST_HEIGHT.set(None);
                                draw(window, cx);
                                let top = ListOffset { item_ix: if mode == ViewMode::List && wall { 201 } else { 51 }, offset_in_item: px(0.) };
                                state.scroll_to(top);
                                draw(window, cx);
                                let count: usize = if wall { 500 } else { 1000 };
                                let columns = count.div_ceil(state.item_count() - if wall { 2 } else { 0 });
                                let Some(row) = state.bounds_for_item(top.item_ix) else { continue };
                                // 用真实行高限定视口，让列表和卡片都容纳 20 个条目。
                                let height = row.size.height * (20 / columns) as f32 - px(5.);
                                TEST_HEIGHT.set(Some(height));
                                state.scroll_to(top);
                                let scrolling = draw(window, cx);
                                app.update(cx, |ui, cx| {
                                    if wall {
                                        ui.medal_panel.update(cx, |panel, cx| panel.render_fixture(mode, true, cx));
                                    } else {
                                        ui.remember_record_position();
                                        ui.panels = ui.record_snapshot.as_ref().unwrap().panels(
                                            crate::model::now() + 1, 1000, RecordPage::History,
                                        ).0;
                                        cx.notify();
                                    }
                                });
                                let redraw = draw(window, cx);
                                if wall {
                                    // 选中并开启多条件高亮后，列表和卡片行都不应被撑高。
                                    assert_eq!(state.bounds_for_item(top.item_ix).unwrap().size.height, row.size.height);
                                }
                                let viewport = state.viewport_bounds();
                                let visible = (top.item_ix..state.item_count())
                                    .map_while(|i| state.bounds_for_item(i))
                                    .take_while(|b| b.top() < viewport.bottom())
                                    .count() * columns;
                                eprintln!("wall={wall} {mode:?} columns={columns} visible={visible} scroll={scrolling} redraw={redraw}");
                                samples.borrow_mut().push((mode, columns, visible, scrolling, redraw));
                            }
                        }
                        TEST_HEIGHT.set(None);
                        TEST_WIDTH.set(None);
                        super::record_detail::check_winner_scroll(window, cx);
                        check_notice_navigation(&app, window, cx);
                        window.remove_window();
                    });
                } else if let Err(error) = opened {
                    eprintln!("{error:#}");
                }
                cx.quit();
            });
        }).detach();
    });
    let samples = result.borrow();
    assert_eq!(samples.len(), 4);
    for &(mode, columns, visible, scroll, redraw) in samples.iter() {
        assert_eq!(columns, if mode == ViewMode::List { 1 } else { 4 });
        assert_eq!(visible, 20);
        // 允许在视口外预先构建少量条目。滚动和数据更新都要检查，以防其中一条路径退化成全量绘制。
        assert!((20..=40).contains(&scroll) && (20..=40).contains(&redraw));
    }
}

#[test]
#[ignore = "需要 Windows 图形环境，使用独立数据目录单独运行 --ignored --nocapture"]
// 临时切换 LOCALAPPDATA 后建立真实 SQLite 备份，验证读取任务结束前阻止恢复及恢复后重载。
fn hidden_restore_wizard_reloads_selected_backup() {
    use std::{env, fs};

    let previous_appdata = env::var_os("LOCALAPPDATA");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("bili-restore-ui-{}-{stamp}", std::process::id()));
    let appdata = root.join("appdata");
    fs::create_dir_all(&appdata).unwrap();
    env::set_var("LOCALAPPDATA", &appdata);
    let data_dir = crate::store::dir();
    let (mut config, shared, _) = preview::sample();
    config.auto_start_monitor = false;
    config.notifications_enabled = false;
    let selected: Vec<_> = shared
        .lock()
        .unwrap()
        .records
        .iter()
        .take(3)
        .cloned()
        .collect();
    assert_eq!(selected.len(), 3);
    let retained_ids: Vec<_> = selected.iter().map(|row| row.id).collect();
    let extra_id = 9_999_999u64;
    let mut db = crate::database::open(&data_dir).unwrap();
    crate::database::save(&mut db, &selected).unwrap();
    drop(db);
    let backup = crate::database::backup(&data_dir).unwrap();
    let backup_name = backup.file_name().unwrap().to_string_lossy().into_owned();
    let mut extra = selected[0].clone();
    extra.id = extra_id;
    extra.status = "win".into();
    let mut db = crate::database::open(&data_dir).unwrap();
    crate::database::save(&mut db, &[extra]).unwrap();
    drop(db);
    let backup = crate::database::backups::restore_preview(&data_dir, &backup_name).unwrap();
    assert_eq!(backup.records, 3);

    let report = Rc::new(RefCell::new(None::<String>));
    let outcome = report.clone();
    let restore_completed = Rc::new(Cell::new(false));
    let completion = restore_completed.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                show: false,
                focus: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(960.), px(640.)),
                ))),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let mut ui = LotteryApp::new(config, shared, None, false, None, window, cx);
                    ui.native = None;
                    ui
                })
            });
            cx.spawn(async move |cx| {
                let checked = match open.await {
                    Err(error) => Err(anyhow::anyhow!("创建隐藏窗口失败：{error:#}")),
                    Ok((handle, app)) => {
                        let result: anyhow::Result<()> = async {
                            handle
                                .update(cx, |_, window, _| {
                                    window.resize(size(px(960.), px(640.)));
                                })
                                .map_err(|_| anyhow::anyhow!("隐藏窗口已关闭"))?;
                            cx.background_executor()
                                .timer(Duration::from_millis(60))
                                .await;
                            cx.update(|cx| {
                                let _ =
                                    handle.update(cx, |_, window, cx| window.bounds_changed(cx));
                            });
                            let mut loaded = false;
                            for _ in 0..600 {
                                loaded = cx.update(|cx| {
                                    let ui = app.read(cx);
                                    ui.recovered.is_some() && !ui.restore.pending()
                                });
                                if loaded {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(25))
                                    .await;
                            }
                            anyhow::ensure!(loaded, "初始参与记录未载入");
                            let initial_rows = cx
                                .update(|cx| app.read(cx).recovered.as_ref().unwrap().rows.clone());
                            anyhow::ensure!(
                                initial_rows.iter().any(|row| row.id == extra_id)
                                    && initial_rows.len() == 4,
                                "未载入备份后的当前记录"
                            );
                            cx.update(|cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    app.update(cx, |ui, cx| {
                                        ui.navigate(Page::Account, window, cx);
                                        ui.select_account_tab(
                                            super::AccountTab::Restore,
                                            window,
                                            cx,
                                        );
                                    });
                                });
                            });
                            let mut listed = false;
                            for _ in 0..600 {
                                listed = cx.update(|cx| {
                                    let ui = app.read(cx);
                                    !ui.restore_list_busy
                                        && ui.restore_backups.len() == 1
                                        && ui.restore_backups[0].id == backup_name
                                });
                                if listed {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(25))
                                    .await;
                            }
                            anyhow::ensure!(listed, "恢复向导未列出唯一有效备份");
                            cx.update(|cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    app.update(cx, |_ui, cx| {
                                        feature_host::preview_restore(
                                            _ui,
                                            backup_name.clone(),
                                            window,
                                            cx,
                                            feature_host::BackupsHost::new(cx.weak_entity()),
                                        );
                                    });
                                });
                            });
                            let mut previewed = false;
                            for _ in 0..600 {
                                previewed = cx.update(|cx| {
                                    let ui = app.read(cx);
                                    let dialog = ui.restore_dialog.borrow();
                                    dialog.preview.is_some() && !dialog.previewing && !dialog.done
                                });
                                if previewed {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(25))
                                    .await;
                            }
                            anyhow::ensure!(previewed, "恢复预览未完成");
                            cx.update(|cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    let read = app.update(cx, |ui, cx| {
                                        ui.footer = Default::default();
                                        // 真实租约模拟后台读取存活；切页清 busy 后仍须等待连接任务归还租约。
                                        let read = ui
                                            .begin_data_read(cx, false)
                                            .expect("恢复确认前应允许读库");
                                        ui.clear_history();
                                        assert!(!ui.history_busy && ui.data_reads.active() == 1);
                                        feature_host::confirm_restore(ui, cx);
                                        assert!(
                                            ui.restore_busy && ui.restore_dialog.borrow().waiting
                                        );
                                        ui.confirm_exit(window, cx);
                                        assert!(!ui.exiting && ui.restore_busy);
                                        feature_host::tick_restore(ui, window, cx);
                                        assert!(
                                            !ui.restore_dialog.borrow().applying,
                                            "仍在读取时不应替换数据库"
                                        );
                                        assert!(ui.begin_data_read(cx, false).is_none());
                                        assert_eq!(ui.data_reads.active(), 1);
                                        read
                                    });
                                    super::claims::check_restore_rejects_reads(
                                        &app.downgrade(),
                                        window,
                                        cx,
                                    );
                                    super::trends::check_restore_rejects_reads(
                                        &app.downgrade(),
                                        window,
                                        cx,
                                    );
                                    app.update(cx, |ui, cx| {
                                        assert_eq!(
                                            ui.data_reads.active(),
                                            1,
                                            "弹窗重试不得派发新的读任务"
                                        );
                                        drop(read);
                                        feature_host::tick_restore(ui, window, cx);
                                        assert!(ui.restore_dialog.borrow().applying);
                                    });
                                });
                            });
                            let mut finished = false;
                            for _ in 0..800 {
                                let state = cx.update(|cx| {
                                    let ui = app.read(cx);
                                    let dialog = ui.restore_dialog.borrow();
                                    (dialog.done, ui.restore_busy, dialog.error.clone())
                                });
                                anyhow::ensure!(
                                    state.2.is_none(),
                                    "恢复向导提示：{}",
                                    state.2.unwrap_or_default()
                                );
                                if state.0 && !state.1 {
                                    finished = true;
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(25))
                                    .await;
                            }
                            anyhow::ensure!(finished, "恢复或重新载入未完成");
                            let (rows, shared_ids, running, paused) = cx.update(|cx| {
                                let ui = app.read(cx);
                                let rows: Vec<_> = ui
                                    .recovered
                                    .as_ref()
                                    .unwrap()
                                    .rows
                                    .iter()
                                    .map(|row| (row.id, row.status.clone()))
                                    .collect();
                                let shared: Vec<_> = ui
                                    .shared
                                    .lock()
                                    .unwrap()
                                    .records
                                    .iter()
                                    .map(|row| (row.id, row.status.clone()))
                                    .collect();
                                (rows, shared, ui.runner.is_some(), ui.restore.pending())
                            });
                            anyhow::ensure!(
                                rows.len() == 3 && !rows.iter().any(|(id, _)| *id == extra_id),
                                "未重新载入所选备份：{rows:?}"
                            );
                            anyhow::ensure!(
                                retained_ids
                                    .iter()
                                    .all(|id| rows.iter().any(|(row, _)| row == id)),
                                "恢复缺少备份中的记录：{rows:?}"
                            );
                            anyhow::ensure!(shared_ids == rows, "界面快照仍包含恢复前记录");
                            anyhow::ensure!(!running && !paused, "恢复后应保持暂停并完成重载");
                            cx.update(|cx| {
                                let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                            });
                            Ok(())
                        }
                        .await;
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                        result
                    }
                };
                match checked {
                    Ok(()) => completion.set(true),
                    Err(error) => *outcome.borrow_mut() = Some(format!("{error:#}")),
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    if let Some(previous) = previous_appdata {
        env::set_var("LOCALAPPDATA", previous);
    } else {
        env::remove_var("LOCALAPPDATA");
    }
    let _ = fs::remove_dir_all(&root);
    let message = report.borrow_mut().take();
    assert!(message.is_none(), "{}", message.unwrap_or_default());
    assert!(
        restore_completed.get(),
        "恢复向导异步验证未全部完成，事件循环提前退出"
    );
}

fn webdav_draw(window: &mut Window, cx: &mut App) {
    window.refresh();
    window.draw(cx).clear(cx);
}

fn click_at(position: gpui_kit::Point<Pixels>, window: &mut Window, cx: &mut App) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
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
        window.refresh();
        window.draw(cx).clear(cx);
    }
}

fn webdav_target(
    app: &Entity<LotteryApp>,
    group: usize,
    index: usize,
    window: &mut Window,
    cx: &mut App,
) -> Bounds<Pixels> {
    let bounds = || match group {
        0 => WEBDAV_BOUNDS.take(),
        1 => WEBDAV_ACTIONS.take(),
        _ => WEBDAV_SWITCH.take(),
    };
    webdav_draw(window, cx);
    let target = bounds()[index];
    let scroll = app.read(cx).account_scroll.clone();
    let viewport = scroll.bounds();
    let offset = scroll.offset();
    // 顶部提示卡片会真实遮挡鼠标；像用户一样将控件滚到视口中部再操作。
    let desired_top = viewport.center().y - target.size.height / 2.;
    scroll.set_offset(point(offset.x, offset.y - (target.top() - desired_top)));
    // 输入控件会在 prepaint 中提交光标可见性滚动，先让滚动/裁剪几何稳定再采样。
    for _ in 0..3 {
        webdav_draw(window, cx);
    }
    let target = bounds()[index];
    eprintln!("WebDAV target group={group} index={index} bounds={target:?} scroll={:?} viewport={viewport:?} window={:?} scale={} footer_present={}", scroll.offset(), window.viewport_size(), window.scale_factor(), app.read(cx).footer.current.is_some());
    assert!(
        target.left() >= px(0.)
            && target.right() <= window.viewport_size().width
            && target.top() >= px(0.)
            && target.bottom() <= window.viewport_size().height,
        "WebDAV 测试绘制边界必须位于真实窗口客户区：{target:?} / {:?}",
        window.viewport_size()
    );
    assert!(target.size.height > px(0.) && target.size.width > px(0.));
    assert!(
        target.top() >= viewport.top() && target.bottom() <= viewport.bottom(),
        "WebDAV 控件不可滚动到视口：{target:?} / {viewport:?}"
    );
    assert!(target.left() >= viewport.left() && target.right() <= viewport.right());
    target
}

#[test]
#[ignore = "需要 Windows 图形环境；独立临时数据与回环 HTTP，单独运行 --ignored --nocapture"]
fn hidden_webdav_controls_draw_input_save_test_and_upload() {
    use gpui_kit::{KeyDownEvent, Keystroke, PlatformInput, ScrollDelta, ScrollEvent};
    use std::env;
    let previous = env::var_os("LOCALAPPDATA");
    let sandbox = crate::webdav::tests::Sandbox::new();
    env::set_var("LOCALAPPDATA", &sandbox.0);
    let data = crate::store::dir();
    drop(crate::database::open(&data).unwrap());
    let outcome = Rc::new(RefCell::new(None::<String>));
    let report = outcome.clone();
    let completed = Rc::new(Cell::new(0usize));
    let completed_themes = completed.clone();
    let finished = Rc::new(Cell::new(false));
    let task_finished = finished.clone();
    WEBDAV_MINIMUM_VIEWPORT.set(true);
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.spawn(async move |cx| {
            // 复用应用唯一窗口，实际走主题切换；全部验证完成后才关闭最后窗口。
            let mut theme_windows: Vec<gpui_kit::AnyWindowHandle> = Vec::new();
            let result: anyhow::Result<()> = async {
                    let options = WindowOptions { show: false, focus: false,
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(960.), px(640.))))), ..Default::default() };
                    let open = cx.update(|cx| gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
                        let (mut config, shared, _) = preview::sample();
                        config.ui_font_size = 18;
                        config.theme_mode = "light".into();
                        config.auto_start_monitor = false;
                        let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                        ui.native = None;
                        ui.preview = false;
                        ui
                    })));
                    let (handle, app) = open.await?;
                    theme_windows.push(handle);
                    handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))?;
                    cx.background_executor().timer(Duration::from_millis(60)).await;
                for mode in ["light", "dark"] {
                    let xml = "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/%E7%9B%AE%E5%BD%95%20%E7%A9%BA%E6%A0%BC/%25/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
                    let (connection, requests, worker) = crate::webdav::tests::fixture(207, xml, Duration::ZERO);
                    handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        app.update(cx, |ui, cx| {
                            ui.config.theme_mode = mode.into();
                            // 每个主题重新建立未保存草稿，沿用同一实际窗口与交互路径。
                            ui.webdav = super::webdav::WebDav::new(true, window, cx, &mut ui._subscriptions);
                            super::Theme::change(super::theme_mode(&ui.config, window.appearance()), Some(window), cx);
                            super::apply_theme(&ui.config, cx);
                            ui.navigate(Page::Account, window, cx);
                            ui.webdav.directory.update(cx, |s, cx| s.set_value(connection.directory.clone(), window, cx));
                            ui.webdav.username.update(cx, |s, cx| s.set_value(connection.username.clone(), window, cx));
                            ui.webdav.password.update(cx, |s, cx| s.set_value(connection.password.clone(), window, cx));
                        });
                        use super::AccountTab::*;
                        for (index, tab) in [Login, Config, Backup, WebDav, Sync, Restore, Json, WebDav].into_iter().enumerate() {
                            webdav_draw(window, cx);
                            let tabs = ACCOUNT_TABS.take();
                            assert_eq!(tabs.len(), 7);
                            let button = tabs[if index == 7 { 3 } else { index }];
                            assert!(button.bottom() <= app.read(cx).account_scroll.bounds().top());
                            click_at(button.center(), window, cx);
                            assert_eq!(app.read(cx).account_tab, tab);
                            assert_eq!(app.read(cx).account_scroll.offset().y, px(0.));
                        }
                        assert_eq!(app.read(cx).webdav.directory.read(cx).value().to_string(), connection.directory);
                        let field = webdav_target(&app, 0, 7, window, cx);
                        click_at(field.center(), window, cx);
                        eprintln!("WebDAV password after click: scroll={:?} focused={} presentation_disabled={}", app.read(cx).account_scroll.offset(), app.read(cx).webdav.password.read(cx).presentation().focus_handle().is_focused(window), app.read(cx).webdav.password.read(cx).presentation().is_disabled());
                        assert!(app.read(cx).webdav.password.read(cx).presentation().is_masked());
                        assert!(app.read(cx).webdav.password.read(cx).presentation().focus_handle().is_focused(window), "真实点击应聚焦密码输入框");
                        let before = app.read(cx).webdav.password.read(cx).value().len();
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke::parse("end").unwrap(), is_held: false, prefer_character_input: false,
                        }), cx);
                        webdav_draw(window, cx);
                        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke::parse("backspace").unwrap(), is_held: false, prefer_character_input: false,
                        }), cx);
                        webdav_draw(window, cx);
                        assert_eq!(app.read(cx).webdav.password.read(cx).value().len(), before - 1, "密码输入框应接受真实键盘删除输入");
                        app.update(cx, |ui, cx| ui.webdav.password.update(cx, |s, cx| s.set_value(connection.password.clone(), window, cx)));
                        let toggle = webdav_target(&app, 2, 1, window, cx);
                        assert!(!app.read(cx).data_directory_gate(cx).backup_controls_blocked() && !app.read(cx).preview && !app.read(cx).exiting);
                        eprintln!("WebDAV {mode} 首次开关点击前：bounds={toggle:?} draft={} saved={}", app.read(cx).webdav.automatic_draft, app.read(cx).webdav.saved.is_some());
                        click_at(toggle.center(), window, cx);
                        assert!(app.read(cx).webdav.automatic_draft, "WebDAV 开关真实点击必须更新草稿，bounds={toggle:?}");
                        assert!(app.read(cx).webdav.saved.is_none(), "WebDAV 开关草稿不得自动保存");
                        // 再次点击关闭，避免测试连接阶段启动每日任务；开关只有保存后生效。
                        let toggle = webdav_target(&app, 2, 1, window, cx);
                        click_at(toggle.center(), window, cx);
                        assert!(!app.read(cx).webdav.automatic_draft);
                        let save = webdav_target(&app, 1, 0, window, cx);
                        click_at(save.center(), window, cx);
                        assert!(!app.read(cx).webdav.dirty(cx));
                        assert_eq!(crate::webdav::load(&crate::store::dir()).unwrap().unwrap().config, connection);
                        let test = webdav_target(&app, 1, 1, window, cx);
                        click_at(test.center(), window, cx);
                        assert!(app.read(cx).webdav.busy);
                        assert!(app.read(cx).data_directory_gate(cx).blocks_exit());
                        assert!(app.read(cx).data_directory_gate(cx).blocks_restore());
                    })?;
                    for _ in 0..400 {
                        if cx.update(|cx| !app.read(cx).webdav.busy) { break; }
                        cx.background_executor().timer(Duration::from_millis(25)).await;
                    }
                    handle.update(cx, |_, _, cx| {
                        let ui = app.read(cx);
                        assert!(!ui.webdav.busy && !ui.webdav.failed, "{}", ui.webdav.message);
                        assert!(ui.webdav.message.contains("写权限须通过上传确认"));
                    })?;
                    requests.recv_timeout(Duration::from_secs(5))?;
                    worker.join().unwrap();
                    let upload_fixture=crate::webdav_sync::tests::Fixture::new();
                    let upload=upload_fixture.config.clone();
                    handle.update(cx, |_, window, cx| {
                        app.update(cx, |ui, cx| {
                            ui.webdav.directory.update(cx, |s, cx| s.set_value(upload.directory.clone(), window, cx));
                            ui.webdav.username.update(cx, |s, cx| s.set_value(upload.username.clone(), window, cx));
                            ui.webdav.password.update(cx, |s, cx| s.set_value(upload.password.clone(), window, cx));
                        });
                        let save = webdav_target(&app, 1, 0, window, cx);
                        click_at(save.center(), window, cx);
                        let backup = webdav_target(&app, 1, 2, window, cx);
                        click_at(backup.center(), window, cx);
                        assert!(app.read(cx).webdav.busy);
                    })?;
                    let upload_deadline = Instant::now() + Duration::from_secs(130);
                    while Instant::now() < upload_deadline {
                        if cx.update(|cx| !app.read(cx).webdav.busy) { break; }
                        cx.background_executor().timer(Duration::from_millis(25)).await;
                    }
                    handle.update(cx, |_, window, cx| {
                        let ui = app.read(cx);
                        assert!(!ui.webdav.busy, "手动 WebDAV 上传等待超时；failed={}, message={}", ui.webdav.failed, ui.webdav.message);
                        assert!(!ui.webdav.failed, "手动 WebDAV 上传失败：{}", ui.webdav.message);
                        assert!(app.read(cx).webdav.message.contains("上传成功"));
                    })?;
                    assert!(upload_fixture.assert_backup_objects()>0,"必须实际上传压缩组件并条件发布可恢复清单");
                    handle.update(cx, |_, window, cx| {
                        let scroll = app.read(cx).account_scroll.clone();
                        scroll.set_offset(point(px(0.), px(0.)));
                        webdav_draw(window, cx);
                        let viewport = scroll.bounds();
                        window.dispatch_event(PlatformInput::Scroll(ScrollEvent { position: viewport.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-180.))), ..Default::default() }), cx);
                        webdav_draw(window, cx);
                        assert!(scroll.offset().y < px(0.), "账号数据页滚轮必须实际滚动");
                    })?;
                    let today = crate::model::local_time()[..10].parse::<jiff::civil::Date>()?;
                    crate::database::backups::daily(&crate::store::dir(), today)?;
                    let automatic_fixture=crate::webdav_sync::tests::Fixture::new();
                    let automatic=automatic_fixture.config.clone();
                    handle.update(cx, |_, window, cx| {
                        app.update(cx, |ui, cx| {
                            ui.daily_backup = super::DailyBackup::Working;
                            ui.webdav.directory.update(cx, |s, cx| s.set_value(automatic.directory.clone(), window, cx));
                            ui.webdav.username.update(cx, |s, cx| s.set_value(automatic.username.clone(), window, cx));
                            ui.webdav.password.update(cx, |s, cx| s.set_value(automatic.password.clone(), window, cx));
                        });
                        let toggle = webdav_target(&app, 2, 1, window, cx);
                        click_at(toggle.center(), window, cx);
                        assert!(app.read(cx).webdav.automatic_draft);
                        let save = webdav_target(&app, 1, 0, window, cx);
                        click_at(save.center(), window, cx);
                        app.update(cx, |ui, cx| {
                            assert!(ui.webdav.saved.as_ref().unwrap().config.automatic);
                            assert!(!ui.ui_preferences.daily_backup);
                            ui.daily_backup = super::DailyBackup::Failed { retry_at: Instant::now() + Duration::from_secs(300) };
                            ui.check_webdav_daily(Instant::now(), cx);
                            assert!(!ui.webdav.busy, "本地daily失败时不能尝试上传");
                        });
                        webdav_draw(window, cx);
                        app.update(cx, |ui, cx| {
                            ui.daily_backup = super::DailyBackup::Done { day: today, created: false, check_at: Instant::now() + Duration::from_secs(60) };
                            ui.check_webdav_daily(Instant::now(), cx);
                            assert!(ui.webdav.busy, "本地daily成功应启动独立自动上传");
                            ui.check_webdav_daily(Instant::now(), cx);
                            assert!(ui.webdav.busy);
                        });
                    })?;
                    let upload_deadline = Instant::now() + Duration::from_secs(130);
                    while Instant::now() < upload_deadline {
                        if cx.update(|cx| !app.read(cx).webdav.busy) { break; }
                        cx.background_executor().timer(Duration::from_millis(25)).await;
                    }
                    handle.update(cx, |_, window, cx| {
                        app.update(cx, |ui, cx| {
                            assert!(!ui.webdav.busy, "每日 WebDAV 上传等待超时；failed={}, message={}", ui.webdav.failed, ui.webdav.message);
                            assert!(!ui.webdav.failed, "每日 WebDAV 上传失败：{}", ui.webdav.message);
                            let stored = crate::webdav::load(&crate::store::dir()).unwrap().unwrap();
                             assert_eq!(stored.last_success.as_deref(), Some(today.to_string().as_str()));
                             assert!(stored.options_hash.is_some(),"每日成功记录须绑定已保存选项");
                            ui.webdav.saved = Some(stored); // 重新载入模拟同日重启，不能再次发请求。
                            ui.check_webdav_daily(Instant::now() + Duration::from_secs(600), cx);
                            assert!(!ui.webdav.busy);
                            let path = crate::store::dir().join("webdav.dpapi");
                            let original = std::fs::read(&path).unwrap();
                            std::fs::write(&path, b"broken-dpapi").unwrap();
                            ui.webdav = super::webdav::WebDav::new(false, window, cx, &mut ui._subscriptions);
                            assert!(ui.webdav.load_error.is_some());
                            ui.save_webdav(cx);
                            assert_eq!(std::fs::read(&path).unwrap(), b"broken-dpapi", "配置读取失败不得被空草稿覆盖");
                            std::fs::write(&path, original).unwrap();
                        });
                        webdav_draw(window, cx);
                        eprintln!("WebDAV {mode} 960x640 font18: 输入遮罩/键盘、开关、保存、连接、手动与自动上传、成功日持久化、门禁、滚轮、本地失败与配置损坏保留通过");
                    })?;
                    assert!(automatic_fixture.assert_backup_objects()>0,"自动上传必须发布保存选项对应的新格式包");
                    completed_themes.set(completed_themes.get() + 1);
                }
                Ok(())
            }.await;
            if let Err(error) = result { *report.borrow_mut() = Some(format!("{error:#}")); }
            task_finished.set(true);
            for handle in theme_windows {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            cx.update(|cx| cx.quit());
        }).detach();
    });
    WEBDAV_MINIMUM_VIEWPORT.set(false);
    if let Some(previous) = previous {
        env::set_var("LOCALAPPDATA", previous);
    } else {
        env::remove_var("LOCALAPPDATA");
    }
    let error = outcome.borrow_mut().take();
    assert!(
        finished.get(),
        "WebDAV GUI 异步测试未返回结果，事件循环提前退出"
    );
    assert!(error.is_none(), "{}", error.unwrap_or_default());
    assert_eq!(completed.get(), 2, "WebDAV GUI 浅深主题必须均完成全部验证");
}

#[test]
#[ignore = "需要 Windows 图形环境，使用隔离数据目录单独运行 --ignored --nocapture"]
fn hidden_storage_capacity_units_scroll_and_close_button() {
    use gpui_kit::{
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta,
        ScrollEvent,
    };
    use std::{env, fs};

    let previous_appdata = env::var_os("LOCALAPPDATA");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("bili-storage-ui-{}-{stamp}", std::process::id()));
    let appdata = root.join("appdata");
    fs::create_dir_all(&appdata).unwrap();
    env::set_var("LOCALAPPDATA", &appdata);
    let data_dir = crate::store::dir();
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(data_dir.join("data.db"), vec![0; 1_500_000]).unwrap();
    fs::write(data_dir.join("logs.db"), vec![0; 1_500]).unwrap();

    let outcome = Rc::new(RefCell::new(None::<String>));
    let report = outcome.clone();
    let finished = Rc::new(Cell::new(false));
    let task_finished = finished.clone();
    super::storage::tests::CLOSE_BOUNDS.set(None);
    crate::ui_scroll::DIALOG_SCROLL.set(None);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                show: false,
                focus: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(960.), px(640.)),
                ))),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    let (mut config, shared, _) = preview::sample();
                    config.auto_start_monitor = false;
                    config.notifications_enabled = false;
                    config.ui_font_size = 18;
                    let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                    ui.native = None;
                    ui
                })
            });
            cx.spawn(async move |cx| {
                let mut handle = None;
                let checked: anyhow::Result<()> = async {
                    let (window_handle, app) = open.await?;
                    handle = Some(window_handle);
                    window_handle.update(cx, |_, window, _| {
                        window.resize(size(px(960.), px(640.)));
                    })?;
                    cx.background_executor().timer(Duration::from_millis(60)).await;
                    window_handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        app.update(cx, |ui, cx| {
                            ui.preview = false;
                            ui.show_storage(window, cx);
                        });
                        assert!(window.has_active_dialog(cx), "打开存储面板后应有活动弹窗");
                    })?;

                    let mut rendered = false;
                    for attempt in 0..200 {
                        rendered = window_handle.update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear(cx);
                            let raw = window.debug_a11y_tree_json();
                            let (has_capacity, values) = raw.as_deref()
                                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                                .and_then(|tree| tree["nodes"].as_object().map(|nodes| {
                                    let values = nodes.values().filter_map(|node| {
                                        node["aria"]["value"].as_str().map(str::to_owned)
                                    }).collect::<Vec<_>>();
                                    let has_capacity = values.iter().any(|value| value.contains("MB"))
                                        && values.iter().any(|value| value.contains("KB"));
                                    (has_capacity, values)
                                }))
                                .unwrap_or((false, Vec::new()));
                            if attempt == 199 && !has_capacity {
                                eprintln!("storage a11y sampling failed: values={values:?}, raw_present={}", raw.is_some());
                            }
                            let close_present = super::storage::tests::CLOSE_BOUNDS.get().is_some();
                            if attempt == 199 && !close_present {
                                eprintln!("storage close bounds sampling failed");
                            }
                            close_present && has_capacity
                        })?;
                        if rendered {
                            break;
                        }
                        cx.background_executor().timer(Duration::from_millis(25)).await;
                    }
                    anyhow::ensure!(rendered, "存储容量文本或关闭按钮没有实际绘制");

                    window_handle.update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear(cx);
                        let raw = window.debug_a11y_tree_json()
                            .expect("存储弹窗绘制后应有无障碍树");
                        let tree: serde_json::Value = serde_json::from_str(&raw)
                            .expect("存储弹窗无障碍树应为有效 JSON");
                        let values: Vec<&str> = tree["nodes"].as_object().into_iter()
                            .flat_map(|nodes| nodes.values())
                            .filter_map(|node| node["aria"]["value"].as_str())
                            .collect();
                        assert!(values.iter().any(|value| value.contains("MB")),
                            "实绘容量无障碍文本必须包含 MB：{values:?}");
                        assert!(values.iter().any(|value| value.contains("KB")),
                            "实绘容量无障碍文本必须包含 KB：{values:?}");

                        let scroll = crate::ui_scroll::DIALOG_SCROLL
                            .take()
                            .expect("存储弹窗应复用 DIALOG_SCROLL");
                        let viewport = scroll.bounds();
                        anyhow::ensure!(viewport.size.height > px(0.)
                            && viewport.bottom() <= window.viewport_size().height
                            && scroll.max_offset().y > px(0.),
                            "存储正文应在真实弹窗视口内产生可滚动内容：{viewport:?}, max={:?}",
                            scroll.max_offset());
                        window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                            position: viewport.center(),
                            delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
                            ..Default::default()
                        }), cx);
                        for _ in 0..2 {
                            window.refresh();
                            window.draw(cx).clear(cx);
                        }
                        anyhow::ensure!(scroll.offset().y < px(0.),
                            "存储正文滚轮输入未移动 DIALOG_SCROLL");

                        let close = super::storage::tests::CLOSE_BOUNDS
                            .take()
                            .expect("storage-close 按钮应有实绘 bounds");
                        anyhow::ensure!(close.size.width > px(0.) && close.size.height > px(0.)
                            && close.left() >= px(0.) && close.top() >= px(0.)
                            && close.right() <= window.viewport_size().width
                            && close.bottom() <= window.viewport_size().height,
                            "关闭按钮应位于真实窗口视口内：{close:?}");
                        let position = close.center();
                        for event in [
                            PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
                            PlatformInput::MouseDown(MouseDownEvent {
                                position, button: MouseButton::Left, click_count: 1, ..Default::default()
                            }),
                            PlatformInput::MouseUp(MouseUpEvent {
                                position, button: MouseButton::Left, click_count: 1, ..Default::default()
                            }),
                        ] {
                            window.dispatch_event(event, cx);
                            window.refresh();
                            window.draw(cx).clear(cx);
                        }
                        assert!(!window.has_active_dialog(cx),
                            "在 storage-close 实绘 bounds 派发点击后应关闭弹窗");
                        Ok(())
                    })??;
                    Ok(())
                }
                .await;
                if let Err(error) = checked {
                    *report.borrow_mut() = Some(format!("{error:#}"));
                }
                if let Some(handle) = handle {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                task_finished.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });

    if let Some(previous) = previous_appdata {
        env::set_var("LOCALAPPDATA", previous);
    } else {
        env::remove_var("LOCALAPPDATA");
    }
    let _ = fs::remove_dir_all(&root);
    let error = outcome.borrow_mut().take();
    assert!(finished.get(), "隐藏存储 UI 测试未执行至完成哨兵");
    assert!(error.is_none(), "{}", error.unwrap_or_default());
}

// 生产 tick 路径：32 条突发系统通知在远小于 300 秒有效期内全部交给托盘通道。
// 旧实现受 10 秒全局节流与 pending 可选资源阻塞；新实现只暂缓带图提醒本身。
#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
fn notification_burst_reaches_tray_without_gating_or_resource_blocking() {
    let outcome = Rc::new(RefCell::new(None));
    let report = outcome.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let open = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        let (mut config, shared, _) = preview::sample();
                        config.notifications_enabled = true;
                        config.notify_failed = true;
                        let mut ui = LotteryApp::new(
                            config,
                            shared,
                            Some(crate::ui::tray::Tray::detached()),
                            true,
                            None,
                            window,
                            cx,
                        );
                        ui.native = None;
                        ui
                    })
                },
            );
            cx.spawn(async move |cx| {
                let opened = open.await;
                if let Ok((handle, app)) = &opened {
                    let _ =
                        handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.))));
                    // 与既有隐藏窗口用例一致：窗口操作在外层 handle 闭包，
                    // 强类型 LotteryApp 实体在里层，托盘借用逐轮取放避免与 tick 冲突。
                    let checked = handle
                        .update(cx, |_, window, cx| {
                            app.update(cx, |ui, cx| -> anyhow::Result<()> {
                                use crate::notification::{enqueue, Kind, RecordId, Target};
                                ui.preview = false;
                                ui.exiting = false;
                                // 最坏情况：可选资源槽位占满且有在途开播资料请求。
                                ui.resource_slots = crate::ui::RESOURCE_SLOTS;
                                ui.pending_live.push(Rc::new(u64::MAX));
                                {
                                    let cfg = ui.config.clone();
                                    let mut view = ui.shared.lock().unwrap();
                                    view.notifications.clear();
                                    for id in 1..=32u64 {
                                        enqueue(
                                            &mut view,
                                            &cfg,
                                            Kind::Failed(RecordId {
                                                uid: 1,
                                                room: 2,
                                                red: false,
                                                id,
                                            }),
                                            format!("参与异常{id}"),
                                            "证据",
                                        );
                                    }
                                }
                                let mut submitted: Vec<Target> = Vec::new();
                                for _ in 0..64 {
                                    ui.tick(window, cx);
                                    submitted.extend(
                                        ui.tray
                                            .as_ref()
                                            .expect("突发测试需要测试托盘")
                                            .take_requests(),
                                    );
                                    if submitted.len() >= 32 {
                                        break;
                                    }
                                }
                                anyhow::ensure!(
                                    submitted.len() == 32,
                                    "32 条突发应全部进入托盘通道，实际 {}，队列剩余 {} 条",
                                    submitted.len(),
                                    ui.shared.lock().unwrap().notifications.len()
                                );
                                let expected: Vec<Target> = (1..=32u64)
                                    .map(|id| {
                                        Kind::Failed(RecordId {
                                            uid: 1,
                                            room: 2,
                                            red: false,
                                            id,
                                        })
                                        .target()
                                    })
                                    .collect();
                                anyhow::ensure!(
                                    submitted == expected,
                                    "派发顺序与点击目标必须保持入队顺序：{submitted:?}"
                                );
                                // 队列清空后没有重复派发或滞留。
                                ui.tick(window, cx);
                                anyhow::ensure!(
                                    ui.tray.as_ref().unwrap().take_requests().is_empty(),
                                    "队列清空后不应有重复请求"
                                );
                                anyhow::ensure!(
                                    ui.shared.lock().unwrap().notifications.is_empty(),
                                    "突发后通知队列应清空"
                                );
                                Ok(())
                            })
                        })
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("突发测试窗口在检查期间已关闭")));
                    if let Err(error) = checked {
                        *report.borrow_mut() = Some(format!("{error:#}"));
                    }
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                } else if let Err(error) = &opened {
                    *report.borrow_mut() = Some(format!("创建通知突发测试窗口失败：{error:#}"));
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    let error = outcome.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
}

// 设置页「系统通知」分组同时提供文字与图片两个测试通知按钮：真实点击图片按钮后
// 应向托盘入队携带本地示例图（hero PNG）的测试请求，点击文字按钮仍为无图请求。
#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
fn settings_image_test_notice_button_sends_detached_image_request() {
    let outcome = Rc::new(RefCell::new(None));
    let report = outcome.clone();
    // 隔离用户数据目录，避免测试进程改写真实应用数据/缓存。
    let root = std::env::temp_dir().join(format!("bili-image-notice-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let previous_appdata = std::env::var_os("LOCALAPPDATA");
    std::env::set_var("LOCALAPPDATA", &root);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let open = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        let (mut config, shared, _) = preview::sample();
                        config.notifications_enabled = true;
                        let mut ui = LotteryApp::new(
                            config,
                            shared,
                            Some(crate::ui::tray::Tray::detached()),
                            true,
                            None,
                            window,
                            cx,
                        );
                        ui.native = None;
                        ui
                    })
                },
            );
            cx.spawn(async move |cx| {
                let opened = open.await;
                if let Ok((handle, app)) = &opened {
                    let _ =
                        handle.update(cx, |_, window, _| window.resize(size(px(1200.), px(820.))));
                    // 隐藏窗口需等待一次真实布局周期后再读取客户区尺寸。
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                    cx.update(|cx| {
                        let _ = handle.update(cx, |_, window, cx| window.bounds_changed(cx));
                    });
                    let checked = handle
                        .update(cx, |_, window, cx| -> anyhow::Result<()> {
                            use gpui_kit::{
                                MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
                                PlatformInput, ScrollDelta, ScrollEvent,
                            };
                            app.update(cx, |ui, cx| {
                                ui.preview = false;
                                ui.exiting = false;
                                ui.setting_group = "系统通知";
                                ui.navigate(Page::Settings, window, cx);
                                cx.notify();
                            });
                            window.bounds_changed(cx);
                            let draw = |window: &mut Window, cx: &mut App| {
                                window.refresh();
                                window.draw(cx).clear(cx);
                            };
                            draw(window, cx);
                            let viewport = window.viewport_size();
                            let mut buttons = NOTICE_BUTTONS.take();
                            anyhow::ensure!(
                                buttons.len() == 2,
                                "设置页应渲染文字与图片两个测试通知按钮，实际 {}",
                                buttons.len()
                            );
                            // 按钮位于设置卡片末尾，像用户一样滚动设置页把按钮带进视口。
                            for _ in 0..12 {
                                if buttons
                                    .iter()
                                    .all(|b| b.top() >= px(0.) && b.bottom() <= viewport.height)
                                {
                                    break;
                                }
                                window.dispatch_event(
                                    PlatformInput::Scroll(ScrollEvent {
                                        position: point(px(480.), px(320.)),
                                        delta: ScrollDelta::Pixels(point(px(0.), px(-220.))),
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                                draw(window, cx);
                                buttons = NOTICE_BUTTONS.take();
                                if buttons.len() != 2 {
                                    break;
                                }
                            }
                            for button in &buttons {
                                anyhow::ensure!(
                                    button.left() >= px(0.)
                                        && button.right() <= viewport.width
                                        && button.top() >= px(0.)
                                        && button.bottom() <= viewport.height,
                                    "测试通知按钮应在视口内可见：{button:?} / {viewport:?}"
                                );
                            }
                            anyhow::ensure!(
                                buttons[1].left() >= buttons[0].right()
                                    && (buttons[1].top() - buttons[0].top()).abs() < px(4.),
                                "图片测试按钮应紧邻文字测试按钮并排展示：{:?}",
                                buttons
                            );
                            let click = |position: gpui_kit::Point<Pixels>,
                                         window: &mut Window,
                                         cx: &mut App| {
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
                            };
                            click(buttons[0].center(), window, cx);
                            let plain = app
                                .read(cx)
                                .tray
                                .as_ref()
                                .expect("测试托盘")
                                .take_request_summaries();
                            anyhow::ensure!(
                                plain.len() == 1
                                    && plain[0].0 == "通知测试"
                                    && plain[0].1.is_none(),
                                "点击文字测试按钮应入队无图测试通知：{plain:?}"
                            );
                            click(buttons[1].center(), window, cx);
                            let image = app
                                .read(cx)
                                .tray
                                .as_ref()
                                .expect("测试托盘")
                                .take_request_summaries();
                            anyhow::ensure!(
                                image.len() == 1
                                    && image[0].0 == "图片通知测试"
                                    && image[0].1.as_ref().is_some_and(|path| path.is_file()),
                                "点击图片测试按钮应入队带本地示例图的测试通知：{image:?}"
                            );
                            let footer = app
                                .read(cx)
                                .footer
                                .current
                                .as_ref()
                                .map(|f| f.message.clone())
                                .unwrap_or_default();
                            anyhow::ensure!(
                                footer.contains("图片测试通知"),
                                "点击后应提示正在发送图片测试通知：{footer:?}"
                            );
                            Ok(())
                        })
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("测试窗口在检查期间已关闭")));
                    if let Err(error) = checked {
                        *report.borrow_mut() = Some(format!("{error:#}"));
                    }
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                } else if let Err(error) = &opened {
                    *report.borrow_mut() = Some(format!("创建测试通知设置窗口失败：{error:#}"));
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    if let Some(previous) = previous_appdata {
        std::env::set_var("LOCALAPPDATA", previous);
    } else {
        std::env::remove_var("LOCALAPPDATA");
    }
    let _ = std::fs::remove_dir_all(&root);
    let error = outcome.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
}
