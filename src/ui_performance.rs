//! 本次会话的展示策略。这里不修改任务节奏、网络策略、账本或磁盘日志。
use super::view::{row, text};
use super::*;

#[derive(Default)]
pub(super) struct Performance {
    adaptive: bool,
    smart_cache: bool,
    pressure: bool,
    last_sweep: Option<Instant>,
    history_idle: Option<Instant>,
    report_idle: Option<Instant>,
    analytics_idle: Option<Instant>,
    reclaimed: usize,
}

impl Performance {
    pub(super) fn adaptive(&self) -> bool {
        self.adaptive
    }

    // 滞回区间避免指标贴近阈值时每帧切换策略。私有提交量并非可用物理内存。
    fn update_pressure(&mut self, sample: Option<(f32, u64)>) {
        self.pressure = self.adaptive
            && sample.is_some_and(|(cpu, bytes)| {
                let (cpu_limit, mb) = if self.pressure { (6., 384) } else { (10., 512) };
                cpu >= cpu_limit || bytes >= mb * 1024 * 1024
            });
    }

    fn interval(&self, base: u64, manual: bool, background: bool, standby: bool) -> u64 {
        let mut floor = if standby { 10 } else { 0 };
        if manual {
            floor = floor.max(if background { 10 } else { 3 });
        }
        if self.adaptive {
            floor = floor.max(match (background, self.pressure) {
                (true, true) => 15,
                (true, false) => 10,
                (false, true) => 5,
                (false, false) => 0,
            });
        }
        base.max(floor)
    }
}

fn idle_since(slot: &mut Option<Instant>, used: bool, now: Instant, grace: Duration) -> bool {
    if used {
        *slot = None;
        return false;
    }
    now.saturating_duration_since(*slot.get_or_insert(now)) >= grace
}

impl LotteryApp {
    pub(super) fn in_standby(&self) -> bool {
        self.page == Page::Tools && self.tools_tab == 5
    }

    pub(super) fn display_interval(&self) -> u64 {
        let base = self.config.ui_refresh_seconds;
        if matches!(self.page, Page::Pending | Page::Active) {
            return base;
        }
        let manual = self.resources.eco();
        let background = (manual || self.performance.adaptive)
            && self
                .native
                .is_some_and(NativeWindow::notification_background);
        self.performance
            .interval(base, manual, background, self.in_standby())
    }

    pub(super) fn tick_performance(&mut self) {
        if self.performance.adaptive {
            self.performance
                .update_pressure(self.resources.latest_load());
        }
        let standby = self.in_standby();
        if !self.performance.smart_cache && !standby {
            return;
        }
        let now = Instant::now();
        let history_active = self.history_busy || (!self.ui_suspended && self.paged());
        let report_active = !self.ui_suspended && self.page == Page::Tools && self.tools_tab == 2;
        let analytics_active = !self.ui_suspended && self.page == Page::Tools && self.tools_tab == 6;
        let policy = &mut self.performance;
        let grace = Duration::from_secs(if policy.pressure || standby { 30 } else { 300 });
        let history_due = idle_since(&mut policy.history_idle, history_active, now, grace);
        let report_due = idle_since(&mut policy.report_idle, report_active, now, grace);
        let analytics_due = idle_since(&mut policy.analytics_idle, analytics_active, now, grace);
        if policy
            .last_sweep
            .is_some_and(|at| now.duration_since(at) < Duration::from_secs(30))
        {
            return;
        }
        policy.last_sweep = Some(now);
        if history_due && self.history_reader.release_idle() {
            policy.reclaimed += 1;
        }
        if report_due && self.insights.release_idle_report() {
            policy.reclaimed += 1;
        }
        if analytics_due && self.analytics.release_idle_report() {
            policy.reclaimed += 1;
        }
        if let Ok(mut state) = self.shared.try_lock() {
            if state.logs.reclaim_capacity() {
                policy.reclaimed += 1;
            }
        }
    }

    pub(super) fn performance_controls(&self, cx: &mut Context<Self>) -> Div {
        let perf = &self.performance;
        div().flex().flex_col().gap_2().text_sm()
            .child(row().flex_wrap().gap_2()
                .child(Button::new("adaptive-refresh").small().label(if perf.adaptive { "自适应刷新：开" } else { "自适应刷新：关" })
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.performance.adaptive = !ui.performance.adaptive;
                        ui.performance.update_pressure(ui.resources.latest_load());
                        ui.last_refresh = None;
                        cx.notify();
                    })))
                .child(Button::new("trim-idle-caches").small().label(if perf.smart_cache { "智能缓存：开" } else { "智能缓存：关" })
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.performance.smart_cache = !ui.performance.smart_cache;
                        ui.performance.history_idle = None;
                        ui.performance.report_idle = None;
                        ui.performance.analytics_idle = None;
                        cx.notify();
                    })))
                .child(text(format!("展示间隔 {} 秒 · 已回收 {} 次", self.display_interval(), perf.reclaimed))))
            .child(text("仅本次运行。自适应根据窗口与进程负载调节刷新；智能缓存回收闲置查询、统计快照和日志空余容量。"))
            .child(text(format!("{}  {}", self.exit_summary, self.restore_summary)))
    }

    pub(super) fn standby_view(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .child(text("极简挂机").text_xl().font_weight(FontWeight::BOLD))
            .child(text(format!(
                "已配置 {} 个房间 · 待参与 {} · 正在参与 {}",
                self.config.rooms.len(),
                self.panels.pending_count,
                self.panels.active_count
            )))
            .child(text(format!(
                "展示每 {} 秒更新。保留监控和文字通知，不加载新通知图片。",
                self.display_interval()
            )))
            .child(text("此页不启动监控。退出极简模式后恢复常规展示。"))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("standby-dashboard")
                            .primary()
                            .label("返回工作台")
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.tools_tab = 0;
                                ui.navigate(Page::Dashboard, window, cx);
                            })),
                    )
                    .child(
                        Button::new("standby-tools")
                            .label("资源与诊断")
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.tools_tab = 0;
                                ui.tools_scroll.set_offset(Default::default());
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{idle_since, Duration, Instant, Performance};

    #[test]
    fn adaptive_hysteresis_and_explicit_intervals() {
        let mut perf = Performance {
            adaptive: true,
            ..Default::default()
        };
        assert_eq!(perf.interval(1, false, false, false), 1);
        perf.update_pressure(Some((11., 1)));
        perf.update_pressure(Some((7., 1)));
        assert_eq!(perf.interval(1, false, false, false), 5);
        assert_eq!(perf.interval(1, false, true, false), 15);
        perf.update_pressure(Some((2., 1)));
        assert_eq!(perf.interval(1, true, false, false), 3);
        assert_eq!(perf.interval(1, false, false, true), 10);
        perf.update_pressure(Some((1., 512 << 20)));
        assert!(perf.pressure);
        assert_eq!(perf.interval(60, true, true, true), 60);
        perf.update_pressure(None);
        assert!(!perf.pressure);
    }

    #[test]
    fn active_cache_cancels_idle_deadline() {
        let mut slot = None;
        let now = Instant::now();
        let grace = Duration::from_secs(300);
        assert!(!idle_since(&mut slot, false, now, grace));
        assert!(!idle_since(&mut slot, true, now + grace, grace));
        assert!(!idle_since(&mut slot, false, now + grace, grace));
        assert!(idle_since(&mut slot, false, now + grace * 2, grace));
    }
}
