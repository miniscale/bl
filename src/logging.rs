//! 运行动态的分类、筛选和有界保留。只根据生产者传来的事件分类，绝不猜测正文。
use crate::model::{local_time, Config, View};
use std::{collections::VecDeque, ops::Deref, sync::Arc, time::{Duration, Instant}};

const BYTE_BUDGET: usize = 8 * 1024 * 1024;
pub const MIN_LOG_LIMIT: usize = 20;
pub const MAX_LOG_LIMIT: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Poll,
    Result,
    Write,
}

impl RequestKind {
    fn enabled(self, cfg: &Config) -> bool {
        match self {
            Self::Poll => cfg.log_network_poll,
            Self::Result => cfg.log_network_result,
            Self::Write => cfg.log_network_write,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogEvent {
    Always, Win, Follow, Monitor, Discovery, Join, Skipped, Ended, RoomStatus, Room, Medal,
    Queue(RequestKind), Start(RequestKind), End(RequestKind), Response(RequestKind),
}

impl LogEvent {
    pub fn enabled(self, cfg: &Config) -> bool {
        let debug = cfg.log_level == "all";
        let normal = cfg.log_level != "important" && cfg.log_running;
        match self {
            Self::Always | Self::Win | Self::Follow => true,
            Self::Join => cfg.log_running && cfg.log_join,
            Self::Monitor => normal && cfg.log_monitor,
            Self::Discovery => normal && cfg.log_discovery,
            Self::Skipped => normal && cfg.log_skipped,
            Self::Ended => normal && cfg.log_ended,
            Self::RoomStatus => normal && cfg.log_room_status,
            Self::Room => normal && cfg.log_room_events,
            Self::Medal => normal && cfg.log_medal,
            Self::Queue(kind) => debug && cfg.log_queue && kind.enabled(cfg),
            Self::Start(kind) => debug && cfg.log_requests && cfg.log_request_start && kind.enabled(cfg),
            Self::End(kind) => debug && cfg.log_requests && cfg.log_request_end && kind.enabled(cfg),
            Self::Response(kind) => debug && cfg.log_responses && kind.enabled(cfg),
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Win | Self::Follow | Self::Always | Self::Join => 2,
            Self::Queue(_) | Self::Start(_) | Self::End(_) | Self::Response(_) => 0,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestInfo {
    pub id: u64,
    pub encoding: &'static str,
    pub endpoint: Option<&'static str>,
    pub kind: RequestKind,
    pub fields: usize,
}

/// 滚动锚点使用稳定编号。合并时保留编号，只替换最后一条的文本和计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub id: u64,
    pub event: LogEvent,
    pub request: Option<RequestInfo>,
    line: Arc<str>,
    last: Instant,
    repeats: u32,
    body_len: usize,
}

impl Deref for LogEntry {
    type Target = str;
    fn deref(&self) -> &str { &self.line }
}

#[derive(Default, Debug)]
pub struct LogBuffer {
    entries: VecDeque<LogEntry>,
    config: Arc<Config>,
    bytes: usize,
    // 仅保留一条尚未呈现的警告。非工作台页面无需复制日志或依靠队列下标追踪它。
    pending_warning: Option<Arc<str>>,
}

impl Deref for LogBuffer {
    type Target = VecDeque<LogEntry>;
    fn deref(&self) -> &Self::Target { &self.entries }
}

impl LogBuffer {
    pub fn take_warning(&mut self) -> Option<Arc<str>> {
        self.pending_warning.take()
    }

    fn trim(&mut self) {
        let limit = self.config.log_limit.clamp(MIN_LOG_LIMIT, MAX_LOG_LIMIT);
        if !self.config.log_smart_retention {
            while self.entries.len() > limit || self.bytes > BYTE_BUDGET {
                self.bytes -= self.entries.pop_front().unwrap().line.len();
            }
            return;
        }
        // 批量缩减时每个优先级只扫一遍，先删除同级最早的日志，保留原有顺序。
        let mut count = self.entries.len();
        let bytes = &mut self.bytes;
        for priority in 0..=2 {
            if count <= limit && *bytes <= BYTE_BUDGET { break; }
            self.entries.retain(|entry| {
                if (count > limit || *bytes > BYTE_BUDGET) && entry.event.priority() == priority {
                    count -= 1;
                    *bytes -= entry.line.len();
                    false
                } else { true }
            });
        }
    }

    fn push(&mut self, event: LogEvent, message: &str, id: u64, now: Instant, request: Option<RequestInfo>) {
        let cfg = &self.config;
        let mut body = message;
        let mut marker = "";
        if cfg.log_detail_limit_enabled {
            let limit = cfg.log_detail_limit.clamp(256, 32768);
            if let Some((end, _)) = body.char_indices().nth(limit - 1) {
                if body[end..].chars().nth(1).is_some() {
                    body = &body[..end];
                    marker = "…";
                }
            }
        }
        let mut line = format!("[{}] {body}{marker}", local_time());
        let body_len = line.len();
        let mut row_id = id;
        let mut repeats = 1;
        if cfg.log_merge_repeats && event.priority() == 0 && self.entries.back().is_some_and(|old| {
            // 合并相同诊断时使用最近一次的请求编号，不能混合不同接口或编码。
            let same_source = match (old.request, request) {
                (Some(a), Some(b)) => RequestInfo { id: b.id, ..a } == b,
                (None, None) => true,
                _ => false,
            };
            old.event == event && same_source && now.duration_since(old.last) <= Duration::from_secs(30)
                && old.line[..old.body_len].split_once("] ").map(|(_, text)| text)
                    == line.split_once("] ").map(|(_, text)| text)
        }) {
            let old = self.entries.pop_back().unwrap();
            self.bytes -= old.line.len();
            row_id = old.id;
            repeats = old.repeats.saturating_add(1);
            line.push_str(&format!("  ×{repeats}"));
        }
        self.bytes += line.len();
        let line: Arc<str> = line.into();
        if event == LogEvent::Always {
            self.pending_warning = Some(line.clone());
        }
        self.entries.push_back(LogEntry { id: row_id, event, request, line, last: now, repeats, body_len });
        self.trim();
    }
}

impl View {
    pub fn configure_logs(&mut self, config: Arc<Config>) {
        self.logs.config = config;
        self.logs.trim();
        self.revision += 1;
    }

    /// 旧调用点默认为不可过滤的错误或安全提示。普通事件须显式给出分类。
    pub fn log(&mut self, message: impl AsRef<str>) {
        self.event(LogEvent::Always, message);
    }

    pub fn event(&mut self, event: LogEvent, message: impl AsRef<str>) {
        self.event_with(event, |_| message);
    }

    /// 关闭诊断时跳过字符串构造和响应摘要计算。回调不得进行 I/O 或获取其他锁。
    pub fn event_with<S: AsRef<str>>(&mut self, event: LogEvent, message: impl FnOnce(&Config) -> S) {
        self.event_with_request(event, None, message);
    }

    pub fn event_with_request<S: AsRef<str>>(&mut self, event: LogEvent, request: Option<RequestInfo>, message: impl FnOnce(&Config) -> S) {
        if !event.enabled(&self.logs.config) { return; }
        let text = message(&self.logs.config);
        self.revision += 1;
        self.logs.push(event, text.as_ref(), self.revision, Instant::now(), request);
    }
}

#[cfg(test)]
#[path = "logging_tests.rs"]
mod tests;
