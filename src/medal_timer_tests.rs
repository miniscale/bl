//! 计时采样不发布业务版本；窗口实绘覆盖逐秒重绘、暂停、切页恢复与收尾冻结。
use super::{
    sync_snapshot_at, Filter, Medal, MedalPanel, MedalState, SearchCache, SharedMedals,
    SnapshotUpdate, TIMER_TEST_STATUS,
};
use crate::medal;
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

#[test]
fn timer_ticks_reuse_wall_and_search_without_publishing_revisions() {
    let start = Instant::now();
    let mut state = MedalState {
        uid: 7,
        running: true,
        status: "发送任务弹幕 10/17 · 当前：花礼Harei".into(),
        medals: (1..=500)
            .map(|anchor| Medal {
                anchor,
                name: format!("主播{anchor}"),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    state.batch_timer.start(start);
    let shared = SharedMedals::new(std::sync::Mutex::new(state));
    let mut view = MedalState::default();
    let mut search = SearchCache::default();
    sync_snapshot_at(&shared, &mut view, false, &mut search, start);
    let filtered = search.visible(&view, Filter::Selected, 42, "主播");
    let rows = view.medals.as_ptr();
    let status = view.status.as_ptr();
    let versions = (view.revision, view.rows_revision, view.durable_revision);
    medal::MEDAL_CLONES.set(0);
    for second in 1..=10 {
        // 暂停仍沿用批次墙钟时间；不把 UI 采样伪装成业务更新。
        shared.lock().unwrap().paused = second >= 5;
        let at = start + Duration::from_secs(second);
        assert_eq!(
            sync_snapshot_at(&shared, &mut view, true, &mut search, at),
            SnapshotUpdate::Progress
        );
        assert_eq!(
            view.batch_timer,
            shared.lock().unwrap().batch_timer.sample(at)
        );
        assert_eq!(
            sync_snapshot_at(&shared, &mut view, true, &mut search, at),
            SnapshotUpdate::Unchanged
        );
        assert_eq!((view.medals.as_ptr(), view.status.as_ptr()), (rows, status));
        assert_eq!(
            (view.revision, view.rows_revision, view.durable_revision),
            versions
        );
        assert!(Rc::ptr_eq(
            &filtered,
            &search.visible(&view, Filter::Selected, 42, "主播")
        ));
    }
    assert_eq!(medal::MEDAL_CLONES.get(), 0);
    assert_eq!(search.indexed_rows, 500);
    {
        let mut state = shared.lock().unwrap();
        assert_eq!(
            (state.revision, state.rows_revision, state.durable_revision),
            versions
        );
        state.batch_timer.finish(start + Duration::from_secs(10));
    }
    // 首次采样已冻结计时，因此需要同步一次新的轻量计时快照；之后应保持不变。
    assert_eq!(
        sync_snapshot_at(
            &shared,
            &mut view,
            true,
            &mut search,
            start + Duration::from_secs(20)
        ),
        SnapshotUpdate::Progress
    );
    let frozen = view.status_text();
    assert!(frozen.ends_with("已耗时 10 秒"));
    assert_eq!(
        sync_snapshot_at(
            &shared,
            &mut view,
            true,
            &mut search,
            start + Duration::from_secs(60)
        ),
        SnapshotUpdate::Unchanged
    );
    assert_eq!(view.status_text(), frozen);
    // 切页会释放展示墙，恢复允许复制一次，但沿用同一已冻结计时。
    view = MedalState::default();
    sync_snapshot_at(
        &shared,
        &mut view,
        false,
        &mut search,
        start + Duration::from_secs(120),
    );
    assert_eq!(view.status_text(), frozen);
}

fn draw_status(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> String {
    TIMER_TEST_STATUS.with_borrow_mut(|slot| *slot = None);
    for _ in 0..3 {
        window.refresh();
        window.draw(cx).clear(cx);
    }
    TIMER_TEST_STATUS
        .with_borrow_mut(|slot| slot.take())
        .expect("实绘状态标签应包含当前主播和耗时")
}

#[test]
#[ignore = "需要 Windows 图形环境；真实绘制状态、暂停及页面隐藏恢复，无网络，单独运行"]
fn hidden_medal_timer_ticks_pause_restore_and_freeze() {
    use crate::{account::Account, model::Shared, ui_layout};
    use gpui_kit::{point, px, size, AppContext, Bounds, WindowBounds, WindowOptions};
    let done = Rc::new(std::cell::Cell::new(false));
    let completed = done.clone();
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
                let (handle, panel) = open.await.expect("创建隐藏计时窗口");
                handle
                    .update(cx, |_, window, cx| {
                        window.resize(size(px(960.), px(640.)));
                        window.bounds_changed(cx);
                    })
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let initial = handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| {
                            let mut state = panel.state.lock().unwrap();
                            state.uid = 7;
                            state.running = true;
                            state.medals.clear();
                            state.status = "发送任务弹幕 10/17 · 当前：花礼Harei".into();
                            state.batch_timer.start(Instant::now());
                            state.revision += 1;
                            drop(state);
                            panel.tick(window, cx, true);
                        });
                        draw_status(window, cx)
                    })
                    .unwrap();
                assert!(initial.ends_with("已耗时 0 秒"), "{initial}");
                // 该 fixture 单独挂载 MedalPanel，没有 LotteryApp 的一秒调度器；等待后显式调用
                // 同一 panel.tick 入口验证同步与实绘，但不据此声称验证了生产 UI 的自动调度。
                cx.background_executor()
                    .timer(Duration::from_millis(1100))
                    .await;
                let ticking = handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| panel.tick(window, cx, true));
                        draw_status(window, cx)
                    })
                    .unwrap();
                assert_ne!(initial, ticking);
                let paused = handle.update(cx, |_, window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.state.lock().unwrap().paused = true;
                        panel.tick(window, cx, false);
                        assert!(!panel.snapshot_valid);
                    });
                });
                paused.unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(1100))
                    .await;
                let restored = handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| panel.tick(window, cx, true));
                        draw_status(window, cx)
                    })
                    .unwrap();
                let paused_status = restored
                    .strip_prefix("已暂停 · ")
                    .expect("实绘状态应精确显示暂停前缀");
                assert_ne!(ticking, paused_status, "暂停和隐藏期间仍累计墙钟时间");
                let frozen = handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| {
                            let mut state = panel.state.lock().unwrap();
                            state.batch_timer.finish(Instant::now());
                            state.running = false;
                            state.paused = false;
                            state.status.push_str(" · 本轮结束");
                            state.revision += 1;
                            drop(state);
                            panel.tick(window, cx, true);
                        });
                        draw_status(window, cx)
                    })
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(1100))
                    .await;
                let finished = handle
                    .update(cx, |_, window, cx| {
                        panel.update(cx, |panel, cx| panel.tick(window, cx, true));
                        draw_status(window, cx)
                    })
                    .unwrap();
                assert_eq!(finished, frozen, "结束后实际绘制的耗时必须冻结");
                eprintln!(
                    "hidden timer: {initial} -> {ticking} -> {restored} -> {finished} (frozen)"
                );
                completed.set(true);
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert!(done.get(), "事件循环必须完成计时、恢复和冻结验证");
}
