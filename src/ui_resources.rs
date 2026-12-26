//! 工具页资源采样、长测与脱敏诊断导出。
use super::view::{row, text, tool_title};
use super::*;
use crate::ui_layout::Palette;
use stats::{elapsed_text, Alerts, Growth, Metric, Summary, MAX_GAP};
use std::{collections::VecDeque, fs::OpenOptions, io::Write};

#[path = "ui_resource_stats.rs"]
mod stats;

const TREND_LIMIT: usize = 120;
const LONG_TEST_LIMIT: usize = 24 * 60 * 60 / 5;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const THREAD_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
    at_seconds: u64,
    cpu_percent: Option<f32>,
    memory_bytes: Option<u64>,
    threads: Option<u32>,
    connections: Option<u32>,
    cache_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestDuration {
    EightHours,
    TwentyFourHours,
}
impl TestDuration {
    fn seconds(self) -> u64 {
        match self {
            Self::EightHours => 8 * 3600,
            Self::TwentyFourHours => 24 * 3600,
        }
    }
}

#[derive(Default)]
pub(super) struct Resources {
    samples: VecDeque<Sample>,
    long_samples: VecDeque<Sample>,
    started: Option<Instant>,
    last_sample: Option<Instant>,
    last_thread_sample: Option<Instant>,
    cpu_previous: Option<(u64, Instant)>,
    eco: bool,
    sampling_enabled: bool,
    alerts: Alerts,
    test_duration: Option<TestDuration>,
    test_started: Option<Instant>,
    summary: Option<Summary>,
    baseline: Option<Summary>,
    last_hourly: Option<u64>,
    hourly: Option<[u64; 3]>,
    report: String,
    feedback: String,
}

impl Resources {
    fn test_active(&mut self, now: Instant) -> bool {
        let Some(start) = self.test_started else {
            return false;
        };
        if now.duration_since(start).as_secs()
            < self
                .test_duration
                .unwrap_or(TestDuration::EightHours)
                .seconds()
        {
            return true;
        }
        self.stop_test(now);
        self.feedback = "长测达到设定时长并自动停止。".into();
        false
    }
    pub(super) fn eco(&self) -> bool {
        self.eco
    }

    pub(super) fn latest_load(&self) -> Option<(f32, u64)> {
        let (_, cpu, memory) = self.new_sample()?;
        Some((cpu?, memory?))
    }

    /// 同一个采样点返回相同时间戳，多个只读消费者各自按时间戳去重。
    pub(super) fn new_sample(&self) -> Option<(Instant, Option<f32>, Option<u64>)> {
        let at = self.last_sample?;
        let latest = self.latest_at(Instant::now())?;
        Some((at, latest.cpu_percent, latest.memory_bytes))
    }

    fn latest_at(&self, now: Instant) -> Option<&Sample> {
        if now.checked_duration_since(self.last_sample?)? > MAX_GAP {
            return None;
        }
        self.samples.back()
    }

    fn push(&mut self, mut sample: Sample, now: Instant, fresh_threads: bool) {
        self.alerts.observe(now, &sample, fresh_threads);
        // 趋势始终使用同一时间原点，长测 CSV 则从本轮开始计时。
        sample.at_seconds = now
            .duration_since(*self.started.get_or_insert(now))
            .as_secs();
        push_bounded(&mut self.samples, sample.clone(), TREND_LIMIT);
        if let Some(start) = self.test_started {
            sample.at_seconds = now.duration_since(start).as_secs();
            if let Some(summary) = self.summary.as_mut() {
                summary.add(&sample);
            }
            let minute = sample.at_seconds / 60;
            if self
                .long_samples
                .back()
                .is_some_and(|s| sample.at_seconds.saturating_sub(s.at_seconds) > MAX_GAP.as_secs())
                || sample.memory_bytes.is_none()
            {
                self.hourly = None;
            }
            push_bounded(&mut self.long_samples, sample, LONG_TEST_LIMIT);
            if self.last_hourly != Some(minute) {
                self.last_hourly = Some(minute);
                self.hourly = stats::hourly_growth(&self.long_samples);
            }
        }
        self.last_sample = Some(now);
    }

    fn show_alert(&mut self, footer: &mut Footer, foreground: bool, now: Instant) -> bool {
        if !foreground || footer.current.is_some() || footer.hovered_since.is_some() {
            return false;
        }
        let Some(message) = self.alerts.take_notice(now) else {
            return false;
        };
        footer.show(FeedbackKind::Warning, message, now);
        true
    }

    fn report_text(&self, counts: (usize, usize, usize)) -> String {
        let latest = self.latest_at(Instant::now());
        let (warning, network, other) = counts;
        format!(
            "资源诊断报告\n采样点：{}\nCPU：{}\n内存：{}\n线程：{}\n连接：{}\n缓存：{}\n日志分类统计（仅计数）：警告 {}，网络 {}，其他 {}\n低资源模式：{}\n",
            self.samples.len(), show_cpu(latest.and_then(|s| s.cpu_percent)),
            latest.and_then(|s| s.memory_bytes).map(bytes).unwrap_or_else(|| "未知".into()),
            latest.and_then(|s| s.threads).map(|v| v.to_string()).unwrap_or_else(|| "未知".into()),
            latest.and_then(|s| s.connections).map(|v| v.to_string()).unwrap_or_else(|| "未知".into()),
            latest.and_then(|s| s.cache_bytes).map(bytes).unwrap_or_else(|| "未知".into()),
            warning, network, other, if self.eco { "开启" } else { "关闭" })
    }

    fn begin_test(&mut self, duration: TestDuration, now: Instant) {
        self.test_duration = Some(duration);
        self.test_started = Some(now);
        self.summary = Some(Summary::new(duration, self.eco));
        self.cpu_previous = None;
        self.last_thread_sample = None;
        self.long_samples.clear();
        self.last_hourly = None;
        self.hourly = None;
        self.feedback = "长测已开始；约每 5 秒记录一次，停止后可手动保存基线。".into();
    }

    fn stop_test(&mut self, now: Instant) {
        if let (Some(start), Some(summary)) = (self.test_started.take(), self.summary.as_mut()) {
            summary.elapsed(now.duration_since(start).as_secs());
        }
    }

    fn toggle_test(
        &mut self,
        duration: TestDuration,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
    ) {
        if self.test_started.is_some() {
            self.stop_test(Instant::now());
            self.feedback = "长测已停止，可导出当前记录。".into();
        } else {
            self.begin_test(duration, Instant::now());
        }
        window.refresh();
        cx.notify();
    }

    fn save_baseline(&mut self, preview: bool, dir: &Path) -> Result<()> {
        ensure!(!preview, "预览不保存基线");
        ensure!(self.test_started.is_none(), "请先停止长测");
        let summary = self
            .summary
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("尚无长测摘要"))?;
        summary.save(dir)?;
        self.baseline = None;
        Ok(())
    }

    fn load_baseline(&mut self, preview: bool, dir: &Path) -> Result<()> {
        ensure!(!preview, "预览不读取基线");
        self.baseline = Summary::load(dir)?;
        ensure!(
            self.baseline.is_some(),
            "尚无基线，请先保存一次已停止的长测。"
        );
        Ok(())
    }

    fn export_long_test(
        &mut self,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
    ) {
        let mut out = String::from(
            "elapsed_seconds,cpu_percent,memory_bytes,threads,connections,cache_bytes\n",
        );
        for s in &self.long_samples {
            out.push_str(&format!(
                "{},{},{},{},{},{}\n",
                s.at_seconds,
                opt_num(s.cpu_percent.map(|v| v as f64)),
                opt_num(s.memory_bytes.map(|v| v as f64)),
                opt_num(s.threads.map(|v| v as f64)),
                opt_num(s.connections.map(|v| v as f64)),
                opt_num(s.cache_bytes.map(|v| v as f64))
            ));
        }
        self.feedback = export_text("resource-test", &out, preview)
            .map(|path| format!("长测已导出：{}", path.display()))
            .unwrap_or_else(|e| format!("长测导出失败：{e:#}"));
        window.refresh();
        cx.notify();
    }

    fn sample(&mut self, shared: &crate::model::Shared, now: Instant) {
        // 休眠或长时间离开资源页后，不把整段空档折算为当前负载。
        if self.latest_at(now).is_none() {
            self.cpu_previous = None;
            self.last_thread_sample = None;
        }
        let mut sample = Sample::default();
        sample.cpu_percent = process_cpu_percent(&mut self.cpu_previous, now);
        let enumerate_threads = self
            .last_thread_sample
            .map_or(true, |last| now.duration_since(last) >= THREAD_INTERVAL);
        let (memory, threads) = process_memory_threads(enumerate_threads);
        sample.memory_bytes = memory;
        sample.threads = if enumerate_threads {
            threads
        } else {
            self.samples.back().and_then(|s| s.threads)
        };
        if enumerate_threads {
            self.last_thread_sample = Some(now);
        }
        if let Ok(view) = shared.lock() {
            sample.cache_bytes = Some(view.logs.retained_bytes() as u64);
            sample.connections = Some(
                view.rooms
                    .iter()
                    .filter(|room| room.connected)
                    .count()
                    .min(u32::MAX as usize) as u32,
            );
        }
        self.push(sample, now, enumerate_threads);
    }
}

impl LotteryApp {
    pub(super) fn resources_view(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let resources = &mut self.resources;
        resources.started.get_or_insert_with(Instant::now);
        let latest = resources.latest_at(Instant::now());
        let status = |name: &'static str, value: String| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(rems(6.))
                .gap_1()
                .child(text(name).text_sm().text_color(p.muted))
                .child(text(value).font_weight(FontWeight::SEMIBOLD))
        };
        let test_text = if let Some(start) = resources.test_started {
            let duration = resources
                .test_duration
                .unwrap_or(TestDuration::EightHours)
                .seconds();
            format!(
                "长测运行中：{} / {} 小时，记录 {} 点",
                elapsed_text(start.elapsed().as_secs()),
                duration / 3600,
                resources.long_samples.len()
            )
        } else {
            format!("长测已停止，保留 {} 点", resources.long_samples.len())
        };
        let mut rules = row().flex_wrap().gap_2().child(
            Button::new("resource-alerts")
                .small()
                .label(if resources.alerts.enabled {
                    "资源告警：开"
                } else {
                    "资源告警：关"
                })
                .on_click(cx.listener(|ui, _, _, cx| {
                    ui.resources.alerts.toggle();
                    cx.notify();
                })),
        );
        for metric in Metric::ALL {
            rules = rules.child(
                Button::new(("alert-rule", metric as usize))
                    .small()
                    .label(resources.alerts.label(metric))
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        ui.resources.alerts.cycle(metric);
                        cx.notify();
                    })),
            );
        }
        let alerts = resources.alerts.active();
        let metrics = row()
            .flex_wrap()
            .items_start()
            .child(status("CPU", show_cpu(latest.and_then(|s| s.cpu_percent))))
            .child(status(
                "内存",
                latest
                    .and_then(|s| s.memory_bytes)
                    .map(bytes)
                    .unwrap_or_else(|| "未知".into()),
            ))
            .child(status(
                "线程",
                latest
                    .and_then(|s| s.threads)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "未知".into()),
            ))
            .child(status(
                "活动连接",
                latest
                    .and_then(|s| s.connections)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "未知".into()),
            ))
            .child(status(
                "日志缓存估算",
                latest
                    .and_then(|s| s.cache_bytes)
                    .map(bytes)
                    .unwrap_or_else(|| "未知".into()),
            ));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(tool_title("资源观察"))
            .child(metrics)
            .child(text(Growth::measure(&resources.samples).description()).text_sm())
            .child(tool_title("资源告警").pt_3().border_t_1().border_color(p.line))
            .child(rules)
            .child(
                text("点击阈值切换；开启后后台也会采样，持续超限 60 秒在前台提示。仅本次运行。 ")
                    .text_sm()
                    .text_color(p.muted),
            )
            .when(!alerts.is_empty(), |body| {
                body.child(text(format!("持续超限：{alerts}")).text_color(p.amber))
            })
            .child(
                row()
                    .flex_wrap()
                    .pt_3()
                    .border_t_1()
                    .border_color(p.line)
                    .child(tool_title("长测与诊断"))
                    .child(text(test_text).text_sm().text_color(p.muted)),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("resources-eco")
                            .small()
                            .label(if resources.eco {
                                "低资源模式：开"
                            } else {
                                "低资源模式：关"
                            })
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.resources.eco = !ui.resources.eco;
                                if ui.resources.test_started.is_some() {
                                    if let Some(summary) = ui.resources.summary.as_mut() {
                                        summary.observe_mode(ui.resources.eco);
                                    }
                                }
                                window.refresh();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("resources-sampling")
                            .small()
                            .label(if resources.sampling_enabled {
                                "挂机采样：停"
                            } else {
                                "挂机采样：开"
                            })
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.resources.sampling_enabled = !ui.resources.sampling_enabled;
                                window.refresh();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("resources-test-8h")
                            .small()
                            .label("开始/停止 8 小时长测")
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.resources
                                    .toggle_test(TestDuration::EightHours, window, cx)
                            })),
                    )
                    .child(
                        Button::new("resources-test-24h")
                            .small()
                            .label("开始/停止 24 小时长测")
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.resources
                                    .toggle_test(TestDuration::TwentyFourHours, window, cx)
                            })),
                    )
                    .child(
                        Button::new("resources-export-test")
                            .small()
                            .label("导出长测")
                            .disabled(self.preview || resources.long_samples.is_empty())
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.resources.export_long_test(ui.preview, window, cx)
                            })),
                    )
                    .child(
                        Button::new("resources-export-report")
                            .small()
                            .label("导出脱敏诊断")
                            .disabled(self.preview)
                            .on_click(cx.listener(|ui, _, window, cx| {
                                let Ok(counts) = ui.shared.lock().map(|v| {
                                    classify_events(v.logs.iter().map(|entry| entry.event))
                                }) else {
                                    ui.resources.feedback = "读取运行日志失败，未导出。".into();
                                    cx.notify();
                                    return;
                                };
                                let report = ui.resources.report_text(counts);
                                ui.resources.report = report.clone();
                                ui.resources.feedback =
                                    export_text("diagnostic", &report, ui.preview)
                                        .map(|path| format!("报告已导出：{}", path.display()))
                                        .unwrap_or_else(|e| format!("报告导出失败：{e:#}"));
                                window.refresh();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("baseline-save")
                            .small()
                            .label("将已停止长测设为基线（覆盖）")
                            .disabled(
                                self.preview
                                    || resources.test_started.is_some()
                                    || resources.long_samples.is_empty(),
                            )
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.resources.feedback = match ui
                                    .resources
                                    .save_baseline(ui.preview, &store::dir())
                                {
                                    Ok(()) => "已保存本次摘要。开始另一轮长测后可读取对比。".into(),
                                    Err(e) => format!("基线未保存：{e}"),
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("baseline-compare")
                            .small()
                            .label("读取基线对比")
                            .disabled(self.preview)
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.resources.feedback =
                                    match ui.resources.load_baseline(ui.preview, &store::dir()) {
                                        Ok(()) => {
                                            "已读取本机基线。请比较相同时长和工作负载的样本。"
                                                .into()
                                        }
                                        Err(e) => {
                                            ui.resources.baseline = None;
                                            format!("无法对比：{e}")
                                        }
                                    };
                                cx.notify();
                            })),
                    ),
            )
            .when_some(resources.summary.as_ref(), |body, summary| {
                let growth = if let Some([a, b, c]) = resources.hourly {
                    let trend = if c > b && b > a {
                        "连续上升，建议检查缓存（不等同于泄漏）"
                    } else {
                        "未连续上升"
                    };
                    format!(
                        "近三小时私有内存中位数：{} → {} → {} · {trend}",
                        bytes(a),
                        bytes(b),
                        bytes(c)
                    )
                } else {
                    "最近三小时连续样本不足，暂不判断长期趋势。".into()
                };
                body.child(text(summary.describe("本次")).text_sm())
                    .child(text(growth).text_sm())
            })
            .when_some(resources.baseline.as_ref(), |body, base| {
                body.child(text(base.describe("基线")).text_sm())
                    .when_some(resources.summary.as_ref(), |d, summary| {
                        d.child(text(summary.compare(base)).text_sm())
                    })
            })
            .when(!resources.feedback.is_empty(), |body| {
                body.child(text(resources.feedback.clone()).text_color(p.muted))
            })
            .when(!resources.report.is_empty(), |body| {
                body.child(text(resources.report.clone()).text_color(p.muted))
            })
    }

    pub(super) fn tick_resources(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let visible = !self.ui_suspended && ((self.page == Page::Tools && self.tools_tab == 0)
            || (self.page == Page::Dashboard && self.ui_preferences.dashboard.resources && self.expanded_panel.is_none()));
        let active = self.resources.test_active(now);
        if !visible
            && !self.resources.sampling_enabled
            && !active
            && !self.resources.alerts.enabled
            && !(self.performance.adaptive() && !self.ui_suspended)
        {
            self.resources.cpu_previous = None;
            return;
        }
        if self
            .resources
            .last_sample
            .map_or(false, |last| now.duration_since(last) < SAMPLE_INTERVAL)
        {
            return;
        }
        self.resources.sample(&self.shared, now);
        let foreground = self.resources.alerts.enabled
            && !self.ui_suspended
            && !self
                .native
                .is_some_and(NativeWindow::notification_background);
        if self.resources.show_alert(&mut self.footer, foreground, now) || visible {
            cx.notify();
        }
    }
}

fn classify_events(events: impl Iterator<Item = LogEvent>) -> (usize, usize, usize) {
    events.fold((0, 0, 0), |(warning, network, other), event| {
        match event.category() {
            "警告" => (warning + 1, network, other),
            crate::log_archive::NETWORK_CATEGORY => (warning, network + 1, other),
            _ => (warning, network, other + 1),
        }
    })
}
fn push_bounded<T>(queue: &mut VecDeque<T>, item: T, limit: usize) {
    if limit == 0 {
        return;
    }
    if queue.len() >= limit {
        queue.pop_front();
    }
    queue.push_back(item);
}
fn show_cpu(value: Option<f32>) -> String {
    value
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| "未知".into())
}
fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < UNITS.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    format!("{amount:.1} {}", UNITS[unit])
}
fn opt_num(value: Option<f64>) -> String {
    value.map(|v| format!("{v:.2}")).unwrap_or_default()
}
fn export_text(kind: &str, text: &str, preview: bool) -> anyhow::Result<std::path::PathBuf> {
    anyhow::ensure!(!preview, "示例预览禁止写入数据目录");
    export_in(&crate::store::dir().join("exports"), kind, text)
}

fn export_in(directory: &Path, kind: &str, text: &str) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(directory)?;
    let stamp = crate::model::local_time().replace(['-', ':', ' '], "");
    for suffix in 0..10_000u32 {
        let ext = if kind == "diagnostic" { "txt" } else { "csv" };
        let name = if suffix == 0 {
            format!("{kind}-{stamp}.{ext}")
        } else {
            format!("{kind}-{stamp}-{suffix}.{ext}")
        };
        let path = directory.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("同名导出文件过多")
}

#[cfg(windows)]
#[derive(Clone, Copy)]
#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}
#[cfg(windows)]
impl FileTime {
    fn ticks(self) -> u64 {
        ((self.high as u64) << 32) | self.low as u64
    }
}
#[cfg(windows)]
#[repr(C)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}
#[cfg(windows)]
#[repr(C)]
struct ThreadEntry32 {
    size: u32,
    usage: u32,
    thread_id: u32,
    owner_process_id: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetCurrentProcessId() -> u32;
    fn GetProcessTimes(
        process: isize,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn K32GetProcessMemoryInfo(
        process: isize,
        counters: *mut ProcessMemoryCountersEx,
        size: u32,
    ) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> isize;
    fn Thread32First(snapshot: isize, entry: *mut ThreadEntry32) -> i32;
    fn Thread32Next(snapshot: isize, entry: *mut ThreadEntry32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}
#[cfg(windows)]
struct SnapshotHandle(isize);
#[cfg(windows)]
impl Drop for SnapshotHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn cpu_percent_from_delta(
    previous: Option<(u64, Instant)>,
    current: (u64, Instant),
    cores: usize,
) -> Option<f32> {
    let (old_cpu, old_at) = previous?;
    let delta = current.0.checked_sub(old_cpu)?;
    let wall = current.1.checked_duration_since(old_at)?.as_secs_f64();
    if wall <= 0.0 || cores == 0 {
        return None;
    }
    Some(((delta as f64 / 10_000_000.0 / wall / cores as f64) * 100.0).clamp(0.0, 100.0) as f32)
}
#[cfg(windows)]
fn process_cpu_percent(previous: &mut Option<(u64, Instant)>, now: Instant) -> Option<f32> {
    let mut creation = FileTime { low: 0, high: 0 };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        *previous = None;
        return None;
    }
    let current = (kernel.ticks().checked_add(user.ticks())?, now);
    let value = cpu_percent_from_delta(
        *previous,
        current,
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
    );
    *previous = Some(current);
    value
}
#[cfg(not(windows))]
fn process_cpu_percent(_previous: &mut Option<(u64, Instant)>, _now: Instant) -> Option<f32> {
    None
}

#[cfg(windows)]
fn process_memory_threads(count_threads: bool) -> (Option<u64>, Option<u32>) {
    let process = unsafe { GetCurrentProcess() };
    let mut counters: ProcessMemoryCountersEx = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
    let memory = (unsafe { K32GetProcessMemoryInfo(process, &mut counters, counters.cb) } != 0)
        .then_some(counters.private_usage as u64);
    let threads = if !count_threads {
        None
    } else {
        const TH32CS_SNAPTHREAD: u32 = 0x00000004;
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if raw == -1 || raw == 0 {
            None
        } else {
            let _handle = SnapshotHandle(raw);
            let pid = unsafe { GetCurrentProcessId() };
            let mut entry: ThreadEntry32 = unsafe { std::mem::zeroed() };
            entry.size = std::mem::size_of::<ThreadEntry32>() as u32;
            let mut count = 0u32;
            let mut ok = unsafe { Thread32First(raw, &mut entry) };
            while ok != 0 {
                if entry.owner_process_id == pid {
                    count = count.saturating_add(1);
                }
                ok = unsafe { Thread32Next(raw, &mut entry) };
            }
            (count > 0).then_some(count)
        }
    };
    (memory, threads)
}
#[cfg(not(windows))]
fn process_memory_threads(_count_threads: bool) -> (Option<u64>, Option<u32>) {
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::{
        classify_events, cpu_percent_from_delta, export_text, push_bounded, Duration, Instant,
        LogEvent, Resources, Sample, VecDeque, TREND_LIMIT,
    };
    #[test]
    fn long_tests_stop_at_deadline() {
        let now = Instant::now();
        for (duration, hours) in [
            (super::TestDuration::EightHours, 8),
            (super::TestDuration::TwentyFourHours, 24),
        ] {
            let mut resources = Resources {
                test_started: Some(now),
                test_duration: Some(duration),
                ..Default::default()
            };
            assert!(resources.test_active(now + Duration::from_secs(hours * 3600 - 1)));
            assert!(!resources.test_active(now + Duration::from_secs(hours * 3600)));
            assert!(resources.test_started.is_none());
        }
    }
    #[cfg(windows)]
    #[test]
    fn local_process_metrics_are_available() {
        let (memory, threads) = super::process_memory_threads(true);
        assert!(memory.is_some_and(|n| n > 0));
        assert!(threads.is_some_and(|n| n > 0));
        let mut previous = None;
        let now = Instant::now();
        assert!(super::process_cpu_percent(&mut previous, now).is_none());
        assert!(super::process_cpu_percent(&mut previous, now + Duration::from_secs(1)).is_some());
    }
    #[test]
    fn bounded_trends_keep_newest() {
        let mut samples = VecDeque::new();
        for n in 0..TREND_LIMIT + 4 {
            push_bounded(&mut samples, n, TREND_LIMIT);
        }
        assert_eq!(samples.len(), TREND_LIMIT);
        assert_eq!(samples.front(), Some(&4));
    }
    #[test]
    fn cpu_delta_is_normalized_by_elapsed_time_and_cores() {
        let now = Instant::now();
        assert_eq!(
            cpu_percent_from_delta(
                Some((10_000_000, now)),
                (30_000_000, now + Duration::from_secs(1)),
                2
            ),
            Some(100.0)
        );
        assert_eq!(cpu_percent_from_delta(None, (1, now), 2), None);
    }
    #[test]
    fn report_exports_only_event_category_counts() {
        let (warning, network, other) = classify_events(
            [
                LogEvent::Always,
                LogEvent::Queue(crate::logging::RequestKind::Poll),
                LogEvent::Monitor,
            ]
            .into_iter(),
        );
        assert_eq!((warning, network, other), (1, 1, 1));
        let mut report = Resources::default();
        report.push(
            Sample {
                cpu_percent: Some(4.0),
                ..Sample::default()
            },
            Instant::now(),
            false,
        );
        let output = report.report_text((warning, network, other));
        assert!(output.contains("警告 1，网络 1，其他 1"));
        assert!(output.contains("CPU：4.0%"));
        assert!(!output.contains("token") && !output.contains("room_id"));
    }
    #[test]
    fn exports_are_distinct_and_do_not_replace_existing_files() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "runtime-export-{}-{}",
            std::process::id(),
            crate::model::now()
        ));
        std::fs::create_dir(&dir)?;
        let first = super::export_in(&dir, "diagnostic", "第一次")?;
        let second = super::export_in(&dir, "diagnostic", "第二次")?;
        let csv = super::export_in(&dir, "resource-test", "elapsed_seconds\n5\n")?;
        assert_ne!(first, second);
        assert_eq!(first.extension().unwrap(), "txt");
        assert_eq!(csv.extension().unwrap(), "csv");
        assert_eq!(std::fs::read_to_string(&first)?, "第一次");
        assert_eq!(std::fs::read_to_string(&second)?, "第二次");
        assert_eq!(std::fs::read_to_string(&csv)?, "elapsed_seconds\n5\n");
        for file in [first, second, csv] {
            assert_eq!(file.parent(), Some(dir.as_path()));
            std::fs::remove_file(file)?;
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn baseline_round_trip_is_explicit_and_preserves_damaged_data() -> anyhow::Result<()> {
        let dir = crate::webdav::tests::Sandbox::new();
        let mut r = Resources::default();
        let now = Instant::now();
        r.begin_test(super::TestDuration::EightHours, now);
        r.push(
            Sample {
                cpu_percent: Some(2.),
                memory_bytes: Some(10),
                ..Default::default()
            },
            now,
            true,
        );
        assert!(r.save_baseline(false, &dir.0).is_err());
        r.stop_test(now + Duration::from_secs(5));
        assert!(r.save_baseline(true, &dir.0).is_err());
        r.save_baseline(false, &dir.0)?;
        let mut second = Resources::default();
        second.load_baseline(false, &dir.0)?;
        assert_eq!(r.summary, second.baseline);
        second.begin_test(super::TestDuration::EightHours, now);
        second.push(
            Sample {
                cpu_percent: Some(5.),
                ..Default::default()
            },
            now,
            true,
        );
        assert!(second
            .summary
            .unwrap()
            .compare(second.baseline.as_ref().unwrap())
            .contains("+3.0 个百分点"));
        let path = dir.0.join("resource-baseline.json");
        std::fs::write(&path, b"bad")?;
        assert!(r.save_baseline(false, &dir.0).is_err());
        assert_eq!(std::fs::read(&path)?, b"bad");
        Ok(())
    }
    #[test]
    fn preview_export_is_rejected() {
        assert!(export_text("test", "safe", true).is_err());
    }
}
