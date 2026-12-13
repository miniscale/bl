//! 单独运行，需要 Windows 图形环境。隐藏窗口只使用内存预览数据。
use super::{preview, LotteryApp, Page, RecordPage, ViewMode};
use crate::ui_scroll::{BUILT_ITEMS, TEST_HEIGHT, TEST_WIDTH};
use gpui_kit::{point, px, size, App, AppContext, Bounds, ListOffset, Window, WindowBounds, WindowOptions};
use std::{cell::RefCell, rc::Rc};

#[test]
#[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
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
                let sample = view.records[0].clone();
                view.records = (1..=1000).map(|id| crate::ledger::Record { id, ..sample.clone() }).collect();
                view.record_total = 1000;
            }
            let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
            ui.native = None;
            ui
        }));
        cx.spawn(async move |cx| {
            let opened = open.await;
            cx.update(|cx| {
                if let Ok((handle, app)) = opened {
                    let _ = handle.update(cx, |_, window, cx| {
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
        assert!((20..=40).contains(&scroll) && (20..=40).contains(&redraw));
    }
}
