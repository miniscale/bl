//! 运行工具 · 本机参与分析。输入是草稿，月历、账号翻页和导出均使用上一次查询的快照。
use super::view::{row, text};
use super::*;
use crate::lottery_info::battery_value;
use crate::ui_layout::Palette;
use jiff::civil::Date;

#[path = "ui_analytics_query.rs"]
mod query;
use query::{Counts, Range, Report, account};

#[derive(Default)]
pub(super) struct Analytics {
    inputs: Option<[Entity<InputState>; 2]>,
    busy: bool,
    message: String,
    report: Option<Arc<Report>>,
    month: Option<Date>,
    reason: Option<&'static str>,
    page: usize,
    rank_page: usize,
    review_page: usize,
}

impl Analytics {
    pub(super) fn release_idle_report(&mut self) -> bool {
        !self.busy && self.report.take().is_some()
    }
}

enum Job {
    Read(Range),
    Export(Arc<Report>),
}

enum Done {
    Loaded(Arc<Report>),
    Message(String),
}

impl LotteryApp {
    fn run_analytics(&mut self, export: bool, cx: &mut Context<Self>) {
        if self.page != Page::Tools || self.tools_tab != 6 || self.analytics.busy {
            return;
        }
        let Some(lease) = self.begin_data_read(cx, self.ui_suspended) else {
            return;
        };
        let state = &mut self.analytics;
        let job = if export {
            let Some(report) = state.report.clone() else {
                return;
            };
            state.message = "正在导出统计快照…".into();
            Job::Export(report)
        } else {
            let Some([start, end]) = &state.inputs else {
                return;
            };
            state.report = None;
            state.reason = None;
            match Range::parse(&start.read(cx).value(), &end.read(cx).value()) {
                Ok(range) => {
                    state.message = "正在后台统计本机记录…".into();
                    Job::Read(range)
                }
                Err(message) => {
                    state.message = message.into();
                    cx.notify();
                    return;
                }
            }
        };
        state.busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let dir = store::dir();
            let done = match job {
                Job::Read(range) => match query::load(&dir, range) {
                    Ok(report) => Done::Loaded(Arc::new(report)),
                    Err(_) => {
                        Done::Message("无法读取统计数据，请检查本机主库和系统时区后重试。".into())
                    }
                },
                Job::Export(report) => Done::Message(match report.export(&dir) {
                    Ok(name) => format!("统计报表已保存至数据目录的 exports/{name}"),
                    Err(_) => "导出失败，请检查数据目录写入权限和磁盘空间。".into(),
                }),
            };
            (done, lease)
        });
        cx.spawn(async move |weak, cx| {
            let (done, _lease) = task.await;
            let _ = weak.update(cx, |ui, cx| {
                let state = &mut ui.analytics;
                state.busy = false;
                state.message.clear();
                if !ui.preview && !ui.exiting {
                    match done {
                        Done::Message(message) => state.message = message,
                        Done::Loaded(report)
                            if ui.page == Page::Tools && ui.tools_tab == 6 && !ui.ui_suspended =>
                        {
                            state.month = Some(report.range.end.first_of_month());
                            state.page = 0;
                            state.rank_page = 0;
                            state.review_page = 0;
                            state.report = Some(report);
                        }
                        _ => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn analytics_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let blocked = self.data_directory_gate(cx).restore_pending_or_busy();
        let state = &mut self.analytics;
        let disabled = self.preview || blocked || state.busy || self.ui_suspended || self.exiting;
        let inputs = state.inputs.get_or_insert_with(|| {
            let today = crate::model::local_time()[..10].parse::<Date>().ok();
            [today.map(Date::first_of_month), today].map(|date| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("YYYY-MM-DD")
                        .default_value(date.map(|d| d.to_string()).unwrap_or_default())
                })
            })
        });
        let mut actions = row().flex_wrap().gap_2();
        for (label, input) in ["开始日期", "结束日期"].into_iter().zip(inputs.iter()) {
            actions = actions.child(
                row().gap_1().child(text(label)).child(
                    div().w(px(142.)).child(
                        Input::new(input)
                            .small()
                            .aria_label(label)
                            .disabled(disabled),
                    ),
                ),
            );
        }
        actions = actions.child(
            Button::new("analytics-query")
                .small()
                .primary()
                .label("查询统计")
                .disabled(disabled)
                .on_click(cx.listener(|ui, _, _, cx| ui.run_analytics(false, cx))),
        );
        let mut presets = row().flex_wrap().gap_2().child(text("快捷查询"));
        for (index, name) in ["近 7 天", "近 30 天", "最近 90 天", "今年", "上月", "今天"]
            .into_iter()
            .enumerate()
        {
            presets = presets.child(
                Button::new(("analytics-preset", index))
                    .small()
                    .label(name)
                    .disabled(disabled)
                    .on_click(cx.listener(move |ui, _, window, cx| {
                        if ui.preview
                            || ui.exiting
                            || ui.ui_suspended
                            || ui.data_directory_gate(cx).restore_pending_or_busy()
                            || ui.analytics.busy
                            || ui.page != Page::Tools
                            || ui.tools_tab != 6
                        {
                            return;
                        }
                        let Some(ranges) = crate::model::local_time()[..10]
                            .parse::<Date>()
                            .ok()
                            .and_then(|d| Range::presets(d).ok())
                        else {
                            return;
                        };
                        let range = ranges[index];
                        if let Some(inputs) = &ui.analytics.inputs {
                            for (input, date) in inputs.iter().zip([range.start, range.end]) {
                                input.update(cx, |s, cx| s.set_value(date.to_string(), window, cx));
                            }
                            ui.run_analytics(false, cx);
                        }
                    })),
            );
        }
        let mut body = column().text_sm().text_color(p.ink)
            .child(text("本机参与结果与主播房间分析").font_weight(FontWeight::SEMIBOLD))
            .child(text("按所有账号的记录最后更新日期统计，使用本地时间，含首尾，最多 366 天。每个账号的同一活动只计当前状态。")
                .text_xs().text_color(p.muted))
            .child(presets).child(actions);
        if self.preview {
            return body.child(text("预览模式不读取本机数据库，也不导出文件。"));
        }
        if blocked {
            return body.child(text("数据库恢复期间暂停查询与导出。"));
        }
        if !state.message.is_empty() {
            body = body.child(text(state.message.clone()).text_color(p.accent));
        }
        let Some(report) = &state.report else {
            return body;
        };
        let snapshot = row()
            .flex_wrap()
            .child(text(format!(
                "快照 {} 至 {} · 查询于 {}",
                report.range.start, report.range.end, report.at
            )))
            .child(
                Button::new("analytics-export")
                    .small()
                    .label("导出此快照 CSV")
                    .disabled(disabled)
                    .on_click(cx.listener(|ui, _, _, cx| ui.run_analytics(true, cx))),
            )
            .child(
                text("报表含每日、每周（周一起）、每月范围内汇总及账号 UID，分享前请检查。")
                    .text_xs()
                    .text_color(p.muted),
            );
        let note = "参与成功率 = 确认参与（已参与、中奖、未中奖）/ 有提交或结果证据的记录（另含被拒绝、参与待确认、结果未知）。中奖率 = 中奖 / 已知开奖结果。无分母显示 —。";
        body = body
            .child(snapshot)
            .child(text(note).text_xs().text_color(p.muted));
        if report.total.total == 0 {
            body = body.child(text("此日期范围没有活动记录。"));
        }
        let mut totals =
            column()
                .p_3()
                .rounded_lg()
                .bg(p.soft)
                .child(summary("全部类型", &report.total, p));
        for (name, counts) in &report.kinds {
            totals = totals.child(summary(name, counts, p));
        }
        body = body.child(totals);
        let ranked = &report.ranked;
        let mut ranking = column().p_3().rounded_lg().bg(p.soft)
            .child(text("主播 / 房间排行 · 各账号分列，按确认电池、中奖次数、参与次数排序").font_weight(FontWeight::SEMIBOLD))
            .child(text("以房间号归集，展示最近记录的主播名。开播观测按房间共用，奖池和估算不计入本人所得。结果未知不算未中奖。 ").text_xs().text_color(p.muted))
            .child(room_pager(false, ranked.len(), state.rank_page, cx));
        for (index, key) in ranked.iter().enumerate().skip(state.rank_page * 5).take(5) {
            let (uid, room) = key;
            let counts = &report.rooms[key];
            let host = report
                .hosts
                .get(key)
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let title = host.map_or_else(
                || format!("房间 {room}"),
                |name| format!("{name} · 房间 {room}"),
            );
            ranking = ranking
                .child(summary(
                    &format!("#{} · {} · {title}", index + 1, account(*uid)),
                    counts,
                    p,
                ))
                .child(
                    text(format!(
                        "红包 {} · 结果未知 {} · 观测开播 {} 次",
                        counts.reds,
                        counts.unknown,
                        report.starts_by_room.get(room).copied().unwrap_or_default()
                    ))
                    .text_xs()
                    .text_color(p.muted),
                );
        }
        if ranked.is_empty() {
            ranking = ranking.child(text("所选日期范围没有可排行的房间记录。"));
        }
        body = body.child(ranking);
        let mut timing = column()
            .p_3()
            .rounded_lg()
            .bg(p.soft)
            .child(text("活动时间分布 · 使用本地时区").font_weight(FontWeight::SEMIBOLD));
        timing = timing.child(
            text(format!(
                "按账号计 {} 条有明确起始时间且在查询范围内的红包记录 / {} 条本地开播观测",
                report.red_starts,
                report.starts_by_hour.iter().sum::<u64>()
            ))
            .text_xs()
            .text_color(p.muted),
        );
        for (name, hours) in [
            ("红包开始", &report.red_by_hour),
            ("开播观测", &report.starts_by_hour),
        ] {
            let mut chart = row().flex_wrap().child(text(name));
            for (bin, group) in hours.chunks_exact(4).enumerate() {
                chart = chart.child(text(format!(
                    "{:02}–{:02}时 {}",
                    bin * 4,
                    bin * 4 + 3,
                    group.iter().sum::<u64>()
                )));
            }
            if hours.iter().sum::<u64>() < 10 {
                chart = chart.child(text("样本不足，不推断规律").text_color(p.muted));
            }
            timing = timing.child(chart);
        }
        body = body.child(timing);
        if !self.config.rooms.is_empty() {
            body = body.child(
                text("直播列表复核 · 快照前 30 天至今未见活动（不随查询区间变化）")
                    .font_weight(FontWeight::SEMIBOLD),
            );
            body = body.child(text("要求首尾两周均有开播观测且共至少 7 个观测日，任一账号有活动即排除。历史清理和监控间断影响结果，不自动移除。")
                .text_xs().text_color(p.muted));
            if self.config.history_retention_days != 0 && self.config.history_retention_days <= 30 {
                body = body.child(text("历史保留期不足，暂不判断。"));
            } else {
                let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let configured: std::collections::HashSet<_> =
                    self.config.rooms.iter().copied().collect();
                let stale: Vec<_> = shared
                    .rooms
                    .iter()
                    .filter(|r| configured.contains(&r.source) && r.anchor > 0 && r.id > 0)
                    .filter_map(|r| {
                        report
                            .review
                            .get(&(r.id, r.anchor))
                            .map(|days| (r.source, r.id, r.anchor, *days))
                    })
                    .collect();
                drop(shared);
                let page = state.review_page.min(stale.len().saturating_sub(1) / 5);
                if stale.is_empty() {
                    body = body.child(text("无待复核房间，未核实身份或样本不足的房间不判断。"));
                }
                body = body.child(room_pager(true, stale.len(), page, cx));
                for &(source, room, anchor, days) in stale.iter().skip(page * 5).take(5) {
                    body = body.child(
                        row()
                            .flex_wrap()
                            .child(text(format!("房间 {room} · 观测开播 {days} 天")))
                            .child(
                                Button::new(format!("analytics-review-{source}"))
                                    .small()
                                    .label("定位直播列表")
                                    .on_click(cx.listener(move |ui, _, window, cx| {
                                        if ui.exiting
                                            || ui.restore_busy
                                            || !ui.config.rooms.contains(&source)
                                            || !ui
                                                .shared
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .rooms
                                                .iter()
                                                .any(|r| {
                                                    (r.source, r.id, r.anchor)
                                                        == (source, room, anchor)
                                                })
                                        {
                                            return;
                                        }
                                        ui.ui_preferences.room_group = None;
                                        ui.ui_preferences.room_filter = Default::default();
                                        ui.room_search.update(cx, |s, cx| {
                                            s.set_value(format!("#{source}"), window, cx)
                                        });
                                        ui.navigate(Page::Dashboard, window, cx);
                                        ui.room_filter_changed(cx);
                                    })),
                            ),
                    );
                }
            }
        }
        for (heading, map) in [
            ("参与结果", &report.results),
            ("跳过原因（归类）", &report.reasons),
        ] {
            let mut entries = row().flex_wrap().child(text(heading).text_color(p.muted));
            if map.is_empty() {
                entries = entries.child(text(format!("暂无{heading}")));
            }
            for (&name, count) in map {
                let label = format!("{name} {count}");
                if heading == "参与结果" {
                    entries = entries.child(text(label));
                } else {
                    entries = entries.child(
                        Button::new(format!("analytics-reason-{name}"))
                            .small()
                            .label(label)
                            .toggled(state.reason == Some(name))
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.analytics.reason =
                                    (ui.analytics.reason != Some(name)).then_some(name);
                                cx.notify();
                            })),
                    );
                }
            }
            body = body.child(entries);
        }
        if let Some(name) = state.reason {
            if let Some(samples) = report.samples.get(name) {
                body = body.child(
                    column()
                        .rounded_lg()
                        .p_2()
                        .bg(p.soft)
                        .child(text(format!(
                            "{name} · 此快照最近 {} 条样本（不导出）",
                            samples.len()
                        )))
                        .children(samples.iter().enumerate().map(|(index, line)| {
                            div()
                                .id(("analytics-sample", index))
                                .child(text(line.clone()))
                        })),
                );
            }
        } else if !report.reasons.is_empty() {
            body = body.child(
                text("点击跳过原因查看本次查询中最近的 5 条样本。未识别的说明不推测原因。")
                    .text_xs()
                    .text_color(p.muted),
            );
        }
        let month = state
            .month
            .unwrap_or_else(|| report.range.end.first_of_month());
        body = body.child(calendar(report, month, p, cx));
        let page = state.page;
        const PAGE_SIZE: usize = 12;
        let pages = report.accounts.len().div_ceil(PAGE_SIZE);
        let mut accounts = row().flex_wrap().child(text(format!(
            "分账号统计 · {} 个账号",
            report.accounts.len()
        )));
        if pages > 1 {
            accounts = accounts.child(text(format!("{} / {pages}", page + 1)));
            for (id, label, target) in [
                ("analytics-prev", "上一页", page.saturating_sub(1)),
                ("analytics-next", "下一页", (page + 1).min(pages - 1)),
            ] {
                accounts = accounts.child(
                    Button::new(id)
                        .small()
                        .label(label)
                        .disabled(page == target)
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            ui.analytics.page = target;
                            cx.notify();
                        })),
                );
            }
        }
        body = body.child(accounts);
        for (&uid, counts) in report
            .accounts
            .iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
        {
            body = body.child(summary(&account(uid), counts, p));
        }
        body
    }
}

fn room_pager(review: bool, n: usize, page: usize, cx: &mut Context<LotteryApp>) -> Div {
    let pages = n.div_ceil(5);
    if pages <= 1 {
        return div();
    }
    let mut pager = row().child(text(format!("{} / {pages}", page + 1)));
    for (name, target) in [
        ("上一页", page.saturating_sub(1)),
        ("下一页", (page + 1).min(pages - 1)),
    ] {
        pager = pager.child(
            Button::new(format!("room-pager-{review}-{name}"))
                .small()
                .label(name)
                .disabled(page == target)
                .on_click(cx.listener(move |ui, _, _, cx| {
                    if review {
                        ui.analytics.review_page = target;
                    } else {
                        ui.analytics.rank_page = target;
                    }
                    cx.notify();
                })),
        );
    }
    pager
}

fn column() -> Div {
    div().flex().flex_col().gap_2().flex_shrink_0().min_w_0()
}

fn summary(label: &str, c: &Counts, p: Palette) -> Stateful<Div> {
    row()
        .id(format!("analytics-summary-{label}"))
        .flex_wrap()
        .gap_2()
        .child(text(label.to_owned()).text_color(p.accent))
        .child(text(format!(
            "记录 {} · 提交或结果证据 {} · 确认参与 {} · 成功率 {}",
            c.total,
            c.submitted,
            c.joined,
            c.success_rate()
        )))
        .child(
            text(format!(
                "中奖 {} · 未中奖 {} · 中奖率 {} · 已知所得 {}",
                c.wins,
                c.losses,
                c.win_rate(),
                battery_value(c.battery)
            ))
            .text_color(p.green),
        )
}

fn calendar(report: &Report, month: Date, p: Palette, cx: &mut Context<LotteryApp>) -> Div {
    let last = month.last_of_month();
    let mut toolbar = row().flex_wrap().child(text(format!(
        "{} 月历 · 参与 / 中奖",
        month.strftime("%Y-%m")
    )));
    let prev = month.yesterday().ok().filter(|d| *d >= report.range.start);
    let next = last.tomorrow().ok().filter(|d| *d <= report.range.end);
    for (id, label, target) in [
        ("analytics-month-prev", "上月", prev),
        ("analytics-month-next", "下月", next),
    ] {
        toolbar = toolbar.child(
            Button::new(id)
                .small()
                .label(label)
                .disabled(target.is_none())
                .on_click(cx.listener(move |ui, _, _, cx| {
                    if let Some(d) = target {
                        ui.analytics.month = Some(d.first_of_month());
                        cx.notify();
                    }
                })),
        );
    }
    let mut grid = div().grid().grid_cols(7).gap_1().text_xs().children(
        ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
            .map(|name| text(name).text_color(p.muted)),
    );
    for _ in 1..month.weekday().to_monday_one_offset() {
        grid = grid.child(div());
    }
    for day in 1..=month.days_in_month() {
        let date =
            Date::new(month.year(), month.month(), day).expect("valid day in calendar month");
        let mut cell = column()
            .id(("analytics-day", day as usize))
            .gap_1()
            .rounded_md()
            .p_1()
            .child(text(day.to_string()).text_color(p.muted));
        if let Some(c) = report.days.get(&date) {
            cell = cell
                .bg(if c.wins > 0 { p.tint } else { p.soft })
                .child(
                    text(format!("{} / {}", c.joined, c.wins)).text_color(if c.wins > 0 {
                        p.green
                    } else {
                        p.ink
                    }),
                )
                .child(text(battery_value(c.battery)).text_color(p.muted));
        } else {
            cell = cell.child(text("—").text_color(p.muted));
        }
        grid = grid.child(cell);
    }
    column()
        .child(toolbar.child(text("— 表示不在查询范围").text_xs().text_color(p.muted)))
        .child(text("每天显示确认参与 / 中奖及已知所得。只累计已确认的本人电池，不含奖池、旧文案估算和其他奖品。").text_xs().text_color(p.muted))
        .child(grid)
}
