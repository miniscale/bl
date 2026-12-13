//! 独立于日志筛选的分类通知队列，由界面线程读取并交给 Windows 托盘发送。
//!
//! 队列有容量和有效期限制，中奖与异常通知先于普通发现通知；实际显示由系统决定。
use crate::{ledger::Record, model::{Config, View}};
use std::time::{Duration, Instant};

const QUEUE_LIMIT: usize = 32;
const MAX_AGE: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordId {
    uid: u64,
    room: u64,
    red: bool,
    id: u64,
}
impl RecordId {
    pub fn new(row: &Record) -> Self {
        Self { uid: row.uid, room: row.room, red: row.kind == "red", id: row.id }
    }
    pub fn find(self, rows: &[Record]) -> Option<&Record> {
        let kind = if self.red { "red" } else { "anchor" };
        rows.iter().find(|row| row.uid == self.uid && row.room == self.room && row.kind == kind && row.id == self.id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target { Room(u64), Record(RecordId), Logs, Settings }

pub fn room_url(room: u64) -> anyhow::Result<String> {
    anyhow::ensure!(room > 0, "无效房间号");
    Ok(format!("https://live.bilibili.com/{room}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Win(RecordId), Discovery(u64), RedDiscovery(u64), Stopped,
    Live { source: u64, room: u64 }, Joined(RecordId), Failed(RecordId),
}
impl Kind {
    fn ordinary(self)->bool { !matches!(self,Self::Win(_)|Self::Stopped) }
    pub fn target(self) -> Target {
        match self {
            Self::Live { room, .. } | Self::Discovery(room) | Self::RedDiscovery(room) => Target::Room(room),
            Self::Win(key) | Self::Joined(key) | Self::Failed(key) => Target::Record(key),
            Self::Stopped => Target::Logs,
        }
    }
    fn enabled(self, config: &Config) -> bool {
        config.notifications_enabled && match self {
            Self::Win(_) => config.notify_win,
            Self::Discovery(_) => config.notify_discovery && config.discovery_kind != "red",
            Self::RedDiscovery(_) => config.notify_discovery && config.discovery_kind != "anchor",
            Self::Stopped => config.notify_stopped,
            Self::Live { source, .. } => config.notify_live && config.live_notice_rooms.contains(&source),
            Self::Joined(_) => config.notify_joined,
            Self::Failed(_) => config.notify_failed,
        }
    }
}

/// 单次运行中的待发提醒，用单调时钟计算有效期，不受系统校时影响。
pub struct Notice {
    pub kind: Kind,
    pub title: String,
    pub body: String,
    created: Instant,
}
impl Notice {
    pub fn allowed(&self, config: &Config, background: bool) -> bool {
        // 发送前按最新设置复核；前台被抑制的通知会被消费，不留到后台补发。
        self.kind.enabled(config)
            && (!config.notification_background_only || background)
            && self.created.elapsed() < MAX_AGE
    }
}

/// 先清理过期项；容量不足时优先淘汰发现通知，防止普通活动挤掉中奖提醒。
pub fn enqueue(view: &mut View, config: &Config, kind: Kind, title: impl AsRef<str>, body: impl AsRef<str>) {
    if !kind.enabled(config) { return; }
    view.notifications.retain(|n| n.created.elapsed() < MAX_AGE);
    if view.notifications.len() >= QUEUE_LIMIT {
        if let Some(index) = view.notifications.iter().position(|n| n.kind.ordinary()) {
            view.notifications.remove(index);
        } else if kind.ordinary() {
            return;
        } else {
            view.notifications.pop_front();
        }
    }
    let notice = Notice {
        kind,
        title: title.as_ref().chars().take(120).collect(),
        body: body.as_ref().chars().take(500).collect(),
        created: Instant::now(),
    };
    if kind.ordinary() {
        view.notifications.push_back(notice);
    } else {
        let index = view.notifications.iter().position(|n| n.kind.ordinary()).unwrap_or(view.notifications.len());
        view.notifications.insert(index, notice);
    }
}

/// 填充 Windows 的 UTF-16 固定字段，保留结尾零，不从代理对中间截断字符。
/// 内嵌零被过滤，避免消息被 Windows 提前截断。
pub fn copy_text(target: &mut [u16], text: &str) {
    target.fill(0);
    let mut offset = 0;
    for ch in text.chars().filter(|ch| *ch != '\0') {
        let mut units = [0; 2];
        let encoded = ch.encode_utf16(&mut units);
        if offset + encoded.len() >= target.len() { break; }
        target[offset..offset + encoded.len()].copy_from_slice(encoded);
        offset += encoded.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const WIN: Kind = Kind::Win(RecordId { uid: 1, room: 2, red: true, id: 3 });
    #[test]
    fn result_click_uses_latest_record_with_all_four_identifiers() {
        let mut row = Record { uid: 1, room: 2, kind: "red".into(), id: 3,
            title: "抽奖".into(), status: "joined".into(), detail: String::new(),
            end: 100, updated: 1, info: Default::default() };
        let key = RecordId::new(&row);
        for kind in [Kind::Joined(key), Kind::Failed(key), WIN] {
            assert_eq!(kind.target(), Target::Record(key));
        }
        let mut rows = vec![Record { uid: 2, ..row.clone() }, Record { room: 3, ..row.clone() },
            Record { kind: "anchor".into(), ..row.clone() }, Record { id: 4, ..row.clone() }];
        assert!(key.find(&rows).is_none());
        row.status = "win".into();
        rows.push(row);
        assert_eq!(key.find(&rows).unwrap().status, "win");
    }
    #[test]
    fn alerts_respect_each_room_and_lottery_kind() {
        let cfg = Config { notify_discovery: true, discovery_kind: "red".into(), live_notice_rooms: vec![12], ..Default::default() };
        assert!(!Kind::Discovery(2).enabled(&cfg) && Kind::RedDiscovery(2).enabled(&cfg));
        let live = Kind::Live { source: 12, room: 98765 };
        assert!(live.enabled(&cfg) && !Kind::Live { source: 13, room: 98765 }.enabled(&cfg));
        assert_eq!(live.target(), Target::Room(98765));
        assert!(!live.enabled(&Config {notify_live:false, ..cfg}));
        assert_eq!(Kind::Stopped.target(), Target::Logs);
        assert_eq!(Kind::Discovery(20).target(), Target::Room(20));
        assert_eq!(Kind::RedDiscovery(21).target(), Target::Room(21));
    }
    #[test]
    fn switches_are_independent_of_logs_and_rechecked_before_dispatch() {
        let mut cfg = Config { log_discovery: false, notify_discovery: true, ..Default::default() };
        let mut view = View::default();
        enqueue(&mut view, &cfg, Kind::Discovery(2), "发现", "活动");
        assert_eq!(view.notifications.len(), 1);
        assert!(view.notifications[0].allowed(&cfg, false));
        cfg.notification_background_only = true;
        assert!(!view.notifications[0].allowed(&cfg, false));
        assert!(view.notifications[0].allowed(&cfg, true));
        cfg.notify_discovery = false;
        assert!(!view.notifications[0].allowed(&cfg, true));
        cfg.notifications_enabled = false;
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        assert_eq!(view.notifications.len(), 1);
    }
    #[test]
    fn priority_queue_is_bounded_and_discovery_cannot_displace_wins() {
        let cfg = Config { notify_discovery: true, ..Default::default() };
        let mut view = View::default();
        for i in 1..=40 { enqueue(&mut view, &cfg, Kind::Discovery(i), "发现", "活动"); }
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        assert_eq!(view.notifications[0].kind, WIN);
        assert_eq!(view.notifications[1].kind.target(), Target::Room(10));
        view.notifications.clear();
        for i in 0..QUEUE_LIMIT { enqueue(&mut view, &cfg, WIN, format!("中奖{i}"), "证据"); }
        enqueue(&mut view, &cfg, Kind::Discovery(2), "发现", "活动");
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        assert!(view.notifications.iter().all(|n| n.kind == WIN));
        view.notifications[0].created = Instant::now() - Duration::from_secs(301);
        assert!(!view.notifications[0].allowed(&cfg, true));
    }
    #[test]
    fn unicode_fields_remain_valid_and_terminated() {
        let mut target = [0; 5];
        copy_text(&mut target, "中😀😀");
        assert_eq!(String::from_utf16(&target[..3]).unwrap(), "中😀");
        assert_eq!(&target[3..], &[0, 0]);
        copy_text(&mut target, "a\0b");
        assert_eq!(&target, &[97, 98, 0, 0, 0]);
        copy_text(&mut [], "anything");
        copy_text(&mut [0], "anything");
    }
}
