//! 收件箱的本地投影：仅允许固定事件类型和首次收集时刻，绝不序列化 Notice 或跳转目标。
//! 所有文件操作在同一后台线程顺序执行。换号立即丢弃旧视图，但不取消先前已提交的写入。
use super::Category;
use crate::{backup_bundle, notification::Kind, store};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
};

pub(super) const LIMIT: usize = 100;
const MAX_BYTES: usize = 32 * 1024;
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const IO_ERROR: &str = "通知历史读写失败，原文件已保留。请检查数据目录后重读。";
const QUEUE_ERROR: &str = "通知历史后台任务不可用或队列已满，部分通知未保存。请重读后再试。";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Event {
    Win,
    LoginExpired,
    Stopped,
    Failed,
    Verification,
    Discovery,
    RedDiscovery,
    Joined,
    Live,
}

impl From<Kind> for Event {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Win(_) => Self::Win,
            Kind::LoginExpired => Self::LoginExpired,
            Kind::Stopped(_) => Self::Stopped,
            Kind::Failed(_) => Self::Failed,
            Kind::Verification(_) => Self::Verification,
            Kind::Discovery(_) => Self::Discovery,
            Kind::RedDiscovery(_) => Self::RedDiscovery,
            Kind::Joined(_) => Self::Joined,
            Kind::Live { .. } => Self::Live,
        }
    }
}

impl Event {
    pub(super) fn category(self) -> Category {
        match self {
            Self::Win => Category::Win,
            Self::LoginExpired | Self::Stopped | Self::Failed | Self::Verification => {
                Category::Attention
            }
            Self::Discovery | Self::RedDiscovery | Self::Joined => Category::Lottery,
            Self::Live => Category::Live,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Win => "中奖提醒",
            Self::LoginExpired => "登录失效",
            Self::Stopped => "监控停止",
            Self::Failed => "参与失败",
            Self::Verification => "需要验证",
            Self::Discovery => "发现天选",
            Self::RedDiscovery => "发现红包",
            Self::Joined => "参与成功",
            Self::Live => "开播提醒",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    // 仅用于同一文件内区分同一秒、同一类别的不同通知，与活动键和日志 ID 无关。
    pub(super) serial: u64,
    pub(super) event: Event,
    pub(super) at: String,
    pub(super) read: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    version: u8,
    serial: u64,
    pub(super) enabled: bool,
    pub(super) entries: VecDeque<Entry>,
}

impl Snapshot {
    fn load(path: &Path) -> anyhow::Result<Self> {
        let Some(bytes) = store::read_limited(path, MAX_BYTES)? else {
            return Ok(Self {
                version: 1,
                serial: 0,
                enabled: false,
                entries: VecDeque::new(),
            });
        };
        let value: Self = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            value.version == 1 && value.entries.len() <= LIMIT,
            "通知历史格式无效"
        );
        let mut last = value.serial;
        for entry in &value.entries {
            anyhow::ensure!(entry.serial > 0 && entry.serial <= last, "通知序号无效");
            last = entry.serial - 1;
            let time = jiff::civil::DateTime::strptime(TIME_FORMAT, &entry.at)?;
            anyhow::ensure!(
                time.strftime(TIME_FORMAT).to_string() == entry.at,
                "通知历史时间无效"
            );
        }
        Ok(value)
    }

    fn apply(&mut self, op: Operation) -> anyhow::Result<bool> {
        match op {
            Operation::Load => return Ok(false),
            Operation::Enable(enabled) => {
                if self.enabled == enabled {
                    return Ok(false);
                }
                self.enabled = enabled;
            }
            Operation::Append(event, at) => {
                if !self.enabled {
                    return Ok(false);
                }
                self.serial = self
                    .serial
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("通知序号超限"))?;
                self.entries.push_front(Entry {
                    serial: self.serial,
                    event,
                    at,
                    read: false,
                });
                self.entries.truncate(LIMIT);
            }
            Operation::Read(serial, read) => {
                let Some(entry) = self.entries.iter_mut().find(|e| e.serial == serial) else {
                    return Ok(false);
                };
                if entry.read == read {
                    return Ok(false);
                }
                entry.read = read;
            }
            Operation::ReadAll(through) => {
                let mut changed = false;
                for entry in self.entries.iter_mut().filter(|e| e.serial <= through) {
                    changed |= !entry.read;
                    entry.read = true;
                }
                return Ok(changed);
            }
            Operation::Clear(category, through) => {
                // 确认后或上一轮刷新后到达的通知必须保留；不能以秒级时间戳作为唯一键。
                let before = self.entries.len();
                self.entries
                    .retain(|e| e.serial > through || !category.includes(e.event));
                return Ok(self.entries.len() != before);
            }
        }
        Ok(true)
    }
}

enum Operation {
    Load,
    Enable(bool),
    Append(Event, String),
    Read(u64, bool),
    ReadAll(u64),
    Clear(Category, u64),
}

// 账号作用域只用于定位文件，不把 UID 写入文件内容或名称。摘要不是加密或登录校验。
fn path_for(root: &Path, uid: u64) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(uid != 0, "缺少账号标识");
    let id = backup_bundle::hash(format!("notice-history/v1/{uid}").as_bytes())?;
    Ok(root.join(format!("{id}.json")))
}

fn process(root: &Path, uid: u64, op: Operation) -> anyhow::Result<Snapshot> {
    let path = path_for(root, uid)?;
    let mut value = Snapshot::load(&path)?;
    if value.apply(op)? {
        let bytes = serde_json::to_vec(&value)?;
        anyhow::ensure!(bytes.len() <= MAX_BYTES, "通知历史超限");
        std::fs::create_dir_all(root)?;
        store::atomic_write(&path, &bytes)?;
    }
    Ok(value)
}

type Reply = (u64, Result<Snapshot, &'static str>);

struct Worker {
    sender: Sender<(u64, u64, Operation)>,
    replies: Receiver<Reply>,
}

impl Worker {
    fn start(root: PathBuf) -> std::io::Result<Self> {
        let (sender, requests) = mpsc::channel();
        let (finish, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("notice-history".into())
            .spawn(move || {
                for (generation, uid, op) in requests {
                    // 原始 IO、JSON 错误可能包含本地目录或损坏文件的内容，不回传给界面和日志。
                    let result = process(&root, uid, op).map_err(|_| IO_ERROR);
                    if finish.send((generation, result)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { sender, replies })
    }
}

#[derive(Default)]
pub(super) struct History {
    root: Option<PathBuf>,
    worker: Option<Worker>,
    // 同时限制排队的请求和未消费的回复。切号不归零，退出前仍等待旧账号写入完成。
    pending: usize,
    // 仅等待上一次用户操作，不让持续抵达的后台通知使按钮始终禁用。
    lock_until: usize,
    uid: Option<u64>,
    pub(super) generation: u64,
    pub(super) snapshot: Option<Snapshot>,
    pub(super) error: Option<&'static str>,
    pub(super) category: Category,
    pub(super) pending_clear: Option<(u64, usize)>,
}

impl History {
    pub(super) fn new(preview: bool) -> Self {
        Self {
            root: (!preview).then(|| store::dir().join("notice-history")),
            ..Self::default()
        }
    }

    pub(super) fn uid(&self) -> Option<u64> {
        self.uid
    }

    pub(super) fn available(&self) -> bool {
        self.root.is_some()
    }

    pub(super) fn select(&mut self, uid: Option<u64>) {
        self.generation = self.generation.wrapping_add(1);
        self.uid = uid.filter(|&id| id > 0 && self.root.is_some());
        self.snapshot = None;
        self.category = Category::All;
        self.pending_clear = None;
        self.lock_until = 0;
        self.error = None;
        if self.uid.is_some() {
            self.send(Operation::Load);
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.pending > 0
    }

    pub(super) fn locked(&self) -> bool {
        self.lock_until > 0
    }

    fn send(&mut self, op: Operation) {
        let (Some(root), Some(uid)) = (&self.root, self.uid) else {
            return;
        };
        if self.worker.is_none() {
            self.worker = Worker::start(root.clone()).ok();
        }
        let command = !matches!(&op, Operation::Append(..));
        if self.pending < LIMIT
            && self
                .worker
                .as_ref()
                .is_some_and(|w| w.sender.send((self.generation, uid, op)).is_ok())
        {
            self.pending += 1;
            if command {
                self.lock_until = self.pending;
            }
        } else {
            self.error = Some(QUEUE_ERROR);
        }
    }

    pub(super) fn capture(&mut self, kind: Kind, at: &str) {
        let Some(uid) = self.uid else {
            return;
        };
        // 开启操作或初次读取在先时也可入队；后台按前一操作真正提交的开关状态决定是否收录。
        if self.error.is_some()
            || (!self.locked() && !self.snapshot.as_ref().is_some_and(|v| v.enabled))
        {
            return;
        }
        if let Kind::Win(key)
        | Kind::Failed(key)
        | Kind::Joined(key)
        | Kind::Verification(key)
        | Kind::Discovery(key)
        | Kind::RedDiscovery(key) = kind
        {
            if key.uid != uid {
                return;
            }
        }
        self.send(Operation::Append(kind.into(), at.to_owned()));
    }

    pub(super) fn toggle(&mut self) {
        if self.locked() || self.error.is_some() {
            return;
        }
        if let Some(value) = &self.snapshot {
            self.pending_clear = None;
            self.send(Operation::Enable(!value.enabled));
        }
    }

    pub(super) fn clear(&mut self, confirming: bool) {
        if self.locked() || self.error.is_some() || self.pending_clear.is_some() != confirming {
            return;
        }
        if let Some(value) = &self.snapshot {
            if let Some((through, _)) = self.pending_clear.take() {
                self.send(Operation::Clear(self.category, through));
            } else {
                let count = value
                    .entries
                    .iter()
                    .filter(|e| self.category.includes(e.event))
                    .count();
                if count > 0 {
                    self.pending_clear = Some((value.serial, count));
                }
            }
        }
    }

    pub(super) fn mark_read(&mut self, item: Option<(u64, bool)>) {
        if self.locked() || self.error.is_some() {
            return;
        }
        if let Some(snapshot) = &self.snapshot {
            self.pending_clear = None;
            self.send(match item {
                Some((serial, read)) => Operation::Read(serial, read),
                None => Operation::ReadAll(snapshot.serial),
            });
        }
    }

    fn receive(&mut self, (generation, result): Reply) -> bool {
        self.pending -= 1;
        self.lock_until = self.lock_until.saturating_sub(1);
        if self.generation != generation {
            return false;
        }
        match result {
            Ok(snapshot) => self.snapshot = Some(snapshot),
            Err(message) => self.error = Some(message),
        }
        true
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some(worker) = &self.worker {
            match worker.replies.try_recv() {
                Ok(reply) => changed |= self.receive(reply),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.pending = 0;
                    self.lock_until = 0;
                    self.error = Some(QUEUE_ERROR);
                    return true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::{path_for, process, Category, Entry, Event, Operation, Snapshot, LIMIT, MAX_BYTES};
    use std::{
        collections::VecDeque,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "notice-history-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn history_persists_only_allowlisted_fields_and_read_state() {
        let root = temp_root();
        let uid = 17;
        let mut snapshot = process(&root, uid, Operation::Load).unwrap();
        snapshot = process(&root, uid, Operation::Enable(true)).unwrap();
        for i in 0..(LIMIT + 3) {
            snapshot = process(
                &root,
                uid,
                Operation::Append(Event::Discovery, format!("2026-12-26 11:{:02}:00", i % 60)),
            )
            .unwrap();
        }
        assert_eq!(snapshot.entries.len(), LIMIT);
        let serial = snapshot.entries.front().unwrap().serial;
        snapshot = process(&root, uid, Operation::Read(serial, true)).unwrap();
        assert!(snapshot.entries.front().unwrap().read);
        let bytes = std::fs::read(path_for(&root, uid).unwrap()).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\"read\":true"));
        assert!(!text.contains("DedeUserID") && !text.contains("title") && !text.contains("body"));
        assert_ne!(
            path_for(&root, uid).unwrap(),
            path_for(&root, uid + 1).unwrap()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabling_stops_collection_and_clear_keeps_newer_entries() {
        let root = temp_root();
        let uid = 8;
        process(&root, uid, Operation::Enable(true)).unwrap();
        let old = process(
            &root,
            uid,
            Operation::Append(Event::Win, "2026-12-26 11:00:00".into()),
        )
        .unwrap();
        let through = old.serial;
        let newest = process(
            &root,
            uid,
            Operation::Append(Event::Live, "2026-12-26 11:00:01".into()),
        )
        .unwrap();
        let cleared = process(&root, uid, Operation::Clear(Category::All, through)).unwrap();
        assert_eq!(
            cleared.entries.iter().map(|e| e.serial).collect::<Vec<_>>(),
            vec![newest.serial]
        );
        let disabled = process(&root, uid, Operation::Enable(false)).unwrap();
        let unchanged = process(
            &root,
            uid,
            Operation::Append(Event::Win, "2026-12-26 11:00:02".into()),
        )
        .unwrap();
        assert_eq!(disabled.entries, unchanged.entries);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_and_oversized_snapshots_are_rejected() {
        let root = temp_root();
        std::fs::create_dir_all(&root).unwrap();
        let path = path_for(&root, 29).unwrap();
        std::fs::write(&path, br#"{"version":1,"serial":1,"enabled":true,"entries":[{"serial":1,"event":"win","at":"not a timestamp","read":false}]}"#).unwrap();
        assert!(Snapshot::load(&path).is_err());
        std::fs::write(&path, vec![b' '; MAX_BYTES + 1]).unwrap();
        assert!(Snapshot::load(&path).is_err());
        let invalid = Snapshot {
            version: 1,
            serial: 0,
            enabled: true,
            entries: VecDeque::from([Entry {
                serial: 1,
                event: Event::Win,
                at: "not a timestamp".into(),
                read: false,
            }]),
        };
        let bytes = serde_json::to_vec(&invalid).unwrap();
        let decoded: Snapshot = serde_json::from_slice(&bytes).unwrap();
        assert!(decoded.entries.len() <= LIMIT);
        std::fs::remove_dir_all(root).unwrap();
    }
}
