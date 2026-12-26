//! 运行动态的分类、筛选和有界保留。只根据生产者传来的事件分类，绝不猜测正文。
use crate::model::{local_time, Config, View};
use crate::log_archive::{Archive, Row};
use std::{collections::VecDeque, ops::Deref, sync::Arc, time::{Duration, Instant}};

// 按每行文本和附带正文的 UTF-8 字节数计费，独立于行数限制。这里不估算容器及索引开销。
// 多行即使共享同一份 Arc 正文也逐行计费，因此这是保留额度，不是进程实际堆内存的精确测量。
const BYTE_BUDGET: usize = 8 * 1024 * 1024;
pub const MIN_LOG_LIMIT: usize = 20;
pub const MAX_LOG_LIMIT: usize = 10_000;

// 历史日志沿用「[时间] 正文」格式。正文可能包含换行或方括号，只拆首个前缀。
const TIME_END: &str = "] ";

pub(crate) fn split_log_line(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix('[')?.split_once(TIME_END)
}

// 请求用途与请求阶段分开建模：同一用途的排队、开始、结束、响应可各自受开关控制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Poll,
    Result,
    Write,
}

/// Safe identifiers that let history searches find the network activity for a room or lottery.
/// Values are populated only for explicitly recognized lottery endpoints; raw parameters are never retained.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestLookup {
    pub room_id: Option<u64>,
    pub lottery_id: Option<u64>,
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

// 分类由调用方显式提供；正文相同也不能改变事件类别、筛选条件或淘汰优先级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogEvent {
    Always, Win, Winners, Follow, Monitor, Discovery, Join, Skipped, Ended, RoomStatus, Room, Medal,
    Queue(RequestKind), Start(RequestKind), End(RequestKind), Response(RequestKind),
}

impl LogEvent {
    pub(crate) fn category(self) -> &'static str {
        crate::log_archive::event_category(self)
    }

    /// 警告、中奖和关注结果始终记录。参与事件可在重要级别显示，但仍受运行日志和参与开关控制。
    /// 网络诊断另按请求用途和阶段筛选，关闭运行日志不会自动关闭网络诊断。
    pub fn enabled(self, cfg: &Config) -> bool {
        let debug = cfg.log_level == "all";
        let normal = cfg.log_level != "important" && cfg.log_running;
        match self {
            Self::Always | Self::Win | Self::Follow => true,
            Self::Join => cfg.log_running && cfg.log_join,
            Self::Monitor => normal && cfg.log_monitor,
            Self::Discovery => normal && cfg.log_discovery,
            Self::Winners => normal && cfg.log_winners,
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

    // 智能保留只决定超限时的淘汰顺序，不决定事件能否写入，也不保证重要行永不淘汰。
    fn priority(self) -> u8 {
        match self {
            Self::Win | Self::Follow | Self::Always | Self::Join => 2,
            Self::Queue(_) | Self::Start(_) | Self::End(_) | Self::Response(_) => 0,
            _ => 1,
        }
    }
}

// 请求编号用于运行内关联；编码、接口、用途和参数项数共同限制诊断合并，只保留白名单公开编号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestInfo {
    pub id: u64,
    pub encoding: &'static str,
    pub endpoint: Option<&'static str>,
    pub kind: RequestKind,
    pub fields: usize,
    pub lookup: RequestLookup,
}

impl RequestInfo {
    /// 只生成可信请求元信息。编码和路径再次按静态白名单筛选，绝不拼接任意字符串或参数值。
    /// writer 在摘要二次脱敏后追加；实时检索使用完全相同的后缀。
    pub(crate) fn search_suffix(self) -> String {
        let mut suffix = format!(" · 请求 #{} · 参数 {} 项", self.id, self.fields);
        if matches!(self.encoding, "GET" | "GET · 查询字符串" | "POST · 表单" | "POST · 签名查询串与表单" | "POST · 分段表单") {
            suffix.push_str(" · ");
            suffix.push_str(self.encoding);
        }
        if let Some(path) = self.endpoint.and_then(crate::api::diagnostic_endpoint) {
            suffix.push_str(" · 接口 ");
            suffix.push_str(path);
        }
        if let Some(room) = self.lookup.room_id.filter(|id| *id > 0) { suffix.push_str(&format!(" · 房间 {room}")); }
        if let Some(lottery) = self.lookup.lottery_id.filter(|id| *id > 0) { suffix.push_str(&format!(" · 抽奖 {lottery}")); }
        suffix
    }
}

/// 响应正文与列表文本分开存储，克隆时共享内容，调试输出只报告字节数。
#[derive(Clone, PartialEq, Eq)]
pub struct ResponseBody(Arc<str>);

impl std::fmt::Debug for ResponseBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ResponseBody({} bytes)", self.0.len())
    }
}

impl ResponseBody {
    pub fn json(&self) -> &str { &self.0 }

    /// Capture a response snapshot using the current user's redaction preference.
    pub fn with_redaction(body: &serde_json::Value, redact: bool) -> Self {
        if redact { return Self::sanitized(body); }
        Self(body.to_string().into())
    }

    /// 在副本上递归处理对象和数组，避免日志脱敏影响业务解析。命中已知敏感特征的值整体替换。
    pub fn sanitized(body: &serde_json::Value) -> Self {
        use serde_json::Value;
        fn clean(value: &mut Value) {
            match value {
                Value::Object(map) => {
                    map.retain(|key, child| {
                        // 动态键也可能直接是带签名的 URL 或凭据串；可疑键连同其值一起移除。
                        if key.contains(['=', '?', ':', '/', '\n', '\r']) { return false; }
                        if crate::redaction::is_sensitive_field(key) {
                            *child = Value::from("[已隐藏]");
                        } else { clean(child); }
                        true
                    });
                }
                Value::Array(items) => items.iter_mut().for_each(clean),
                // 普通字符串按共享关键词整体隐藏，不尝试从混杂文本里截取一个“安全”片段。
                Value::String(text) if crate::redaction::contains_sensitive_marker(text) => *value = Value::from("[已隐藏]"),
                _ => {}
            }
        }
        let mut copy = body.clone();
        clean(&mut copy);
        Self(copy.to_string().into())
    }
}

/// 合并诊断时沿用首条的行编号作为滚动锚点，时间和请求信息取最近一次，重复次数累计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub id: u64,
    pub event: LogEvent,
    pub timestamp: i64,
    pub restored: bool,
    room: Option<u64>,
    pub request: Option<RequestInfo>,
    pub response: Option<ResponseBody>,
    /// Safe request shape; parameter values, cookies and signatures are never retained.
    pub request_template: Option<Arc<str>>,
    archived_body: bool,
    line: Arc<str>,
    last: Instant,
    repeats: u32,
    body_len: usize,
}

impl LogEntry {
    /// 历史 writer 另在二次脱敏后追加可信请求后缀；响应正文不参与关键词检索。
    fn searchable_line(&self) -> String {
        match self.room {
            Some(id) => self.line.replacen(TIME_END, &format!("{TIME_END}房间 {id} · "), 1),
            None => self.line.to_string(),
        }
    }

    pub(crate) fn matches_keyword(&self, keyword: &str) -> bool {
        if keyword.is_empty() || self.line.contains(keyword) {
            return true;
        }
        let mut line = self.searchable_line();
        if let Some(req) = self.request {
            line.push_str(&req.search_suffix());
        }
        line.make_ascii_lowercase();
        line.contains(keyword)
    }

    fn bytes(&self) -> usize {
        self.line.len()
            .saturating_add(self.response.as_ref().map_or(0, |body| body.json().len()))
            .saturating_add(self.request_template.as_ref().map_or(0, |template| template.len()))
    }
}

impl Deref for LogEntry {
    type Target = str;
    fn deref(&self) -> &str { &self.line }
}

/// 归档服务本身的故障没有对应日志行，不能借用最近一条警告的编号。
#[derive(Debug)]
pub struct LogWarning {
    pub id: Option<u64>,
    pub line: Arc<str>,
}

impl Deref for LogWarning {
    type Target = str;
    fn deref(&self) -> &str { &self.line }
}

impl From<&str> for LogWarning {
    fn from(line: &str) -> Self { Self { id: None, line: line.into() } }
}

// 工作台的有界内存队列独立于持久化：归档失败不会回滚这里的追加或筛选结果。
#[derive(Default, Debug)]
pub struct LogBuffer {
    entries: VecDeque<LogEntry>,
    revision: u64,
    // 中间删除、头部恢复均会改变已有行的相对位置，下一次刷新必须重建。
    layout_revision: u64,
    archive: Option<Archive>,
    config: Arc<Config>,
    bytes: usize,
    // 各自跳过已确认不含诊断、普通事件的前缀。尾部追加与同类合并不改变已有前缀。
    smart_skip: [usize; 2],
    // 仅保留一条尚未呈现的警告。非工作台页面无需复制日志或依靠队列下标追踪它。
    pending_warning: Option<LogWarning>,
    // 仅记住近期名单的指纹，避免轮询和弹幕重复写入，不持有原始响应。
    winner_fingerprints: VecDeque<u64>,
}

impl Deref for LogBuffer {
    type Target = VecDeque<LogEntry>;
    fn deref(&self) -> &Self::Target { &self.entries }
}

impl LogBuffer {
    pub(crate) fn retained_bytes(&self) -> usize { self.bytes }
    // 仅释放闲置队列容量，不改变保留条数、顺序、日志正文或增量同步版本。
    pub(crate) fn reclaim_capacity(&mut self) -> bool {
        let target = self.entries.len().max(256);
        if self.entries.capacity() <= target.saturating_mul(3) { return false; }
        self.entries.shrink_to(target);
        true
    }
    pub fn revision(&self) -> (u64, u64) { (self.revision, self.layout_revision) }

    /// 布局版本一致时，按行编号移除已淘汰的前缀，刷新可能被合并的旧末行，再追加新行。
    /// 智能裁剪可能在中间删除，历史恢复会在头部插入。这两种情况都要清空展示副本后重建。
    pub fn sync_rows(&self, rows: &mut Vec<LogEntry>, previous: Option<(u64, u64)>) {
        if previous.is_some_and(|(_, layout)| layout == self.layout_revision) {
            if let Some(first) = self.entries.front() {
                let removed = rows.partition_point(|row| row.id < first.id);
                rows.drain(..removed);
                if !rows.is_empty() {
                    let index = rows.len() - 1;
                    rows[index].clone_from(&self.entries[index]);
                }
            } else { rows.clear(); }
        } else { rows.clear(); }
        rows.extend(self.entries.range(rows.len()..).cloned());
        if rows.capacity() > rows.len().max(256) * 4 { rows.shrink_to_fit(); }
    }

    pub fn archive(&self) -> Option<Archive> { self.archive.clone() }

    pub fn take_warning(&mut self) -> Option<LogWarning> {
        // 先取归档服务故障，再取最新的业务警告；服务告警没有可定位的日志行编号。
        if let Some(message) = self.archive.as_ref().and_then(Archive::take_warning) {
            return Some(LogWarning::from(format!("[{}] {message}", local_time()).as_str()));
        }
        self.pending_warning.take()
    }

    fn trim(&mut self) {
        let limit = self.config.log_limit.clamp(MIN_LOG_LIMIT, MAX_LOG_LIMIT);
        if self.entries.len() <= limit && self.bytes <= BYTE_BUDGET { return; }
        self.revision += 1;
        if !self.config.log_smart_retention {
            self.smart_skip = [0; 2];
            while self.entries.len() > limit || self.bytes > BYTE_BUDGET {
                self.bytes -= self.entries.pop_front().unwrap().bytes();
            }
            return;
        }
        // 常见的单行溢出复用扫描前缀；配置骤缩或正文超字节预算则改走分级批量淘汰。
        if self.entries.len() == limit + 1 && self.bytes <= BYTE_BUDGET {
            self.trim_smart_one();
        } else {
            self.trim_smart_bulk(limit);
        }
    }

    fn trim_smart_one(&mut self) {
        // 找到同级最早的一条就停止。两级都没有时只剩重要日志，直接淘汰队首。
        let mut index = 0;
        for (priority, skip) in self.smart_skip.iter_mut().enumerate() {
            while *skip < self.entries.len() && self.entries[*skip].event.priority() != priority as u8 {
                *skip += 1;
            }
            if *skip < self.entries.len() {
                index = *skip;
                break;
            }
        }
        self.bytes -= self.entries.remove(index).unwrap().bytes();
        for skip in &mut self.smart_skip {
            if *skip > index { *skip -= 1; }
        }
        if index != 0 { self.layout_revision += 1; }
    }

    fn trim_smart_bulk(&mut self, limit: usize) {
        // 批量缩减时每个优先级只扫一遍，先删除同级最早的日志，保留原有顺序。
        self.smart_skip = [0; 2];
        self.layout_revision += 1;
        let mut count = self.entries.len();
        let bytes = &mut self.bytes;
        for priority in 0..=2 {
            if count <= limit && *bytes <= BYTE_BUDGET { break; }
            self.entries.retain(|entry| {
                if (count > limit || *bytes > BYTE_BUDGET) && entry.event.priority() == priority {
                    count -= 1;
                    *bytes -= entry.bytes();
                    false
                } else { true }
            });
        }
    }

    fn push_template(&mut self, event: LogEvent, message: &str, id: u64, now: Instant, request: Option<RequestInfo>, response: Option<ResponseBody>, request_template: Option<Arc<str>>) {
        self.push_entry(event, message, id, now, request, response, request_template, None);
    }

    fn push_entry(&mut self, event: LogEvent, message: &str, id: u64, now: Instant, request: Option<RequestInfo>, response: Option<ResponseBody>, request_template: Option<Arc<str>>, room: Option<u64>) {
        let cfg = &self.config;
        let mut body = message;
        let mut marker = "";
        // 按字符边界截断消息，恰好达到上限时保留全文。只有确实超长才把最后一位留给省略号。
        if cfg.log_detail_limit_enabled {
            let limit = cfg.bounded_log_detail_limit();
            if let Some((end, _)) = body.char_indices().nth(limit - 1) {
                if body[end..].chars().nth(1).is_some() {
                    body = &body[..end];
                    marker = "…";
                }
            }
        }
        let timestamp = crate::model::now() as i64;
        let mut line = format!("[{}{TIME_END}{body}{marker}", local_time());
        // 先记下未加重复次数的字节长度，下一次用它排除末尾的计数，再去掉时间前缀比较消息。
        let body_len = line.len();
        let mut row_id = id;
        let mut repeats = 1;
        let persist_body = cfg.log_persist && cfg.log_network_persist && cfg.log_response_persist;
        // 仅比较相邻诊断，时间窗口从最近一次命中重新起算。任一行需归档正文时单独保留请求关联。
        if cfg.log_merge_repeats && event.priority() == 0 && !(persist_body && response.is_some()) && self.entries.back().is_some_and(|old| {
            if old.archived_body { return false; }
            // 只忽略请求编号，其余字段必须相同；还要比较事件、脱敏正文与去时间后的展示文本。
            // 因而不同请求可合并同类诊断，合并后保留旧行锚点并使用最新请求编号。
            let same_source = match (old.request, request) {
                (Some(a), Some(b)) => RequestInfo { id: b.id, ..a } == b,
                (None, None) => true,
                _ => false,
            };
            old.event == event && same_source && now.duration_since(old.last) <= Duration::from_secs(30)
                && old.request_template == request_template && old.response == response
                && split_log_line(&old.line[..old.body_len]).map(|(_, text)| text)
                    == split_log_line(&line).map(|(_, text)| text)
        }) {
            let old = self.entries.pop_back().unwrap();
            self.bytes -= old.bytes();
            row_id = old.id;
            repeats = old.repeats.saturating_add(1);
            line.push_str(&format!("  ×{repeats}"));
        }
        let line: Arc<str> = line.into();
        if event == LogEvent::Always {
            self.pending_warning = Some(LogWarning { id: Some(row_id), line: line.clone() });
        }
        let archived_body = persist_body && response.is_some();
        let entry = LogEntry { id: row_id, event, timestamp, restored: false, room, request, response, request_template: request_template.clone(), line, last: now, repeats, body_len, archived_body };
        if let Some(archive) = &self.archive {
            // 网络摘要与响应正文分别受额外保存开关控制；正文遵循采集时的脱敏设置，摘要入库前还会二次脱敏。
            if cfg.log_persist && (event.priority() != 0 || cfg.log_network_persist) {
                archive.append(Row { id: row_id, timestamp,
                    category: event.category().into(), line: entry.searchable_line(), request_id: request.map(|r| r.id),
                    request,
                    response: entry.response.clone().filter(|_| persist_body),
                    request_template: request_template.as_ref().map(|template| template.to_string()), ..Default::default() });
            }
        }
        self.bytes += entry.bytes();
        self.entries.push_back(entry);
        self.revision += 1;
        self.trim();
    }
}

impl View {
    pub fn attach_archive(&mut self, archive: Archive) {
        // 预留有序锚点给异步恢复的旧行，避免覆盖启动期间已产生的新日志。
        self.revision += MAX_LOG_LIMIT as u64;
        self.logs.archive = Some(archive);
        self.event(LogEvent::Monitor, "程序启动");
    }

    /// 历史按从新到旧传入，逐条前插后恢复为时间正序。启动以来的新日志优先占用行数和字节额度。
    pub fn restore_logs(&mut self, rows: Vec<Row>) {
        if !self.logs.config.log_restore { return; }
        self.logs.smart_skip = [0; 2];
        self.logs.layout_revision += 1;
        let limit = self.logs.config.log_limit.min(MAX_LOG_LIMIT);
        for (index, row) in rows.into_iter().take(limit).enumerate() {
            let row_bytes = row.line.len().saturating_add(row.request_template.as_ref().map_or(0, String::len));
            if self.logs.entries.len() >= limit || self.logs.bytes.saturating_add(row_bytes) > BYTE_BUDGET { break; }
            let event = crate::log_archive::restore_event(&row.category);
            self.logs.bytes += row_bytes;
            // 不走事件入口，避免重写历史、重发旧警告或和本次请求合并。
            self.logs.entries.push_front(LogEntry { id: (MAX_LOG_LIMIT-index) as u64, event,
                timestamp: row.timestamp, restored: true, room: None,
                request: None, response: None, request_template: row.request_template.map(Into::into),
                line: row.line.into(), last: Instant::now(), repeats: 1, body_len: 0, archived_body: false });
        }
        self.revision += 1;
    }

    /// 设置页已有即时反馈，仅在历史里留下变更时间，不记录配置值。
    pub fn archive_config_change(&mut self) {
        if let Some(archive) = &self.logs.archive {
            if self.logs.config.log_persist && LogEvent::Monitor.enabled(&self.logs.config) {
                self.revision += 1;
                archive.append(Row { id: self.revision, timestamp: crate::model::now() as i64,
                    category: LogEvent::Monitor.category().into(), line: format!("[{}] 设置已更新", local_time()), ..Default::default() });
            }
        }
    }

    pub fn configure_logs(&mut self, config: Arc<Config>) {
        // 新策略立即裁剪现存队列，但不会重新筛选旧事件或重新截断旧行的文本。
        if let Some(archive) = &self.logs.archive { archive.configure(config.clone()); }
        self.logs.config = config;
        self.logs.trim();
        if self.logs.entries.capacity() > self.logs.entries.len().max(256) * 4 {
            self.logs.entries.shrink_to_fit();
        }
        self.revision += 1;
    }

    /// 旧调用点默认为不可过滤的错误或安全提示。普通事件须显式给出分类。
    pub fn log(&mut self, message: impl AsRef<str>) {
        self.log_with_id(message);
    }

    /// Always 不受筛选且不合并，写入时的版本号就是本次运行中的行编号。
    pub fn log_with_id(&mut self, message: impl AsRef<str>) -> u64 {
        self.event(LogEvent::Always, message);
        self.revision
    }

    pub fn event(&mut self, event: LogEvent, message: impl AsRef<str>) {
        self.event_with(event, |_| message);
    }

    pub fn room_event(&mut self, event: LogEvent, room: u64, message: &str) {
        if !event.enabled(&self.logs.config) { return; }
        self.revision += 1;
        self.logs.push_entry(event, message, self.revision, Instant::now(), None, None, None, Some(room));
    }

    pub(crate) fn winner_log_limit(&self) -> Option<usize> {
        let cfg = &self.logs.config;
        LogEvent::Winners.enabled(cfg).then_some(if cfg.log_detail_limit_enabled {
            cfg.bounded_log_detail_limit()
        } else { crate::model::MAX_LOG_DETAIL_LIMIT })
    }

    /// 整份名单只登记一次指纹，分段文本仍逐行写入。近期指纹有独立容量，日志裁剪不会立即解除去重。
    pub(crate) fn log_winners(&mut self, fingerprint: u64, parts: Vec<String>) {
        if self.winner_log_limit().is_none() || self.logs.winner_fingerprints.contains(&fingerprint) {
            return;
        }
        if self.logs.winner_fingerprints.len() >= 1024 {
            self.logs.winner_fingerprints.pop_front();
        }
        self.logs.winner_fingerprints.push_back(fingerprint);
        for part in parts { self.event(LogEvent::Winners, part); }
    }

    /// 关闭诊断时跳过字符串构造和响应摘要计算。回调不得进行 I/O 或获取其他锁。
    pub fn event_with<S: AsRef<str>>(&mut self, event: LogEvent, message: impl FnOnce(&Config) -> S) {
        self.event_with_request(event, None, message);
    }

    pub fn event_with_request<S: AsRef<str>>(&mut self, event: LogEvent, request: Option<RequestInfo>, message: impl FnOnce(&Config) -> S) {
        self.event_with_request_template(event, request, None, message);
    }

    pub fn event_with_request_template<S: AsRef<str>>(&mut self, event: LogEvent, request: Option<RequestInfo>, request_template: Option<Arc<str>>, message: impl FnOnce(&Config) -> S) {
        if !event.enabled(&self.logs.config) { return; }
        let text = message(&self.logs.config);
        self.revision += 1;
        self.logs.push_template(event, text.as_ref(), self.revision, Instant::now(), request, None, request_template);
    }

    pub fn wants_response_body(&self, kind: RequestKind) -> bool {
        LogEvent::Response(kind).enabled(&self.logs.config) && !self.logs.config.log_response_summary
    }

    /// Return the response capture policy atomically with its eligibility.
    pub fn response_redaction(&self, kind: RequestKind) -> Option<bool> {
        self.wants_response_body(kind).then_some(self.logs.config.log_response_redact)
    }

    /// Return the request-template redaction preference. Credential-like headers and
    /// fields remain hidden even when this preference is disabled.
    pub fn request_template_redaction(&self) -> bool {
        self.logs.config.log_request_redact
    }

    pub fn log_response(&mut self, request: RequestInfo, response: Option<ResponseBody>, summary: impl FnOnce(bool) -> String) {
        self.log_response_with_template(request, response, None, summary);
    }

    pub fn log_response_with_template(&mut self, request: RequestInfo, response: Option<ResponseBody>, request_template: Option<Arc<str>>, summary: impl FnOnce(bool) -> String) {
        let event = LogEvent::Response(request.kind);
        if !event.enabled(&self.logs.config) { return; }
        // 生成正文期间可能已切回摘要模式，写入时再次读取配置并丢弃不再需要的正文引用。
        let brief = self.logs.config.log_response_summary;
        self.revision += 1;
        self.logs.push_template(event, &summary(brief), self.revision, Instant::now(), Some(request), response.filter(|_| !brief), request_template);
    }
}

#[cfg(test)]
mod request_template_restore_budget_tests {
    use super::BYTE_BUDGET;
    use crate::{log_archive::Row, logging::LogEvent, model::{Config, View}};
    use std::sync::Arc;

    #[test]
    fn restored_template_bytes_share_the_line_budget_and_accept_exact_boundary() {
        let config = Arc::new(Config { log_restore: true, ..Default::default() });
        let mut exact = View::default();
        exact.configure_logs(config.clone());
        exact.restore_logs(vec![Row {
            line: "x".repeat(BYTE_BUDGET - 3),
            request_template: Some("abc".into()),
            ..Default::default()
        }]);
        assert_eq!(exact.logs.len(), 1);
        assert_eq!(exact.logs.bytes, BYTE_BUDGET);

        let mut over = View::default();
        over.configure_logs(config);
        over.restore_logs(vec![Row {
            line: "x".repeat(BYTE_BUDGET - 2),
            request_template: Some("abc".into()),
            ..Default::default()
        }]);
        assert!(over.logs.is_empty());
        assert_eq!(over.logs.bytes, 0);
    }

    #[test]
    fn restore_skips_over_budget_template_but_keeps_plain_history_and_new_logs() {
        let config = Arc::new(Config { log_restore: true, ..Default::default() });

        let mut plain = View::default();
        plain.configure_logs(config.clone());
        plain.restore_logs(vec![Row { line: "old history".into(), ..Default::default() }]);
        assert_eq!(plain.logs.len(), 1);
        assert!(plain.logs[0].restored);
        assert_eq!(plain.logs[0].request_template, None);

        let mut live = View::default();
        live.configure_logs(config);
        live.event(LogEvent::Always, "new log has priority");
        let live_line = live.logs[0].line.clone();
        let live_bytes = live.logs.bytes;
        live.restore_logs(vec![Row {
            line: "x".repeat(BYTE_BUDGET - 1),
            request_template: Some("t".into()),
            ..Default::default()
        }]);
        assert_eq!(live.logs.len(), 1);
        assert_eq!(live.logs[0].line, live_line);
        assert!(!live.logs[0].restored);
        assert_eq!(live.logs.bytes, live_bytes);
    }
}

#[cfg(test)]
#[path = "logging_tests.rs"]
mod tests;
