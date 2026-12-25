//! 中奖趋势只读取本机账本。两个周期复用同一份快照，切换时不修改历史筛选。
use super::*;
use crate::database::trends::{self as db, Day, Snapshot, Totals};
use crate::lottery_info::battery_value;
use crate::ui_layout::TrendChartMode;

// 加载、成功快照和失败说明互斥，避免旧图表与新请求的加载提示同时被当成当前数据。
enum Data {
    Loading,
    Ready(Snapshot),
    Failed(String),
}

// 周期和滚动仅属于本弹窗，既不改历史页的 Query，也不切换当前账号的监控范围。
struct Panel {
    thirty_days: bool,
    chart_mode: TrendChartMode,
    scroll: ScrollHandle,
    data: Data,
}

type Handle = Rc<RefCell<Panel>>;

impl LotteryApp {
    // 一次查询准备三十天快照和两份汇总，普通周期切换只选切片；跨本地日期后切换才重查。
    // 新的中奖写入不会自动刷新现有快照，用户可主动刷新，以查询时间辨认统计版本。
    pub(super) fn show_trends(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lease) = self.begin_data_read(cx, self.ui_suspended) else {
            return;
        };
        let owner = cx.weak_entity();
        let state = Rc::new(RefCell::new(Panel {
            thirty_days: false,
            chart_mode: self.ui_preferences.trends_chart_mode,
            scroll: ScrollHandle::new(),
            data: Data::Loading,
        }));
        #[cfg(test)]
        tests::PANEL.with(|panel| *panel.borrow_mut() = Rc::downgrade(&state));
        start_load(&state, lease, window, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let p = Palette::new(cx);
            let panel = state.borrow();
            let busy = matches!(panel.data, Data::Loading);
            let period = |id: &'static str, label: &'static str, thirty_days: bool| {
                let state = state.clone();
                let owner = owner.clone();
                let selected = panel.thirty_days == thirty_days;
                Button::new(id)
                    .small()
                    .label(label)
                    .accessibility_label(if selected {
                        format!("{label}，已选中")
                    } else {
                        label.to_owned()
                    })
                    .when(selected, |b| b.primary())
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        load(&state, &owner, Some(thirty_days), window, cx);
                    })
            };
            let refresh = state.clone();
            let refresh_owner = owner.clone();
            let actions = row()
                .gap_2()
                .flex_wrap()
                .child(period("trends-week", "近 7 天", false))
                .child(period("trends-month", "近 30 天", true))
                .child(chart_switch(&state, &owner, panel.chart_mode, p))
                .child(
                    Button::new("trends-refresh")
                        .small()
                        .ml_auto()
                        .label(if matches!(panel.data, Data::Failed(_)) {
                            "重试"
                        } else {
                            "刷新"
                        })
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            if !matches!(refresh.borrow().data, Data::Loading) {
                                load(&refresh, &refresh_owner, None, window, cx);
                            }
                        }),
                );
            #[cfg(test)]
            let actions = actions.on_children_prepainted(|bounds, _, _| tests::ACTIONS.set(bounds));
            let body = col().gap_2().text_sm().text_color(p.ink).pr_3().child(
                text("本机所有账号，按记录最后更新的本地日期统计，含今天，不受列表筛选影响。")
                    .text_color(p.muted),
            );
            let body = match &panel.data {
                Data::Loading => body.child(text("正在读取中奖记录…").text_color(p.muted)),
                Data::Failed(message) => body.child(text(message.clone()).text_color(p.danger)),
                Data::Ready(data) => {
                    body.child(report(data, panel.thirty_days, panel.chart_mode, p))
                }
            };
            dialog
                .title("中奖趋势")
                .width((cx.theme().font_size * 46.).min(window.viewport_size().width * 0.92))
                .child(actions)
                .child(dialog_scroll_area(
                    "trends-scroll",
                    &panel.scroll,
                    window.viewport_size().height * 0.57,
                    body,
                ))
        });
    }
}

fn chart_switch(
    state: &Handle,
    owner: &WeakEntity<LotteryApp>,
    current: TrendChartMode,
    p: Palette,
) -> Div {
    let switch = row()
        .flex_shrink_0()
        .gap_1()
        .p_1()
        .rounded_lg()
        .border_1()
        .border_color(p.line)
        .bg(p.panel)
        .children(
            [
                (TrendChartMode::Bar, IconName::ChartColumn, "柱状图"),
                (TrendChartMode::Line, IconName::ChartLine, "折线图"),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (mode, icon, label))| {
                let state = state.clone();
                let owner = owner.clone();
                Button::new(("trends-chart-mode", index))
                    .ghost()
                    .small()
                    .icon(icon)
                    .tooltip(label)
                    .accessibility_label(if current == mode {
                        format!("{label}，已选中")
                    } else {
                        label.into()
                    })
                    .toggled(current == mode)
                    .rounded_md()
                    .when(current == mode, |button| {
                        button.bg(p.tint).text_color(p.accent)
                    })
                    .when(current != mode, |button| button.text_color(p.muted))
                    .on_click(move |_, window, cx| {
                        if state.borrow().chart_mode == mode {
                            return;
                        }
                        // 复用主实体的预览隔离、错误提示及 dirty 自动重试；不触及数据读取入口。
                        if owner
                            .update(cx, |ui, cx| {
                                ui.ui_preferences.trends_chart_mode = mode;
                                ui.save_ui_preferences(cx);
                            })
                            .is_ok()
                        {
                            state.borrow_mut().chart_mode = mode;
                            window.refresh();
                        }
                    })
            }),
        );
    #[cfg(test)]
    let switch = switch.on_children_prepainted(|bounds, _, _| tests::MODES.set(bounds));
    switch
}

// 初次加载之外的每次入口都重新向主实体准入；被恢复门禁拒绝时不清掉旧快照或切换周期。
fn load(
    state: &Handle,
    owner: &WeakEntity<LotteryApp>,
    period: Option<bool>,
    window: &mut Window,
    cx: &mut App,
) {
    if matches!(state.borrow().data, Data::Loading) {
        return;
    }
    let lease = owner
        .update(cx, |ui, cx| ui.begin_data_read(cx, ui.ui_suspended))
        .ok()
        .flatten();
    let Some(lease) = lease else {
        return;
    };
    if let Some(period) = period {
        let mut panel = state.borrow_mut();
        let expired = matches!(&panel.data, Data::Ready(data) if data.expired(crate::model::now()));
        panel.thirty_days = period;
        panel.scroll.set_offset(point(px(0.), px(0.)));
        if !expired {
            drop(panel);
            drop(lease);
            window.refresh();
            return;
        }
    }
    start_load(state, lease, window, cx);
}

// worker 在 db::load 的局部连接返回并释放后才交还租约；弹窗关闭只影响显示，不影响读计数。
fn start_load(state: &Handle, lease: data_reads::Lease, window: &mut Window, cx: &mut App) {
    {
        let mut panel = state.borrow_mut();
        panel.data = Data::Loading;
        panel.scroll.set_offset(point(px(0.), px(0.)));
    }
    window.refresh();
    // 关闭后不持有弹窗，也不把上次查询结果送到新打开的弹窗。
    let target = Rc::downgrade(state);
    let task = cx.background_executor().spawn(async move {
        let result = db::load(&store::dir());
        drop(lease);
        result
    });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            let Some(state) = target.upgrade() else {
                return;
            };
            state.borrow_mut().data = match result {
                Ok(data) => Data::Ready(data),
                Err(err) => Data::Failed(format!("读取中奖趋势失败，请重试。{err}")),
            };
            let _ = cx.update(|window, _| window.refresh());
        })
        .detach();
}

// 已确认的本人红包所得与旧记录文案估算单独显示，不能相加后伪装成实际到账；电池换算由共享函数处理。
fn summary(totals: Totals) -> String {
    let mut line = format!(
        "中奖 {} 次 · 本人确认所得 {}",
        totals.wins,
        battery_value(totals.confirmed_battery)
    );
    if totals.legacy_count > 0 {
        line.push_str(&format!(
            " · 另估算 {}（{} 条旧记录）",
            battery_value(totals.legacy_battery),
            totals.legacy_count
        ));
    }
    line
}

// 数据层保证每日切片完整且最近在前（七项或三十项），日期标题与明细因此直接按首尾索引读取。
// 过期判断沿用查询时捕获的本地日边界；只提示刷新，不在渲染过程中隐式发起数据库查询。
fn report(data: &Snapshot, thirty_days: bool, mode: TrendChartMode, p: Palette) -> Div {
    let (days, totals) = data.period(thirty_days);
    let expired = data.expired(crate::model::now());
    let mut body = col()
        .gap_2()
        .flex_shrink_0()
        .child(
            text(format!(
                "{} 至 {} · 查询于 {}",
                days[days.len() - 1].date,
                days[0].date,
                data.queried_at
            ))
            .text_xs()
            .text_color(p.muted),
        )
        .when(expired, |body| {
            body.child(text("本地日期已变化，请刷新查看最新日期。").text_color(p.amber))
        });
    if totals.wins == 0 {
        return body.child(empty(
            "这段时间暂无中奖记录",
            "可切换统计周期，或在有新的中奖记录后刷新。",
            IconName::Trophy,
            p,
        ));
    }
    body = body.child(text(summary(totals)).font_weight(FontWeight::SEMIBOLD))
        .child(text("电池只计本人红包所得，旧记录按文案估算并单列。礼物和亲密度只计中奖次数。请以官方到账为准。")
            .text_xs().text_color(p.muted))
        .child(chart(days, false, mode, p))
        .child(chart(days, true, mode, p))
        .child(row().justify_between().text_xs().text_color(p.muted)
            .child(text(days[days.len() - 1].date.clone()))
            .child(text(days[days.len() / 2].date.clone()))
            .child(text(days[0].date.clone())))
        .child(text("每日明细 · 最近在前").font_weight(FontWeight::SEMIBOLD));
    body.children(days.iter().enumerate().map(|(i, day)| {
        row()
            .id(("trend-day", i))
            .flex_shrink_0()
            .items_start()
            .py_1()
            .border_b_1()
            .border_color(p.line)
            .child(text(day.date.clone()).text_color(p.muted).flex_shrink_0())
            .child(text(summary(day.totals)).flex_1().min_w_0())
    }))
}

// 两行分别按各自的日峰值缩放，日期对齐。零值保留空列，不画出虚假的最小值。
// 数据本来最近在前，绘图反向迭代后从左到右由旧到新；明细保持原顺序便于先看最近日期。
// 仅正值进入比值计算，此时峰值必大于零；两像素下限只保证非零细柱可见，不用于补造零值。
fn chart(days: &[Day], battery: bool, mode: TrendChartMode, p: Palette) -> Div {
    let value = |day: &Day| {
        if battery {
            day.totals.confirmed_battery
        } else {
            day.totals.wins
        }
    };
    let peak = days.iter().map(value).max().unwrap_or_default();
    let (id, color, title) = if battery {
        (
            "trend-battery",
            p.green,
            format!("本人确认所得 · 单日最高 {}", battery_value(peak)),
        )
    } else {
        (
            "trend-wins",
            p.blue,
            format!("中奖次数 · 单日最高 {peak} 次"),
        )
    };
    let mut plot = div()
        .relative()
        .flex()
        .items_end()
        .w_full()
        .h(rems(2.75))
        .flex_shrink_0()
        .when(mode == TrendChartMode::Bar, |plot| {
            plot.border_b_1().border_color(p.line)
        });
    if mode == TrendChartMode::Line {
        // 折线和日命中区域使用同样的列中心；零值在基线，全部为零时也不会产生 NaN。
        let values: Vec<_> = days.iter().rev().map(value).collect();
        plot = plot.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let points = line_points(&values, bounds);
                    // 基线与零值节点中心重合；两像素下边距容纳节点半径，避免零值节点被裁切。
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(2.)),
                            size(bounds.size.width, px(1.)),
                        ),
                        p.line,
                    ));
                    let mut path = PathBuilder::stroke(px(2.));
                    for (index, &position) in points.iter().enumerate() {
                        if index == 0 {
                            path.move_to(position);
                        } else {
                            path.line_to(position);
                        }
                    }
                    if points.len() > 1 {
                        if let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                    }
                    for position in &points {
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    *position - point(px(2.), px(2.)),
                                    size(px(4.), px(4.)),
                                ),
                                color,
                            )
                            .corner_radii(px(2.)),
                        );
                    }
                    #[cfg(test)]
                    tests::LINES.with(|lines| lines.borrow_mut().push((battery, bounds, points)));
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    plot = plot.children(days.iter().rev().enumerate().map(|(i, day)| {
        let n = value(day);
        let hint = format!("{} · {}", day.date, summary(day.totals));
        div()
            .id((id, i))
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_end()
            .justify_center()
            .when(mode == TrendChartMode::Bar, |day| {
                day.hover(|s| s.bg(p.soft))
            })
            .role(Role::Label)
            .aria_value(hint.clone())
            .tooltip(move |window, cx| {
                #[cfg(test)]
                tests::HINTS.with(|hints| hints.borrow_mut().push(hint.clone()));
                Tooltip::new(hint.clone()).build(window, cx)
            })
            .when(mode == TrendChartMode::Bar && n > 0, |bar| {
                bar.child(
                    div()
                        .w(relative(0.7))
                        .bg(color)
                        .rounded_md()
                        .h(relative(n as f32 / peak as f32))
                        .min_h(px(2.)),
                )
            })
    }));
    #[cfg(test)]
    let plot = plot.on_children_prepainted(move |bounds, _, _| {
        tests::DAYS.with(|days| days.borrow_mut().push((battery, mode, bounds)));
    });
    col()
        .gap_1()
        .flex_shrink_0()
        .child(text(title).text_xs())
        .child(plot)
}

// 在每个日单元中心取样；顶部留两像素防止节点裁切，零值始终落在底部基线上。
fn line_points(values: &[u64], bounds: Bounds<Pixels>) -> Vec<Point<Pixels>> {
    let peak = values.iter().copied().max().unwrap_or_default();
    let height = (bounds.size.height - px(4.)).max(px(0.));
    values
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            let ratio = if peak == 0 {
                0.
            } else {
                value as f32 / peak as f32
            };
            point(
                bounds.left() + bounds.size.width * ((index as f32 + 0.5) / values.len() as f32),
                bounds.bottom() - px(2.) - height * ratio,
            )
        })
        .collect()
}

#[cfg(test)]
pub(in crate::ui) fn check_restore_rejects_reads(
    owner: &WeakEntity<LotteryApp>,
    window: &mut Window,
    cx: &mut App,
) {
    let state = Rc::new(RefCell::new(Panel {
        thirty_days: false,
        chart_mode: TrendChartMode::Bar,
        scroll: ScrollHandle::new(),
        data: Data::Failed("保留原趋势结果".into()),
    }));
    let before = owner.update(cx, |ui, _| ui.data_reads.active()).unwrap();
    // 实际刷新/重试与周期切换入口均要重新准入，拒绝时保留数据状态和原周期。
    for period in [None, Some(true), Some(false)] {
        load(&state, owner, period, window, cx);
        let panel = state.borrow();
        assert!(!panel.thirty_days);
        assert!(matches!(&panel.data, Data::Failed(message) if message == "保留原趋势结果"));
        assert_eq!(
            owner.update(cx, |ui, _| ui.data_reads.active()).unwrap(),
            before
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{line_points, summary, Data, Handle, Panel, Totals, TrendChartMode};
    use crate::{
        model::{Config, View},
        store,
        ui::LotteryApp,
        ui_layout::Preferences,
    };
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        point, px, size, App, AppContext, Bounds, KeyDownEvent, Keystroke, MouseButton,
        MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta,
        ScrollEvent, Window, WindowBounds, WindowOptions,
    };
    use std::{cell::RefCell, rc::Rc, time::Duration};

    thread_local! {
        pub(super) static PANEL: RefCell<std::rc::Weak<RefCell<Panel>>> = RefCell::new(std::rc::Weak::new());
        pub(super) static ACTIONS: std::cell::Cell<Vec<Bounds<Pixels>>> = const { std::cell::Cell::new(Vec::new()) };
        pub(super) static MODES: std::cell::Cell<Vec<Bounds<Pixels>>> = const { std::cell::Cell::new(Vec::new()) };
        pub(super) static LINES: RefCell<Vec<(bool, Bounds<Pixels>, Vec<Point<Pixels>>)>> = const { RefCell::new(Vec::new()) };
        pub(super) static DAYS: RefCell<Vec<(bool, TrendChartMode, Vec<Bounds<Pixels>>)>> = const { RefCell::new(Vec::new()) };
        pub(super) static HINTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    #[test]
    fn trend_line_points_align_days_and_preserve_zero_baseline() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(60.)));
        let points = line_points(&[0, 10, 5], bounds);
        assert_eq!(
            points,
            vec![
                point(px(60.), px(78.)),
                point(px(160.), px(22.)),
                point(px(260.), px(50.))
            ]
        );
        assert_eq!(
            line_points(&[0, 0, 0], bounds)
                .iter()
                .map(|p| p.y)
                .collect::<Vec<_>>(),
            vec![px(78.); 3]
        );
        assert!(line_points(&[], bounds).is_empty());
        assert_eq!(line_points(&[u64::MAX, 0], bounds)[1].y, px(78.));
    }

    fn draw(window: &mut Window, cx: &mut App) {
        LINES.with(|v| v.borrow_mut().clear());
        DAYS.with(|v| v.borrow_mut().clear());
        window.refresh();
        window.draw(cx).clear(cx);
    }

    fn click(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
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

    fn panel() -> Handle {
        PANEL
            .with(|p| p.borrow().upgrade())
            .expect("中奖趋势未打开")
    }

    fn verify_plots(mode: TrendChartMode, count: usize, window: &Window) {
        DAYS.with(|v| {
            let plots = v.borrow();
            assert_eq!(plots.len(), 2, "两项指标都应绘制");
            for (battery, actual, bounds) in plots.iter() {
                assert_eq!(*actual, mode);
                // 折线图多一个绝对定位画布，不参与日单元的布局。
                let cells = &bounds[usize::from(mode == TrendChartMode::Line)..];
                assert_eq!(cells.len(), count);
                assert!(cells
                    .windows(2)
                    .all(|pair| pair[0].right() <= pair[1].left() + px(1.)));
                assert!(
                    cells[0].left() >= px(0.)
                        && cells[count - 1].right() <= window.viewport_size().width
                );
                assert!(cells[0].size.height > px(20.), "{battery}: 图表高度不足");
            }
        });
        LINES.with(|v| {
            let lines = v.borrow();
            assert_eq!(
                lines.len(),
                if mode == TrendChartMode::Line { 2 } else { 0 }
            );
            for (_, bounds, points) in lines.iter() {
                assert_eq!(points.len(), count);
                assert!(points.iter().all(|p| p.x >= bounds.left()
                    && p.x <= bounds.right()
                    && p.y >= bounds.top()
                    && p.y <= bounds.bottom()));
            }
        });
    }

    #[test]
    #[ignore = "需要 Windows 图形环境；隔离目录，单独运行 --ignored --test-threads=1 --nocapture"]
    fn hidden_trends_switch_persists_and_preserves_snapshot() {
        use std::{env, fs};
        let previous = env::var_os("LOCALAPPDATA");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("bili-trends-ui-{}-{stamp}", std::process::id()));
        let appdata = root.join("appdata");
        fs::create_dir_all(&appdata).unwrap();
        env::set_var("LOCALAPPDATA", &appdata);
        let dir = store::dir();
        let mut db = crate::database::open(&dir).unwrap();
        let records: Vec<_> = (0..30)
            .map(|i| {
                let mut row = crate::ledger::Record {
                    uid: 123,
                    room: 7,
                    id: i + 1,
                    kind: "red".into(),
                    title: "隔离趋势样例".into(),
                    status: "win".into(),
                    updated: crate::model::now().saturating_sub(i * 86400),
                    end: 1,
                    detail: String::new(),
                    info: Default::default(),
                };
                // 保持第二项全零，验证折线在全零情况下仍有完整的安全基线。
                row.info.personal_amount = Some(crate::lottery_info::PersonalAmount::Battery(0));
                row
            })
            .collect();
        crate::database::save(&mut db, &records).unwrap();
        drop(db);
        let result = Rc::new(RefCell::new(None::<String>));
        let outcome = result.clone();
        let completed = Rc::new(std::cell::Cell::new(false));
        let finished = completed.clone();
        gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
            gpui_kit::init(cx);
            cx.spawn(async move |cx| {
                let checked: anyhow::Result<()> = async {
                    let mut windows = Vec::new();
                    // 第二轮构造全新主实体，经正式 Preferences::load 路径恢复落盘值。
                    for restart in [false, true] {
                        let options = WindowOptions {
                            show: false, focus: false,
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                point(px(0.), px(0.)), size(px(960.), px(640.)),
                            ))), ..Default::default()
                        };
                        let opened = cx.update(|cx| gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
                            let config = Config { auto_start_monitor: false, notifications_enabled: false,
                                rooms: Vec::new(), ..Config::default() };
                            let shared = std::sync::Arc::new(std::sync::Mutex::new(View::default()));
                            let mut ui = LotteryApp::new(config, shared, None, false, None, window, cx);
                            ui.native = None;
                            ui
                        }))).await?;
                        let (handle, app) = opened;
                        handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))?;
                        cx.background_executor().timer(Duration::from_millis(80)).await;
                        handle.update(cx, |_, window, cx| {
                            window.bounds_changed(cx);
                            app.update(cx, |ui, cx| {
                                assert_eq!(ui.ui_preferences.trends_chart_mode,
                                    if restart { TrendChartMode::Line } else { TrendChartMode::Bar });
                                assert!(ui.runner.is_none());
                                ui.show_trends(window, cx);
                            });
                        })?;
                        for _ in 0..400 {
                            let ready = cx.update(|_| matches!(panel().borrow().data, Data::Ready(_)));
                            if ready { break; }
                            cx.background_executor().timer(Duration::from_millis(25)).await;
                        }
                        handle.update(cx, |_, window, cx| {
                            assert!(matches!(panel().borrow().data, Data::Ready(_)));
                            draw(window, cx);
                            if !restart {
                                for theme in ["light", "dark"] {
                                    app.update(cx, |ui, cx| {
                                        let mut config = ui.config.clone();
                                        config.theme_mode = theme.into();
                                        config.ui_font_size = crate::model::MAX_UI_FONT_SIZE;
                                        ui.preview = true;
                                        ui.persist(config, window, cx).unwrap();
                                        ui.preview = false;
                                    });
                                    draw(window, cx);
                                    let state = panel();
                                    let query = match &state.borrow().data {
                                        Data::Ready(data) => data.queried_at.clone(), _ => unreachable!(),
                                    };
                                    let viewport = state.borrow().scroll.bounds();
                                    window.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                                        position: viewport.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-24.))),
                                        ..Default::default()
                                    }), cx);
                                    draw(window, cx);
                                    let offset = state.borrow().scroll.offset();
                                    assert!(offset.y < px(0.), "滚轮输入必须实际滚动趋势明细");
                                    let modes = MODES.take();
                                    assert_eq!(modes.len(), 2);
                                    assert!(modes[0].right() <= modes[1].left());
                                    click(modes[1].center(), window, cx);
                                    assert_eq!(state.borrow().chart_mode, TrendChartMode::Line);
                                    assert_eq!(state.borrow().scroll.offset(), offset);
                                    assert_eq!(app.read(cx).data_reads.active(), 0);
                                    assert!(!state.borrow().thirty_days);
                                    assert!(matches!(&state.borrow().data, Data::Ready(data) if data.queried_at == query));
                                    verify_plots(TrendChartMode::Line, 7, window);
                                    let saved = Preferences::load(&store::dir()).unwrap();
                                    assert_eq!(saved.trends_chart_mode, TrendChartMode::Line);
                                    assert!(!app.read(cx).preference_write.dirty);
                                    let actions = ACTIONS.take();
                                    assert_eq!(actions.len(), 4);
                                    for b in &actions { assert!(b.top() >= px(0.) && b.right() <= window.viewport_size().width); }
                                    click(actions[1].center(), window, cx);
                                    assert!(state.borrow().thirty_days);
                                    verify_plots(TrendChartMode::Line, 30, window);
                                    let modes = MODES.take();
                                    click(modes[0].center(), window, cx);
                                    assert_eq!(state.borrow().chart_mode, TrendChartMode::Bar);
                                    verify_plots(TrendChartMode::Bar, 30, window);
                                    let actions = ACTIONS.take();
                                    click(actions[0].center(), window, cx);
                                    assert!(!state.borrow().thirty_days);
                                    let modes = MODES.take();
                                    click(modes[1].center(), window, cx);
                                    verify_plots(TrendChartMode::Line, 7, window);
                                    eprintln!("trends 960x640 font{} {theme}: 两模式、两周期、独立保存与快照/滚动保持通过", crate::model::MAX_UI_FONT_SIZE);
                                }
                                let actions = ACTIONS.take();
                                click(actions[3].center(), window, cx);
                                assert!(matches!(panel().borrow().data, Data::Loading));
                                assert_eq!(panel().borrow().chart_mode, TrendChartMode::Line);
                            } else {
                                verify_plots(TrendChartMode::Line, 7, window);
                                eprintln!("trends fresh LotteryApp: ui-preferences.json 恢复 line 通过");
                            }
                        })?;
                        if !restart {
                            for _ in 0..400 {
                                if cx.update(|_| matches!(panel().borrow().data, Data::Ready(_))) { break; }
                                cx.background_executor().timer(Duration::from_millis(25)).await;
                            }
                            handle.update(cx, |_, window, cx| {
                                assert!(matches!(panel().borrow().data, Data::Ready(_)));
                                draw(window, cx);
                                assert_eq!(panel().borrow().chart_mode, TrendChartMode::Line);
                                window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                                    keystroke: Keystroke::parse("escape").unwrap(),
                                    is_held: false, prefer_character_input: false,
                                }), cx);
                                draw(window, cx);
                            })?;
                            cx.background_executor().timer(Duration::from_millis(300)).await;
                            handle.update(cx, |_, window, cx| {
                                draw(window, cx);
                                assert!(!window.has_active_dialog(cx), "Escape 应关闭趋势弹窗");
                                app.update(cx, |ui, cx| ui.show_trends(window, cx));
                                assert_eq!(panel().borrow().chart_mode, TrendChartMode::Line);
                                assert!(window.has_active_dialog(cx));
                            })?;
                        }
                        // 等待读租约归还再移除窗口，保证隔离目录清理时没有后台连接。
                        for _ in 0..400 {
                            if cx.update(|cx| app.read(cx).data_reads.active() == 0) { break; }
                            cx.background_executor().timer(Duration::from_millis(25)).await;
                        }
                        if restart {
                            handle.update(cx, |_, window, cx| {
                                draw(window, cx);
                                let position = DAYS.with(|days| days.borrow()[0].2[1].center());
                                HINTS.with(|hints| hints.borrow_mut().clear());
                                window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
                                draw(window, cx);
                            })?;
                            cx.background_executor().timer(Duration::from_millis(900)).await;
                            handle.update(cx, |_, window, cx| {
                                draw(window, cx);
                                HINTS.with(|hints| assert!(hints.borrow().iter().any(|hint| hint.contains("中奖")
                                    && hint.contains("本人确认所得")), "每日悬浮应构造原始统计提示"));
                                verify_plots(TrendChartMode::Line, 7, window);
                            })?;
                        }
                        windows.push(handle);
                    }
                    finished.set(true);
                    eprintln!("trends completed: 刷新、Escape、关窗重开、新实体重读磁盘、每日hover全部通过");
                    for handle in windows { handle.update(cx, |_, window, _| window.remove_window())?; }
                    Ok(())
                }.await;
                if let Err(error) = checked { *outcome.borrow_mut() = Some(format!("{error:#}")); }
                cx.update(|cx| cx.quit());
            }).detach();
        });
        if let Some(previous) = previous {
            env::set_var("LOCALAPPDATA", previous);
        } else {
            env::remove_var("LOCALAPPDATA");
        }
        let _ = fs::remove_dir_all(&root);
        let message = result.borrow_mut().take();
        assert!(message.is_none(), "{}", message.unwrap_or_default());
        assert!(completed.get(), "图形事件循环提前退出，未完成所有验收步骤");
    }

    #[test]
    fn trends_show_personal_and_estimated_amounts_separately() {
        let mut totals = Totals {
            wins: 2,
            confirmed_battery: 5,
            ..Default::default()
        };
        assert_eq!(summary(totals), "中奖 2 次 · 本人确认所得 0.05 电池");
        totals.legacy_count = 1;
        totals.legacy_battery = 225;
        assert_eq!(
            summary(totals),
            "中奖 2 次 · 本人确认所得 0.05 电池 · 另估算 2.25 电池（1 条旧记录）"
        );
    }
}
