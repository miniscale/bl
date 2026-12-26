//! 只消费本进程的已有采样。基线保存聚合数值，不保存原始采样、日志或房间信息。
use super::{bytes, Sample, TestDuration, LONG_TEST_LIMIT};
use crate::store;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    time::{Duration, Instant},
};

const MIB: u64 = 1024 * 1024;
pub(super) const MAX_GAP: Duration = Duration::from_secs(15);
const WINDOW: usize = 10;
const WINDOWS: usize = 6;
const POINTS: usize = WINDOW * WINDOWS;

// 只在长测过程中每分钟更新一次，避免绘制时遍历全部历史。按秒而非点数分桶。
pub(super) fn hourly_growth(samples: &VecDeque<Sample>) -> Option<[u64; 3]> {
    let end = samples.back()?.at_seconds;
    if end < 10800 {
        return None;
    }
    let mut buckets: [Vec<u64>; 3] = Default::default();
    let mut later = end;
    for s in samples.iter().rev() {
        if later.checked_sub(s.at_seconds)? > MAX_GAP.as_secs() {
            return None;
        }
        let age = end.checked_sub(s.at_seconds)?;
        if age >= 10800 {
            break;
        }
        buckets[2 - (age / 3600) as usize].push(s.memory_bytes?);
        later = s.at_seconds;
    }
    if end - later < 10800 - MAX_GAP.as_secs() || buckets.iter().any(|b| b.len() < 240) {
        return None;
    }
    Some(buckets.map(|mut b| {
        let middle = b.len() / 2;
        b.sort_unstable();
        let lower = b[(b.len() - 1) / 2];
        lower + (b[middle] - lower) / 2
    }))
}

#[derive(Debug, PartialEq)]
pub(super) enum Growth {
    Collecting(usize),
    Stable,
    Rising(u64),
}

impl Growth {
    // 取连续 60 点，按时间顺序分成六段；中位数过滤单次分配尖峰。
    pub(super) fn measure(samples: &VecDeque<Sample>) -> Self {
        let mut values = [0; POINTS];
        let mut count = 0;
        let mut next: Option<u64> = None;
        for s in samples.iter().rev().take(POINTS) {
            let Some(memory) = s.memory_bytes else { break };
            if let Some(later) = next {
                if !matches!(later.checked_sub(s.at_seconds), Some(gap) if (1..=MAX_GAP.as_secs()).contains(&gap))
                {
                    break;
                }
            }
            count += 1;
            values[POINTS - count] = memory;
            next = Some(s.at_seconds);
        }
        if count < POINTS {
            return Self::Collecting(count);
        }
        let mut medians = [0; WINDOWS];
        for (median, group) in medians.iter_mut().zip(values.chunks_exact_mut(WINDOW)) {
            group.sort_unstable();
            let lower = group[WINDOW / 2 - 1];
            *median = lower + (group[WINDOW / 2] - lower) / 2;
        }
        let rise = medians[WINDOWS - 1].saturating_sub(medians[0]);
        if rise >= 16 * MIB && medians.windows(2).all(|w| w[1].saturating_sub(w[0]) >= MIB) {
            Self::Rising(rise)
        } else {
            Self::Stable
        }
    }

    pub(super) fn description(&self) -> String {
        match self {
            Self::Collecting(n) => {
                format!("私有内存趋势：正在收集连续样本 {n}/{POINTS}（约 5 分钟）")
            }
            Self::Stable => format!("私有内存趋势：最近 {POINTS} 点未见明显持续增长"),
            Self::Rising(delta) => format!(
                "私有内存持续增长：最近 {POINTS} 点分段中位数上升 {}，仅为趋势，不能据此判定泄漏。",
                bytes(*delta)
            ),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Metric {
    Cpu,
    Threads,
    Memory,
}

impl Metric {
    pub(super) const ALL: [Self; 3] = [Self::Cpu, Self::Threads, Self::Memory];

    fn limits(self) -> &'static [u32] {
        // 第一项是默认阈值，按钮循环选择，不引入可越界的数值草稿。
        match self {
            Self::Cpu => &[30, 50, 75, 90, 5, 10, 20],
            Self::Threads => &[128, 256, 512, 16, 32, 64, 96],
            Self::Memory => &[512, 768, 1024, 1536, 2048, 4096, 128, 256, 384],
        }
    }
}

const SUSTAINED: Duration = Duration::from_secs(60);
const COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Rule {
    choice: usize,
    since: Option<Instant>,
    readings: u8,
    sustained: bool,
    reported: bool,
    last_report: Option<Instant>,
}

impl Rule {
    fn reset(&mut self) {
        self.since = None;
        self.readings = 0;
        self.sustained = false;
        self.reported = false;
        // 短时回落、调阈值或关开开关都不能绕过该指标的冷却。
    }

    fn observe(&mut self, now: Instant, above: bool) {
        if !above {
            self.reset();
            return;
        }
        let since = *self.since.get_or_insert(now);
        self.readings = self.readings.saturating_add(1);
        self.sustained = self.readings >= 3 && now.duration_since(since) >= SUSTAINED;
    }

    fn due(&self, now: Instant) -> bool {
        self.sustained
            && !self.reported
            && self
                .last_report
                .is_none_or(|last| now.duration_since(last) >= COOLDOWN)
    }
}

#[derive(Default)]
pub(super) struct Alerts {
    pub(super) enabled: bool,
    rules: [Rule; 3],
    last: Option<Instant>,
}

impl Alerts {
    pub(super) fn toggle(&mut self) {
        self.enabled = !self.enabled;
        self.last = None;
        for rule in &mut self.rules {
            rule.reset();
        }
    }

    pub(super) fn cycle(&mut self, metric: Metric) {
        let rule = &mut self.rules[metric as usize];
        rule.choice = (rule.choice + 1) % metric.limits().len();
        rule.reset();
    }

    fn limit(&self, metric: Metric) -> u32 {
        metric.limits()[self.rules[metric as usize].choice]
    }

    pub(super) fn label(&self, metric: Metric) -> String {
        let limit = self.limit(metric);
        match metric {
            Metric::Cpu => format!("CPU > {limit}%"),
            Metric::Threads => format!("线程 > {limit}"),
            Metric::Memory => format!("私有内存 > {limit} MiB"),
        }
    }

    pub(super) fn observe(&mut self, now: Instant, s: &Sample, fresh_threads: bool) {
        if !self.enabled {
            return;
        }
        let interrupted = self
            .last
            .replace(now)
            .is_some_and(|last| now.duration_since(last) > MAX_GAP);
        for metric in Metric::ALL {
            let limit = self.limit(metric);
            let rule = &mut self.rules[metric as usize];
            if interrupted {
                rule.reset();
            }
            let above = match metric {
                Metric::Cpu => s.cpu_percent.is_some_and(|v| v > limit as f32),
                Metric::Memory => s.memory_bytes.is_some_and(|v| v > u64::from(limit) * MIB),
                // 5 秒采样中沿用的线程数只用于显示，不能算作一次真实枚举。
                Metric::Threads if !fresh_threads => continue,
                Metric::Threads => s.threads.is_some_and(|v| v > limit),
            };
            rule.observe(now, above);
        }
    }

    pub(super) fn active(&self) -> String {
        Metric::ALL
            .into_iter()
            .filter(|m| self.rules[*m as usize].sustained)
            .map(|m| self.label(m))
            .collect::<Vec<_>>()
            .join("、")
    }

    // 仅在有空闲展示位时消费。持续异常只提醒一次，恢复后重入还须满足冷却。
    pub(super) fn take_notice(&mut self, now: Instant) -> Option<String> {
        let mut due = Vec::new();
        for metric in Metric::ALL {
            let rule = &mut self.rules[metric as usize];
            if rule.due(now) {
                rule.reported = true;
                rule.last_report = Some(now);
                due.push(self.label(metric));
            }
        }
        (!due.is_empty()).then(|| format!("进程告警 · 持续超限 60 秒：{}", due.join("、")))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Values {
    count: u32,
    mean: f64,
    peak: f64,
    first: f64,
    last: f64,
}

impl Values {
    fn add(&mut self, value: f64) {
        if self.count == 0 {
            self.first = value;
        }
        self.count += 1;
        self.mean += (value - self.mean) / f64::from(self.count);
        self.peak = self.peak.max(value);
        self.last = value;
    }

    fn valid(&self, samples: u32, max: f64) -> bool {
        if self.count == 0 {
            return self == &Self::default();
        }
        self.count <= samples
            && (0.0..=max).contains(&self.peak)
            && [self.mean, self.first, self.last]
                .iter()
                .all(|v| (0.0..=self.peak).contains(v))
    }

    fn stats(&self) -> [Option<f64>; 3] {
        [
            (self.count > 0).then_some(self.mean),
            (self.count > 0).then_some(self.peak),
            (self.count > 1).then_some(self.last - self.first),
        ]
    }

    fn line(&self, cpu: bool, base: Option<&Self>) -> String {
        let mut stats = self.stats();
        if let Some(base) = base {
            for (value, previous) in stats.iter_mut().zip(base.stats()) {
                *value = value.zip(previous).map(|(a, b)| a - b);
            }
        }
        let display = |i: usize| {
            let Some(value) = stats[i] else {
                return "—".to_string();
            };
            let signed = base.is_some() || i == 2;
            let sign = if !signed {
                ""
            } else if value < 0.0 {
                "−"
            } else {
                "+"
            };
            if cpu {
                let unit = if signed { " 个百分点" } else { "%" };
                format!("{sign}{:.1}{unit}", value.abs())
            } else {
                format!("{sign}{}", bytes(value.abs().round() as u64))
            }
        };
        let name = if cpu { "CPU" } else { "私有内存" };
        let points = if base.is_none() {
            format!("（{} 点）", self.count)
        } else {
            String::new()
        };
        format!(
            "{name}{points}：平均 {} · 峰值 {} · 首末变化 {}",
            display(0),
            display(1),
            display(2)
        )
    }
}

const BASELINE: &str = "resource-baseline.json";
const MAX_BYTES: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Summary {
    schema: u8,
    version: String,
    target_seconds: u64,
    seconds: u64,
    eco: bool,
    switched: bool,
    samples: u32,
    cpu: Values,
    memory: Values,
}

impl Summary {
    pub(super) fn new(duration: TestDuration, eco: bool) -> Self {
        Self {
            schema: 1,
            version: crate::app_info::VERSION.into(),
            target_seconds: duration.seconds(),
            seconds: 0,
            eco,
            switched: false,
            samples: 0,
            cpu: Values::default(),
            memory: Values::default(),
        }
    }

    pub(super) fn observe_mode(&mut self, eco: bool) {
        self.switched |= self.eco != eco;
    }

    pub(super) fn elapsed(&mut self, seconds: u64) {
        self.seconds = seconds.min(self.target_seconds);
    }

    pub(super) fn add(&mut self, sample: &Sample) {
        self.elapsed(sample.at_seconds);
        self.samples += 1;
        if let Some(cpu) = sample.cpu_percent {
            self.cpu.add(f64::from(cpu));
        }
        if let Some(memory) = sample.memory_bytes {
            self.memory.add(memory as f64);
        }
    }

    pub(super) fn describe(&self, name: &str) -> String {
        let mode = if self.switched {
            "中途切换"
        } else if self.eco {
            "开"
        } else {
            "关"
        };
        format!(
            "{name} · v{} · {} / {} 小时 · {} 点 · 低资源模式：{}\n{}\n{}",
            self.version,
            elapsed_text(self.seconds),
            self.target_seconds / 3600,
            self.samples,
            mode,
            self.cpu.line(true, None),
            self.memory.line(false, None)
        )
    }

    pub(super) fn compare(&self, base: &Self) -> String {
        let sign = if self.seconds < base.seconds {
            "−"
        } else {
            "+"
        };
        format!(
            "本次 − 基线 · 时长 {sign}{}\n{}\n{}",
            elapsed_text(self.seconds.abs_diff(base.seconds)),
            self.cpu.line(true, Some(&base.cpu)),
            self.memory.line(false, Some(&base.memory))
        )
    }

    pub(super) fn valid(&self) -> bool {
        self.schema == 1
            && self.version.len() <= 32
            && self.version.split('.').count() == 3
            && self
                .version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && [
                TestDuration::EightHours.seconds(),
                TestDuration::TwentyFourHours.seconds(),
            ]
            .contains(&self.target_seconds)
            && self.seconds <= self.target_seconds
            && self.samples as usize <= LONG_TEST_LIMIT
            && (self.cpu.count > 0 || self.memory.count > 0)
            && self.cpu.valid(self.samples, 100.0)
            && self.memory.valid(self.samples, u64::MAX as f64)
    }

    // 不接收用户路径，也不扫描/解析任意 CSV。预览模式在调用方禁止读写。
    pub(super) fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(BASELINE);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_file() && !m.is_symlink() => (),
            _ => anyhow::bail!("基线不可读取或不是普通文件"),
        }
        let bytes = store::read_limited(&path, MAX_BYTES)
            .map_err(|_| anyhow::anyhow!("无法读取基线或大小超过 4 KiB"))?
            .ok_or_else(|| anyhow::anyhow!("基线文件已变化"))?;
        let summary: Self =
            serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("基线格式无效"))?;
        ensure!(summary.valid(), "基线版本或数值无效");
        Ok(Some(summary))
    }

    pub(super) fn save(&self, dir: &Path) -> Result<()> {
        ensure!(self.valid(), "没有可保存的有效样本");
        // 保留不兼容或损坏的旧文件，不把读失败当作从未创建。
        Self::load(dir)?;
        let data = serde_json::to_vec(self)?;
        fs::create_dir_all(dir)?;
        store::atomic_write(&dir.join(BASELINE), &data)
            .map_err(|_| anyhow::anyhow!("无法写入本地基线"))
    }
}

pub(super) fn elapsed_text(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trends_reject_missing_values_gaps_and_short_spikes() {
        let mut samples: VecDeque<_> = (0..=2160u64)
            .map(|i| Sample {
                at_seconds: i * 5,
                memory_bytes: Some(i * MIB),
                ..Default::default()
            })
            .collect();
        assert!(matches!(Growth::measure(&samples), Growth::Rising(_)));
        let medians = hourly_growth(&samples).unwrap();
        assert_eq!(medians[2] - medians[0], 1440 * MIB);
        samples[2150].memory_bytes = None;
        assert!(hourly_growth(&samples).is_none());
        assert_eq!(Growth::measure(&samples), Growth::Collecting(10));
        for sample in &mut samples {
            sample.memory_bytes = Some(10 * MIB);
        }
        samples[2155].memory_bytes = Some(100 * MIB);
        assert_eq!(Growth::measure(&samples), Growth::Stable);
        samples.drain(2120..2125);
        assert!(hourly_growth(&samples).is_none());
        assert!(matches!(Growth::measure(&samples), Growth::Collecting(_)));
    }

    #[test]
    fn alert_requires_sustained_fresh_readings_and_respects_cooldown() {
        let mut alerts = Alerts::default();
        let start = Instant::now();
        let at = |i| start + Duration::from_secs(i * 5u64);
        let high = Sample {
            cpu_percent: Some(45.),
            threads: Some(129),
            ..Default::default()
        };
        alerts.toggle();
        for i in 0u64..12 {
            alerts.observe(at(i), &high, i == 0);
        }
        assert!(alerts.take_notice(at(11)).is_none());
        alerts.observe(at(12), &high, false);
        let notice = alerts.take_notice(at(12)).unwrap();
        assert!(notice.contains("CPU") && !notice.contains("线程"));
        assert!(alerts.take_notice(at(12)).is_none());
        alerts.observe(at(13), &Sample::default(), true);
        for i in 14..=26 {
            alerts.observe(at(i), &high, false);
        }
        assert!(alerts.take_notice(at(26)).is_none());
        alerts.observe(at(40), &high, true);
        assert!(alerts.active().is_empty());
        for i in 41..=75 {
            alerts.observe(at(i), &high, i % 6 == 0);
        }
        let notice = alerts.take_notice(at(75)).unwrap();
        assert!(notice.contains("CPU") && notice.contains("线程"));
    }
}
