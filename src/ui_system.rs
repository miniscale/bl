//! 系统状态：复用一秒定时器和已有只读快照。切到本页不会初始化账号、启动采样或联网。
use super::view::{row, text};
use super::*;
use crate::ui_layout::Palette;

#[path = "system_metrics.rs"]
mod metrics;
use metrics::{Counters, Daily, LoginSnapshot, Observation, Report};
pub(super) use metrics::{LoginResult, Startup};

pub(super) const TAB: usize = 12;

#[derive(Default)]
pub(super) struct System {
    pub(super) startup: Option<Startup>,
    ledger: Option<(Duration, bool)>,
    daily: Daily,
}

impl System {
    pub(super) fn finish_ledger(&mut self, elapsed: Duration, success: bool) {
        // 备份恢复、同步重载等后续操作不覆盖启动时的首次结果。
        self.ledger.get_or_insert((elapsed, success));
    }

    fn startup_view(&self, preview: bool, p: Palette) -> Div {
        let mut body = section("启动耗时分析", p);
        let Some(startup) = &self.startup else {
            return body.child(text("本次未记录启动分段。"));
        };
        body = body.child(text(format!(
            "{}初始化 {} · 最耗时：{}",
            if preview { "预览" } else { "" },
            milliseconds(startup.total()),
            startup.slowest().unwrap_or("暂无分段")
        )));
        let mut phases = row().flex_wrap();
        for &(label, elapsed) in &startup.phases {
            phases = phases.child(text(format!("{label} {}", milliseconds(elapsed))));
        }
        let ledger = match self.ledger {
            _ if preview => "示例预览不恢复本机账本".to_owned(),
            Some((cost, ok)) => format!(
                "首次账本恢复{} · {}",
                if ok { "完成" } else { "失败" },
                milliseconds(cost)
            ),
            None => "正在恢复账本…".to_owned(),
        };
        body.child(phases).child(text(ledger)).child(
            text("初始化计至主窗口首份展示快照，不是屏幕首帧。后台账本恢复计至结果回调，可能与初始化重叠，不计入分段合计。")
                .text_xs().text_color(p.muted),
        )
    }
}

fn milliseconds(duration: Duration) -> String {
    if duration < Duration::from_millis(1) {
        "<1 毫秒".into()
    } else {
        format!("{} 毫秒", duration.as_millis())
    }
}

fn section(title: &'static str, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w_full()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(p.soft)
        .child(text(title).font_weight(FontWeight::BOLD))
}

fn report_view(report: &Report) -> Stateful<Div> {
    let event = report.events;
    let cpu = report
        .cpu_peak
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| "无读数".into());
    let memory = report
        .memory_peak
        .map(|v| format!("{:.1} MiB", v as f64 / 1_048_576.))
        .unwrap_or_else(|| "无读数".into());
    let duration = crate::duration_format::format_seconds;
    div()
        .id(SharedString::from(format!("system-day-{}", report.date)))
        .flex()
        .flex_col()
        .gap_1()
        .child(text(format!(
            "{} · 观测 {} · 监控 {} · 其中调度受阻 {} · 采样间断 {} 次",
            report.date,
            duration(report.observed.as_secs()),
            duration(report.running.as_secs()),
            duration(report.blocked.as_secs()),
            report.gaps
        )))
        .child(text(format!(
            "断线 {} 次 · 建连失败 {} 次 · 恢复检查 {} 次",
            event.disconnects, event.failures, event.recoveries
        )))
        .child(text(format!(
            "进程 CPU 峰值 {cpu}（{} 点） · 私有提交峰值 {memory}（{} 点）",
            report.cpu_count, report.memory_count
        )))
}

fn local_day(stamp: &str) -> &str {
    stamp.split_once(' ').map_or(stamp, |(day, _)| day)
}

impl LotteryApp {
    pub(super) fn tick_system(&mut self, cx: &mut Context<Self>) {
        if self.preview || self.exiting || self.restore_busy {
            return;
        }
        // 只取 Copy 字段，不在锁内构造界面或遍历房间。锁忙时宁可漏点，不等待后台。
        let point = {
            let Ok(view) = self.shared.try_lock() else {
                return;
            };
            let health = &view.connections;
            let current = health.account_generation == view.account_generation;
            Observation {
                at: Instant::now(),
                wall_seconds: crate::model::now(),
                generation: view.account_generation,
                run: self.started_at,
                running: view.running && self.runner.is_some() && !self.stopping,
                blocked: current && health.blocked.is_some(),
                counters: if current {
                    Counters {
                        disconnects: health.disconnects,
                        failures: health.failures,
                        recoveries: health.recoveries,
                    }
                } else {
                    Counters::default()
                },
            }
        };
        self.system
            .daily
            .observe(local_day(&crate::model::local_time()), point);
        if let Some((at, cpu, memory)) = self.resources.new_sample() {
            self.system.daily.resource(at, cpu, memory);
        }
        if !self.ui_suspended && self.page == Page::Tools && self.tools_tab == TAB {
            cx.notify();
        }
    }

    fn system_account_view(&self, p: Palette, running: bool, cx: &mut Context<Self>) -> Div {
        let body = section("账号状态", p);
        if self.preview {
            return body.child(text("示例预览不读取或核验本机账号。"));
        }
        let api = self.account_client.current();
        let cooldown = api.as_ref().map_or(0, |api| api.cooldown_seconds());
        let login = LoginSnapshot {
            expired: self.health.expired || api.as_ref().is_some_and(|api| api.expired()),
            unverified: api.as_ref().is_some_and(|api| api.login_unverified()),
            checking: self.health.checking.is_some(),
            cached: api.is_some(),
            // engine::run 只在 nav 确认登录且账号匹配后才发布 running。
            monitor_verified: running && self.runner.is_some() && !self.stopping,
            last_result: self.health.last_result,
        };
        let mut details = row().flex_wrap().child(text(login.status()));
        if cooldown > 0 {
            details =
                details.child(text(format!("共享冷却剩余 {cooldown} 秒")).text_color(p.amber));
        }
        body.child(details)
            .child(
                row()
                    .flex_wrap()
                    .child(
                        Button::new("system-login-check")
                            .small()
                            .label(if login.checking {
                                "核验中…"
                            } else {
                                "联网检查登录"
                            })
                            .disabled(
                                login.checking || cooldown > 0 || self.restore_busy || self.exiting,
                            )
                            .on_click(cx.listener(|ui, _, _, cx| {
                                if !ui.restore_busy && !ui.ui_suspended {
                                    ui.check_login(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("system-open-account")
                            .small()
                            .label("账号与数据")
                            .disabled(self.exiting || self.restore_busy)
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.account_tab = AccountTab::Login;
                                ui.account_scroll.set_offset(Default::default());
                                ui.navigate(Page::Account, window, cx);
                            })),
                    ),
            )
            .child(
                text("仅显示本机状态与最近核验结果，不代表实时在线。打开本页不会发送请求。")
                    .text_xs()
                    .text_color(p.muted),
            )
    }

    pub(super) fn system_view(&self, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let mut daily = section("挂机健康日报", p);
        let snapshot = self
            .shared
            .try_lock()
            .ok()
            .map(|view| (view.account_generation, view.running));
        let stamp = crate::model::local_time();
        if self.preview {
            daily = daily.child(text("示例预览不统计真实挂机数据。"));
        } else if let Some((today, previous)) =
            snapshot.and_then(|(id, _)| self.system.daily.reports(id, local_day(&stamp)))
        {
            daily = daily.child(report_view(today));
            if let Some(previous) = previous {
                daily = daily.child(report_view(previous));
            }
            daily = daily.child(text("只保留本次运行、本账号今天及上一观测日。本机跨日重新计数，超过 5 秒的间断不补时。资源峰值只取已有读数，可在“资源与诊断”开启挂机采样。")
                .text_xs().text_color(p.muted));
        } else {
            daily = daily.child(text("等待当前账号的本机观测…"));
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .text_sm()
            .child(self.system_account_view(p, snapshot.is_some_and(|(_, running)| running), cx))
            .child(daily)
            .child(self.system.startup_view(self.preview, p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn later_reload_cannot_mask_startup_failure() {
        let mut state = System::default();
        state.finish_ledger(Duration::from_secs(1), false);
        state.finish_ledger(Duration::from_secs(2), true);
        assert_eq!(state.ledger, Some((Duration::from_secs(1), false)));
        assert_eq!(milliseconds(Duration::from_micros(985)), "<1 毫秒");
        assert_eq!(local_day("2026-01-02 00:00:00"), "2026-01-02");
    }
}
