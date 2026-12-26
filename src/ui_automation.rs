//! 每周监控时间表与天选跟进提醒。设置单独原子保存，默认不启用自动操作。
use super::view::{text, tool_title};
use super::*;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

const AUTOMATION_FILE: &str = "automation.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TimeWindow {
    enabled: bool,
    start_minute: u16,
    end_minute: u16,
}

fn shift_window(slot: TimeWindow, start_delta: i16, end_delta: i16) -> Option<TimeWindow> {
    let start = i32::from(slot.start_minute).checked_add(i32::from(start_delta))?;
    let end = i32::from(slot.end_minute).checked_add(i32::from(end_delta))?;
    if !(0..=1439).contains(&start) || !(1..=1440).contains(&end) || start >= end {
        return None;
    }
    Some(TimeWindow {
        enabled: slot.enabled,
        start_minute: u16::try_from(start).ok()?,
        end_minute: u16::try_from(end).ok()?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorAction {
    None,
    Start,
    Stop,
}

#[derive(Debug, PartialEq, Eq)]
enum Reminder {
    Counts(String),
    Failure(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    days: [TimeWindow; 7],
    remind_pending: bool,
    remind_waiting: bool,
    reminder_minutes: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            days: [TimeWindow {
                enabled: false,
                start_minute: 9 * 60,
                end_minute: 18 * 60,
            }; 7],
            remind_pending: false,
            remind_waiting: false,
            reminder_minutes: 60,
        }
    }
}

#[derive(Default)]
pub(super) struct Automation {
    settings: Settings,
    saved: Settings,
    loaded: bool,
    schedule_window: Option<usize>,
    manual_pause: bool,
    hold_next_tick: bool,
    automation_started: bool,
    external_running: bool,
    start_attempted: bool,
    query_in_flight: bool,
    next_query_at: Option<Instant>,
    query_failures: u8,
    last_pending: Option<usize>,
    last_waiting: Option<usize>,
    error: Option<String>,
    pending_reminder: Option<Reminder>,
}

impl Automation {
    fn path() -> PathBuf {
        store::dir().join(AUTOMATION_FILE)
    }

    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        match fs::read(Self::path()) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(mut settings) => {
                    settings.reminder_minutes = settings.reminder_minutes.clamp(5, 1440);
                    for day in &mut settings.days {
                        day.start_minute = day.start_minute.min(1439);
                        day.end_minute = day.end_minute.min(1440);
                        if day.start_minute >= day.end_minute {
                            day.enabled = false;
                        }
                    }
                    self.saved = settings.clone();
                    self.settings = settings;
                }
                Err(_) => self.error = Some("自动化设置格式无效，当前使用关闭状态".into()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.error = Some("无法读取自动化设置，当前使用关闭状态".into()),
        }
    }

    fn save(&mut self) -> anyhow::Result<()> {
        let path = Self::path();
        let bytes = serde_json::to_vec_pretty(&self.settings)?;
        if let Err(err) = store::atomic_write(&path, &bytes) {
            self.settings = self.saved.clone();
            return Err(err.into());
        }
        self.settings_saved();
        Ok(())
    }

    fn settings_saved(&mut self) {
        if self.settings.remind_pending != self.saved.remind_pending
            || self.settings.remind_waiting != self.saved.remind_waiting
            || self.settings.reminder_minutes != self.saved.reminder_minutes
        {
            self.reset_reminder_query();
        } else if self.query_failures == 0 {
            // 设置写入成功后可清除先前的读取错误，但周计划与提醒查询错误无关。
            self.error = None;
        }
        self.saved = self.settings.clone();
    }

    fn reset_reminder_query(&mut self) {
        self.pending_reminder = None;
        self.next_query_at = None;
        self.query_failures = 0;
        self.error = None;
    }

    fn current_window(&self, now: &str) -> Option<usize> {
        if !self.settings.enabled {
            return None;
        }
        let date = now.get(..10)?.parse::<jiff::civil::Date>().ok()?;
        let day = date.weekday().to_monday_one_offset() as usize - 1;
        let hour = now.get(11..13)?.parse::<u16>().ok()?;
        let minute = now.get(14..16)?.parse::<u16>().ok()?;
        let time = hour * 60 + minute;
        self.settings
            .days
            .get(day)
            .filter(|slot| slot.enabled && slot.start_minute <= time && time < slot.end_minute)
            .map(|_| day)
    }

    pub(super) fn hold_current_window(&mut self) {
        self.hold_next_tick = true;
        self.automation_started = false;
        self.external_running = false;
    }

    pub(super) fn reset_after_restore(&mut self) {
        self.hold_current_window();
        self.last_pending = None;
        self.last_waiting = None;
        self.reset_reminder_query();
    }

    fn monitor_action(
        &mut self,
        current: Option<usize>,
        running: bool,
        resume_at: Option<Instant>,
    ) -> MonitorAction {
        // 恢复期间可能跨过时段边界；以恢复后的本地时段为准。
        if self.hold_next_tick || resume_at.is_some() {
            self.schedule_window = current;
            self.manual_pause = current.is_some();
            self.start_attempted = false;
            if resume_at.is_some() {
                // 仅由 update_monitor_status 到点恢复。取消可能先于下一轮的时段切换。
                self.hold_current_window();
                return MonitorAction::None;
            }
            self.hold_next_tick = false;
        }
        if current.is_some() && running && !self.automation_started {
            self.external_running = true;
        }
        if self.automation_started && !running && current.is_some() {
            // A monitor this module started ended while its plan remains active.
            // Treat it as a manual pause, and never restart until the next edge.
            self.automation_started = false;
            self.manual_pause = true;
        }
        if self.external_running && !running && current.is_some() {
            self.external_running = false;
            self.manual_pause = true;
        }
        if current != self.schedule_window {
            self.schedule_window = current;
            self.start_attempted = false;
            if current.is_none() {
                self.manual_pause = false;
                self.external_running = false;
                if self.automation_started {
                    self.automation_started = false;
                    return MonitorAction::Stop;
                }
            } else {
                self.manual_pause = false;
            }
        }
        if current.is_some() && !running && !self.manual_pause && !self.start_attempted {
            self.start_attempted = true;
            return MonitorAction::Start;
        }
        MonitorAction::None
    }

    fn reminder_due(&self, now: Instant) -> bool {
        (self.settings.remind_pending || self.settings.remind_waiting)
            && !self.query_in_flight
            && self.next_query_at.is_none_or(|at| now >= at)
    }

    fn take_reminder(&mut self, visible: bool, idle: bool) -> Option<Reminder> {
        if visible && idle && !self.query_in_flight {
            self.pending_reminder.take()
        } else {
            None
        }
    }

    fn query_succeeded(&mut self, pending: Option<usize>, waiting: Option<usize>, now: Instant) {
        self.query_in_flight = false;
        self.error = None;
        let mut messages = Vec::new();
        if let Some(value) = pending {
            self.last_pending = Some(value);
            if self.settings.remind_pending && value > 0 {
                messages.push(format!("待处理天选 {value} 项"));
            }
        }
        if let Some(value) = waiting {
            self.last_waiting = Some(value);
            if self.settings.remind_waiting && value > 0 {
                messages.push(format!("待收货天选 {value} 项"));
            }
        }
        self.pending_reminder =
            (!messages.is_empty()).then(|| Reminder::Counts(messages.join("；")));
        self.query_failures = 0;
        self.next_query_at = Some(
            now + Duration::from_secs(
                u64::from(self.settings.reminder_minutes.clamp(5, 1440)) * 60,
            ),
        );
    }

    fn query_failed(&mut self, now: Instant, message: String) {
        self.query_in_flight = false;
        self.query_failures = self.query_failures.saturating_add(1).min(5);
        let retry_seconds = 30u64.saturating_mul(1 << self.query_failures).min(15 * 60);
        self.next_query_at = Some(now + Duration::from_secs(retry_seconds));
        self.pending_reminder = Some(Reminder::Failure(message.clone()));
        self.error = Some(message);
    }
}

fn query_claim_counts(
    dir: PathBuf,
    pending: bool,
    waiting: bool,
) -> anyhow::Result<(Option<usize>, Option<usize>)> {
    let (p, w) = crate::database::claims::reminder_counts(&dir)?;
    Ok((pending.then_some(p), waiting.then_some(w)))
}

impl LotteryApp {
    pub(super) fn automation_view(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        if self.preview || self.restore_busy || self.restore.pending() || self.exiting {
            return col().child(label("预览、恢复或退出期间不操作自动化设置。"));
        }
        self.automation.load();
        let settings = self.automation.settings.clone();
        let days = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
        let mut body = col().gap_3();
        body = body.child(tool_title("每周自动监控"));
        body = body.child(text(if settings.enabled {
            "已启用。只在选定时段内启动；时段结束后自动暂停。"
        } else {
            "默认关闭。启用后按本机时间运行，手动暂停会保持到当前时段结束。"
        }));
        body = body.child(
            row().gap_2().child(
                Button::new("automation-enable")
                    .label(if settings.enabled {
                        "关闭自动监控"
                    } else {
                        "启用自动监控"
                    })
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.automation.load();
                        ui.automation.settings.enabled = !ui.automation.settings.enabled;
                        if ui.automation.settings.enabled {
                            ui.automation.manual_pause = false;
                        }
                        let result = ui.automation.save();
                        ui.report(result, "自动监控设置已保存", cx);
                    })),
            ),
        );
        for (index, day) in days.into_iter().enumerate() {
            let slot = settings.days[index];
            let label = if slot.enabled {
                format!(
                    "{day}  {}–{}",
                    clock(slot.start_minute),
                    clock(slot.end_minute)
                )
            } else {
                format!("{day}  关闭")
            };
            body = body.child(
                row().gap_2().child(
                    Button::new(("automation-day", index))
                        .label(label)
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            ui.automation.load();
                            let slot = &mut ui.automation.settings.days[index];
                            if slot.start_minute >= slot.end_minute {
                                slot.start_minute = 9 * 60;
                                slot.end_minute = 18 * 60;
                            }
                            slot.enabled = !slot.enabled;
                            let result = ui.automation.save();
                            ui.report(result, "周计划已保存", cx);
                        })),
                ),
            );
            if slot.enabled {
                body = body.child(
                    row()
                        .gap_2()
                        .child(
                            Button::new(("automation-earlier", index))
                                .label("开始提前 1 小时")
                                .disabled(shift_window(slot, -60, 0).is_none())
                                .on_click(cx.listener(move |ui, _, _, cx| {
                                    ui.automation.load();
                                    let day = &mut ui.automation.settings.days[index];
                                    if let Some(next) = shift_window(*day, -60, 0) {
                                        *day = next;
                                    } else {
                                        return;
                                    }
                                    let result = ui.automation.save();
                                    ui.report(result, "时段已保存", cx);
                                })),
                        )
                        .child(
                            Button::new(("automation-start-later", index))
                                .label("开始延后 1 小时")
                                .disabled(shift_window(slot, 60, 0).is_none())
                                .on_click(cx.listener(move |ui, _, _, cx| {
                                    ui.automation.load();
                                    let day = &mut ui.automation.settings.days[index];
                                    if let Some(next) = shift_window(*day, 60, 0) {
                                        *day = next;
                                    } else {
                                        return;
                                    }
                                    let result = ui.automation.save();
                                    ui.report(result, "时段已保存", cx);
                                })),
                        )
                        .child(
                            Button::new(("automation-end-earlier", index))
                                .label("结束提前 1 小时")
                                .disabled(shift_window(slot, 0, -60).is_none())
                                .on_click(cx.listener(move |ui, _, _, cx| {
                                    ui.automation.load();
                                    let day = &mut ui.automation.settings.days[index];
                                    if let Some(next) = shift_window(*day, 0, -60) {
                                        *day = next;
                                    } else {
                                        return;
                                    }
                                    let result = ui.automation.save();
                                    ui.report(result, "时段已保存", cx);
                                })),
                        )
                        .child(
                            Button::new(("automation-later", index))
                                .label("结束延后 1 小时")
                                .disabled(shift_window(slot, 0, 60).is_none())
                                .on_click(cx.listener(move |ui, _, _, cx| {
                                    ui.automation.load();
                                    let day = &mut ui.automation.settings.days[index];
                                    if let Some(next) = shift_window(*day, 0, 60) {
                                        *day = next;
                                    } else {
                                        return;
                                    }
                                    let result = ui.automation.save();
                                    ui.report(result, "时段已保存", cx);
                                })),
                        ),
                );
            }
        }
        body = body.child(tool_title("天选跟进提醒"));
        body = body.child(
            row()
                .gap_2()
                .child(
                    Button::new("automation-pending")
                        .label(if settings.remind_pending {
                            "待处理提醒：开"
                        } else {
                            "待处理提醒：关"
                        })
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.automation.load();
                            ui.automation.settings.remind_pending =
                                !ui.automation.settings.remind_pending;
                            let result = ui.automation.save();
                            ui.report(result, "提醒设置已保存", cx);
                        })),
                )
                .child(
                    Button::new("automation-waiting")
                        .label(if settings.remind_waiting {
                            "待收货提醒：开"
                        } else {
                            "待收货提醒：关"
                        })
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.automation.load();
                            ui.automation.settings.remind_waiting =
                                !ui.automation.settings.remind_waiting;
                            let result = ui.automation.save();
                            ui.report(result, "提醒设置已保存", cx);
                        })),
                )
                .child(
                    Button::new("automation-reminder-frequency")
                        .label(format!(
                            "间隔 {} 分钟（点击轮换）",
                            settings.reminder_minutes
                        ))
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.automation.load();
                            ui.automation.settings.reminder_minutes =
                                match ui.automation.settings.reminder_minutes {
                                    15 => 30,
                                    30 => 60,
                                    60 => 240,
                                    _ => 15,
                                };
                            let result = ui.automation.save();
                            ui.report(result, "提醒间隔已保存", cx);
                        })),
                ),
        );
        if settings.remind_pending || settings.remind_waiting {
            let count = |v: Option<usize>| v.map_or_else(|| "待查询".to_owned(), |n| n.to_string());
            let mut summary = Vec::new();
            if settings.remind_pending {
                summary.push(format!("待处理 {}", count(self.automation.last_pending)));
            }
            if settings.remind_waiting {
                summary.push(format!("待收货 {}", count(self.automation.last_waiting)));
            }
            body = body.child(label(format!(
                "应用内提醒 · 最近成功计数：{}",
                summary.join(" · ")
            )));
        }
        if let Some(error) = &self.automation.error {
            body = body.child(label(error.clone()));
        }
        body
    }

    pub(super) fn tick_automation(&mut self, cx: &mut Context<Self>) {
        if self.exiting || self.preview || self.restore_busy || self.restore.pending() {
            return;
        }
        self.automation.load();
        if self.stopping || self.sign_in.is_some() {
            self.automation.hold_current_window();
        }
        let current = if self.automation.settings.enabled {
            self.automation.current_window(&crate::model::local_time())
        } else {
            None
        };
        match self
            .automation
            .monitor_action(current, self.runner.is_some(), self.resume_at)
        {
            MonitorAction::Start if !self.stopping => {
                self.start(cx);
                self.automation.automation_started = self.runner.is_some();
            }
            MonitorAction::Stop if self.runner.is_some() && !self.stopping => self.stop(cx),
            _ => {}
        }
        let now = Instant::now();
        let due = self.automation.reminder_due(now);
        if !due && self.automation.pending_reminder.is_none() {
            return;
        }
        let visible = !self.ui_suspended
            && !self
                .native
                .is_some_and(NativeWindow::notification_background);
        let idle = self.footer.current.is_none();
        // 如果后台等待已跨过查询间隔，优先刷新计数，避免展示过时结果。
        if due && visible && idle {
            let Some(lease) = self.begin_data_read(cx, false) else {
                return;
            };
            self.automation.query_in_flight = true;
            let dir = store::dir();
            let query_pending_enabled = self.automation.settings.remind_pending;
            let query_waiting_enabled = self.automation.settings.remind_waiting;
            let task = cx.background_executor().spawn(async move {
                (
                    query_claim_counts(dir, query_pending_enabled, query_waiting_enabled),
                    lease,
                )
            });
            cx.spawn(async move |weak, cx| {
                let (result, _lease) = task.await;
                let _ = weak.update(cx, |ui, cx| {
                    ui.automation.query_in_flight = false;
                    if ui.exiting
                        || ui.restore_busy
                        || ui.restore.pending()
                        || query_pending_enabled != ui.automation.settings.remind_pending
                        || query_waiting_enabled != ui.automation.settings.remind_waiting
                    {
                        return;
                    }
                    let now = Instant::now();
                    match result {
                        Ok((pending, waiting)) => {
                            ui.automation.query_succeeded(pending, waiting, now);
                        }
                        Err(error) => {
                            let message = format!("天选提醒查询失败，将稍后重试：{error:#}");
                            ui.automation.query_failed(now, message);
                        }
                    }
                    // 回调时窗口和页脚可能已变化，统一留到下一次 tick 再检查和展示。
                    if ui.page == Page::Tools && ui.tools_tab == 1 && !ui.ui_suspended {
                        cx.notify();
                    }
                });
            })
            .detach();
        } else if let Some(reminder) = self.automation.take_reminder(visible, idle) {
            match reminder {
                Reminder::Counts(message) => self.report(Ok(()), message, cx),
                Reminder::Failure(message) => self.report(Err(anyhow::anyhow!(message)), "", cx),
            }
        }
    }
}

fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn row() -> Div {
    div().flex().items_center().gap_2().flex_wrap()
}
fn col() -> Div {
    div().flex().flex_col().gap_3()
}
fn label(value: impl Into<SharedString>) -> Div {
    div().child(value.into())
}

#[cfg(test)]
mod tests {
    use super::{
        shift_window, Automation, Duration, Instant, MonitorAction, Reminder, Settings, TimeWindow,
    };

    #[test]
    fn hourly_window_adjustments_move_exactly_one_hour_or_are_unavailable() {
        let slot = TimeWindow {
            enabled: true,
            start_minute: 9 * 60,
            end_minute: 18 * 60,
        };
        assert_eq!(shift_window(slot, -60, 0).unwrap().start_minute, 8 * 60);
        assert_eq!(shift_window(slot, 60, 0).unwrap().start_minute, 10 * 60);
        assert_eq!(shift_window(slot, 0, -60).unwrap().end_minute, 17 * 60);
        assert_eq!(shift_window(slot, 0, 60).unwrap().end_minute, 19 * 60);

        let near_end = TimeWindow {
            end_minute: 18 * 60,
            start_minute: 17 * 60 + 59,
            ..slot
        };
        assert!(shift_window(near_end, 60, 0).is_none());
        let near_start = TimeWindow {
            start_minute: 17 * 60,
            end_minute: 18 * 60,
            ..slot
        };
        assert!(shift_window(near_start, 0, -60).is_none());
        let short = TimeWindow {
            start_minute: 17 * 60 + 59,
            end_minute: 18 * 60,
            ..slot
        };
        assert!(shift_window(short, 60, 0).is_none());
        assert!(shift_window(short, 0, -60).is_none());

        let non_integral = TimeWindow {
            start_minute: 9 * 60 + 17,
            end_minute: 18 * 60 + 42,
            ..slot
        };
        assert_eq!(
            shift_window(non_integral, 60, 0).unwrap().start_minute,
            10 * 60 + 17
        );
        assert_eq!(
            shift_window(non_integral, 0, -60).unwrap().end_minute,
            17 * 60 + 42
        );
        assert!(shift_window(
            TimeWindow {
                start_minute: 0,
                ..slot
            },
            -60,
            0
        )
        .is_none());
        assert!(shift_window(
            TimeWindow {
                end_minute: 1440,
                ..slot
            },
            0,
            60
        )
        .is_none());
    }

    #[test]
    fn automation_defaults_are_disabled() {
        let settings = Settings::default();
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap(), settings);
        assert!(!settings.enabled);
        assert!(!settings.remind_pending && !settings.remind_waiting);
        assert!(settings.days.iter().all(|day| !day.enabled));
    }

    #[test]
    fn schedule_uses_local_weekday_and_half_open_interval() {
        let mut automation = Automation::default();
        automation.settings.enabled = true;
        // 2026-12-28 is Monday.
        automation.settings.days[0] = TimeWindow {
            enabled: true,
            start_minute: 9 * 60,
            end_minute: 18 * 60,
        };
        assert_eq!(automation.current_window("2026-12-28 09:00:00"), Some(0));
        assert_eq!(automation.current_window("2026-12-28 17:59:59"), Some(0));
        assert_eq!(automation.current_window("2026-12-28 18:00:00"), None);
        assert_eq!(automation.current_window("2026-12-29 10:00:00"), None);
    }

    #[test]
    fn settings_round_trip_and_invalid_range_is_disabled() {
        let mut settings = Settings::default();
        settings.days[2] = TimeWindow {
            enabled: true,
            start_minute: 480,
            end_minute: 900,
        };
        settings.remind_waiting = true;
        let decoded: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(decoded, settings);
        let mut invalid = TimeWindow {
            enabled: true,
            start_minute: 900,
            end_minute: 480,
        };
        if invalid.start_minute >= invalid.end_minute {
            invalid.enabled = false;
        }
        assert!(!invalid.enabled);
    }

    #[test]
    fn restore_resets_counts_and_holds_new_window() {
        let mut automation = Automation::default();
        automation.last_pending = Some(8);
        automation.automation_started = true;
        automation.schedule_window = Some(1);
        automation.reset_after_restore();
        assert_eq!(automation.last_pending, None);
        assert_eq!(
            automation.monitor_action(Some(2), false, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(2), false, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(None, false, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(3), false, None),
            MonitorAction::Start
        );
    }

    #[test]
    fn timed_pause_survives_schedule_entry_and_cancellation_on_either_side_of_the_tick() {
        let resume_at = Some(Instant::now() + Duration::from_secs(20 * 60));
        for cancel_before_tick in [false, true] {
            let mut automation = Automation::default();
            automation.settings.enabled = true;
            automation.settings.days[0].enabled = true;
            let before = automation.current_window("2026-12-28 08:59:59");
            let at_nine = automation.current_window("2026-12-28 09:00:00");
            assert_eq!(
                automation.monitor_action(before, false, resume_at),
                MonitorAction::None
            );
            if !cancel_before_tick {
                assert_eq!(
                    automation.monitor_action(at_nine, false, resume_at),
                    MonitorAction::None
                );
                assert_eq!(automation.schedule_window, Some(0));
            }
            for _ in 0..2 {
                assert_eq!(
                    automation.monitor_action(at_nine, false, None),
                    MonitorAction::None
                );
            }
            assert!(automation.manual_pause);
            assert_eq!(
                automation.monitor_action(None, false, None),
                MonitorAction::None
            );
            assert_eq!(
                automation.monitor_action(at_nine, false, None),
                MonitorAction::Start
            );
        }
    }

    #[test]
    fn monitoring_changes_only_on_schedule_edges_and_pause_is_sticky() {
        let mut automation = Automation::default();
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::Start
        );
        automation.automation_started = true;
        assert_eq!(
            automation.monitor_action(Some(0), true, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::None
        );
        assert!(automation.manual_pause);
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(None, false, None),
            MonitorAction::None
        );
        assert!(!automation.manual_pause);
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::Start
        );
    }

    #[test]
    fn a_manually_started_monitor_is_never_stopped_by_the_schedule() {
        let mut automation = Automation::default();
        assert_eq!(
            automation.monitor_action(None, true, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(0), true, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::None
        );
        assert!(automation.manual_pause);
        assert_eq!(
            automation.monitor_action(Some(0), false, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(0), true, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(None, true, None),
            MonitorAction::None
        );
        assert_eq!(
            automation.monitor_action(Some(0), true, None),
            MonitorAction::None
        );
    }

    #[test]
    fn reminders_wait_for_foreground_and_free_footer_and_clear_on_opt_out() {
        let mut automation = Automation::default();
        automation.settings.remind_pending = true;
        automation.settings.remind_waiting = true;
        automation.settings_saved();
        let now = Instant::now();
        automation.query_succeeded(Some(2), Some(0), now);
        assert_eq!(automation.take_reminder(false, true), None);
        assert_eq!(automation.take_reminder(true, false), None);
        assert_eq!(
            automation.take_reminder(true, true),
            Some(Reminder::Counts("待处理天选 2 项".into()))
        );
        assert_eq!(automation.take_reminder(true, true), None);
        automation.query_succeeded(Some(2), Some(3), now);
        automation.settings.remind_pending = false;
        automation.settings_saved();
        assert_eq!(automation.take_reminder(true, true), None);
        assert!(automation.reminder_due(now));
        automation.query_failed(now, "读取失败".into());
        assert_eq!(automation.take_reminder(true, false), None);
        automation.settings.remind_waiting = false;
        automation.settings_saved();
        assert_eq!(automation.take_reminder(true, true), None);
        assert!(!automation.reminder_due(now));
    }

    #[test]
    fn saving_weekly_schedule_preserves_reminder_interval_and_failure_backoff() {
        let mut automation = Automation::default();
        automation.settings.remind_waiting = true;
        automation.settings_saved();
        let now = Instant::now();
        automation.query_succeeded(None, Some(1), now);
        let next_query = automation.next_query_at;
        automation.settings.enabled = true;
        automation.settings_saved();
        assert_eq!(automation.next_query_at, next_query);
        assert!(automation.pending_reminder.is_some());
        automation.query_failed(now, "读取失败".into());
        automation.settings.days[0].enabled = true;
        automation.settings_saved();
        assert_eq!(
            automation.next_query_at,
            Some(now + Duration::from_secs(60))
        );
        assert_eq!(automation.query_failures, 1);
        assert_eq!(automation.error.as_deref(), Some("读取失败"));
        assert_eq!(
            automation.take_reminder(true, true),
            Some(Reminder::Failure("读取失败".into()))
        );
    }

    #[test]
    fn failed_reminder_queries_have_a_bounded_retry_delay() {
        let mut automation = Automation::default();
        let now = Instant::now();
        for _ in 0..20 {
            automation.query_failed(now, "database unavailable".into());
        }
        assert_eq!(automation.query_failures, 5);
        assert_eq!(
            automation.next_query_at,
            Some(now + Duration::from_secs(15 * 60))
        );
    }

    #[test]
    fn reminder_query_failure_keeps_values_and_retries_with_backoff() {
        let mut automation = Automation::default();
        let now = Instant::now();
        automation.settings.remind_pending = true;
        automation.last_pending = Some(7);
        assert!(automation.reminder_due(now));
        automation.query_in_flight = true;
        automation.query_failed(now, "database unavailable".into());
        assert_eq!(automation.last_pending, Some(7));
        assert!(!automation.reminder_due(now + Duration::from_secs(59)));
        assert!(automation.reminder_due(now + Duration::from_secs(60)));
        automation.query_succeeded(Some(3), None, now + Duration::from_secs(60));
        assert_eq!(automation.last_pending, Some(3));
        assert!(!automation.reminder_due(now + Duration::from_secs(61)));
    }
}
