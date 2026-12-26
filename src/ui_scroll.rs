//! 共用的滚动视口组合方式。
//!
//! 滚动条必须与滚动内容作为兄弟元素，不能放入 overflow_y_scroll 内容内部。
//! 否则命中区域会随内容移动，滚动后拖动滑块时，指针坐标会映射到错误的滚动位置。

use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        scroll::{Scrollbar, ScrollbarHandle},
        ActiveTheme, Sizable,
    },
    prelude::*,
    *,
};

/// 最小字号下 0.75rem 只有 9 个逻辑像素，轨道的点击范围也必须放得下。
pub(crate) const TRACK_WIDTH: Pixels = px(9.);
pub(crate) const GUTTER_REM: f32 = 0.75;

/// 在组件主题同步之后调整底层样式，让长菜单、多行输入框也使用同宽的窄轨道。
pub(crate) fn apply_scrollbar_theme(cx: &mut App) {
    let bar = &mut gpui_kit::base::Theme::global_mut(cx).scrollbar;
    let styles = bar
        .styles()
        .clone()
        .track(|track| track.width(TRACK_WIDTH))
        .thumb(|thumb| thumb.width(px(4.)).inset(px(2.)))
        .thumb_hover(|thumb| thumb.width(px(6.)))
        .thumb_active(|thumb| thumb.width(px(6.)));
    *bar = bar.clone().with_styles(styles);
}

#[cfg(test)]
thread_local! {
    pub(crate) static BUILT_ITEMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_HEIGHT: std::cell::Cell<Option<Pixels>> = const { std::cell::Cell::new(None) };
    pub(crate) static TEST_WIDTH: std::cell::Cell<Option<Pixels>> = const { std::cell::Cell::new(None) };
    pub(crate) static DIALOG_SCROLL: std::cell::Cell<Option<ScrollHandle>> = const { std::cell::Cell::new(None) };
}

/// 列表每项是一整行，卡片按列数分组。屏外只有高度估计，实际行高由 GPUI 测量。
pub struct LazyRows<K = ()> {
    pub state: ListState,
    // columns 是上次布局列数；saved 是挂起前位置，anchor 是换数据前首项的稳定业务标识。
    // 数据重排时先用标识查找新下标，再用新列数换算行号。单靠像素偏移无法跟随同一条记录。
    columns: usize,
    estimate: Pixels,
    saved: Option<ListOffset>,
    anchor: Option<K>,
}

impl<K> Default for LazyRows<K> {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(100.)),
            columns: 1,
            estimate: px(0.),
            saved: None,
            anchor: None,
        }
    }
}

impl<K> LazyRows<K> {
    pub fn top(&mut self) {
        // 主动翻页或清筛选代表用户要求从头阅读，同时放弃旧位置和业务锚点。
        self.anchor = None;
        self.saved = None;
        self.state.scroll_to(ListOffset::default());
    }

    /// 替换数据前记下首行第一项。连续更新或挂起时，保留上次实际绘制的位置。
    pub fn remember(&mut self, key_at: impl FnOnce(usize) -> Option<K>) {
        // 顶部不记锚点，让新数据自然出现在最前；已有锚点时不再被连续后台刷新覆盖。
        let top = self.saved.unwrap_or_else(|| self.state.logical_scroll_top());
        if self.anchor.is_none() && top != ListOffset::default() {
            self.anchor = key_at(top.item_ix * self.columns);
        }
    }

    /// 无表头的记录页先用旧列数推算原数据下标，再按记录标识查找新下标，最后换算成新行号。
    /// 若记录已离开当前页，沿用 prepare 根据列数和行数调整后的位置。
    pub fn prepare_anchored(
        &mut self, len: usize, columns: u16, estimate: Pixels,
        locate: impl FnOnce(K, usize) -> Option<usize>,
    ) -> usize {
        // 定位闭包获得旧首项下标，可用于快速验证或回退查找；找到后仍需按新列数转换成行号。
        let top = self.saved.unwrap_or_else(|| self.state.logical_scroll_top());
        let index = self.anchor.take().and_then(|key| locate(key, top.item_ix * self.columns));
        let rows = self.prepare(len, columns, estimate, false);
        if let Some(index) = index.filter(|&i| i < len) {
            let target = ListOffset { item_ix: index / self.columns, ..top };
            if target != self.state.logical_scroll_top() {
                self.state.scroll_to(target);
            }
        }
        rows
    }

    /// 挂起时释放逐行布局信息，单独保存逻辑位置，下一次准备列表时再恢复。
    pub fn suspend(&mut self) {
        self.saved = Some(self.state.logical_scroll_top());
        self.state.reset(0);
    }

    /// 勋章墙将操作区和页尾各作为一项，仍共用一个滚动条。返回值只算数据行，排除这两项。
    pub fn prepare(&mut self, len: usize, columns: u16, estimate: Pixels, bookends: bool) -> usize {
        // bookends 同时加入头尾两项；换列时先排除头部偏移，数据缩短时再夹紧到最后一个有效项。
        // 尺寸和数量不变时保留 GPUI 已测行高，避免每次渲染都丢失深滚动的布局缓存。
        let columns = usize::from(columns.max(1));
        let rows = len.div_ceil(columns);
        let header = usize::from(bookends);
        let count = rows + 2 * header;
        if self.saved.is_some()
            || self.state.item_count() != count
            || self.columns != columns
            || self.estimate != estimate
        {
            let mut top = self
                .saved
                .take()
                .unwrap_or_else(|| self.state.logical_scroll_top());
            if top.item_ix >= header && self.columns != columns {
                // 窗口调整列数时，继续显示原首行中的第一项。
                top.item_ix = header + (top.item_ix - header) * self.columns / columns;
                top.offset_in_item = px(0.);
            }
            if top.item_ix >= count {
                top = ListOffset {
                    item_ix: count.saturating_sub(1),
                    offset_in_item: px(0.),
                };
            }
            self.state.reset_with_uniform_height(count, estimate);
            self.state.scroll_to(top);
            self.columns = columns;
            self.estimate = estimate;
        }
        rows
    }

    pub fn render(
        &self,
        render_row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Div {
        // 虚拟列表按视口需要调用 render_row；固定外层视口给滚动条提供不随内容移动的命中区域。
        let state = self.state.clone();
        let width = state.viewport_bounds().size.width;
        let estimate = self.estimate;
        let viewport = div().size_full();
        #[cfg(test)]
        let viewport = viewport
            .when_some(TEST_WIDTH.get(), |v, w| v.w(w).flex_shrink_0())
            .when_some(TEST_HEIGHT.get(), |v, h| v.h(h).flex_shrink_0());
        viewport
            .child(list(state.clone(), render_row).size_full())
            .on_children_prepainted(move |_, _, _| {
                // 首帧和宽度变化时 GPUI 会清空屏外估计，补回后才能直接拖到末尾。
                if state.viewport_bounds().size.width != width {
                    state.clone().with_uniform_item_height(estimate);
                }
            })
    }
}

/// 将从零开始的数据行号换算为切片范围。末行可以不满一排，超出数据末尾时返回空范围。
pub fn row_range(row: usize, columns: u16, len: usize) -> std::ops::Range<usize> {
    let columns = usize::from(columns.max(1));
    let start = (row * columns).min(len);
    start..(start + columns).min(len)
}

// 将描边向视口外扩展，内沿恰好落在内容边界；矩形裁剪后仅四角可见。
// 不给滚动内容增加 padding，也不改变虚拟行测量或滚动条命中位置。
pub fn viewport_corners(surface: Option<Hsla>) -> impl IntoElement + Styled {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let radius = (window.rem_size() * if surface.is_some() { 0.75 } else { 0.5 })
                .min(bounds.size.width * 0.5)
                .min(bounds.size.height * 0.5);
            if radius <= px(0.) {
                return;
            }
            let color = surface.unwrap_or_else(|| cx.theme().background);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(
                    outline(bounds.dilate(radius), color, Default::default())
                        .corner_radii(radius * 2.)
                        .border_widths(radius),
                );
            });
        },
    )
    .absolute()
    .inset_0()
}

/// 为已经配置好滚动行为的内容包裹固定的滚动条层，本函数不替内容启用滚动。
///
/// scrollbar_id 必须由调用方显式提供，以区分多个独立滚动句柄，避免元素身份冲突。
pub fn with_vertical_scrollbar(
    viewport_id: impl Into<ElementId>,
    scrollbar_id: impl Into<ElementId>,
    scroll_handle: &(impl ScrollbarHandle + Clone),
    content: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id(viewport_id)
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .pr(rems(GUTTER_REM))
        .overflow_hidden()
        .child(content)
        // 不包裹滚动内容，以免影响弹窗按内容收紧、列表测高和滚轮事件。
        // 仅把滚动条限制在右侧留白中，悬停变粗或淡出也不会改变列宽。
        .child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(TRACK_WIDTH)
                .overflow_hidden()
                // 分离后轨道不再覆盖正文，指针留在滑块上时也要能继续滚动同一视口。
                .child(gpui_kit::base::ScrollableMask::new(
                    Axis::Vertical,
                    scroll_handle,
                ))
                .child(
                    Scrollbar::vertical(scroll_handle)
                        .id(scrollbar_id)
                        .viewport_from_layout(),
                ),
        )
}

/// 非虚拟内容：每个视口独立管理元素身份，滚动条按本帧布局判断是否溢出。
pub fn scroll_area(id: &'static str, scroll: &ScrollHandle, content: Div) -> Stateful<Div> {
    with_vertical_scrollbar(
        id,
        format!("{id}-scrollbar"),
        scroll,
        content
            // 内容节点也必须随视口区分；弹窗覆盖页面时，底层页面和弹窗
            // 会同时出现在无障碍树中，固定的 "content" 会造成节点 ID 冲突。
            .id(format!("{id}-content"))
            .flex_auto()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll),
    )
}

/// 弹窗正文按内容收紧，达到上限后只滚动正文，不挤走标题和操作按钮。
pub fn dialog_scroll_area(
    id: &'static str,
    scroll: &ScrollHandle,
    max_height: Pixels,
    content: Div,
) -> Stateful<Div> {
    #[cfg(test)]
    DIALOG_SCROLL.set(Some(scroll.clone()));
    scroll_area(id, scroll, content)
        .flex_initial()
        .max_h(max_height)
        .child(viewport_corners(None).right(rems(GUTTER_REM)))
}

/// 普通页面和虚拟列表共用回到顶部操作。
pub fn page_viewport(
    viewport_id: impl Into<ElementId>,
    scrollbar_id: impl Into<ElementId>,
    scroll: &(impl ScrollbarHandle + Clone),
    content: impl IntoElement,
) -> Stateful<Div> {
    with_vertical_scrollbar(viewport_id, scrollbar_id, scroll, content).when(
        scroll.offset().y <= px(-240.),
        |viewport| {
            let scroll = scroll.clone();
            // 留出右侧滚动条和底部操作行（如勋章墙的清除按钮）。
            viewport.child(
                div().absolute().right_5().bottom_16().occlude().child(
                    Button::new("back-to-top")
                        .primary()
                        .with_size(px(40.))
                        .rounded_full()
                        .shadow_md()
                        .icon(IconName::ChevronUp)
                        .accessibility_label("回到顶部")
                        .tooltip("回到顶部")
                        .on_click(move |_, window, _| {
                            scroll.set_offset(point(px(0.), px(0.)));
                            window.refresh();
                        }),
                ),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{px, row_range, LazyRows, ListOffset, GUTTER_REM, TRACK_WIDTH};

    #[test]
    fn scrollbar_track_fits_smallest_content_gutter() {
        let rem = px(crate::model::MIN_UI_FONT_SIZE as f32);
        assert!(TRACK_WIDTH <= rem * GUTTER_REM);
    }

    #[test]
    fn lazy_rows_cover_each_item_once_including_partial_last_row() {
        for len in [0, 1, 5, 6, 7, 1000, 10_003] {
            for columns in 1..=6 {
                let mut list = LazyRows::<()>::default();
                let rows = list.prepare(len, columns, px(120.), false);
                assert_eq!(list.state.item_count(), rows);
                assert!((0..rows)
                    .flat_map(|i| row_range(i, columns, len))
                    .eq(0..len));
                assert!(row_range(rows, columns, len).is_empty());
            }
        }
    }

    #[test]
    fn deep_scroll_survives_refresh_and_suspension_then_clamps_on_shrink() {
        let mut list = LazyRows::<()>::default();
        list.prepare(1000, 1, px(90.), false);
        let top = ListOffset {
            item_ix: 893,
            offset_in_item: px(30.),
        };
        list.state.scroll_to(top);
        list.prepare(1001, 1, px(90.), false);
        assert_eq!(list.state.logical_scroll_top(), top);
        list.suspend();
        assert_eq!(list.state.item_count(), 0);
        list.prepare(1001, 1, px(90.), false);
        assert_eq!(list.state.logical_scroll_top(), top);
        list.prepare(3, 1, px(90.), false);
        assert_eq!(
            list.state.logical_scroll_top(),
            ListOffset {
                item_ix: 2,
                offset_in_item: px(0.)
            }
        );
        list.prepare(0, 1, px(90.), false);
        assert_eq!(list.state.logical_scroll_top(), ListOffset::default());
    }

    #[test]
    fn stable_position_survives_reorder_resize_suspend_and_removal() {
        for columns in [1, 4] {
            let mut list = LazyRows::<usize>::default();
            let mut ids: Vec<_> = (0..1000).collect();
            list.prepare(ids.len(), columns, px(100.), false);
            list.remember(|_| panic!("顶部应显示新数据"));
            let top = ListOffset { item_ix: 51, offset_in_item: px(17.) };
            list.state.scroll_to(top);
            let expected = top.item_ix * usize::from(columns);
            list.remember(|i| ids.get(i).copied());
            ids.rotate_right(7);
            list.remember(|_| panic!("连续更新不得覆盖原锚点"));
            list.prepare_anchored(ids.len(), columns, px(100.), |key, old| {
                assert_eq!((key, old), (expected, expected));
                ids.iter().position(|&id| id == key)
            });
            let moved = list.state.logical_scroll_top();
            assert_eq!(moved.item_ix, (expected + 7) / usize::from(columns));
            assert_eq!(moved.offset_in_item, top.offset_in_item);
            let first = ids[moved.item_ix * usize::from(columns)];
            list.remember(|i| ids.get(i).copied());
            list.suspend();
            ids.insert(0, 1001);
            list.prepare_anchored(ids.len(), 3, px(120.), |key, _| ids.iter().position(|&id| id == key));
            let restored = list.state.logical_scroll_top();
            assert!(ids[row_range(restored.item_ix, 3, ids.len())].contains(&first));
            assert_eq!(restored.offset_in_item, top.offset_in_item);
            list.remember(|i| ids.get(i).copied());
            list.prepare_anchored(6, 3, px(120.), |_, _| None);
            assert_eq!(list.state.logical_scroll_top().item_ix, 1);
            list.remember(Some);
            list.top();
            list.prepare_anchored(1000, 1, px(90.), |_, _| panic!("主动翻页应重置锚点"));
            assert_eq!(list.state.logical_scroll_top(), ListOffset::default());
        }
    }

    #[test]
    fn medal_grid_preserves_data_anchor_and_keeps_both_controls_reachable() {
        let mut list = LazyRows::<()>::default();
        assert_eq!(list.prepare(1000, 3, px(320.), true), 334);
        assert_eq!(list.state.item_count(), 336);
        list.state.scroll_to(ListOffset {
            item_ix: 12,
            offset_in_item: px(90.),
        });
        list.prepare(1000, 5, px(320.), true);
        let top = list.state.logical_scroll_top();
        assert_eq!(top.offset_in_item, px(0.));
        assert!(row_range(top.item_ix - 1, 5, 1000).contains(&33));
        list.top();
        list.prepare(0, 5, px(320.), true);
        assert_eq!(list.state.item_count(), 2);
        assert_eq!(list.state.logical_scroll_top(), ListOffset::default());
    }
}
