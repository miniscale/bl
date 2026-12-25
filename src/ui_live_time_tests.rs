//! 独立运行的离线隐藏窗口回归；采样真实 prepaint 文字，不使用固定 root 尺寸。
use super::{preview, DashboardPanel, LotteryApp, Page};
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, Entity, Pixels, Window, WindowBounds, WindowOptions,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

thread_local! {
    pub(super) static ACTIVE: Cell<bool> = const { Cell::new(false) };
    pub(super) static TEXT: RefCell<Vec<(String, Vec<Bounds<Pixels>>)>> = const { RefCell::new(Vec::new()) };
    pub(super) static ROWS: RefCell<Vec<(u64, Vec<Bounds<Pixels>>)>> = const { RefCell::new(Vec::new()) };
    pub(super) static HEADER: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
}

fn draw(window: &mut Window, cx: &mut App) {
    // 第二帧让 UniformList 的测量与滚动范围稳定，保留最后一帧的实际绘制采样。
    for _ in 0..2 {
        TEXT.with_borrow_mut(Vec::clear);
        ROWS.with_borrow_mut(Vec::clear);
        HEADER.with_borrow_mut(Vec::clear);
        window.refresh();
        window.draw(cx).clear(cx);
    }
}

fn key(value: &'static str, window: &mut Window, cx: &mut App) {
    use gpui_kit::{KeyDownEvent, Keystroke, PlatformInput};
    window.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke::parse(value).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    );
    draw(window, cx);
}

fn inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    let tolerance = px(1.);
    inner.left() >= outer.left() - tolerance
        && inner.right() <= outer.right() + tolerance
        && inner.top() >= outer.top() - tolerance
        && inner.bottom() <= outer.bottom() + tolerance
}

// 只验收落在实际列表视口内的行；测量行和被虚拟列表部分裁剪的行不能冒充可见文字。
fn check_visible(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) -> Vec<u64> {
    draw(window, cx);
    let viewport = app.read(cx).room_scroll.0.borrow().base_handle.bounds();
    let actual = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
    assert!(
        viewport.size.height > px(30.) && inside(viewport, actual),
        "真实列表视口 {viewport:?} / {actual:?}"
    );
    let rows = ROWS.with_borrow(Clone::clone);
    let text = TEXT.with_borrow(Clone::clone);
    let header = HEADER.with_borrow(Clone::clone);
    assert_eq!(
        header.len(),
        6,
        "表头必须为 主播/标题/开播时间/直播状态/连接/操作 六列：{header:?}"
    );
    assert!(
        header[0].right() <= header[1].left() + px(1.)
            && header[1].right() <= header[2].left() + px(1.),
        "表头标题列与开播时间列必须分开且不重叠：{header:?}"
    );
    assert!(
        header[1].size.width > px(0.),
        "表头标题列必须有宽度：{header:?}"
    );
    let mut visible = Vec::new();
    for (source, cells) in rows {
        assert_eq!(
            cells.len(),
            5,
            "{source} 直播间行必须包含 信息/时间/状态/连接/操作 五列"
        );
        let info = cells[0];
        if !inside(info, viewport) {
            continue;
        }
        let snapshot = app
            .read(cx)
            .rooms
            .iter()
            .find(|row| row.source == source)
            .unwrap();
        let time = if snapshot.live == Some(1) {
            snapshot.live_time.as_deref().unwrap_or("—")
        } else {
            "—"
        };
        let column = cells[1];
        let (_, painted) = text
            .iter()
            .find(|(label, bounds)| {
                label == time
                    && bounds.iter().any(|bound| {
                        bound.size.width > px(0.)
                            && bound.size.height > px(0.)
                            && inside(*bound, column)
                    })
            })
            .unwrap_or_else(|| {
                panic!("时间未完整绘制：{source} {time} column={column:?} samples={text:?}")
            });
        assert!(
            painted.iter().all(|bound| inside(*bound, column)),
            "时间文字超出列：{painted:?} / {column:?}"
        );
        assert!(
            painted.iter().all(|bound| !inside(*bound, info)),
            "开播时间必须与主播/标题列分开：{painted:?} / {info:?}"
        );
        // 标题从信息列内开始绘制，不与开播时间列重叠。
        let (_, title_bounds) = text
            .iter()
            .find(|(label, _)| label.starts_with("非常长的直播标题"))
            .unwrap_or_else(|| panic!("标题未绘制：{source} samples={text:?}"));
        assert!(
            title_bounds
                .iter()
                .any(|bound| bound.left() >= info.left() - px(1.) && bound.left() < column.left()),
            "标题必须位于信息列且与开播时间分列：{title_bounds:?} / info={info:?} time={column:?}"
        );
        // 表头「开播时间」单元格（第 3 列）与数据行时间列左缘对齐，确认是同一独立列。
        assert!(
            (header[2].left() - column.left()).abs() <= px(2.),
            "开播时间表头未与时间列对齐：{:?} / column={column:?}",
            header[2]
        );
        assert!(
            (header[1].left() - info.left()).abs() <= px(30.) || header[1].left() < column.left(),
            "标题表头必须在时间列左侧：{header:?} / info={info:?} time={column:?}"
        );
        for pair in cells.windows(2) {
            assert!(
                pair[0].right() <= pair[1].left() + px(1.),
                "各列互相覆盖：{cells:?}"
            );
        }
        assert!(
            cells.iter().all(|bound| bound.left() >= viewport.left()
                && bound.right() <= viewport.right() + px(1.)),
            "列超出视口：{cells:?} / {viewport:?}"
        );
        visible.push(source);
    }
    visible.sort_unstable();
    visible.dedup();
    assert!(
        !visible.is_empty(),
        "必须有真实可见行：viewport={viewport:?}, text={text:?}"
    );
    visible
}

#[test]
#[ignore = "需 Windows 图形环境；离线实际viewport、浅深主题、font18、宽窄、滚轮、刷新、展开/Esc/关闭；单独运行"]
fn hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.set(false);
            TEXT.with_borrow_mut(Vec::clear);
            ROWS.with_borrow_mut(Vec::clear);
            HEADER.with_borrow_mut(Vec::clear);
        }
    }
    let _reset = Reset;
    ACTIVE.set(true);
    let report = Rc::new(RefCell::new(None::<String>));
    let outcome = report.clone();
    let completed = Rc::new(Cell::new(0usize));
    let matrix_completed = completed.clone();
    let finished = Rc::new(Cell::new(false));
    let task_finished = finished.clone();
    let closed = Rc::new(Cell::new(false));
    let window_closed = closed.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.spawn(async move |cx| {
            let mut opened: Option<gpui_kit::AnyWindowHandle> = None;
            let result: anyhow::Result<()> = async {
                let options = WindowOptions { show: false, focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(960.), px(640.))))),
                    ..Default::default() };
                let (handle, app) = cx.update(|cx| gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
                    let (mut config, shared, _) = preview::sample();
                    config.rooms = (10001..10049).collect();
                    config.ui_font_size = 18;
                    config.auto_start_monitor = false;
                    {
                        let mut state = shared.lock().unwrap();
                        state.rooms = config.rooms.iter().enumerate().map(|(index, &source)| crate::model::RoomSnapshot {
                            source, id: source, anchor: 0, name: format!("离线验证主播 {index} · 长名称"),
                            title: "非常长的直播标题，用于核实日期时间不会和标题、状态、操作按钮互相覆盖".repeat(3),
                            live_time: (index != 2).then(|| format!("2024-01-01 08:00:{index:02}")),
                            live: Some(if index == 1 { 0 } else { 1 }), connected: index != 1,
                        }).collect();
                        state.rooms_revision += 1;
                        state.revision += 1;
                    }
                    let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
                    ui.native = None;
                    ui.footer = Default::default();
                    ui
                }))).await?;
                opened = Some(handle);
                for theme in ["light", "dark"] {
                    for (width, height, narrow) in [(960., 640., true), (1700., 900., false)] {
                        handle.update(cx, |_, window, _| window.resize(size(px(width), px(height))))?;
                        cx.background_executor().timer(Duration::from_millis(80)).await;
                        handle.update(cx, |_, window, cx| {
                            window.bounds_changed(cx);
                            let actual = window.viewport_size();
                            let actual_width = f32::from(actual.width);
                            let actual_height = f32::from(actual.height);
                            let rem = f32::from(window.rem_size()).max(1.);
                            let sidebar = crate::ui_layout::sidebar_width(!narrow);
                            let available_rem = ((actual_width - sidebar) / rem - 2.5).max(0.);
                            if narrow {
                                assert!((actual_width - width).abs() <= 1. && (actual_height - height).abs() <= 1.,
                                    "窄场景必须核实真实960×640 viewport，请求={width}×{height} 实测={actual:?}");
                                assert!(available_rem < 48., "960×640 + 字号18 必须走压缩列宽：{available_rem}rem");
                            } else {
                                assert!(actual_width >= 1442. && actual_height >= 900.,
                                    "宽场景须至少达到本机已实测viewport 1442×900，请求={width}×{height} 实测={actual:?}");
                                assert!(available_rem >= 48.,
                                    "折叠侧栏后的实际内容宽度须使用完整列宽：viewport={actual:?}, available={available_rem}rem");
                            }
                            app.update(cx, |ui, cx| {
                                ui.config.theme_mode = theme.into();
                                ui.config.ui_font_size = 18;
                                super::Theme::change(super::theme_mode(&ui.config, window.appearance()), Some(window), cx);
                                super::apply_theme(&ui.config, cx);
                                ui.expanded_panel = None;
                                ui.ui_preferences.sidebar_collapsed = !narrow;
                                ui.navigate(Page::Dashboard, window, cx);
                                ui.clear_room_filter(window, cx);
                                ui.room_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
                                ui.workspace_focus.focus(window, cx);
                                ui.refresh(window, cx);
                            });
                            let initial = check_visible(&app, window, cx);
                            assert!(initial.contains(&10001), "顶部第一行必须实际绘制");
                            let viewport = app.read(cx).room_scroll.0.borrow().base_handle.bounds();
                            use gpui_kit::{PlatformInput, ScrollDelta, ScrollEvent};
                            window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                                position: viewport.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-280.))), ..Default::default()
                            }), cx);
                            let scrolled = check_visible(&app, window, cx);
                            assert!(app.read(cx).room_scroll.0.borrow().base_handle.offset().y < px(0.), "真实滚轮必须移动列表");
                            assert_ne!(initial, scrolled, "虚拟列表必须绘制不同数据，不能只移动装饰滚动条");
                            app.read(cx).room_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
                            app.update(cx, |ui, cx| {
                                {
                                    let mut state = ui.shared.lock().unwrap();
                                    state.rooms[0].live_time = Some("2024-02-29 23:59:59".into());
                                    state.rooms_revision += 1;
                                    state.revision += 1;
                                }
                                ui.refresh(window, cx);
                            });
                            check_visible(&app, window, cx);
                            assert!(TEXT.with_borrow(|samples| samples.iter().any(|(text, _)| text.contains("2024-02-29 23:59:59"))),
                                "时间单独变化须经refresh更新实际文字");
                            app.update(cx, |ui, cx| {
                                let mut state = ui.shared.lock().unwrap();
                                state.rooms[0].live = Some(0);
                                state.rooms[0].live_time = None;
                                state.rooms_revision += 1;
                                state.revision += 1;
                                drop(state);
                                ui.refresh(window, cx);
                            });
                            check_visible(&app, window, cx);
                            assert!(!TEXT.with_borrow(|samples| samples.iter().any(|(text, _)| text.contains("2024-02-29 23:59:59"))),
                                "下播刷新后实际绘制不得残留旧时间");
                            // 直接分派 GPUI 键盘输入，经过正式根视图快捷键路径。
                            let focus = app.read(cx).workspace_focus.clone();
                            focus.focus(window, cx);
                            key("ctrl-alt-shift-enter", window, cx);
                            assert_eq!(app.read(cx).expanded_panel, Some(DashboardPanel::Rooms), "实际按键须展开房间面板");
                            check_visible(&app, window, cx);
                            let expanded_height = app.read(cx).room_scroll.0.borrow().base_handle.bounds().size.height;
                            assert!(expanded_height > viewport.size.height);
                            key("escape", window, cx);
                            assert_eq!(app.read(cx).expanded_panel, None, "Esc须退出房间面板全屏");
                            check_visible(&app, window, cx);
                            app.update(cx, |ui, cx| {
                                let mut state = ui.shared.lock().unwrap();
                                state.rooms[0].live = Some(1);
                                state.rooms[0].live_time = Some("2024-01-01 08:00:00".into());
                                state.rooms_revision += 1;
                                state.revision += 1;
                                drop(state);
                                ui.refresh(window, cx);
                            });
                            eprintln!("LIVE_TIME_MATRIX_PASS theme={theme} requested={width}x{height} actual={:?} rem={:?} sidebar_collapsed={} available_rem={available_rem:.2} initial={initial:?} scrolled={scrolled:?} expanded_height={expanded_height:?}", window.viewport_size(), window.rem_size(), !narrow);
                        })?;
                        matrix_completed.set(matrix_completed.get() + 1);
                    }
                }
                Ok(())
            }.await;
            if let Err(error) = result { *outcome.borrow_mut() = Some(format!("{error:#}")); }
            if let Some(handle) = opened {
                match handle.update(cx, |_, window, _| window.remove_window()) {
                    Ok(()) => window_closed.set(true),
                    Err(error) => *outcome.borrow_mut() = Some(format!("关闭测试窗口失败：{error:#}")),
                }
            }
            task_finished.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(
        finished.get(),
        "GUI异步任务未到完成哨兵，不能将事件循环提前退出视作通过"
    );
    assert!(closed.get(), "隐藏原生窗口未关闭");
    let error = report.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
    assert_eq!(completed.get(), 4, "浅深主题×真实宽窄窗口均须完成");
    eprintln!("LIVE_TIME_GUI_COMPLETE matrix=4 window_closed=true");
}
