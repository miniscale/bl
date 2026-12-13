//! 勋章墙的临时高亮与框选。松开时才写选择草稿，避免「已选择」视图在拖动中重排。
use super::*;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

#[derive(Default)]
pub(super) struct WallSelection {
    highlights: Vec<Filter>,
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
    first_anchor: u64,
    start: Point<Pixels>,
    end: Point<Pixels>,
    scroll_offset: Point<Pixels>,
    add: bool,
}

/// 每帧重新收集实际绘制的行。仅参与测高的屏外行没有命中区域。
#[derive(Clone, Default)]
pub(super) struct RowHits(Rc<RefCell<Vec<(u64, Bounds<Pixels>)>>>);

impl Drag {
    fn rectangle(self, scroll: &ListState) -> Option<Bounds<Pixels>> {
        // 起点随内容滚动，终点始终跟随指针。
        let start = self.start + (scroll.scroll_px_offset_for_scrollbar() - self.scroll_offset);
        drag_rect(start, self.end, scroll.viewport_bounds())
    }
}

fn drag_rect(
    start: Point<Pixels>,
    end: Point<Pixels>,
    viewport: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let mut rect = Bounds::from_corners(start.min(&end), start.max(&end));
    if rect.size.width.max(rect.size.height) < px(4.) {
        return None;
    }
    // 纯水平、垂直拖动也应有可见宽度。绘制区域限制在视口内。
    rect.size.width = rect.size.width.max(px(1.));
    rect.size.height = rect.size.height.max(px(1.));
    let rect = rect.intersect(&viewport);
    (!rect.is_empty()).then_some(rect)
}

// 仅在跨屏松手时补齐已经回收的行。列范围取自当前卡片的实际水平边界。
fn extend_drag(
    first_anchor: u64, columns: u16, visible: &[usize], medals: &[Medal],
    hits: &[(u64, Bounds<Pixels>)], rect: Bounds<Pixels>,
) -> Vec<(u64, Bounds<Pixels>)> {
    let mut result = hits.to_vec();
    if hits.iter().any(|(id, _)| *id == first_anchor) { return result; }
    let cols = usize::from(columns.max(1));
    let positions: HashMap<_, _> = visible.iter().enumerate()
        .map(|(pos, &i)| (medals[i].anchor, pos)).collect();
    let Some(&start) = positions.get(&first_anchor) else { return Vec::new(); };
    let mut span = start / cols..=start / cols;
    let mut selected_columns = BTreeSet::new();
    for (id, bounds) in hits {
        if !rect.intersects(bounds) { continue; }
        if let Some(&pos) = positions.get(id) {
            let row = pos / cols;
            span = row.min(*span.start())..=row.max(*span.end());
            selected_columns.insert(pos % cols);
        }
    }
    for row in span {
        for col in &selected_columns {
            if let Some(&index) = visible.get(row * cols + col) {
                result.push((medals[index].anchor, rect));
            }
        }
    }
    result
}

fn apply_box(
    selected: &mut BTreeSet<u64>,
    hits: &[(u64, Bounds<Pixels>)],
    rect: Bounds<Pixels>,
    add: bool,
) -> bool {
    let mut changed = false;
    for &(anchor, ref item) in hits {
        if rect.intersects(item) {
            changed |= if add {
                selected.insert(anchor)
            } else {
                selected.remove(&anchor)
            };
        }
    }
    changed
}

impl WallSelection {
    pub(super) fn cancel_drag(&mut self) {
        self.drag = None;
    }

    fn matches<'a>(
        &'a self,
        medal: &'a Medal,
        selected: &'a BTreeSet<u64>,
        day: u64,
    ) -> impl Iterator<Item = (Filter, &'static str)> + 'a {
        Filter::ALL.into_iter().filter(move |(filter, _)| {
            self.highlights.contains(filter) && filter.matches(medal, selected, day)
        })
    }
}

impl MedalPanel {
    pub(super) fn highlight_controls(&self, c: Colors, locked: bool, cx: &Context<Self>) -> Div {
        row()
            .flex_shrink_0()
            .flex_wrap()
            .text_xs()
            .child(div().text_color(c.muted).child(label("高亮（可多选）")))
            .children(Filter::ALL.into_iter().filter_map(|(filter, title)| {
                if filter == Filter::All {
                    return None;
                }
                Some(
                    Checkbox::new(("medal-highlight", filter as usize))
                        .small()
                        .label(title)
                        .checked(self.selection.highlights.contains(&filter))
                        .tooltip("标记每位主播符合的所有条件，保留当前筛选和勾选。")
                        .on_change(cx.listener(move |panel, checked: &bool, _, cx| {
                            let active = &mut panel.selection.highlights;
                            active.retain(|item| *item != filter);
                            if *checked {
                                active.push(filter);
                            }
                            cx.notify();
                        })),
                )
            }))
            .when(!locked, |bar| {
                bar.child(
                    div()
                        .text_color(c.muted)
                        .child(label("拖动框选 · Shift + 拖动取消")),
                )
            })
    }

    pub(super) fn highlight_medal(
        &self,
        item: Stateful<Div>,
        medal: &Medal,
        day: u64,
        c: Colors,
    ) -> Stateful<Div> {
        let mut matches = self
            .selection
            .matches(medal, &self.view.selected, day)
            .peekable();
        if matches.peek().is_none() {
            return item;
        }
        item.child(
            row()
                .flex_wrap()
                .gap_1()
                .children(matches.map(|(filter, title)| {
                    let color = match filter {
                        Filter::Live => c.green,
                        Filter::NoFeed => c.amber,
                        Filter::Lit => c.purple,
                        _ => c.blue,
                    };
                    chip(title, color, c).bg(color.opacity(0.12))
                })),
        )
    }

    pub(super) fn selectable_row(
        &self,
        index: usize,
        medals: &[usize],
        locked: bool,
        hits: RowHits,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = ("medal-row", index);
        if locked {
            return div().id(id);
        }
        let anchors: Vec<_> = medals.iter().map(|&i| self.view.medals[i].anchor).collect();
        let Some(&first_anchor) = anchors.first() else { return div().id(id); };
        div()
            .on_children_prepainted(move |items, _, _| {
                hits.0
                    .borrow_mut()
                    .extend(anchors.iter().copied().zip(items));
            })
            .id(id)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, event: &MouseDownEvent, window, _| {
                    // 复选框等可聚焦控件已处理按下事件，保留其原有行为。
                    if !window.default_prevented() {
                        panel.selection.drag = Some(Drag {
                            first_anchor,
                            start: event.position,
                            end: event.position,
                            scroll_offset: panel.scroll.state.scroll_px_offset_for_scrollbar(),
                            add: !event.modifiers.shift,
                        });
                    }
                }),
            )
    }

    pub(super) fn selection_overlay(
        &self,
        viewport: Stateful<Div>,
        hits: RowHits,
        visible: Rc<Vec<usize>>,
        columns: u16,
        c: Colors,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        // 松手由固定视口处理，即使起始行已滚出并被回收也能完成框选。
        let finish = Rc::new(cx.listener(move |panel, event: &MouseUpEvent, _, cx| {
            if event.button != MouseButton::Left {
                return;
            }
            let Some(mut drag) = panel.selection.drag.take() else {
                return;
            };
            drag.end = event.position;
            cx.notify();
            if panel.busy() || panel.closing || panel.view.refreshed_at == 0 {
                return;
            }
            let Some(rect) = drag.rectangle(&panel.scroll.state) else {
                return;
            };
            let targets = extend_drag(drag.first_anchor, columns, &visible, &panel.view.medals, &hits.0.borrow(), rect);
            let mut state = panel.state.lock().unwrap();
            if state.uid != panel.view.uid || state.revision != panel.view.revision { return; }
            if apply_box(&mut state.selected, &targets, rect, drag.add) {
                state.revision += 1;
                panel.view.selected.clone_from(&state.selected);
                panel.view.revision = state.revision;
            }
        }));
        let finish_out = finish.clone();
        let viewport = viewport
            .capture_any_mouse_up(move |event, window, cx| finish(event, window, cx))
            .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
                finish_out(event, window, cx)
            })
            .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| {
                let Some(drag) = &mut panel.selection.drag else {
                    return;
                };
                if event.dragging() {
                    drag.end = event.position;
                } else {
                    panel.selection.cancel_drag();
                }
                cx.notify();
            }));
        let Some(drag) = self.selection.drag else {
            return viewport;
        };
        let scroll = self.scroll.state.clone();
        let color = if drag.add { c.accent } else { c.danger };
        // 画布仅绘制覆盖层，不占列表布局、不截获复选框或滚动事件。
        viewport.child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    if let Some(rect) = drag.rectangle(&scroll) {
                        window.paint_quad(fill(rect, color.opacity(0.14)));
                        window.paint_quad(outline(rect, color, Default::default()));
                    }
                },
            )
            .absolute()
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_box, drag_rect, point, px, BTreeSet, Bounds, Filter, Medal, Pixels, Point,
        WallSelection,
    };

    fn p(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn reverse_drag_clips_to_viewport_and_ignores_clicks() {
        let viewport = Bounds::from_corners(p(0., 20.), p(100., 100.));
        assert_eq!(
            drag_rect(p(40., 80.), p(-10., 10.), viewport),
            Some(Bounds::from_corners(p(0., 20.), p(40., 80.)))
        );
        assert!(drag_rect(p(5., 30.), p(7., 33.), viewport).is_none());
        assert_eq!(
            drag_rect(p(5., 30.), p(5., 60.), viewport)
                .unwrap()
                .size
                .width,
            px(1.)
        );
    }

    #[test]
    fn box_updates_all_hits_and_preserves_hidden_and_adjacent_choices() {
        let mut selected = BTreeSet::from([2, 99]);
        let hits = [
            (1, Bounds::from_corners(p(0., 0.), p(10., 10.))),
            (2, Bounds::from_corners(p(10., 0.), p(20., 10.))),
            (3, Bounds::from_corners(p(0., 10.), p(10., 20.))),
        ];
        let rect = Bounds::from_corners(p(5., 5.), p(10., 15.));
        assert!(apply_box(&mut selected, &hits, rect, true));
        assert_eq!(selected, BTreeSet::from([1, 2, 3, 99]));
        assert!(!apply_box(&mut selected, &hits, rect, true));
        assert!(apply_box(&mut selected, &hits, rect, false));
        assert_eq!(selected, BTreeSet::from([2, 99]));
    }

    #[test]
    fn drag_across_recycled_rows_uses_filtered_order_and_column() {
        let medals: Vec<_> = (1..=500).map(|anchor| Medal { anchor, ..Default::default() }).collect();
        let visible: Vec<_> = (0..500).step_by(2).collect();
        let rect = Bounds::from_corners(p(11., 0.), p(16., 8.));
        let mut selected = BTreeSet::from([2, 498]);
        for (start, last, add) in [(1, 101, true), (101, 1, false)] {
            let hits = [(last, Bounds::from_corners(p(0., 0.), p(10., 10.))),
                        (last+2, Bounds::from_corners(p(10., 0.), p(20., 10.)))];
            let targets = super::extend_drag(start, 2, &visible, &medals, &hits, rect);
            assert!(apply_box(&mut selected, &targets, rect, add));
            let mut expected = BTreeSet::from([2, 498]);
            if add { expected.extend((3..=103).step_by(4)); }
            assert_eq!(selected, expected);
        }
    }

    #[test]
    fn multiple_highlights_use_the_same_day_and_selection_as_filters() {
        let state = WallSelection {
            highlights: vec![Filter::Lit, Filter::Live, Filter::NoFeed, Filter::Selected],
            drag: None,
        };
        let medal = Medal {
            anchor: 42,
            live: Some(1),
            lit: Some(true),
            feed_day: 8,
            ..Default::default()
        };
        let selected = BTreeSet::from([42]);
        assert_eq!(
            state
                .matches(&medal, &selected, 8)
                .map(|(f, _)| f)
                .collect::<Vec<_>>(),
            [Filter::Selected, Filter::Live, Filter::Lit]
        );
        assert_eq!(state.matches(&medal, &selected, 9).count(), 4);
        assert_eq!(
            WallSelection::default()
                .matches(&medal, &selected, 9)
                .count(),
            0
        );
    }
}
