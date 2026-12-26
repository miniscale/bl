//! 勋章墙的手动任务范围、边框高亮与框选。松开时才写选择草稿，避免「已选择」视图在拖动中重排。
//! 高亮复用分类筛选条件，只改变边框。框选使用筛选后的顺序和本帧的卡片边界，滚动后也能跨行选择。
//! 手动任务范围、持久化名单和拖动草稿各自独立；弹幕预览还要固定文字、日期、版本和明确列出的收件人。
use super::*;
use gpui_kit::component::WindowExt as _;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

#[cfg(test)]
thread_local! {
    static DANMAKU_TEST_ROWS: RefCell<Vec<(u64, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
    static DANMAKU_TEST_FOOTER: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
    static DANMAKU_TEST_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DANMAKU_TEST_SCROLL: RefCell<Option<ListState>> = const { RefCell::new(None) };
}

// “当前筛选”指完整搜索结果，不仅是已绘制的视口；切换范围不改草稿，也不影响快捷/自动点赞的保存名单。
impl TaskScope {
    fn label(self) -> &'static str {
        match self {
            Self::Filtered => "当前筛选内已选",
            Self::AllSelected => "全部已选",
        }
    }

    fn targets(self, view: &MedalState, visible: &[usize], day: u64) -> TaskTargets {
        // 先与已选集合相交，再交由 TaskTargets 绑定完整快照版本；开始批次前会在共享状态锁内再次核对。
        let anchors = match self {
            Self::Filtered => visible
                .iter()
                .map(|&i| view.medals[i].anchor)
                .filter(|id| view.selected.contains(id))
                .collect(),
            Self::AllSelected => view.selected.clone(),
        };
        TaskTargets::new(view, day, anchors)
    }
}

// hidden 仅标记该主播在当前筛选外；名单按整墙顺序生成，不以名称或当前虚拟行位置作身份。
#[derive(Debug, PartialEq, Eq)]
struct Recipient {
    anchor: u64,
    name: String,
    hidden: bool,
    live: u64,
    progress: (u64, u64),
    offline_at: Option<u64>,
}

// 派生等值比较供确认按钮复核整个预览：文字、手动范围、候选身份和快照版本任一变化都要求重新预览。
#[derive(Debug, PartialEq, Eq)]
struct DanmakuPreview {
    scope: TaskScope,
    targets: TaskTargets,
    message: String,
    recipients: Vec<Recipient>,
    live: usize,
    unknown: usize,
    completed: usize,
    unqueried: usize,
    missing_task: usize,
}

fn danmaku_done(row: &Medal, day: u64) -> bool {
    // 接口已接受的展示下限也能阻止重复发送；不把它反向当作官方确认完成的证据。
    let done = |task: &Option<medal::Progress>| {
        task.as_ref()
            .is_some_and(|p| p.done || p.current >= p.target)
    };
    row.task_day == day
        && (done(&row.tasks.danmaku)
            || row.local_danmaku_day == Some(day) && done(&row.official_danmaku))
}

impl DanmakuPreview {
    fn all_selected(view: &MedalState, visible: &[usize], day: u64, message: &str) -> Result<Self> {
        // 弹幕任务按完整勾选名单预览，不受勋章墙当前分类或搜索词影响。
        Self::new(view, visible, day, TaskScope::AllSelected, message)
    }

    fn new(
        view: &MedalState,
        visible: &[usize],
        day: u64,
        scope: TaskScope,
        message: &str,
    ) -> Result<Self> {
        // 预览只纳入明确未开播或轮播的目标，未知状态单独计数，不能当成离线候选。
        let message = message.trim();
        medal::validate_message(message)?;
        let mut targets = scope.targets(view, visible, day);
        let (mut live, mut unknown) = (0, 0);
        let (mut completed, mut unqueried, mut missing_task) = (0, 0, 0);
        let mut recipients = Vec::new();
        for (index, row) in view.medals.iter().enumerate() {
            if !targets.anchors.contains(&row.anchor) {
                continue;
            }
            if danmaku_done(row, day) {
                completed += 1;
                continue;
            }
            // 点赞或房间变化后允许预览，发送前后台会复查。弹幕提交后待复核仍排除。
            if row.task_day != day || !(row.detail_verified || row.danmaku_preview_only) {
                unqueried += 1;
                continue;
            }
            let Some(progress) = &row.tasks.danmaku else {
                missing_task += 1;
                continue;
            };
            match row.live {
                Some(status @ (0 | 2)) => recipients.push(Recipient {
                    anchor: row.anchor,
                    name: crate::model::host_name(&row.name).to_owned(),
                    // visible_indices 按墙上的下标升序返回所有匹配项。
                    hidden: visible.binary_search(&index).is_err(),
                    live: status,
                    progress: (progress.current, progress.target),
                    offline_at: row.stream_times.last_offline,
                }),
                Some(1) => live += 1,
                _ => unknown += 1,
            }
        }
        // 仅提交预览列出的主播。后台再刷新墙时，即便其他主播刚刚下播，也不能补进本轮。
        targets.anchors = recipients.iter().map(|row| row.anchor).collect();
        Ok(Self {
            scope,
            targets,
            message: message.into(),
            recipients,
            live,
            unknown,
            completed,
            unqueried,
            missing_task,
        })
    }

    fn selected_targets(&self, selected: &BTreeSet<u64>) -> TaskTargets {
        // 本次勾选只能缩小不可变候选计划，不能补进名单外或明确排除的主播。
        let mut targets = self.targets.clone();
        targets.anchors.retain(|anchor| selected.contains(anchor));
        targets
    }

    fn initial_selection(&self) -> BTreeSet<u64> {
        self.recipients.iter().map(|row| row.anchor).collect()
    }
}

fn set_recipient_selected(selected: &mut BTreeSet<u64>, anchor: u64, checked: bool) {
    if checked {
        selected.insert(anchor);
    } else {
        selected.remove(&anchor);
    }
}

impl MedalPanel {
    pub(super) fn scope_controls(
        &self,
        visible: usize,
        hidden: usize,
        c: Colors,
        cx: &Context<Self>,
    ) -> Div {
        let all = self.task_scope == TaskScope::AllSelected;
        let mut controls = row().flex_wrap().items_center().gap_2().text_xs();
        controls = controls.child(label("手动任务范围").text_color(c.muted));
        for (scope, count) in [
            (TaskScope::Filtered, visible),
            (TaskScope::AllSelected, visible + hidden),
        ] {
            let active = self.task_scope == scope;
            let button = Button::new(("medal-scope", scope as usize)).small().compact().ghost()
                .label(format!("{} {count}", scope.label()))
                .toggled(active)
                .bg(if active { c.tint } else { c.panel })
                .text_color(if active { c.accent } else { c.muted })
                .disabled(self.busy() || self.closing)
                .tooltip(match scope {
                    TaskScope::Filtered => "查询和点赞只处理符合当前分类与搜索的已选主播，包括未滚动到的结果。任务弹幕预览始终检查全部已勾选主播。",
                    TaskScope::AllSelected => "查询和点赞包含筛选外的勾选。任务弹幕预览始终检查全部已勾选主播；保存选择、快捷和自动点赞的名单不受此开关影响。",
                })
                .on_click(cx.listener(move |panel, _, _, cx| {
                    if panel.task_scope != scope {
                        panel.task_scope = scope;
                        panel.publish_filters(cx);
                    }
                }));
            controls = controls.child(button);
        }
        if hidden > 0 {
            controls = controls.child(if all {
                label(format!("包含筛选外 {hidden} 位")).text_color(c.amber)
            } else {
                label(format!("筛选外 {hidden} 位保留勾选，本次跳过")).text_color(c.muted)
            });
        }
        controls
    }

    pub(super) fn start_selected(&mut self, action: Action, cx: &mut Context<Self>) {
        let day = medal::beijing_day(crate::model::now());
        let targets = self
            .task_scope
            .targets(&self.view, &self.visible_indices(cx, day), day);
        self.start(action, Some(targets), cx);
    }

    fn danmaku_plan(&self, cx: &App) -> Result<DanmakuPreview> {
        let day = medal::beijing_day(crate::model::now());
        let visible = self.visible_indices(cx, day);
        DanmakuPreview::all_selected(&self.view, &visible, day, &self.message.read(cx).value())
    }

    pub(super) fn preview_danmaku(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview || self.suspended || self.closing || self.busy() {
            return;
        }
        let plan = match self.danmaku_plan(cx) {
            Ok(plan) => Rc::new(plan),
            Err(error) => return self.feedback(Err(error), "", cx),
        };
        let count = plan.recipients.len();
        let hidden = plan.recipients.iter().filter(|row| row.hidden).count();
        let account_name = self.view.account.trim().to_owned();
        let owner = cx.weak_entity();
        let rows = RefCell::new(crate::ui_scroll::LazyRows::<()>::default());
        let chosen = Rc::new(RefCell::new(plan.initial_selection()));
        // 对话框持有不可变计划，列表只虚拟绘制可见收件人；确认时重新生成计划，避免长时间停留后误用旧范围。
        window.open_dialog(cx, move |dialog, window, cx| {
            let owner = owner.clone();
            let plan = plan.clone();
            let chosen = chosen.clone();
            let c = Colors::new(cx);
            let font = cx.theme().font_size;
            // 对话框每次重绘均从本次勾选计算数量和按钮禁用状态，避免显示初始值。
            let chosen_count = chosen.borrow().len();
            #[cfg(test)]
            DANMAKU_TEST_COUNT.set(chosen_count);
            let dialog = dialog.title("确认发送任务弹幕？")
                .width((font * 35.).min(window.viewport_size().width * 0.9))
                .child(label(format!("账号 {} · {} · 候选 {count} 位 · 本次选择 {chosen_count} 位",
                    if account_name.is_empty() { "未知账号" } else { &account_name }, plan.scope.label())).text_sm())
                .child(div().p_3().bg(c.soft).rounded_lg().text_color(c.ink).child(label(plan.message.clone())))
                .child(label(format!("已排除任务完成 {} 位、直播中 {} 位、状态未知 {} 位", plan.completed, plan.live, plan.unknown)).text_xs().text_color(c.muted))
                .child(label(format!("任务待查 {} 位、无弹幕任务 {} 位", plan.unqueried, plan.missing_task)).text_xs().text_color(c.muted))
                .when(plan.unqueried > 0, |d| d.child(label("部分主播今日未查询或弹幕进度待复核，请点“查询任务”后重新预览。").text_sm().text_color(c.amber)))
                .when(hidden > 0, |d| d.child(label(format!("候选中包含筛选外 {hidden} 位主播")).text_sm().text_color(c.amber)));
            let dialog = if count == 0 {
                dialog.child(label("没有可选主播：仅展示任务范围内当日已查询、弹幕任务未完成且未开播或轮播的主播。未查询时请先点“查询任务”。"))
            } else {
                let mut rows = rows.borrow_mut();
                let row_height = font * 3.5;
                rows.prepare(count, 1, row_height, false);
                #[cfg(test)]
                DANMAKU_TEST_SCROLL.with_borrow_mut(|state| *state = Some(rows.state.clone()));
                let snapshot = plan.clone();
                let selected = chosen.clone();
                let selection_owner = owner.clone();
                let list = rows.render(move |i, _, _| {
                    let row = &snapshot.recipients[i];
                    let anchor = row.anchor;
                    let selected = selected.clone();
                    let selection_owner = selection_owner.clone();
                    let checked = selected.borrow().contains(&anchor);
                    let live = match row.live {
                        0 => "未开播",
                        2 => "轮播",
                        _ => "未知",
                    };
                    let (current, target) = row.progress;
                    let offline_at = crate::model::local_timestamp(row.offline_at);
                    let checkbox = Checkbox::new(("medal-danmaku-recipient", anchor)).checked(checked)
                        .flex_shrink_0()
                        .accessibility_label(format!("本次选择主播 · {} · UID {anchor} · {live} · 弹幕进度 {current}/{target}", row.name))
                        .on_change(move |value, window, cx| {
                            set_recipient_selected(&mut selected.borrow_mut(), anchor, *value);
                            let _ = selection_owner.update(cx, |_, cx| cx.notify());
                            window.refresh();
                        });
                    // 记录真实 Checkbox 子项边界，而非整行中心，确保重复勾选确实命中控件。
                    #[cfg(test)]
                    let checkbox = div().on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            DANMAKU_TEST_ROWS.with_borrow_mut(|items| items.push((anchor, *bounds)));
                        }
                    }).child(checkbox);
                    // label 的身份包含调用点及文本；相同状态/进度会重复，须先按主播 UID 隔离整行子树。
                    let item = div()
                        .pl_2().pr_1().py_1().h(row_height).text_sm().flex().items_center().gap_2()
                        .child(checkbox)
                        .child(col().flex_1().min_w_0().gap_1()
                            .child(div().truncate().text_color(if row.hidden { c.amber } else { c.ink })
                                .child(label(format!("{}{} · UID {anchor}", if row.hidden { "[筛选外] " } else { "" }, row.name))))
                            .child(div().text_xs().text_color(c.muted).child(label(format!("{live} · 下播时间：{} · 弹幕任务 {current}/{target} · 未完成",
                                if offline_at.is_empty() { "暂无记录" } else { &offline_at })))));
                    item.id(("medal-danmaku-row", anchor)).into_any_element()
                });
                let height = (row_height * count.min(6) as f32).min(window.viewport_size().height * 0.28);
                dialog.child(crate::ui_scroll::with_vertical_scrollbar(
                    "medal-recipients", "medal-recipients-scrollbar", &rows.state, list,
                ).flex_none().h(height))
                .child(label(format!("仅向勾选的未开播或轮播主播发送。按任务缺口逐条发送，每位最多 {} 条。已完成或开播时跳过。", medal::MAX_DANMAKU_PER_HOST))
                    .text_sm().text_color(c.muted))
            };
            let footer = row().flex_wrap().justify_end()
                .child(Button::new("medal-send-cancel").label("取消").on_click(|_, w, cx| w.close_dialog(cx)))
                .child(Button::new("medal-send-confirm").primary().label("确认发送").disabled(chosen_count == 0)
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let _ = owner.update(cx, |panel, cx| {
                            let selected = chosen.borrow().clone();
                            if panel.suspended || panel.closing || panel.busy() || selected.is_empty() { return; }
                            if !panel.danmaku_plan(cx).is_ok_and(|current| current == *plan) {
                                return panel.feedback(Err(anyhow::anyhow!("弹幕内容或任务范围已变化，请重新预览")), "", cx);
                            }
                            panel.start(Action::Danmaku(plan.message.clone()), Some(plan.selected_targets(&selected)), cx);
                        });
                    }));
            #[cfg(test)]
            let footer = footer.on_children_prepainted(|bounds, _, _| {
                DANMAKU_TEST_FOOTER.with_borrow_mut(|items| *items = bounds);
            });
            dialog.footer(footer)
        });
    }
}

#[cfg(test)]
#[path = "medal_danmaku_ui_tests.rs"]
mod danmaku_ui_tests;

// 高亮是显示偏好，drag 是本次按下到松手的短期状态；拖动中不提前修改共享 selected。
#[derive(Default)]
pub(super) struct WallSelection {
    pub(super) highlights: Vec<Filter>,
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
    // 保存起始行首位主播的 UID 来定位行。实际选中哪些列由拖动矩形决定，起点可以落在这一行的任意列。
    first_anchor: u64,
    start: Point<Pixels>,
    end: Point<Pixels>,
    scroll_offset: Point<Pixels>,
    // 按下时就根据 Shift 键确定加入或移除，拖动中松开按键不会改变操作方向。
    add: bool,
}

/// 每帧由各行在预绘制时登记子项的主播 UID 和实际边界，供同一视口的松手回调读取。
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
    // 两个方向都不足四像素时视作点击，避免按复选框时轻微移动便触发框选。
    if rect.size.width.max(rect.size.height) < px(4.) {
        return None;
    }
    // 纯水平、垂直拖动也应有可见宽度。绘制区域限制在视口内。
    rect.size.width = rect.size.width.max(px(1.));
    rect.size.height = rect.size.height.max(px(1.));
    let rect = rect.intersect(&viewport);
    (!rect.is_empty()).then_some(rect)
}

// 起始行仍有实测边界时直接做相交检查。跨屏拖动时，虚拟列表可能已回收起始行，需要补出中间的命中项。
fn extend_drag(
    first_anchor: u64,
    columns: u16,
    visible: &[usize],
    medals: &[Medal],
    hits: &[(u64, Bounds<Pixels>)],
    rect: Bounds<Pixels>,
) -> Vec<(u64, Bounds<Pixels>)> {
    // 起始行仍在视口时仅使用本帧实测边界；只有它被回收后，才根据筛选顺序和已命中的列补足跨屏区间。
    let mut result = hits.to_vec();
    if hits.iter().any(|(id, _)| *id == first_anchor) {
        return result;
    }
    let cols = usize::from(columns.max(1));
    // 行列号要从筛选结果中的位置计算。起始主播已被筛掉时放弃本次操作，避免误选同一位置上的其他主播。
    let positions: HashMap<_, _> = visible
        .iter()
        .enumerate()
        .map(|(pos, &i)| (medals[i].anchor, pos))
        .collect();
    let Some(&start) = positions.get(&first_anchor) else {
        return Vec::new();
    };
    let mut span = start / cols..=start / cols;
    let mut selected_columns = BTreeSet::new();
    for (id, bounds) in hits {
        if !rect.intersects(bounds) {
            continue;
        }
        if let Some(&pos) = positions.get(id) {
            let row = pos / cols;
            span = row.min(*span.start())..=row.max(*span.end());
            selected_columns.insert(pos % cols);
        }
    }
    // 以当前实际命中的列贯穿起止行。补出的项直接使用选框作为边界，末行不存在的列由下标检查跳过。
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
    // 相交判定由 Bounds 实现：仅贴住边缘不等于有效面积相交；不命中的隐藏项与相邻项都保留原选择。
    let mut changed = false;
    for &(anchor, ref item) in hits {
        if rect.intersects(item) {
            // 补出的项可能和实测项重合，集合的插入和移除可以重复执行。即使前一项已改变，也要处理余下所有项。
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
    pub(super) fn new(highlights: &[Filter]) -> Self {
        // 恢复偏好时按固定枚举顺序去重，并忽略“全部”，使分段颜色稳定且不会把所有卡片都高亮。
        Self {
            highlights: Filter::ALL
                .into_iter()
                .map(|(filter, _)| filter)
                .filter(|filter| *filter != Filter::All && highlights.contains(filter))
                .collect(),
            drag: None,
        }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.drag = None;
    }

    fn matches<'a>(
        &'a self,
        medal: &'a Medal,
        selected: &'a BTreeSet<u64>,
        day: u64,
    ) -> impl Iterator<Item = (Filter, &'static str)> + 'a {
        // 按控件的固定顺序分配颜色。用户先后勾选的顺序和从偏好读回的顺序都不会改变分段位置。
        Filter::ALL.into_iter().filter(move |(filter, _)| {
            self.highlights.contains(filter) && filter.matches(medal, selected, day)
        })
    }
}

fn highlight_color(filter: Filter, c: Colors) -> Hsla {
    match filter {
        Filter::Selected => c.blue,
        Filter::Live => c.green,
        Filter::NoFeed => c.amber,
        Filter::Lit => c.purple,
        Filter::All => c.line,
    }
}

fn border_segment(bounds: Bounds<Pixels>, index: usize, count: usize) -> Bounds<Pixels> {
    // 相邻区段共用同一条分界线，按总宽度直接算端点，避免反复累加小数宽度造成接缝。
    let edge = |i| bounds.left() + bounds.size.width * (i as f32 / count as f32);
    Bounds::from_corners(
        point(edge(index), bounds.top()),
        point(edge(index + 1), bounds.bottom()),
    )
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
                        .accessibility_label(title)
                        .child(div().text_color(highlight_color(filter, c)).child(title))
                        .checked(self.selection.highlights.contains(&filter))
                        .tooltip("边框颜色对应高亮选项。同时符合多项时，按这里的顺序分段显示。")
                        .on_change(cx.listener(move |panel, checked: &bool, _, cx| {
                            let active = &mut panel.selection.highlights;
                            active.retain(|item| *item != filter);
                            if *checked {
                                active.push(filter);
                            }
                            panel.publish_filters(cx);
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
        if self.selection.highlights.is_empty() {
            return item;
        }
        let colors: Vec<_> = self
            .selection
            .matches(medal, &self.view.selected, day)
            .map(|(filter, _)| highlight_color(filter, c))
            .collect();
        if colors.is_empty() {
            // 高亮开启后，普通勾选只由复选框表示，以免主题色与高亮混淆。
            return item.border_color(c.line);
        }
        // 各颜色绘制同一条完整轮廓，再用水平分区裁剪。圆角只出现在外侧，覆盖层不影响行高和框选边界。
        item.border_color(transparent_black()).child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let (outer, radius) = (bounds, window.rem_size() * 0.75);
                    for (index, &color) in colors.iter().enumerate() {
                        let mask = ContentMask {
                            bounds: border_segment(outer, index, colors.len()),
                        };
                        window.with_content_mask(Some(mask), |window| {
                            window.paint_quad(
                                outline(outer, color, Default::default())
                                    .corner_radii(radius)
                                    .border_widths(px(2.)),
                            );
                        });
                    }
                },
            )
            .absolute()
            .inset_0(),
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
        // 行 ID 只属于虚拟列表容器，卡片身份和松手后的选择目标始终用主播 UID 表达。
        if locked {
            return div().id(id);
        }
        let anchors: Vec<_> = medals.iter().map(|&i| self.view.medals[i].anchor).collect();
        let Some(&first_anchor) = anchors.first() else {
            return div().id(id);
        };
        div()
            .on_children_prepainted(move |items, _, _| {
                hits.0
                    .borrow_mut()
                    .extend(anchors.iter().copied().zip(items.iter().copied()));
            })
            .id(id)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, event: &MouseDownEvent, window, cx| {
                    // 卡片获得焦点时 GPUI 也会 prevent_default，不能据此否决空白处框选。
                    // 按钮、链接和复选框各自拦截按下事件；文字区域仍留给拖选。
                    if !gpui_kit::base::TextSelection::is_selectable_at(event.position, window, cx)
                    {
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
            // capture_any_mouse_up 在 click 派发前截获真正拖动；阻止它继续冒泡到卡片 on_click。
            // 小于阈值的纯单击没有 rectangle，仍会正常派发详情点击。
            cx.stop_propagation();
            let targets = extend_drag(
                drag.first_anchor,
                columns,
                &visible,
                &panel.view.medals,
                &hits.0.borrow(),
                rect,
            );
            // 任务或保存开始后不再接受框选；目标计算与真正写入之间仍需做下面的账号及版本校验。
            let mut state = panel.state.lock().unwrap();
            // 命中范围基于界面快照计算。共享状态若已切换账号或先更新了一版，就不能再把这批下标对应的选择写回。
            if state.uid != panel.view.uid || state.revision != panel.view.revision {
                return;
            }
            if apply_box(&mut state.selected, &targets, rect, drag.add) {
                state.revision += 1;
                panel.view.selected.clone_from(&state.selected);
                panel.view.revision = state.revision;
            }
        }));
        // 在视口内外松手都走同一回调。首次处理时已取走拖动状态，重复收到松手事件也不会提交两次。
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
    // 直接验证范围集合和几何计算，避免依赖界面截图推断屏外选项、筛选顺序或零面积命中行为。
    use super::{
        apply_box, drag_rect, point, px, set_recipient_selected, BTreeSet, Bounds, DanmakuPreview,
        Filter, Medal, MedalState, Pixels, Point, TaskScope, WallSelection,
    };
    use crate::medal::{Progress, Tasks};

    fn danmaku_candidate(anchor: u64, live: Option<u64>, day: u64) -> Medal {
        Medal {
            anchor,
            live,
            task_day: day,
            detail_verified: true,
            tasks: Tasks {
                danmaku: Some(Progress {
                    current: 1,
                    target: 3,
                    done: false,
                }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn filtered_tasks_use_the_whole_result_without_replacing_draft_or_saved_choices() {
        // 目标含第 500 位，证明当前范围覆盖完整结果；生成目标后当前草稿和已保存名单均应保持原样。
        let view = MedalState {
            medals: (1..=500)
                .map(|anchor| Medal {
                    anchor,
                    ..Default::default()
                })
                .collect(),
            selected: [1, 2, 500].into(),
            saved_selection: Some(std::sync::Arc::new([2, 3].into())),
            ..Default::default()
        };
        let visible = [0, 2, 499];
        assert_eq!(
            TaskScope::Filtered.targets(&view, &visible, 8).anchors,
            BTreeSet::from([1, 500])
        );
        assert!(TaskScope::Filtered
            .targets(&view, &[2], 8)
            .anchors
            .is_empty());
        assert_eq!(
            TaskScope::default().targets(&view, &[], 8).anchors,
            BTreeSet::from([1, 2, 500])
        );
        assert_eq!(view.selected, BTreeSet::from([1, 2, 500]));
        assert_eq!(
            view.saved_selection.as_deref(),
            Some(&BTreeSet::from([2, 3]))
        );
    }

    #[test]
    fn danmaku_preview_binds_message_and_candidates_and_marks_hidden_hosts() {
        // 同时放入离线、直播、未知与轮播状态，核对筛选外提示、去空白文字、上限和空候选计划。
        let view = MedalState {
            uid: 7,
            medals: [Some(0), Some(1), None, Some(2), Some(0)]
                .into_iter()
                .enumerate()
                .map(|(i, live)| danmaku_candidate(i as u64 + 1, live, 8))
                .collect(),
            selected: [1, 2, 3, 4].into(),
            ..Default::default()
        };
        let preview = |scope, text: &str| DanmakuPreview::new(&view, &[0, 1, 2, 4], 8, scope, text);
        let plan = preview(TaskScope::Filtered, " 晚上好 ").unwrap();
        assert_eq!(plan.message, "晚上好");
        assert_eq!(plan.targets.anchors, BTreeSet::from([1]));
        assert_eq!((plan.live, plan.unknown), (1, 1));
        assert!(!plan.recipients[0].hidden);
        assert_eq!(
            (plan.recipients[0].live, plan.recipients[0].progress),
            (0, (1, 3))
        );
        let all = preview(TaskScope::AllSelected, "晚上好").unwrap();
        assert_eq!(all.targets.anchors, BTreeSet::from([1, 4]));
        assert!(all.recipients[1].hidden);
        assert_eq!(
            (all.recipients[1].live, all.recipients[1].progress),
            (2, (1, 3))
        );
        assert_ne!(plan, preview(TaskScope::Filtered, "早上好").unwrap());
        assert!(preview(TaskScope::Filtered, "  ").is_err());
        assert!(preview(TaskScope::Filtered, &"字".repeat(21)).is_err());
        let empty = DanmakuPreview::new(&view, &[1, 2], 8, TaskScope::Filtered, "晚上好").unwrap();
        assert!(empty.targets.anchors.is_empty() && empty.recipients.is_empty());
        assert_eq!(view.selected, BTreeSet::from([1, 2, 3, 4]));
    }

    #[test]
    fn danmaku_preview_uses_all_selected_hosts_even_when_filter_has_no_matches() {
        let view = MedalState {
            medals: vec![
                danmaku_candidate(1, Some(0), 8),
                danmaku_candidate(2, Some(2), 8),
            ],
            selected: [1, 2].into(),
            ..Default::default()
        };

        // 墙当前分类/搜索可以没有结果；弹幕预览仍从全部已勾选主播中找可执行任务。
        let plan = DanmakuPreview::all_selected(&view, &[], 8, "晚上好").unwrap();
        assert_eq!(plan.scope, TaskScope::AllSelected);
        assert_eq!(plan.targets.anchors, BTreeSet::from([1, 2]));
        assert!(plan.recipients.iter().all(|row| row.hidden));
    }

    #[test]
    fn danmaku_preview_marks_only_unmatched_selected_hosts_as_hidden() {
        let view = MedalState {
            medals: vec![
                danmaku_candidate(1, Some(0), 8),
                danmaku_candidate(2, Some(2), 8),
            ],
            selected: [1, 2].into(),
            ..Default::default()
        };

        // 匹配墙面筛选的主播正常显示，筛选外候选仍进入预览并被明确标注。
        let plan = DanmakuPreview::all_selected(&view, &[0], 8, "晚上好").unwrap();
        assert_eq!(plan.targets.anchors, BTreeSet::from([1, 2]));
        assert_eq!(
            plan.recipients
                .iter()
                .map(|row| row.hidden)
                .collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn danmaku_preview_keeps_queried_replay_after_like_but_not_pending_danmaku() {
        let mut row = danmaku_candidate(9, Some(2), 8);
        row.tasks.like = Some(Progress {
            current: 10,
            target: 10,
            done: true,
        });
        row.tasks.danmaku = Some(Progress {
            current: 0,
            target: 10,
            done: false,
        });
        row.detail_verified = false;
        row.danmaku_preview_only = true;
        let mut view = MedalState {
            medals: vec![row],
            selected: [9].into(),
            ..Default::default()
        };
        let plan =
            |view: &MedalState, day| DanmakuPreview::all_selected(view, &[], day, "比心").unwrap();
        assert_eq!(plan(&view, 8).recipients[0].progress, (0, 10));
        assert_eq!(plan(&view, 9).unqueried, 1);
        view.medals[0].danmaku_preview_only = false;
        assert_eq!(plan(&view, 8).unqueried, 1);
    }

    #[test]
    fn danmaku_preview_only_lists_queried_incomplete_tasks() {
        // 覆盖官方完成、计数达标、本地已接受下限、过期/未查询、无任务、开播与未知状态。
        let mut medals: Vec<_> = (1..=12)
            .map(|anchor| danmaku_candidate(anchor, Some(0), 8))
            .collect();
        medals[0].tasks.danmaku.as_mut().unwrap().done = true;
        medals[1].tasks.danmaku.as_mut().unwrap().current = 3;
        medals[2].local_danmaku_day = Some(8);
        medals[2].official_danmaku = medals[2].tasks.danmaku.clone();
        medals[2].tasks.danmaku.as_mut().unwrap().current = 3;
        medals[2].detail_verified = false;
        medals[3].task_day = 7;
        medals[3].tasks.danmaku.as_mut().unwrap().done = true;
        medals[4].detail_verified = false;
        medals[5].tasks.danmaku = None;
        medals[6].live = Some(1);
        medals[7].live = None;
        medals[8].live = Some(3);
        medals[10].live = Some(2);
        medals.push(danmaku_candidate(1_703_797_642, Some(0), 8));
        let view = MedalState {
            selected: (1..=11).chain([1_703_797_642]).collect(),
            medals,
            ..Default::default()
        };
        let visible: Vec<_> = (0..view.medals.len()).collect();
        for scope in [TaskScope::Filtered, TaskScope::AllSelected] {
            let plan = DanmakuPreview::new(&view, &visible, 8, scope, "晚上好").unwrap();
            assert_eq!(
                plan.targets.anchors,
                BTreeSet::from([10, 11, 1_703_797_642])
            );
            assert_eq!(
                plan.recipients
                    .iter()
                    .map(|row| row.anchor)
                    .collect::<Vec<_>>(),
                [10, 11, 1_703_797_642]
            );
            assert_eq!(
                (plan.completed, plan.unqueried, plan.missing_task),
                (3, 2, 1)
            );
            assert_eq!((plan.live, plan.unknown), (1, 2));
            assert!(plan
                .selected_targets(&BTreeSet::from([1, 12]))
                .anchors
                .is_empty());
            assert_eq!(
                plan.selected_targets(&BTreeSet::from([1, 10, 1_703_797_642]))
                    .anchors,
                BTreeSet::from([10, 1_703_797_642])
            );
        }
    }

    #[test]
    fn danmaku_session_selection_cannot_expand_candidates_or_mutate_wall_choices() {
        // 名单覆盖屏外第500项；本次取消、全部取消、再次勾选和名单外UID均只影响本次发送子集。
        let view = MedalState {
            uid: 7,
            revision: 42,
            medals: (1..=500)
                .map(|anchor| danmaku_candidate(anchor, Some(0), 8))
                .collect(),
            selected: [1, 2, 500].into(),
            saved_selection: Some(std::sync::Arc::new([2].into())),
            ..Default::default()
        };
        let plan = DanmakuPreview::new(&view, &[0, 499], 8, TaskScope::Filtered, "晚上好").unwrap();
        assert_eq!(plan.targets.anchors, BTreeSet::from([1, 500]));
        let mut chosen = plan.initial_selection();
        assert_eq!(chosen, BTreeSet::from([1, 500]), "确认弹窗默认勾选所有候选");
        assert_eq!(chosen.len(), 2);
        set_recipient_selected(&mut chosen, 1, false);
        assert_eq!(chosen.len(), 1, "取消一位后实时数量减少");
        assert_eq!(
            plan.selected_targets(&chosen).anchors,
            BTreeSet::from([500])
        );
        set_recipient_selected(&mut chosen, 500, false);
        assert!(chosen.is_empty(), "全部取消后实时数量归零");
        assert!(plan.selected_targets(&chosen).anchors.is_empty());
        set_recipient_selected(&mut chosen, 1, true);
        assert_eq!(chosen.len(), 1, "重新勾选后实时数量增加");
        set_recipient_selected(&mut chosen, 2, true);
        set_recipient_selected(&mut chosen, 1_703_797_642, true);
        assert_eq!(
            plan.selected_targets(&chosen).anchors,
            BTreeSet::from([1]),
            "本次勾选不能加入计划外主播"
        );
        assert_eq!(view.selected, BTreeSet::from([1, 2, 500]));
        assert_eq!(view.saved_selection.as_deref(), Some(&BTreeSet::from([2])));
        assert_eq!(
            DanmakuPreview::new(&view, &[0, 499], 8, TaskScope::Filtered, "晚上好").unwrap(),
            plan
        );
    }

    #[test]
    fn danmaku_confirmation_snapshot_changes_for_progress_status_identity_day_and_scope() {
        let view = MedalState {
            uid: 7,
            revision: 42,
            medals: vec![
                danmaku_candidate(1, Some(0), 8),
                danmaku_candidate(2, Some(2), 8),
            ],
            selected: [1, 2].into(),
            ..Default::default()
        };
        let plan = DanmakuPreview::new(&view, &[0], 8, TaskScope::Filtered, "晚上好").unwrap();
        let check_changed = |changed: &MedalState| {
            assert_ne!(
                DanmakuPreview::new(changed, &[0], 8, TaskScope::Filtered, "晚上好").unwrap(),
                plan
            );
        };
        let mut changed = view.clone();
        changed.medals[0].tasks.danmaku.as_mut().unwrap().current = 2;
        check_changed(&changed);
        changed = view.clone();
        changed.medals[0].live = Some(1);
        check_changed(&changed);
        changed = view.clone();
        changed.medals[0].detail_verified = false;
        check_changed(&changed);
        changed = view.clone();
        changed.medals[0].tasks.danmaku.as_mut().unwrap().done = true;
        check_changed(&changed);
        changed = view.clone();
        changed.uid = 9;
        check_changed(&changed);
        changed = view.clone();
        changed.revision += 1;
        check_changed(&changed);
        assert_ne!(
            DanmakuPreview::new(&view, &[0], 9, TaskScope::Filtered, "晚上好").unwrap(),
            plan
        );
        assert_ne!(
            DanmakuPreview::new(&view, &[0], 8, TaskScope::AllSelected, "晚上好").unwrap(),
            plan
        );
        assert_ne!(
            DanmakuPreview::new(&view, &[1], 8, TaskScope::Filtered, "晚上好").unwrap(),
            plan
        );
    }

    fn p(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn reverse_drag_clips_to_viewport_and_ignores_clicks() {
        // 反向拖动可裁剪出有效矩形，轻微抖动仍视作点击；纯垂直拖动则保留一像素可命中的宽度。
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
        // 选框只碰到主播 2 的边缘，主播 99 没有参与绘制。连续加入再移除后，这两项原有选择都要保留。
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
        // 只显示奇数 UID 并分成两列，第二列应为 3、7、11……。只提供末行边界，再反向框选取消，校验中间行的还原。
        let medals: Vec<_> = (1..=500)
            .map(|anchor| Medal {
                anchor,
                ..Default::default()
            })
            .collect();
        let visible: Vec<_> = (0..500).step_by(2).collect();
        let rect = Bounds::from_corners(p(11., 0.), p(16., 8.));
        let mut selected = BTreeSet::from([2, 498]);
        for (start, last, add) in [(1, 101, true), (101, 1, false)] {
            let hits = [
                (last, Bounds::from_corners(p(0., 0.), p(10., 10.))),
                (last + 2, Bounds::from_corners(p(10., 0.), p(20., 10.))),
            ];
            let targets = super::extend_drag(start, 2, &visible, &medals, &hits, rect);
            assert!(apply_box(&mut selected, &targets, rect, add));
            let mut expected = BTreeSet::from([2, 498]);
            if add {
                expected.extend((3..=103).step_by(4));
            }
            assert_eq!(selected, expected);
        }
    }

    #[test]
    fn restored_highlights_ignore_all_and_duplicate_choices() {
        // 偏好可能含乱序、重复或“全部”，恢复后只保留唯一且按控件顺序排列的具体高亮条件。
        let wall = WallSelection::new(&[Filter::Lit, Filter::All, Filter::Live, Filter::Lit]);
        assert_eq!(wall.highlights, [Filter::Live, Filter::Lit]);
        assert!(wall.drag.is_none());
    }

    #[test]
    fn highlight_segments_cover_the_same_outline_without_gaps() {
        // 用小数端点检查各段首尾衔接和最终右边界，防止分段累积误差产生缝隙或越界。
        let outer = Bounds::from_corners(p(12.5, 24.), p(301., 277.));
        for count in 1..=4 {
            let mut left = outer.left();
            for index in 0..count {
                let part = super::border_segment(outer, index, count);
                assert_eq!(part.left(), left);
                assert_eq!(part.top(), outer.top());
                assert_eq!(part.bottom(), outer.bottom());
                assert!(part.size.width > px(0.));
                left = part.right();
            }
            assert_eq!(left, outer.right());
        }
    }

    #[test]
    fn multiple_highlights_use_the_same_day_and_selection_as_filters() {
        // 保持勾选和直播状态不变，仅切换日期。昨天的获得记录不能让今天的“今日未获取”高亮消失。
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
