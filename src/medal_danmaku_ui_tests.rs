//! 使用隔离预览数据实际绘制与点击确认弹窗；不发送业务请求。
use super::{
    MedalPanel, DANMAKU_TEST_COUNT, DANMAKU_TEST_FOOTER, DANMAKU_TEST_ROWS, DANMAKU_TEST_SCROLL,
};
use crate::{
    account::Account,
    medal::{self, Medal, Progress, Tasks},
    model::Shared,
    ui_layout,
};
use gpui_kit::component::{Theme, ThemeMode, WindowExt as _};
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, ListOffset, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Window, WindowBounds, WindowOptions,
};
use std::{cell::Cell, rc::Rc, time::Duration};

fn draw(window: &mut Window, cx: &mut App) {
    for _ in 0..3 {
        DANMAKU_TEST_ROWS.with_borrow_mut(|rows| rows.clear());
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
        "点击目标超出真实视口: {bounds:?} / {:?}",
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
    }
    // 弹窗入场布局在中间帧可能移动目标；按一次完整按下/抬起后再重绘，避免把夹具的中间帧误判为点击失效。
    draw(window, cx);
}

fn assert_distinct_progress_nodes(window: &Window) {
    // 多位主播的状态/进度故意相同，实绘后应保留各自的节点，不能靠关闭 a11y 或丢弃重复项通过。
    let raw = window.debug_a11y_tree_json().expect("实绘后应有无障碍树");
    let tree: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let nodes = tree["nodes"].as_object().expect("无障碍树应含节点");
    let ids: std::collections::BTreeSet<_> = nodes
        .values()
        .map(|node| node["accesskit_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), nodes.len(), "实绘节点身份应唯一");
    let repeated = nodes
        .values()
        .filter(|node| {
            node["aria"]["role"] == "Label"
                && node["aria"]["value"] == "未开播 · 下播时间：暂无记录 · 弹幕任务 1/3 · 未完成"
        })
        .count();
    assert!(
        repeated >= 2,
        "相同进度文案必须保留在不同主播行的无障碍节点中：{raw}"
    );
}

#[test]
#[ignore = "需要 Windows 图形环境；真实绘制点击，无网络，单独运行"]
fn hidden_danmaku_candidates_select_scroll_and_cancel() {
    let done = Rc::new(Cell::new(0));
    let completed = done.clone();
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
            let (handle, panel) = open.await.expect("创建隐藏弹幕测试窗口");
            handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.)))).unwrap();
            cx.background_executor().timer(Duration::from_millis(50)).await;
            for theme in [ThemeMode::Light, ThemeMode::Dark] {
                handle.update(cx, |_, window, cx| {
                    window.bounds_changed(cx);
                    Theme::change(theme, Some(window), cx);
                    crate::ui_scroll::apply_scrollbar_theme(cx);
                    window.set_rem_size(px(18. * 16. / 14.));
                    panel.update(cx, |panel, cx| {
                        let day = medal::beijing_day(crate::model::now());
                        let mut state = panel.state.lock().unwrap();
                        state.uid = 7;
                        state.refreshed_at = crate::model::now();
                        state.medals = (1..=12).map(|anchor| Medal { anchor, room: anchor,
                            name: format!("离线测试主播{anchor}"), live: Some(if anchor == 2 { 2 } else { 0 }),
                            task_day: day, detail_verified: true,
                            tasks: Tasks { danmaku: Some(Progress { current: 1, target: 3, done: false }), ..Default::default() },
                            ..Default::default() }).collect();
                        state.medals[2].tasks.danmaku.as_mut().unwrap().done = true;
                        state.medals[3].detail_verified = false;
                        state.medals[4].live = Some(1);
                        state.medals[5].live = None;
                        state.medals[6].anchor = 1_703_797_642;
                        state.selected = state.medals.iter().map(|m| m.anchor).collect();
                        state.rows_changed();
                        panel.view = state.clone();
                        drop(state);
                        panel.search_cache = Default::default();
                        panel.suspended = false;
                        panel.message.update(cx, |input, cx| input.set_value("测试弹幕", window, cx));
                        panel.preview = false;
                        panel.preview_danmaku(window, cx);
                    });
                    draw(window, cx);
                    assert!(window.has_active_dialog(cx));
                    assert_eq!(DANMAKU_TEST_COUNT.get(), 8);
                    assert_distinct_progress_nodes(window);
                    let scroll = DANMAKU_TEST_SCROLL.with_borrow(|s| s.clone()).unwrap();
                    assert_eq!(scroll.item_count(), 8);
                    let first = DANMAKU_TEST_ROWS.with_borrow(|rows| rows.iter().find(|r| r.0 == 1).copied()).expect("首位候选实际绘制");
                    click(first.1, window, cx);
                    assert_eq!(DANMAKU_TEST_COUNT.get(), 7, "真实取消勾选后数量更新");
                    draw(window, cx);
                    let first = DANMAKU_TEST_ROWS.with_borrow(|rows| rows.iter().find(|r| r.0 == 1).copied()).expect("取消后首位候选仍在名单");
                    click(first.1, window, cx);
                    assert_eq!(DANMAKU_TEST_COUNT.get(), 8, "重新勾选后数量恢复");
                    for (index, anchor) in [1, 2, 1_703_797_642, 8, 9, 10, 11, 12].into_iter().enumerate() {
                        scroll.scroll_to(ListOffset { item_ix: index, offset_in_item: px(0.) });
                        draw(window, cx);
                        let target = DANMAKU_TEST_ROWS.with_borrow(|rows| rows.iter().copied().find(|(id, b)| *id == anchor && scroll.viewport_bounds().contains(&b.center()))).expect("滚动行应可见");
                        assert!(![3,4,5,6].contains(&target.0));
                        click(target.1, window, cx);
                    }
                    assert_eq!(DANMAKU_TEST_COUNT.get(), 0, "逐项取消全部候选");
                    let footer = DANMAKU_TEST_FOOTER.with_borrow(|b| b.clone());
                    assert_eq!(footer.len(), 2);
                    click(footer[1], window, cx);
                    assert!(window.has_active_dialog(cx), "零选择确认按钮禁用");
                    click(footer[0], window, cx);
                    assert!(!window.has_active_dialog(cx), "取消关闭弹窗");
                    assert_eq!(panel.read(cx).state.lock().unwrap().selected.len(), 12, "临时勾选不改墙名单");
                    eprintln!("{theme:?}: 960x640 font18 候选过滤、勾选计数、滚动、零选择禁用和取消通过");
                }).unwrap();
                completed.set(completed.get() + 1);
            }
            handle.update(cx, |_, window, _| window.remove_window()).unwrap();
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert_eq!(done.get(), 2, "事件循环必须完成两种主题");
}
