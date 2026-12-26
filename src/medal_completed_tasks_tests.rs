//! 已完成任务进度隐藏的纯逻辑与真实隐藏窗口绘制回归；只用内存预览，不发业务请求。
use super::{hide_completed_task_progress, MedalPanel, TaskProgressKind, DETAIL_TEST_BOUNDS};
use crate::{
    account::Account,
    medal::{self, Medal, Progress, Tasks},
    model::Shared,
    ui_layout::{self, ViewMode},
};
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, ListOffset, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Window, WindowBounds, WindowOptions,
};
use std::{cell::Cell, rc::Rc, time::Duration};

#[test]
fn completed_progress_filter_obeys_task_kind_and_done_flag_only() {
    let done_but_count_lags = Progress {
        current: 2,
        target: 10,
        done: true,
    };
    let count_reaches_target_but_not_done = Progress {
        current: 10,
        target: 10,
        done: false,
    };
    let completed = Progress {
        current: 4,
        target: 4,
        done: true,
    };
    assert!(hide_completed_task_progress(
        TaskProgressKind::Like,
        Some(&done_but_count_lags),
        true
    ));
    assert!(hide_completed_task_progress(
        TaskProgressKind::Danmaku,
        Some(&completed),
        true
    ));
    assert!(!hide_completed_task_progress(
        TaskProgressKind::Like,
        Some(&count_reaches_target_but_not_done),
        true
    ));
    assert!(!hide_completed_task_progress(
        TaskProgressKind::Danmaku,
        Some(&count_reaches_target_but_not_done),
        true
    ));
    assert!(!hide_completed_task_progress(
        TaskProgressKind::Watch,
        Some(&completed),
        true
    ));
    assert!(!hide_completed_task_progress(
        TaskProgressKind::Like,
        None,
        true
    ));
    assert!(!hide_completed_task_progress(
        TaskProgressKind::Danmaku,
        Some(&completed),
        false
    ));
}

#[test]
fn medal_display_switch_combinations_roundtrip_without_losing_filters() {
    use crate::medal::Filter;
    use crate::ui_layout::{MedalFilters, Preferences};

    for (show_task_details, hide_completed_task_progress) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let mut preferences = Preferences::default();
        preferences.medal_filters = MedalFilters {
            filter: Filter::Selected,
            search: "组合测试".into(),
            highlights: vec![Filter::Live, Filter::NoFeed],
            show_task_details,
            hide_completed_task_progress,
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&preferences).expect("勋章显示偏好应可序列化");
        let restored: Preferences = serde_json::from_slice(&bytes).expect("勋章显示偏好应可重载");
        assert_eq!(restored.medal_filters, preferences.medal_filters);
    }
}

fn draw(window: &mut Window, cx: &mut App) {
    for _ in 0..3 {
        DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| bounds.clear());
        window.refresh();
        window.draw(cx).clear(cx);
    }
}

fn click(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let position = bounds.center();
    assert!(
        position.x >= px(0.)
            && position.y >= px(0.)
            && position.x < window.viewport_size().width
            && position.y < window.viewport_size().height,
        "点击目标必须位于真实窗口视口内：{bounds:?} / {:?}",
        window.viewport_size()
    );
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

fn tree_has_label(tree: &serde_json::Value, expected: &str) -> bool {
    let root = tree["root"].as_str().expect("可访问性树应含根节点 ID");
    let nodes = tree["nodes"].as_object().expect("可访问性树应含节点映射");
    let mut pending = vec![root];
    let mut visited = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let node = nodes
            .get(id)
            .unwrap_or_else(|| panic!("可访问性树子节点 ID 不存在：{id}"));
        if node["aria"]["role"] == "Label" && node["aria"]["value"].as_str() == Some(expected) {
            return true;
        }
        if let Some(children) = node["children"].as_array() {
            for child in children {
                pending.push(child.as_str().expect("可访问性树子节点 ID 应为字符串"));
            }
        }
    }
    false
}

fn assert_tree_progress(window: &Window, hidden: bool) {
    let raw = window
        .debug_a11y_tree_json()
        .expect("真实绘制后应有可访问性树");
    let tree: serde_json::Value = serde_json::from_str(&raw).expect("可访问性树应为 JSON");
    assert_eq!(
        tree_has_label(&tree, "点赞进度"),
        !hidden,
        "点赞进度行显隐应与开关一致：{raw}"
    );
    assert_eq!(
        tree_has_label(&tree, "弹幕进度"),
        !hidden,
        "弹幕进度行显隐应与开关一致：{raw}"
    );
    assert!(
        tree_has_label(&tree, "观看进度"),
        "观看行即使完成也应保留：{raw}"
    );
    assert!(
        raw.contains("失败备注"),
        "任务备注与失败提示仍应显示：{raw}"
    );
    assert!(
        tree_has_label(&tree, "任务进度待获取"),
        "跨日任务仍应显示待获取：{raw}"
    );
    assert!(
        !tree_has_label(&tree, "暂无可用任务"),
        "隐藏完全部已完成行不能误报没有任务：{raw}"
    );
}

fn assert_all_hidden_geometry(mode: ViewMode) {
    DETAIL_TEST_BOUNDS.with_borrow(|bounds| {
        match mode {
            ViewMode::Cards => {
                // anchor=3 只有身份、状态和亲密度进度三个真实子项；若任务容器仍存在，这里会多出一个实绘子项。
                let card = bounds
                    .get("card-all-hidden")
                    .expect("缺少 anchor=3 卡片实绘边界");
                assert_eq!(card.len(), 3, "全部隐藏卡片不应有任务容器或空列：{card:?}");
                assert!(
                    card.iter().all(|item| item.size.height > px(0.)),
                    "卡片真实子项高度不能为零：{card:?}"
                );
            }
            ViewMode::List => {
                let row = bounds
                    .get("list-row-all-hidden")
                    .expect("缺少 anchor=3 列表行实绘边界");
                assert_eq!(row.len(), 1, "全部隐藏列表行只能保留内容列：{row:?}");
                let content = bounds
                    .get("list-content-all-hidden")
                    .expect("缺少 anchor=3 列表内容实绘边界");
                assert_eq!(
                    content.len(),
                    2,
                    "全部隐藏列表内容只能保留摘要和进度：{content:?}"
                );
                assert!(
                    content.iter().all(|item| item.size.height > px(0.)),
                    "列表实际内容高度不能为零：{content:?}"
                );
                if let Some(grid) = bounds.get("list-grid-all-hidden") {
                    assert_eq!(
                        grid.len(),
                        1,
                        "窄列表全部隐藏时网格只能保留亲密度进度：{grid:?}"
                    );
                    assert!(
                        grid[0].size.height > px(0.),
                        "窄列表亲密度进度边界不能为零：{grid:?}"
                    );
                }
            }
        }
    });
}

#[test]
#[ignore = "需要 Windows 图形环境；隐藏窗口真实绘制与鼠标点击，无网络，单独运行"]
fn hidden_completed_task_progress_draws_and_toggles_in_wall_layouts() {
    use gpui_kit::component::{Theme, ThemeMode};
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let open = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(960.), px(640.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        let config = crate::model::Config::default();
                        MedalPanel::new(
                            Shared::default(),
                            Rc::new(Account::new(true, &config)),
                            true,
                            &ui_layout::Preferences::default(),
                            &crate::room_open::RoomOpener::default(),
                            window,
                            cx,
                        )
                    })
                },
            );
            cx.spawn(async move |cx| {
                let (handle, panel) = open.await.expect("创建隔离的隐藏勋章测试窗口");
                handle
                    .update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let day = medal::beijing_day(crate::model::now());
                for theme in [ThemeMode::Light, ThemeMode::Dark] {
                    for (mode, width, height, font) in [
                        (ViewMode::Cards, 960., 640., 18.),
                        (ViewMode::List, 960., 640., 18.),
                        (ViewMode::List, 1510., 1000., 14.),
                    ] {
                        handle
                            .update(cx, |_, window, cx| {
                                window.resize(size(px(width), px(height)));
                                window.bounds_changed(cx);
                                Theme::change(theme, Some(window), cx);
                                window.set_rem_size(px(font * 16. / 14.));
                                panel.update(cx, |panel, cx| {
                                    // 每个布局/主题用例都从顶部开始，确保后续首屏 a11y 断言覆盖相同内容。
                                    panel.scroll.top();
                                    panel.view_mode = mode;
                                    panel.show_task_details = true;
                                    panel.hide_completed_task_progress = true;
                                    panel.view.refreshed_at = crate::model::now();
                                    panel.view.medals = vec![
                                        Medal {
                                            anchor: 1,
                                            name: "进度滞后主播".into(),
                                            task_day: day,
                                            tasks: Tasks {
                                                like: Some(Progress {
                                                    current: 1,
                                                    target: 10,
                                                    done: true,
                                                }),
                                                watch: Some(Progress {
                                                    current: 4,
                                                    target: 4,
                                                    done: true,
                                                }),
                                                danmaku: Some(Progress {
                                                    current: 2,
                                                    target: 10,
                                                    done: true,
                                                }),
                                            },
                                            note: "失败备注：保留原提示".into(),
                                            ..Default::default()
                                        },
                                        Medal {
                                            anchor: 2,
                                            name: "跨日主播".into(),
                                            task_day: day.saturating_sub(1),
                                            ..Default::default()
                                        },
                                        Medal {
                                            anchor: 3,
                                            name: "全部隐藏主播".into(),
                                            task_day: day,
                                            tasks: Tasks {
                                                like: Some(Progress {
                                                    current: 0,
                                                    target: 1,
                                                    done: true,
                                                }),
                                                danmaku: Some(Progress {
                                                    current: 0,
                                                    target: 1,
                                                    done: true,
                                                }),
                                                ..Default::default()
                                            },
                                            ..Default::default()
                                        },
                                    ];
                                    // 直接替换 view 绕过正常快照同步，不能沿用首帧空墙的筛选缓存。
                                    panel.search_cache = Default::default();
                                    panel.suspended = false;
                                    cx.notify();
                                });
                                draw(window, cx);
                                assert_tree_progress(window, true);
                                if mode == ViewMode::List {
                                    // 列表项 0 是操作区，1..=3 是数据行，4 是页尾；anchor=3 需滚入视口才会实绘。
                                    panel.update(cx, |panel, _| {
                                        panel.scroll.state.scroll_to(ListOffset {
                                            item_ix: 3,
                                            offset_in_item: px(0.),
                                        });
                                    });
                                    draw(window, cx);
                                }
                                assert_all_hidden_geometry(mode);
                            })
                            .unwrap();
                    }
                }
                handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.view_mode = ViewMode::Cards;
                            panel.hide_completed_task_progress = true;
                            cx.notify();
                        });
                        draw(window, cx);
                        let bounds = DETAIL_TEST_BOUNDS
                            .with_borrow(|items| {
                                items
                                    .get("hide-completed-toggle")
                                    .and_then(|items| items.first())
                                    .copied()
                            })
                            .expect("新开关应有实际绘制边界");
                        click(bounds, window, cx);
                        assert!(
                            !panel.read(cx).hide_completed_task_progress,
                            "真实鼠标点击应立即更新局部开关"
                        );
                        assert_tree_progress(window, false);
                        let bounds = DETAIL_TEST_BOUNDS
                            .with_borrow(|items| {
                                items
                                    .get("hide-completed-toggle")
                                    .and_then(|items| items.first())
                                    .copied()
                            })
                            .expect("切换后开关仍应可点击");
                        click(bounds, window, cx);
                        assert!(
                            panel.read(cx).hide_completed_task_progress,
                            "再次点击应恢复隐藏"
                        );
                        assert_tree_progress(window, true);

                        // 整体详情开关关闭时独立隐藏偏好仍保留；重新打开详情后应按隐藏开关当前值显示。
                        let details = DETAIL_TEST_BOUNDS
                            .with_borrow(|items| {
                                items.get("toggle").and_then(|items| items.first()).copied()
                            })
                            .expect("整体任务详情开关应有真实绘制边界");
                        click(details, window, cx);
                        assert!(!panel.read(cx).show_task_details);
                        assert!(panel.read(cx).hide_completed_task_progress);
                        let hide = DETAIL_TEST_BOUNDS
                            .with_borrow(|items| {
                                items
                                    .get("hide-completed-toggle")
                                    .and_then(|items| items.first())
                                    .copied()
                            })
                            .expect("隐藏开关应有真实绘制边界");
                        click(hide, window, cx);
                        assert!(!panel.read(cx).show_task_details);
                        assert!(!panel.read(cx).hide_completed_task_progress);
                        let details = DETAIL_TEST_BOUNDS
                            .with_borrow(|items| {
                                items.get("toggle").and_then(|items| items.first()).copied()
                            })
                            .expect("重新开启整体任务详情开关应有真实绘制边界");
                        click(details, window, cx);
                        assert!(panel.read(cx).show_task_details);
                        assert!(!panel.read(cx).hide_completed_task_progress);
                        assert_tree_progress(window, false);
                    })
                    .unwrap();
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
                done.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert!(finished.get(), "事件循环应完成布局与鼠标回归");
}

#[test]
#[ignore = "需要 Windows 图形环境；隐藏窗口点击勋章墙进度和日志，无网络，单独运行"]
fn hidden_medal_batch_log_opens_from_progress_and_stays_on_clicked_run() {
    use gpui_kit::component::WindowExt as _;
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let open = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(960.), px(640.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        MedalPanel::new(
                            Shared::default(),
                            Rc::new(Account::new(true, &Default::default())),
                            true,
                            &ui_layout::Preferences::default(),
                            &crate::room_open::RoomOpener::default(),
                            window,
                            cx,
                        )
                    })
                },
            );
            cx.spawn(async move |cx| {
                let (handle, panel) = open.await.unwrap();
                handle
                    .update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let tree = |window: &Window| window.debug_a11y_tree_json().unwrap();
                let target =
                    |key: &str, i: usize| DETAIL_TEST_BOUNDS.with_borrow(|items| items[key][i]);
                handle
                    .update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        let first = medal::BatchLog::default();
                        first.push("主播甲：未入队 · 未开播或轮播");
                        panel.update(cx, |panel, cx| {
                            panel.view_mode = ViewMode::Cards;
                            panel.batch_log = Some(first.clone());
                            let mut state = panel.state.lock().unwrap();
                            state.medals[0].stream_times.last_offline = Some(1_735_000_000);
                            state.running = true;
                            state.batch_timer.start(std::time::Instant::now());
                            state.status =
                                "快捷点赞 12/12 位 · 处理成功 0 / 跳过 12 / 异常 0 · 未入队 6"
                                    .into();
                            state.rows_changed();
                            drop(state);
                            panel.tick(window, cx, true);
                        });
                        draw(window, cx);
                        assert!(
                            tree(window).contains("星河放映厅") && tree(window).contains("直播中")
                        );
                        assert!(!tree(window).contains("最后下播"));
                        click(target("header-status", 0), window, cx);
                        assert!(
                            window.has_active_dialog(cx) && tree(window).contains("主播甲：未入队")
                        );
                        first.push("主播乙：已在本地跳过");
                        panel.update(cx, |panel, cx| {
                            let mut state = panel.state.lock().unwrap();
                            state.batch_timer.finish(std::time::Instant::now());
                            state.running = false;
                            state.status.push_str(" · 本轮结束");
                            state.revision += 1;
                            drop(state);
                            panel.tick(window, cx, true);
                        });
                        draw(window, cx);
                        assert!(tree(window).contains("主播乙：已在本地跳过"));
                        let second = medal::BatchLog::default();
                        second.push("下一轮的独立记录");
                        panel.update(cx, |p, cx| {
                            p.batch_log = Some(second);
                            cx.notify();
                        });
                        draw(window, cx);
                        assert!(
                            tree(window).contains("主播甲：未入队")
                                && !tree(window).contains("下一轮的独立记录")
                        );
                        click(target("medal-log-footer", 0), window, cx);
                        assert!(!window.has_active_dialog(cx));
                    })
                    .unwrap();
                // 等待 GPUI 关闭动画退出，避免把尚在退场的旧对话框当成新弹窗的内容。
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                handle
                    .update(cx, |_, window, cx| {
                        draw(window, cx);
                        assert!(!tree(window).contains("主播甲：未入队"));
                        click(target("header-status", 1), window, cx);
                        assert!(
                            window.has_active_dialog(cx)
                                && tree(window).contains("下一轮的独立记录")
                        );
                        assert!(!tree(window).contains("主播甲：未入队"));
                        window.close_dialog(cx);
                        panel.update(cx, |p, cx| p.set_view_mode(ViewMode::List, cx));
                        draw(window, cx);
                        assert!(tree(window).contains("最后下播"));
                        panel.update(cx, |p, cx| p.reset(window, cx).unwrap());
                        assert!(panel.read(cx).batch_log.is_none());
                        window.remove_window();
                    })
                    .unwrap();
                done.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert!(finished.get());
}
