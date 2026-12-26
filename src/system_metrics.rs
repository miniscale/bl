//! 系统状态页的纯内存统计。输入不包含账号标识、房间号、日志正文或网络响应。
use std::time::{Duration, Instant};

pub struct Startup {
    previous: Instant,
    pub phases: Vec<(&'static str, Duration)>,
}

impl Startup {
    pub fn new(launched: Instant) -> Self {
        Self {
            previous: launched,
            phases: Vec::new(),
        }
    }

    pub fn mark(&mut self, label: &'static str) {
        self.mark_at(label, Instant::now());
    }

    fn mark_at(&mut self, label: &'static str, now: Instant) {
        self.phases
            .push((label, now.saturating_duration_since(self.previous)));
        self.previous = now;
    }

    pub fn total(&self) -> Duration {
        self.phases.iter().map(|(_, cost)| *cost).sum()
    }

    pub fn slowest(&self) -> Option<&'static str> {
        self.phases
            .iter()
            .max_by_key(|(_, cost)| *cost)
            .map(|(label, _)| *label)
    }
}

/// 来自已有的登录核验流程，不从提示文案中提取，也不据客户端存在判断登录有效。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginResult {
    Missing,
    Unreadable,
    Verified,
    Unavailable,
}

#[derive(Default)]
pub struct LoginSnapshot {
    pub expired: bool,
    pub unverified: bool,
    pub checking: bool,
    pub cached: bool,
    pub monitor_verified: bool,
    pub last_result: Option<LoginResult>,
}

impl LoginSnapshot {
    pub fn status(&self) -> &'static str {
        if self.expired {
            return "已确认登录失效，请重新登录";
        }
        if self.unverified {
            return "登录状态待确认，写操作暂停";
        }
        if self.checking {
            return "正在核验登录状态";
        }
        match self.last_result {
            Some(LoginResult::Unavailable) => "最近核验未成功，不能据此判断是否失效",
            _ if self.monitor_verified => "当前监控启动时已核验登录",
            Some(LoginResult::Verified) => "最近一次登录核验通过",
            _ if self.cached => "本机客户端已加载，尚无单独核验结果",
            Some(LoginResult::Missing) => "未保存账号",
            Some(LoginResult::Unreadable) => "无法读取本机账号，请检查 Windows 用户或重新登录",
            None => "尚未加载账号，登录状态未知",
        }
    }
}

/// 按连接事件而非按房间别名计数。后台每次重新启动监控时从零开始。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub disconnects: u64,
    pub failures: u64,
    pub recoveries: u64,
}

impl Counters {
    fn accumulate(&mut self, current: Self, base: Self) {
        let add = |sum: u64, new: u64, old: u64| sum.saturating_add(new.saturating_sub(old));
        self.disconnects = add(self.disconnects, current.disconnects, base.disconnects);
        self.failures = add(self.failures, current.failures, base.failures);
        self.recoveries = add(self.recoveries, current.recoveries, base.recoveries);
    }
}

#[derive(Clone, Copy)]
pub struct Observation {
    pub at: Instant,
    pub wall_seconds: u64,
    pub generation: u64,
    pub run: Option<Instant>,
    pub running: bool,
    pub blocked: bool,
    pub counters: Counters,
}

#[derive(Default)]
pub struct Report {
    pub date: String,
    pub observed: Duration,
    pub running: Duration,
    pub blocked: Duration,
    pub gaps: u64,
    pub events: Counters,
    pub cpu_peak: Option<f32>,
    pub memory_peak: Option<u64>,
    pub cpu_count: u64,
    pub memory_count: u64,
}

#[derive(Default)]
pub struct Daily {
    today: Report,
    previous: Option<Report>,
    last: Option<Observation>,
    last_resource: Option<Instant>,
}

impl Daily {
    /// 只在相邻两次观测都支持相同状态时计时。休眠、系统时间跳变、跨日不补点。
    /// 事件已有后台累计值，不随界面休眠而丢弃；跨日无法拆分的增量则不归入任一天。
    pub fn observe(&mut self, date: &str, point: Observation) {
        let Some(prev) = self
            .last
            .replace(point)
            .filter(|p| p.generation == point.generation)
        else {
            self.today = Report {
                date: date.into(),
                ..Default::default()
            };
            self.previous = None;
            self.last_resource = Some(point.at);
            return;
        };
        if self.today.date != date {
            let next = Report {
                date: date.into(),
                ..Default::default()
            };
            let old = std::mem::replace(&mut self.today, next);
            self.previous = (old.date.as_str() < date).then_some(old);
            self.last_resource = Some(point.at);
            return;
        }
        let report = &mut self.today;
        let same_run = point.run.is_some() && prev.run == point.run;
        if point.run.is_some() {
            report.events.accumulate(
                point.counters,
                if same_run {
                    prev.counters
                } else {
                    Counters::default()
                },
            );
        }
        let elapsed = point.at.saturating_duration_since(prev.at);
        if elapsed > Duration::from_secs(5)
            || !matches!(
                point.wall_seconds.checked_sub(prev.wall_seconds),
                Some(0..=5)
            )
        {
            report.gaps += 1;
            return;
        }
        report.observed += elapsed;
        if same_run && prev.running && point.running {
            report.running += elapsed;
            if prev.blocked && point.blocked {
                report.blocked += elapsed;
            }
        }
    }

    /// 既有采样器每几秒才产出新点。跨日或换号的首个观测此前的资源点不可复用。
    pub fn resource(&mut self, at: Instant, cpu: Option<f32>, memory: Option<u64>) {
        if self.last_resource.is_some_and(|last| at <= last) {
            return;
        }
        self.last_resource = Some(at);
        let report = &mut self.today;
        if let Some(cpu) = cpu.filter(|n| n.is_finite() && *n >= 0.) {
            report.cpu_peak = Some(report.cpu_peak.map_or(cpu, |peak| peak.max(cpu)));
            report.cpu_count += 1;
        }
        if let Some(memory) = memory {
            report.memory_peak = report.memory_peak.max(Some(memory));
            report.memory_count += 1;
        }
    }

    /// 即使换号后尚未收到下一轮 tick，也不允许展示旧代次。
    pub fn reports(&self, generation: u64, date: &str) -> Option<(&Report, Option<&Report>)> {
        (self.last?.generation == generation && self.today.date == date)
            .then_some((&self.today, self.previous.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_costs_are_disjoint_and_stop_at_last_mark() {
        let start = Instant::now();
        let mut startup = Startup::new(start);
        assert_eq!(startup.slowest(), None);
        startup.mark_at("配置", start + Duration::from_millis(30));
        startup.mark_at("窗口", start + Duration::from_millis(48));
        assert_eq!(startup.total(), Duration::from_millis(48));
        assert_eq!(startup.phases[1].1, Duration::from_millis(18));
        assert_eq!(startup.slowest(), Some("配置"));
    }

    #[test]
    fn cached_or_failed_is_not_valid_and_expiry_beats_stale_success() {
        let mut state = LoginSnapshot::default();
        assert!(state.status().contains("未知"));
        state.cached = true;
        assert!(state.status().contains("尚无"));
        state.last_result = Some(LoginResult::Unavailable);
        assert!(state.status().contains("不能据此"));
        state.last_result = Some(LoginResult::Verified);
        assert!(state.status().contains("核验通过"));
        state.checking = true;
        assert!(state.status().contains("正在核验"));
        state.unverified = true;
        assert!(state.status().contains("暂停"));
        state.expired = true;
        assert!(state.status().contains("失效"));
    }

    #[test]
    fn monitor_confirmation_is_distinct_from_loading_credentials() {
        let mut state = LoginSnapshot {
            last_result: Some(LoginResult::Missing),
            ..Default::default()
        };
        assert_eq!(state.status(), "未保存账号");
        state.last_result = Some(LoginResult::Unreadable);
        assert!(state.status().contains("无法读取"));
        state.cached = true;
        assert!(state.status().contains("已加载"));
        state.monitor_verified = true;
        assert!(state.status().contains("启动时"));
        state.unverified = true;
        assert!(state.status().contains("暂停"));
    }

    fn observation(run: Instant, seconds: u64, count: u64) -> Observation {
        Observation {
            at: run + Duration::from_secs(seconds),
            wall_seconds: seconds,
            generation: 0,
            run: Some(run),
            running: true,
            blocked: false,
            counters: Counters {
                disconnects: count,
                failures: count * 2,
                recoveries: count * 3,
            },
        }
    }

    #[test]
    fn restart_does_not_recount_and_sleep_is_not_monitor_time() {
        let mut daily = Daily::default();
        let run = Instant::now();
        for seconds in [0, 1, 2, 61] {
            let mut p = observation(run, seconds, seconds.min(2));
            p.blocked = seconds >= 1;
            daily.observe("2026-01-01", p);
        }
        let mut next = observation(run, 62, 3);
        next.run = Some(next.at);
        daily.observe("2026-01-01", next);
        daily.observe("2026-01-01", next);
        assert_eq!(
            daily.today.events,
            Counters {
                disconnects: 5,
                failures: 10,
                recoveries: 15
            }
        );
        assert_eq!(daily.today.observed.as_secs(), 3);
        assert_eq!(daily.today.running.as_secs(), 2);
        assert_eq!(daily.today.blocked.as_secs(), 1);
        assert_eq!(daily.today.gaps, 1);
    }

    #[test]
    fn rollover_baselines_counters_and_switch_hides_both_days() {
        let mut daily = Daily::default();
        let run = Instant::now();
        daily.observe("2026-01-01", observation(run, 0, 0));
        daily.observe("2026-01-01", observation(run, 1, 2));
        daily.observe("2026-01-02", observation(run, 2, 3));
        daily.observe("2026-01-02", observation(run, 3, 4));
        let (today, previous) = daily.reports(0, "2026-01-02").unwrap();
        assert_eq!(today.events.disconnects, 1);
        assert_eq!(previous.unwrap().events.disconnects, 2);
        assert!(daily.reports(1, "2026-01-02").is_none());
        let mut switched = observation(run, 4, 5);
        switched.generation = 1;
        daily.observe("2026-01-02", switched);
        assert!(daily.previous.is_none());
        assert_eq!(daily.today.events, Counters::default());
    }

    #[test]
    fn resource_gaps_and_duplicates_do_not_make_up_readings() {
        let mut daily = Daily::default();
        let run = Instant::now();
        daily.observe("2026-01-01", observation(run, 0, 0));
        let next = run + Duration::from_secs(1);
        daily.resource(next, None, Some(8));
        daily.resource(next, Some(90.), Some(32));
        assert_eq!(daily.today.cpu_peak, None);
        assert_eq!(daily.today.memory_count, 1);
        assert_eq!(daily.today.memory_peak, Some(8));
        daily.observe("2026-01-02", observation(run, 3, 0));
        daily.resource(next, Some(50.), Some(16));
        assert_eq!(daily.today.cpu_count, 0);
        assert_eq!(daily.today.memory_peak, None);
    }

    #[test]
    fn backwards_local_time_does_not_reuse_a_future_day() {
        let mut daily = Daily::default();
        let run = Instant::now();
        let mut first = observation(run, 0, 0);
        first.wall_seconds = 900;
        daily.observe("2026-01-02", first);
        daily.observe("2026-01-02", observation(run, 1, 0));
        assert_eq!(daily.today.gaps, 1);
        assert_eq!(daily.today.running, Duration::ZERO);
        daily.observe("2026-01-01", observation(run, 2, 0));
        assert!(daily.previous.is_none());
    }
}
