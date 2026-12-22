//! 归档线程串行处理日志写入、查询、导出和清理。持有视图锁的生产者只尝试入队，磁盘操作留给后台。
//! 队列过载或写入失败时累计未保存条数，工作台的内存日志仍可独立更新。
use crate::{
    log_db::LogDb,
    logging::{LogEvent, RequestKind},
    model::{now, Config, View},
};
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
        Arc, Mutex, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// 命令通道另限 2048 项；本额度只统计待处理日志的文本和正文，包含尚未提交的合批。
const QUEUE_BYTES: usize = 8 * 1024 * 1024;
const BATCH: usize = 100;
const FLUSH: Duration = Duration::from_secs(1);
const MAINTENANCE: Duration = Duration::from_secs(3600);
// 容量整理可能触发 FTS 全量合并；稳态写入只做低频检查，避免每批日志都触发重整理。
const CAPACITY_CHECK: Duration = Duration::from_secs(60);
const WARNING_INTERVAL: Duration = Duration::from_secs(60);

// 这些值是历史库的存储协议。修改界面文案时只调整 Category.label。
pub(crate) const WINNERS_CATEGORY: &str = "开奖";
pub(crate) const NETWORK_CATEGORY: &str = "网络";

pub(crate) const fn event_category(event: LogEvent) -> &'static str {
    use LogEvent::*;
    match event {
        Winners => WINNERS_CATEGORY,
        Win => "中奖",
        Join | Follow => "参与",
        Always => "警告",
        Monitor | Ended | RoomStatus => "常规",
        Discovery => "发现",
        Skipped => "跳过",
        Medal => "勋章",
        Room => "连接",
        Queue(_) | Start(_) | End(_) | Response(_) => NETWORK_CATEGORY,
    }
}

// 保存期限与事件筛选互不替代；连接类别固定七天，其他类别从配置取值。
enum Retention {
    Regular,
    Important,
    Room,
    Network,
}

pub(crate) struct Category {
    pub key: &'static str,
    pub label: &'static str,
    restored: LogEvent,
    retention: Retention,
}

impl Category {
    const fn new(restored: LogEvent, retention: Retention) -> Self {
        let key = event_category(restored);
        Self { key, label: key, restored, retention }
    }

    pub fn days(&self, cfg: &Config) -> u64 {
        match self.retention {
            Retention::Regular => cfg.log_regular_days,
            Retention::Important => cfg.log_important_days,
            Retention::Room => 7,
            Retention::Network => cfg.log_network_days,
        }
    }
}

// 按筛选菜单的顺序排列。一个类别可对应多种事件，恢复时只还原代表事件。
pub(crate) const CATEGORIES: &[Category] = &[
    Category::new(LogEvent::Winners, Retention::Regular),
    Category::new(LogEvent::Win, Retention::Important),
    Category::new(LogEvent::Join, Retention::Important),
    Category::new(LogEvent::Always, Retention::Important),
    Category::new(LogEvent::Monitor, Retention::Regular),
    Category::new(LogEvent::Discovery, Retention::Regular),
    Category::new(LogEvent::Skipped, Retention::Regular),
    Category::new(LogEvent::Medal, Retention::Regular),
    Category::new(LogEvent::Room, Retention::Room),
    Category::new(LogEvent::End(RequestKind::Poll), Retention::Network),
];

pub(crate) fn restore_event(key: &str) -> LogEvent {
    CATEGORIES.iter().find(|c| c.key == key).map_or(LogEvent::Monitor, |c| c.restored)
}

pub(crate) fn category_label(key: &str) -> &str {
    CATEGORIES.iter().find(|c| c.key == key).map_or(key, |c| c.label)
}

// 对可能混入摘要、主播名、接口提示或错误链的凭据做第二道保护，
// 保守丢弃整段可疑文本，只保留形状匹配的 22 字节时间前缀，避免分行截取后误留部分值。
pub(crate) fn redact(line: &mut String) {
    // 显式 URL 协议前缀判定留在归档侧；共享关键词中的“//”同样会命中通常的 URL。
    const URL_MARKERS: &[&str] = &["https://", "http://", "wss://"];
    let lower = line.to_ascii_lowercase();
    if crate::redaction::contains_sensitive_marker(line)
        || URL_MARKERS.iter().any(|marker| lower.contains(marker))
    {
        let prefix = line
            .get(..22)
            .filter(|s| s.starts_with('[') && s.ends_with("] "))
            .map_or(0, str::len);
        line.truncate(prefix);
        line.push_str("[已隐藏可能包含凭据或链接的内容]");
    }
}

/// 起止时间均包含边界。首次查询返回序号上限，翻页和批量操作沿用它以排除后来写入的行。
/// 这个上限不会锁住旧记录，后台清理仍可能让匹配条数减少。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub keyword: String,
    pub category: String,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub previous: bool,
    pub snapshot: Option<i64>,
}
/// id 用于同次运行内的合并，seq 是数据库写入序号。多个请求阶段可共用一个 request_id。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub seq: i64,
    pub request_id: Option<u64>,
    // 仅待写队列携带，写入前变成脱敏后的可信检索后缀；不增加数据库列或推断旧日志。
    pub request: Option<crate::logging::RequestInfo>,
    // 仅写入队列携带正文，分页和启动恢复不加载它。
    pub response: Option<crate::logging::ResponseBody>,
    /// A safe request template: endpoint and app-supplied headers only; all payload values and cookies are redacted.
    pub request_template: Option<String>,
    pub timestamp: i64,
    pub category: String,
    pub line: String,
}
impl Row {
    fn bytes(&self) -> usize {
        self.line.len()
            .saturating_add(self.response.as_ref().map_or(0, |body| body.json().len()))
            .saturating_add(self.request_template.as_ref().map_or(0, String::len))
            .saturating_add(self.request.map_or(0, |request| request.search_suffix().len()))
    }
}
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub rows: Vec<Row>,
    pub index: usize,
    /// 通知定位时的页内下标，普通查询不选中任何行。
    pub focus: Option<usize>,
    // total 是筛选范围内的匹配数，count 是当前全库行数；沿用旧序号上限时两者可不同步增长。
    pub total: usize,
    pub count: usize,
    pub bytes: u64,
    pub snapshot: i64,
}

/// DELETE 已提交。后续检查点失败只影响空间整理，不改变已删除条数。
#[derive(Debug, Default)]
pub(crate) struct Deleted {
    pub count: usize,
    pub checkpoint_error: Option<anyhow::Error>,
}

// 仅当关闭保存且磁盘上没有历史库时返回 Ok(None)，打开失败仍要报告。
type Task = Box<dyn FnOnce(Result<Option<&mut LogDb>>) + Send>;
// 追加与配置通知只尝试非阻塞入队；查询等 Task 和停止命令使用阻塞发送，调用方须避开视图锁。
enum Command {
    Append(Row),
    Configure,
    Task(Task),
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Open,
    Restore,
    Write,
    Queue,
    Cleanup,
    Capacity,
}
impl Operation {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "打开",
            Self::Restore => "恢复",
            Self::Write => "写入",
            Self::Queue => "入队",
            Self::Cleanup => "清理",
            Self::Capacity => "空间清理",
        }
    }
}

// 故障按操作类别合并。pending 表示有未报告的新失败，recovered 保留一次可取出的恢复提示。
#[derive(Debug)]
struct Fault {
    operation: Operation,
    message: String,
    last_warning: Option<Instant>,
    pending: bool,
    recovered: bool,
}

#[derive(Debug, Default)]
struct Health {
    // 每类操作最多一条，恢复和复发在后台记录，不依赖主窗口恰好刷新。
    faults: Vec<Fault>,
    dropped: usize,
}
impl Health {
    fn fail(&mut self, operation: Operation, message: String, dropped: usize) {
        let first_loss = self.dropped == 0 && dropped != 0;
        self.dropped = self.dropped.saturating_add(dropped);
        if let Some(fault) = self.faults.iter_mut().find(|f| f.operation == operation) {
            // 首次实际丢行、错误内容变化或恢复后复发需要立即可见；普通重试仍受一分钟限频。
            if fault.recovered || first_loss || fault.message != message {
                fault.last_warning = None;
            }
            fault.message = message;
            fault.pending = true;
            fault.recovered = false;
        } else {
            self.faults.push(Fault { operation, message, last_warning: None, pending: true, recovered: false });
        }
    }

    fn recover(&mut self, operation: Operation) {
        if let Some(fault) = self.faults.iter_mut().find(|f| f.operation == operation) {
            fault.recovered = true;
        }
    }

    fn summary(&self, mut message: String) -> Option<String> {
        if self.dropped != 0 {
            if !message.is_empty() { message.push('，'); }
            message.push_str(&format!("本次已有 {} 条日志未保存", self.dropped));
        }
        (!message.is_empty()).then_some(message)
    }

    fn take_warning(&mut self, now: Instant) -> Option<String> {
        // 先报尚未解决的问题。只有再次失败才需要限频重报，累计条数变化不重置时间窗。
        let message = if let Some(fault) = self.faults.iter_mut().find(|f| {
            !f.recovered && f.pending && f.last_warning.is_none_or(|last| now.saturating_duration_since(last) >= WARNING_INTERVAL)
        }) {
            fault.last_warning = Some(now);
            fault.pending = false;
            fault.message.clone()
        } else {
            let index = self.faults.iter().position(|f| f.recovered)?;
            let fault = self.faults.remove(index);
            format!("运行日志{}已恢复", fault.operation.label())
        };
        self.summary(message)
    }
}

#[derive(Debug, Default)]
struct State {
    bytes: AtomicUsize,
    health: Mutex<Health>,
    // 合并配置通知，队列满时下一轮仍能取到最新策略。
    policy: Mutex<Option<Arc<Config>>>,
}
impl State {
    // I/O 在进入该方法前完成。只有对应操作成功，才解除它的故障。
    fn record<T>(&self, operation: Operation, result: Result<T>, lost_on_error: usize) -> Option<T> {
        match result {
            Ok(value) => {
                let mut health = self.health.lock().unwrap();
                health.recover(operation);
                // 完整维护的最后一步是检查空间上限。
                if operation == Operation::Cleanup { health.recover(Operation::Capacity); }
                Some(value)
            }
            Err(error) => {
                let message = format!("运行日志{}失败：{error:#}", operation.label());
                self.health.lock().unwrap().fail(operation, message, lost_on_error);
                None
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Archive {
    sender: SyncSender<Command>,
    state: Arc<State>,
}

/// 应用事件循环持有线程句柄。析构时在视图锁外发送停止命令，等待排在它之前的命令处理完毕。
pub struct Worker {
    archive: Archive,
    handle: Option<JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.archive.sender.send(Command::Stop);
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                eprintln!("日志后台线程异常退出");
            }
        }
    }
}
impl Worker {
    pub fn start(dir: PathBuf, shared: &Arc<Mutex<View>>, config: Arc<Config>) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(2048);
        let state = Arc::new(State::default());
        let archive = Archive {
            sender,
            state: state.clone(),
        };
        // 后台只在恢复历史时临时取得视图。先持锁再启动线程，确保恢复前已为历史行预留编号。
        let view = Arc::downgrade(shared);
        let mut current = shared.lock().unwrap();
        let handle = thread::Builder::new()
            .name("log-archive".into())
            .spawn(move || run(dir, receiver, state, config, view))?;
        current.attach_archive(archive.clone());
        Ok(Self {
            archive,
            handle: Some(handle),
        })
    }
}

impl Archive {
    pub fn status(&self) -> Option<String> {
        let health = self.state.health.lock().unwrap();
        let errors = health.faults.iter().filter(|f| !f.recovered)
            .map(|f| f.message.as_str()).collect::<Vec<_>>().join("，");
        health.summary(errors)
    }
    pub(crate) fn take_warning(&self) -> Option<String> {
        self.state.health.lock().unwrap().take_warning(Instant::now())
    }
    // 共享槽只保留最新配置，Configure 只是唤醒信号，不为每次设置变更排一个完整配置副本。
    pub fn configure(&self, cfg: Arc<Config>) {
        *self.state.policy.lock().unwrap() = Some(cfg);
        let _ = self.sender.try_send(Command::Configure);
    }
    /// 先预占字节再尝试入队，任一限制触发都退还本行额度。已入队的行在批次处理结束后才释放额度。
    // try_send 不等待通道空位；健康状态仍需短暂互斥锁，不能把整个方法理解为无锁操作。
    pub fn append(&self, row: Row) {
        let n = row.bytes();
        let bytes = &self.state.bytes;
        if bytes.fetch_add(n, Ordering::Relaxed).saturating_add(n) > QUEUE_BYTES
            || self.sender.try_send(Command::Append(row)).is_err()
        {
            bytes.fetch_sub(n, Ordering::Relaxed);
            self.state.health.lock().unwrap().fail(Operation::Queue, "日志写入队列已满或服务已停止".into(), 1);
        } else {
            self.state.health.lock().unwrap().recover(Operation::Queue);
        }
    }
    // 调用方会等待入队和返回结果，应在后台且不持有视图锁时调用。
    // 归档线程先尝试提交排在任务之前的记录。写入失败单独上报，查询仍可读取已提交的历史。
    fn request<T: Send + 'static>(
        &self,
        op: impl FnOnce(Option<&mut LogDb>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        let task = Command::Task(Box::new(move |db| {
            let _ = tx.send(db.and_then(op));
        }));
        self.sender
            .send(task)
            .map_err(|_| anyhow::anyhow!("日志服务已停止"))?;
        rx.recv().context("日志服务未返回结果")?
    }
    pub fn query(&self, filter: Filter, page: usize, limit: usize) -> Result<Page> {
        self.request(move |db| match db {
            Some(db) => db.query(&filter, page, limit),
            None => Ok(Page { snapshot: filter.snapshot.unwrap_or_default(), ..Default::default() }),
        })
    }
    pub fn locate(&self, id: u64, limit: usize) -> Result<Page> {
        self.request(move |db| db.map_or(Ok(Page::default()), |db| db.locate(id, limit)))
    }
    pub fn response(&self, seq: i64) -> Result<Option<String>> {
        self.request(move |db| db.map_or(Ok(None), |db| db.response(seq)))
    }
    pub fn request_template(&self, seq: i64) -> Result<Option<String>> {
        self.request(move |db| db.map_or(Ok(None), |db| db.request_template(seq)))
    }
    pub fn delete(&self, filter: Filter) -> Result<Deleted> {
        // 服务入口要求调用方沿用已查询的序号上限；数据库层仍支持内部维护使用的无上限条件。
        anyhow::ensure!(filter.snapshot.is_some(), "请先查询并确认清理范围");
        self.request(move |db| db.map_or(Ok(Deleted::default()), |db| db.delete(&filter)))
    }
    pub fn export(&self, filter: Filter, csv: bool) -> Result<PathBuf> {
        self.request(move |db| db.context("暂无可导出的历史日志")?.export(&filter, csv))
    }
}

fn run(
    dir: PathBuf,
    receiver: Receiver<Command>,
    state: Arc<State>,
    mut config: Arc<Config>,
    view: Weak<Mutex<View>>,
) {
    let mut db = None;
    let mut pending = Vec::with_capacity(BATCH);
    let mut next_maintenance = Instant::now() + MAINTENANCE;
    let mut next_capacity_check = Instant::now();
    let mut deadline = Instant::now() + FLUSH;
    // 关闭新日志保存后仍可维护已有库。没有旧库时，空查询无需建库。
    if config.log_persist || dir.join("logs.db").exists() {
        if let Some(mut store) = state.record(Operation::Open, LogDb::open(&dir), 0) {
            let _ = state.record(Operation::Cleanup, store.maintain(&config, now() as i64), 0);
            if config.log_restore {
                if let Some(rows) = state.record(Operation::Restore, store.recent(config.log_limit), 0) {
                    if let Some(shared) = view.upgrade() {
                        shared.lock().unwrap().restore_logs(rows);
                    }
                }
            }
            db = Some(store);
        }
    }
    loop {
        // 没有待写行时只等命令或维护期限，第一条日志到达后才开始一秒的合批窗口。
        let wake = if pending.is_empty() { next_maintenance } else { deadline.min(next_maintenance) };
        let command =
            match receiver.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Command::Stop),
            };
        let mut task = None;
        let stop = matches!(command, Some(Command::Stop));
        match command {
            Some(Command::Append(row)) => {
                if pending.is_empty() { deadline = Instant::now() + FLUSH; }
                pending.push(row);
            }
            Some(Command::Task(action)) => task = Some(action),
            _ => {}
        }
        // 配置命令只负责唤醒，每轮都取最新策略。即使通知因队列已满而丢失，后续命令也能带动更新。
        let updated = state.policy.lock().unwrap().take();
        let maintain = updated.is_some() || Instant::now() >= next_maintenance;
        if let Some(next) = updated {
            config = next;
        }
        // 批次未满也要按截止时间提交。收到查询、维护或停止请求时提前处理，避免尾批滞留。
        if !stop
            && task.is_none()
            && !maintain
            && pending.len() < BATCH
            && Instant::now() < deadline
        {
            continue;
        }
        if maintain {
            next_maintenance = Instant::now() + MAINTENANCE;
        }
        if !pending.is_empty() || task.is_some() || maintain && (config.log_persist || db.is_some())
        {
            // 历史查询及开奖名单回查都可能在从未开启保存时触发。不能跳过关闭前已入队的写入。
            if db.is_none() && pending.is_empty() && !config.log_persist
                && matches!(dir.join("logs.db").try_exists(), Ok(false))
            {
                if let Some(task) = task {
                    task(Ok(None));
                }
                continue;
            }
            if db.is_none() {
                db = state.record(Operation::Open, LogDb::open(&dir), pending.len());
            }
            // 脱敏可能改变文本长度，释放额度时必须按入队时的长度计算。
            let bytes: usize = pending.iter().map(Row::bytes).sum();
            if let Some(store) = &mut db {
                if !pending.is_empty() {
                    for row in &mut pending {
                        redact(&mut row.line);
                        // 关联号是类型化的公开数字，描述只来自静态白名单。放在二次脱敏后，
                        // 即使原消息含凭据被整段隐藏，也仍可按房间/抽奖找到这一次请求。
                        if let Some(request) = row.request.take() { row.line.push_str(&request.search_suffix()); }
                    }
                    if state.record(Operation::Write, store.write(&pending), pending.len()).is_some() && !maintain
                        && Instant::now() >= next_capacity_check
                    {
                        let _ = state.record(Operation::Capacity, store.capacity(config.log_space_mb), 0);
                        next_capacity_check = Instant::now() + CAPACITY_CHECK;
                    }
                }
                if maintain {
                    let _ = state.record(Operation::Cleanup, store.maintain(&config, now() as i64), 0);
                    next_capacity_check = Instant::now() + CAPACITY_CHECK;
                }
            }
            // 打开或写入失败也清空本批且释放额度，不在内存里无限重试；丢失条数已进入健康状态。
            pending.clear();
            state.bytes.fetch_sub(bytes, Ordering::Relaxed);
            if let Some(task) = task {
                task(db.as_mut().context("无法打开运行日志数据库").map(Some));
            }
        }
        if stop {
            break;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::Shared;
    use std::fs;

    pub(crate) struct Temp(PathBuf);
    impl Temp {
        pub(crate) fn new() -> Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "bili-archive-{}-{}-{}",
                std::process::id(),
                now(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }
        pub(crate) fn launch(&self, cfg: Config) -> Result<(Shared, Worker, Archive)> {
            let shared = Arc::new(Mutex::new(View::default()));
            let cfg = Arc::new(cfg);
            shared.lock().unwrap().configure_logs(cfg.clone());
            let worker = Worker::start(self.0.clone(), &shared, cfg)?;
            let archive = shared.lock().unwrap().logs.archive().unwrap();
            Ok((shared, worker, archive))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // 固定历史键与菜单顺序，防止改展示文案时破坏旧库筛选或把恢复事件误当原始事件。
    #[test]
    fn historical_category_keys_restore_and_filter_in_menu_order() {
        use LogEvent::*;
        let expected = [
            ("开奖", Winners), ("中奖", Win), ("参与", Join), ("警告", Always),
            ("常规", Monitor), ("发现", Discovery), ("跳过", Skipped), ("勋章", Medal),
            ("连接", Room), ("网络", End(RequestKind::Poll)),
        ];
        assert_eq!(CATEGORIES.len(), expected.len());
        for (category, (key, event)) in CATEGORIES.iter().zip(expected) {
            assert_eq!(category.key, key);
            assert_eq!(category_label(key), key);
            assert_eq!(event.category(), key);
            assert_eq!(restore_event(key), event);
        }
        assert_eq!(Follow.category(), "参与");
        for event in [Ended, RoomStatus] {
            assert_eq!(event.category(), "常规");
        }
        for kind in [RequestKind::Poll, RequestKind::Result, RequestKind::Write] {
            for event in [Queue(kind), Start(kind), End(kind), Response(kind)] {
                assert_eq!(event.category(), "网络");
            }
        }
        assert_eq!(restore_event("未知旧类别"), Monitor);
        assert_eq!(category_label("未知旧类别"), "未知旧类别");
    }

    // 通知锚点可回查已被内存淘汰的行，但重启后复用相同行编号不能定位到上次运行。
    #[test]
    fn notice_locates_evicted_warning_in_its_own_run() -> Result<()> {
        let temp = Temp::new()?;
        let cfg = Config { log_limit: 20, log_persist: true, log_restore: false, ..Default::default() };
        let (view, worker, archive) = temp.launch(cfg.clone())?;
        let id = {
            let mut view = view.lock().unwrap();
            let id = view.log_with_id("同一条警告");
            let warning = view.logs.take_warning().unwrap();
            for _ in 0..27 { view.log("同一条警告"); }
            assert_eq!(warning.id, Some(id));
            assert!(!view.logs.iter().any(|row| row.id == id));
            id
        };
        let page = archive.locate(id, 10)?;
        assert_eq!((page.index, page.focus), (2, Some(7)));
        assert_eq!(page.rows[7].id, id);
        let filter = Filter { snapshot: Some(page.snapshot), ..Default::default() };
        assert_eq!(archive.query(filter, 2, 10)?.rows, page.rows);
        drop(worker);
        let (next, _worker, archive) = temp.launch(cfg)?;
        assert!(archive.locate(id, 10)?.focus.is_none());
        assert_eq!(next.lock().unwrap().log_with_id("本次警告"), id);
        let page = archive.locate(id, 10)?;
        assert!(page.rows[page.focus.unwrap()].line.ends_with("本次警告"));
        archive.delete(Filter { snapshot: Some(page.snapshot), ..Default::default() })?;
        assert!(archive.locate(id, 10)?.focus.is_none());
        Ok(())
    }

    #[test]
    fn restart_drains_tail_and_restores_without_replaying_alerts() -> Result<()> {
        let temp = Temp::new()?;
        let (view, worker, _) = temp.launch(Config::default())?;
        {
            let mut v = view.lock().unwrap();
            // 跨过两个整批并留下一小批，销毁工作器后立即重启，检查最后几条是否也能恢复。
            for i in 0..205 {
                v.event(LogEvent::Join, format!("第 {i} 条"));
            }
            v.log("上次警告");
        }
        drop(worker);
        let (next, worker, archive) = temp.launch(Config::default())?;
        next.lock().unwrap().event(LogEvent::Win, "本次中奖");
        let page = archive.query(
            Filter {
                previous: true,
                ..Default::default()
            },
            0,
            500,
        )?;
        assert_eq!((page.total, page.count), (207, 209));
        let mut v = next.lock().unwrap();
        assert_eq!(v.logs.len(), 209);
        assert!(v.logs[206].ends_with("上次警告") && v.logs[208].ends_with("本次中奖"));
        assert!(v
            .logs
            .iter()
            .map(|entry| entry.id)
            .is_sorted_by(|a, b| a < b));
        assert!(v.logs.take_warning().is_none());
        assert!(v.notifications.is_empty());
        assert_eq!(v.records_revision, 0);
        drop(v);
        drop(worker);
        let (next, _worker, a) = temp.launch(Config {
            log_restore: false,
            ..Default::default()
        })?;
        assert_eq!(a.query(Filter::default(), 0, 50)?.count, 210);
        assert_eq!(next.lock().unwrap().logs.len(), 1);
        Ok(())
    }

    // 穷举保存与恢复两个开关：关闭新写入不应阻止读取旧库，关闭恢复也不应阻止新日志持久化。
    #[test]
    fn startup_restore_and_new_persistence_are_independent() -> Result<()> {
        for log_persist in [false, true] {
            for log_restore in [false, true] {
                let temp = Temp::new()?;
                let (old, worker, _) = temp.launch(Config::default())?;
                old.lock().unwrap().log("旧警告");
                drop(worker);
                let (view, _worker, archive) = temp.launch(Config { log_persist, log_restore, ..Default::default() })?;
                view.lock().unwrap().event(LogEvent::Win, "新中奖");
                let page = archive.query(Filter::default(), 0, 50)?;
                assert_eq!(page.total, if log_persist { 4 } else { 2 });
                assert_eq!(page.rows.iter().any(|r| r.line.ends_with("新中奖")), log_persist);
                let mut v = view.lock().unwrap();
                assert_eq!(v.logs.iter().filter(|r| r.restored).count(), if log_restore { 2 } else { 0 });
                assert_eq!(v.logs.iter().any(|r| r.ends_with("旧警告")), log_restore);
                assert!(v.logs.back().unwrap().ends_with("新中奖"));
                assert!(v.logs.take_warning().is_none());
            }
        }
        Ok(())
    }

    // 名单是独立业务日志：检查去重、完整性升级、检索、导出与重启回查，并排除原始响应附带字段。
    #[test]
    fn winner_list_is_searchable_exportable_and_restored_without_network_logging() -> Result<()> {
        use crate::{ledger::Record, lottery_result::log_draw};
        use serde_json::json;
        let temp = Temp::new()?;
        let (view, worker, archive) = temp.launch(Config::default())?;
        let row = Record {
            uid: 7, room: 123, kind: "anchor".into(), id: 45, title: "抱枕".into(),
            status: "joined".into(), detail: String::new(), end: 100, updated: 1, info: Default::default(),
        };
        let mut raw = json!({"award_users":[{"uid":7,"uname":"小七","face":"https://example.org/avatar"}],"award_num":2});
        log_draw(&row, &raw, &view);
        raw["award_users"].as_array_mut().unwrap().push(json!({
            "uid":8,"uinfo":{"base":{"name":"小八"}},"unused":"never-save"
        }));
        log_draw(&row, &raw, &view);
        log_draw(&row, &raw, &view);
        let filter = Filter { category: "开奖".into(), ..Default::default() };
        let page = archive.query(filter.clone(), 0, 50)?;
        assert_eq!(page.total, 2);
        assert!(page.rows[1].line.contains("部分名单 1 人"));
        assert!(page.rows[0].line.contains("完整名单 2 人"));
        for key in ["UID 8", "小八", "抽奖 45", "抱枕"] {
            let searched = archive.query(Filter { keyword: key.into(), ..filter.clone() }, 0, 50)?;
            assert_eq!(searched.rows.first(), page.rows.first());
        }
        for csv in [true, false] {
            let exported = fs::read_to_string(archive.export(filter.clone(), csv)?)?;
            assert!(exported.contains("UID 7（本人） · 小七") && exported.contains("UID 8 · 小八"));
            assert!(!exported.contains("never-save") && !exported.contains("avatar"));
        }
        drop(worker);
        {
            let (history, _worker, _) = temp.launch(Config { log_restore: false, log_running: false, ..Default::default() })?;
            let winners = crate::lottery_result::winner_list::load(&row, &history);
            assert!(winners.complete && !winners.read_failed);
            assert_eq!(winners.entries, ["本人 · 小七", "UID 8 · 小八"]);
        }
        let (next, _worker, a) = temp.launch(Config::default())?;
        assert_eq!(a.query(Filter { previous: true, ..filter }, 0, 50)?.total, 2);
        let v = next.lock().unwrap();
        assert_eq!(v.logs.iter().filter(|entry| entry.event == LogEvent::Winners).count(), 2);
        assert!(v.notifications.is_empty());
        Ok(())
    }

    // 开启响应展示与网络归档仍不足以保存正文，默认配置只能导出摘要。
    #[test]
    fn response_body_is_not_saved_by_default() -> Result<()> {
        use crate::logging::{RequestInfo, ResponseBody};
        let temp = Temp::new()?;
        let cfg = Config { log_responses: true, log_response_summary: false, log_network_persist: true, ..Default::default() };
        let (view, _worker, archive) = temp.launch(cfg)?;
        let req = RequestInfo { id: 55, encoding: "GET", kind: RequestKind::Poll, fields: 1, endpoint: None, lookup: Default::default() };
        let body = ResponseBody::sanitized(&serde_json::json!({"data":"memory-only"}));
        view.lock().unwrap().log_response(req, Some(body), |_| "诊断摘要".into());
        let page = archive.query(Filter { category: "网络".into(), ..Default::default() }, 0, 50)?;
        assert_eq!(page.total, 1);
        assert!(page.rows[0].line.contains("诊断摘要") && !page.rows[0].line.contains("memory-only"));
        assert_eq!(archive.response(page.rows[0].seq)?, None);
        for csv in [true, false] {
            let exported = fs::read_to_string(archive.export(Filter::default(), csv)?)?;
            assert!(exported.contains("诊断摘要") && !exported.contains("memory-only"));
        }
        Ok(())
    }

    // 显式保存后的正文仅按需取出，分页和导出不携带正文；同号请求跨运行隔离，删除正文后关联失效。
    #[test]
    fn saved_response_is_redacted_lazy_and_scoped_to_one_run() -> Result<()> {
        use crate::logging::{RequestInfo, ResponseBody};
        let temp = Temp::new()?;
        let mut cfg = Config {
            log_requests: true, log_responses: true, log_response_summary: false,
            log_network_persist: true, log_response_persist: true, ..Default::default()
        };
        let req = RequestInfo { id: 10, encoding: "GET", kind: RequestKind::Poll, fields: 2, endpoint: None, lookup: Default::default() };
        let (view, worker, archive) = temp.launch(cfg.clone())?;
        let body = ResponseBody::sanitized(&serde_json::json!({
            "data": {"name":"仅详情可见", "token":"never-save", "url":"https://example.org/never-save"}
        }));
        {
            let mut v = view.lock().unwrap();
            v.event_with_request(LogEvent::End(req.kind), Some(req), |_| "HTTP 200");
            for id in [10, 11, 12, 13] {
                cfg.log_response_persist = id != 12;
                cfg.log_response_summary = id == 13;
                v.configure_logs(Arc::new(cfg.clone()));
                v.log_response(RequestInfo { id, ..req }, Some(body.clone()), |_| "业务摘要".into());
            }
        }
        let filter = Filter { category: "网络".into(), ..Default::default() };
        let page = archive.query(filter.clone(), 0, 10)?;
        assert_eq!(page.total, 5);
        for row in &page.rows {
            assert!(row.response.is_none() && !row.line.contains("仅详情可见"));
            let saved = archive.response(row.seq)?;
            if matches!(row.request_id, Some(10 | 11)) {
                let json = saved.unwrap();
                assert!(json.contains("仅详情可见") && !json.contains("never-save"));
            } else { assert!(saved.is_none()); }
        }
        for csv in [true, false] {
            assert!(!fs::read_to_string(archive.export(filter.clone(), csv)?)?.contains("仅详情可见"));
        }
        let status = page.rows.last().unwrap().seq;
        drop(worker);
        cfg.log_response_summary = false;
        let (next, _worker, archive) = temp.launch(cfg)?;
        next.lock().unwrap().log_response(req, Some(ResponseBody::sanitized(&serde_json::json!(42))), |_| "新响应".into());
        let latest = archive.query(filter.clone(), 0, 1)?.rows[0].seq;
        assert_eq!(archive.response(latest)?.as_deref(), Some("42"));
        assert_eq!(archive.response(status)?.as_deref(), Some(body.json()));
        assert_eq!(archive.delete(Filter { keyword: "业务摘要".into(), snapshot: Some(page.snapshot), ..filter })?.count, 4);
        assert_eq!(archive.response(status)?, None);
        assert_eq!(archive.response(latest)?.as_deref(), Some("42"));
        Ok(())
    }

    #[test]
    fn history_search_finds_network_stages_by_lottery_and_room_and_loads_saved_response() -> Result<()> {
        use crate::logging::{RequestInfo, RequestLookup, ResponseBody};
        let temp = Temp::new()?;
        let cfg = Config {
            log_level: "all".into(), log_requests: true, log_responses: true,
            log_response_summary: false, log_persist: true, log_network_persist: true,
            log_response_persist: true, ..Default::default()
        };
        let (view, worker, archive) = temp.launch(cfg.clone())?;
        let request = RequestInfo {
            id: 292, encoding: "POST · 表单", endpoint: Some("/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw"),
            kind: RequestKind::Write, fields: 8,
            lookup: RequestLookup { room_id: Some(41682), lottery_id: Some(29212676) },
        };
        let body = ResponseBody::sanitized(&serde_json::json!({"code":0,"data":{"message":"accepted"}}));
        {
            let mut view = view.lock().unwrap();
            view.event_with_request(LogEvent::Start(RequestKind::Write), Some(request), |_| "POST 红包参与 · 准备请求");
            view.event_with_request(LogEvent::End(RequestKind::Write), Some(request), |_| "红包参与 · HTTP 200");
            view.log_response(request, Some(body.clone()), |_| "红包参与 · 业务码 0".into());
        }

        let by_lottery = archive.query(Filter { keyword: "29212676".into(), ..Default::default() }, 0, 50)?;
        assert_eq!(by_lottery.total, 3);
        assert!(by_lottery.rows.iter().all(|row| row.request_id == Some(request.id)));
        assert!(by_lottery.rows.iter().any(|row| row.line.contains("请求 #292 · 参数 8 项")));
        assert_eq!(archive.query(Filter { keyword: "41682".into(), ..Default::default() }, 0, 50)?.total, 3);
        assert_eq!(archive.query(Filter { keyword: "29212677".into(), ..Default::default() }, 0, 50)?.total, 0);
        assert!(by_lottery.rows.iter().all(|row| !row.line.contains("accepted")));
        assert_eq!(archive.response(by_lottery.rows[0].seq)?.as_deref(), Some(body.json()));
        drop(worker);

        // Restart keeps the exact correlation key and detail lookup in the prior run.
        let (_view, _worker, archive) = temp.launch(cfg)?;
        let restored = archive.query(Filter { keyword: "29212676".into(), previous: true, ..Default::default() }, 0, 50)?;
        assert_eq!(restored.total, 3);
        assert_eq!(archive.response(restored.rows[0].seq)?.as_deref(), Some(body.json()));
        Ok(())
    }

    #[test]
    fn trusted_request_suffix_survives_redaction_without_accepting_arbitrary_descriptions() -> Result<()> {
        use crate::logging::{RequestInfo, RequestLookup};
        let temp = Temp::new()?;
        let (view, _worker, archive) = temp.launch(Config {
            log_requests: true, log_network_persist: true, ..Default::default()
        })?;
        let request = RequestInfo {
            id: 41, fields: 9, kind: RequestKind::Write,
            encoding: "Cookie: never-encoding", endpoint: Some("/private?token=never-endpoint"),
            lookup: RequestLookup { room_id: Some(41682), lottery_id: Some(29212676) },
        };
        view.lock().unwrap().event_with_request(LogEvent::End(request.kind), Some(request), |_| "远端错误 token=never-message");
        let page = archive.query(Filter { keyword: "29212676".into(), ..Default::default() }, 0, 50)?;
        assert_eq!(page.total, 1);
        let line = &page.rows[0].line;
        assert!(line.contains("已隐藏") && line.contains("请求 #41 · 参数 9 项") && line.contains("房间 41682"));
        assert!(!line.contains("never-") && !line.contains("private"));
        assert!(page.rows[0].request.is_none());
        assert!(archive.query(Filter { keyword: "never-".into(), ..Default::default() }, 0, 50)?.rows.is_empty());
        Ok(())
    }

    #[test]
    fn pending_trusted_suffix_is_charged_before_queue_admission() {
        use crate::logging::{RequestInfo, RequestLookup};
        let (sender, receiver) = mpsc::sync_channel(2);
        let archive = Archive { sender, state: Arc::new(State::default()) };
        let request = RequestInfo {
            id: u64::MAX, fields: usize::MAX, kind: RequestKind::Poll, encoding: "GET",
            endpoint: Some("/xlive/lottery-interface/v1/Anchor/Check"),
            lookup: RequestLookup { room_id: Some(u64::MAX), lottery_id: None },
        };
        let suffix_bytes = request.search_suffix().len();
        let row = Row { line: "x".repeat(QUEUE_BYTES - suffix_bytes), request: Some(request), ..Default::default() };
        assert_eq!(row.bytes(), QUEUE_BYTES);
        archive.append(row);
        archive.append(Row { request: Some(request), ..Default::default() });
        assert_eq!(archive.state.bytes.load(Ordering::Relaxed), QUEUE_BYTES);
        assert_eq!(archive.state.health.lock().unwrap().dropped, 1);
        assert!(matches!(receiver.try_recv().unwrap(), Command::Append(_)));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn pending_request_template_is_charged_before_queue_admission() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let archive = Archive { sender, state: Arc::new(State::default()) };
        let row = Row {
            line: "xx".into(),
            request_template: Some("t".repeat(QUEUE_BYTES - 2)),
            ..Default::default()
        };
        assert_eq!(row.bytes(), QUEUE_BYTES);
        archive.append(row);
        archive.append(Row { line: "x".into(), ..Default::default() });
        assert_eq!(archive.state.bytes.load(Ordering::Relaxed), QUEUE_BYTES);
        assert_eq!(archive.state.health.lock().unwrap().dropped, 1);
        assert!(matches!(receiver.try_recv().unwrap(), Command::Append(_)));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn opt_in_redaction_merge_and_live_toggle() -> Result<()> {
        let temp = Temp::new()?;
        let mut cfg = Config {
            log_requests: true,
            ..Default::default()
        };
        let (view, _worker, archive) = temp.launch(cfg.clone())?;
        let event = LogEvent::Start(RequestKind::Poll);
        view.lock().unwrap().event(event, "仅内存");
        let network = Filter {
            category: "网络".into(),
            ..Default::default()
        };
        assert_eq!(archive.query(network.clone(), 0, 50)?.total, 0);
        cfg.log_network_persist = true;
        {
            let mut v = view.lock().unwrap();
            v.configure_logs(Arc::new(cfg.clone()));
            v.event(event, "请求摘要");
            v.event(event, "请求摘要");
            v.event(event, "Cookie: SESSDATA=never-save");
            v.log("远端消息 {\"w_rid\":\"never-save\"}");
            cfg.log_persist = false;
            v.configure_logs(Arc::new(cfg));
            v.log("关闭后仅内存");
            assert!(v.logs.back().unwrap().contains("关闭后仅内存"));
        }
        let page = archive.query(network, 0, 50)?;
        assert_eq!(page.total, 2);
        assert!(page.rows[1].line.ends_with("×2"));
        for csv in [true, false] {
            let exported = fs::read_to_string(archive.export(Filter::default(), csv)?)?;
            assert!(!exported.contains("never-save") && !exported.contains("仅内存"));
            assert!(exported.contains("已隐藏"));
        }
        assert!(archive.delete(Filter::default()).is_err());
        assert_eq!(
            archive.delete(Filter {
                snapshot: Some(page.snapshot),
                ..Default::default()
            })?.count,
            4
        );
        assert!(!view.lock().unwrap().logs.is_empty());
        Ok(())
    }

    // 空查询不应在关闭保存时创建数据库；关闭前已经入队的记录仍须落盘，已有历史继续可查。
    #[test]
    fn disabled_queries_do_not_create_a_database_and_still_read_saved_history() -> Result<()> {
        let temp = Temp::new()?;
        let disabled = Config { log_persist: false, ..Default::default() };
        let (view, worker, archive) = temp.launch(disabled.clone())?;
        let page = archive.query(Filter::default(), 0, 50)?;
        assert_eq!((page.total, page.count, page.bytes, page.snapshot), (0, 0, 0, 0));
        assert!(page.rows.is_empty());
        assert_eq!(archive.response(1)?, None);
        let empty = Filter { snapshot: Some(page.snapshot), ..Default::default() };
        assert_eq!(archive.delete(empty.clone())?.count, 0);
        assert!(archive.export(empty.clone(), true).is_err());
        assert_eq!(fs::read_dir(&temp.0)?.count(), 0);
        assert!(archive.status().is_none());
        {
            let mut v = view.lock().unwrap();
            v.configure_logs(Arc::new(Config::default()));
            v.log("已开启保存");
            v.configure_logs(Arc::new(disabled.clone()));
        }
        assert_eq!(archive.query(Filter::default(), 0, 50)?.total, 1);
        assert_eq!(archive.delete(empty)?.count, 0);
        drop(worker);
        let (_view, _worker, archive) = temp.launch(disabled)?;
        let page = archive.query(Filter::default(), 0, 50)?;
        assert_eq!(page.total, 1);
        assert!(page.rows[0].line.ends_with("已开启保存"));
        Ok(())
    }

    // 用损坏文件验证打开错误可见、原文件不被重建覆盖，并且内存日志照常追加。
    #[test]
    fn disabled_creates_no_file_and_broken_db_keeps_memory_active() -> Result<()> {
        let temp = Temp::new()?;
        let (view, worker, _) = temp.launch(Config {
            log_persist: false,
            ..Default::default()
        })?;
        view.lock().unwrap().log("仅在工作台");
        drop(worker);
        let path = temp.0.join("logs.db");
        assert!(!path.exists());
        fs::write(&path, b"broken database")?;
        let (view, _worker, archive) = temp.launch(Config::default())?;
        view.lock().unwrap().event(LogEvent::Join, "内存仍可用");
        assert!(archive.query(Filter::default(), 0, 50).is_err());
        assert!(archive.status().unwrap().contains("未保存"));
        let mut v = view.lock().unwrap();
        assert!(v.logs.take_warning().is_some());
        assert!(v.logs.back().unwrap().ends_with("内存仍可用"));
        assert_eq!(fs::read(path)?, b"broken database");
        Ok(())
    }

    #[test]
    fn repeated_faults_are_throttled_without_hiding_new_losses_or_recurrence() {
        let mut health = Health::default();
        let start = Instant::now();
        let retry = start + WARNING_INTERVAL;
        health.fail(Operation::Open, "打开失败".into(), 0);
        assert_eq!(health.take_warning(start).as_deref(), Some("打开失败"));
        health.fail(Operation::Open, "打开失败".into(), 2);
        assert!(health.take_warning(start).unwrap().contains("2 条日志未保存"));
        health.fail(Operation::Open, "打开失败".into(), 3);
        assert!(health.take_warning(retry - Duration::from_millis(1)).is_none());
        assert!(health.take_warning(retry).unwrap().contains("5 条日志未保存"));
        assert!(health.take_warning(retry + WARNING_INTERVAL).is_none());
        // 主窗口两次刷新之间已经恢复又失败，不能被上一轮限频吞掉。
        health.recover(Operation::Open);
        health.fail(Operation::Open, "打开失败".into(), 1);
        assert!(health.take_warning(retry).unwrap().contains("6 条日志未保存"));
        health.fail(Operation::Open, "新错误".into(), 0);
        assert!(health.take_warning(retry).unwrap().contains("新错误"));
    }

    // 各类故障分别恢复；服务告警与业务警告不会互相覆盖，恢复后累计未保存条数仍应保留。
    #[test]
    fn workbench_reports_independent_failures_and_history_keeps_total_losses() {
        let (sender, _rx) = mpsc::sync_channel(1);
        let state = Arc::new(State::default());
        let archive = Archive { sender, state: state.clone() };
        let mut view = View::default();
        view.configure_logs(Arc::new(Config { log_persist: false, ..Default::default() }));
        view.attach_archive(archive.clone());
        view.log("普通警告");
        let failure = || Err::<(), _>(anyhow::anyhow!("存储异常"));
        let _ = state.record(Operation::Cleanup, failure(), 0);
        assert!(view.logs.take_warning().unwrap().contains("清理失败"));
        let _ = state.record(Operation::Write, failure(), 3);
        let warning = view.logs.take_warning().unwrap();
        assert!(warning.contains("写入失败") && warning.contains("3 条日志未保存"));
        let _ = state.record(Operation::Write, failure(), 2);
        assert!(view.logs.take_warning().unwrap().ends_with("普通警告"));
        assert!(view.logs.take_warning().is_none());
        let _ = state.record(Operation::Write, Ok(()), 0);
        assert!(view.logs.take_warning().unwrap().contains("写入已恢复"));
        let status = archive.status().unwrap();
        assert!(status.contains("清理失败") && !status.contains("写入失败"));
        let _ = state.record(Operation::Cleanup, Ok(()), 0);
        assert!(view.logs.take_warning().unwrap().contains("清理已恢复"));
        assert!(view.logs.take_warning().is_none());
        assert_eq!(archive.status().as_deref(), Some("本次已有 5 条日志未保存"));
        let _ = state.record(Operation::Write, failure(), 1);
        assert!(view.logs.take_warning().unwrap().contains("6 条日志未保存"));
    }

    #[test]
    fn overload_does_not_block_producers_or_leak_the_byte_budget() {
        // 保持接收端存活且不取消息，依次触发命令队列满和字节超限，最终只应占用首行的额度。
        let (sender, rx) = mpsc::sync_channel(1);
        let a = Archive {
            sender,
            state: Arc::new(State::default()),
        };
        a.append(Row {
            line: "ok".into(),
            ..Default::default()
        });
        a.append(Row {
            line: "full".into(),
            ..Default::default()
        });
        a.append(Row {
            line: "x".repeat(QUEUE_BYTES),
            ..Default::default()
        });
        assert_eq!(a.state.health.lock().unwrap().dropped, 2);
        assert_eq!(a.state.bytes.load(Ordering::Relaxed), 2);
        assert!(a.take_warning().unwrap().contains("队列已满"));
        let _ = rx.try_recv().unwrap();
        a.append(Row::default());
        assert!(a.take_warning().unwrap().contains("入队已恢复"));
        assert_eq!(a.status().as_deref(), Some("本次已有 2 条日志未保存"));
        a.append(Row::default());
        assert!(a.take_warning().unwrap().contains("3 条日志未保存"));
    }
}
