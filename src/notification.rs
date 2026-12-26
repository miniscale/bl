//! 独立于日志筛选的分类通知队列，由界面线程选择系统通知或应用内提示。
//!
//! 中奖、监控停止、参与异常和登录过期排在普通提醒前面。出队时选取首条当前能显示的提醒。
pub use crate::ledger::RecordId;
use crate::model::{Config, View};
use std::time::{Duration, Instant};

const QUEUE_LIMIT: usize = 32;
const MAX_AGE: Duration = Duration::from_secs(300);

/// 用户可见的勋章后台任务快照。单位由 kind 决定，不替代勋章 Stats 的主播统计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskKind {
    Like,
    Danmaku,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskPhase {
    Preparing,
    Running,
    Paused,
    Completed,
    Stopped,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskProgress {
    pub(crate) batch_id: u64,
    pub(crate) kind: TaskKind,
    pub(crate) phase: TaskPhase,
    /// Like 为已处理主播数；Danmaku 为已进入 POST 的尝试条数（包括拒绝和结果未知）。
    pub(crate) done: u64,
    /// Like 为队列主播数；Danmaku 为可确定的计划条数，详情不全时为 None。
    pub(crate) total: Option<u64>,
    /// 尚未得到整批计划时，记录已知计划条数和仍缺详情的主播数。
    pub(crate) partial_plan: Option<(u64, usize)>,
    pub(crate) title: String,
    pub(crate) status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskNotification {
    Update(TaskProgress),
    Clear,
}

/// 记录类通知只保存活动键，点击时再查找当前记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Room(u64),
    Record(RecordId),
    Log(u64),
    Settings,
    Account,
    Medals,
}

// 统一生成官方直播间地址，拒绝零房间号，供外部打开入口复用。
pub fn room_url(room: u64) -> anyhow::Result<String> {
    anyhow::ensure!(room > 0, "无效房间号");
    Ok(format!("https://live.bilibili.com/{room}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Win(RecordId),
    Discovery(RecordId),
    RedDiscovery(RecordId),
    Stopped(u64),
    LoginExpired,
    Live { source: u64, room: u64, anchor: u64 },
    Joined(RecordId),
    Failed(RecordId),
    Verification(RecordId),
}
impl Kind {
    // 四类重要提醒共享同一优先级；登录过期始终启用并定位账号页。
    fn ordinary(self) -> bool {
        !matches!(
            self,
            Self::Win(_)
                | Self::Stopped(_)
                | Self::Failed(_)
                | Self::Verification(_)
                | Self::LoginExpired
        )
    }
    pub fn target(self) -> Target {
        match self {
            Self::Live { room, .. } => Target::Room(room),
            Self::Verification(key) => Target::Room(key.room),
            Self::Discovery(key)
            | Self::RedDiscovery(key)
            | Self::Win(key)
            | Self::Joined(key)
            | Self::Failed(key) => Target::Record(key),
            Self::Stopped(id) => Target::Log(id),
            Self::LoginExpired => Target::Account,
        }
    }
    fn enabled(self, config: &Config) -> bool {
        match self {
            Self::Win(_) => config.notify_win,
            Self::Discovery(_) => config.notify_discovery && config.discovery_kind != "red",
            Self::RedDiscovery(_) => config.notify_discovery && config.discovery_kind != "anchor",
            Self::Stopped(_) => config.notify_stopped,
            Self::Verification(_) => true,
            Self::LoginExpired => true,
            Self::Live { source, .. } => {
                config.notify_live && config.live_notice_rooms.contains(&source)
            }
            Self::Joined(_) => config.notify_joined,
            Self::Failed(_) => config.notify_failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    System,
    InApp,
}

/// 单次运行中的待发提醒，用单调时钟计算有效期，不受系统校时影响。
#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: Kind,
    pub title: String,
    pub body: String,
    /// 来源已校验的可选图片地址；在队列内携带，避免通知派发早于账本视图刷新时丢图。
    pub image_url: Option<String>,
    created: Instant,
    in_app_only: bool,
    red_alert_end: Option<u64>,
    account_generation: u64,
}
impl Notice {
    pub(crate) fn created_at(&self) -> Instant {
        self.created
    }

    /// 出队后仍可能等图片或托盘回退；无 UID 的开播、停止等提醒也要随换号失效。
    pub(crate) fn is_current_for(&self, view: &View) -> bool {
        self.account_generation == view.account_generation
    }

    pub(crate) fn is_red_alert(&self) -> bool {
        self.red_alert_end.is_some()
    }

    /// 可选资源：开播资料/头像与中奖图片。资源并发预算不足时带图提醒暂缓出队，
    /// 其余提醒照常派发；资源请求失败或超时也不阻塞任何其他通知。
    pub(crate) fn needs_optional_resource(&self) -> bool {
        matches!(self.kind, Kind::Live { .. })
            || (matches!(self.kind, Kind::RedDiscovery(_)) && !self.is_red_alert())
            || matches!(self.kind, Kind::Win(key) if key.red)
    }

    /// 分类开关和有效期决定是否保留提醒。系统通知总开关只影响显示渠道。
    pub fn eligible(&self, config: &Config) -> bool {
        self.created.elapsed() < MAX_AGE
            && self.red_alert_end.map_or_else(
                || self.kind.enabled(config),
                |end| end > crate::model::now(),
            )
    }

    // 入队时已限定为应用内的提醒不会因后来打开总开关而改发系统通知。
    // 其余提醒按派发时的总开关、后台限制和窗口状态选择渠道。
    pub fn channel(&self, config: &Config, background: bool) -> Channel {
        if !self.in_app_only
            && config.notifications_enabled
            && (!config.notification_background_only || background)
        {
            Channel::System
        } else {
            Channel::InApp
        }
    }

    /// 系统已拒绝或页面暂时不可用时，保留原时间和点击目标，不再尝试系统通知。
    pub fn defer_in_app(mut self, view: &mut View) {
        if !self.is_current_for(view) || expired(self.created) {
            return;
        }
        self.in_app_only = true;
        queue(view, self);
    }
}

/// 本地红包发现/临期提醒复用现有队列与派发渠道，不改变自动参与或全局发现开关。
pub(crate) fn enqueue_red_alert(
    view: &mut View,
    config: &Config,
    key: RecordId,
    end: u64,
    title: &str,
    body: &str,
) {
    let kind = Kind::RedDiscovery(key);
    // 临期到达时替换尚未派发的发现提醒，避免一次看到两份矛盾倒计时。
    view.notifications.retain(|n| n.kind != kind);
    let account_generation = view.account_generation;
    queue(
        view,
        Notice {
            kind,
            title: title.chars().take(120).collect(),
            body: body.chars().take(500).collect(),
            image_url: None,
            created: Instant::now(),
            in_app_only: !config.notifications_enabled,
            red_alert_end: Some(end),
            account_generation,
        },
    );
}

/// 提醒创建时间是否已超过有效期。托盘气泡出队前复用同一标准，不再把过期的
/// 旧提醒当作新通知弹出。
pub fn expired(created: Instant) -> bool {
    created.elapsed() >= MAX_AGE
}

/// 暂时无法显示的应用内提醒留在队列中，不阻塞其他可发送的系统通知。
pub fn take_ready(
    view: &mut View,
    config: &Config,
    background: bool,
    system_available: bool,
    in_app_ready: bool,
    resource_available: bool,
) -> Option<Notice> {
    let account_generation = view.account_generation;
    view.notifications
        .retain(|notice| notice.account_generation == account_generation);
    let index = view.notifications.iter().position(|notice| {
        (in_app_ready
            || (system_available && notice.channel(config, background) == Channel::System))
            && (resource_available || !notice.needs_optional_resource())
    })?;
    view.notifications.remove(index)
}

pub fn live_title(name: &str) -> String {
    let name = crate::model::host_name(name);
    // 兼容托盘标题最多 63 个 UTF-16 单元，给开播后缀留出空间。
    let mut short = [0; 60];
    copy_text(&mut short, name);
    let end = short
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(short.len());
    format!("{} 开播了", String::from_utf16_lossy(&short[..end]))
}

/// 用用户配置的房间号判断是否订阅，用解析后的真实房间号查主播名并生成点击目标。
pub fn enqueue_live(
    view: &mut View,
    config: &Config,
    source: u64,
    room: u64,
    anchor: u64,
    name: &str,
    title: &str,
) {
    let headline = live_title(if name.trim().is_empty() {
        view.room_host(room)
    } else {
        name
    });
    enqueue(
        view,
        config,
        Kind::Live {
            source,
            room,
            anchor,
        },
        headline,
        title.trim(),
    );
}

/// 通过开关检查后先清理过期项。满队列优先淘汰最早的普通提醒。
/// 如果全是优先提醒，直接丢弃新来的普通提醒，新的优先提醒则替换最早的一条。
pub fn enqueue(
    view: &mut View,
    config: &Config,
    kind: Kind,
    title: impl AsRef<str>,
    body: impl AsRef<str>,
) {
    enqueue_with_image(view, config, kind, title, body, None);
}

pub fn enqueue_with_image(
    view: &mut View,
    config: &Config,
    kind: Kind,
    title: impl AsRef<str>,
    body: impl AsRef<str>,
    image_url: Option<String>,
) {
    if !kind.enabled(config) {
        return;
    }
    queue(
        view,
        Notice {
            kind,
            title: title.as_ref().chars().take(120).collect(),
            body: body.as_ref().chars().take(500).collect(),
            image_url,
            created: Instant::now(),
            in_app_only: !config.notifications_enabled,
            red_alert_end: None,
            account_generation: view.account_generation,
        },
    );
}

// 队列容量固定为三十二条；重新排入应用内回退时仍保留原始创建时间。
fn queue(view: &mut View, notice: Notice) {
    let kind = notice.kind;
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
    if kind.ordinary() {
        view.notifications.push_back(notice);
    } else {
        // 插到普通提醒之前，同一优先级内按本次入队的顺序排列。
        let index = view
            .notifications
            .iter()
            .position(|n| n.kind.ordinary())
            .unwrap_or(view.notifications.len());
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
        if offset + encoded.len() >= target.len() {
            break;
        }
        target[offset..offset + encoded.len()].copy_from_slice(encoded);
        offset += encoded.len();
    }
}

// 测试辅助：构造带指定年龄的提醒，供托盘过期与回退测试复用，不创建系统通知。
#[cfg(test)]
pub(crate) fn test_notice(kind: Kind, title: &str, age: Duration) -> Notice {
    Notice {
        kind,
        title: title.chars().take(120).collect(),
        body: String::new(),
        image_url: None,
        created: Instant::now() - age,
        in_app_only: false,
        red_alert_end: None,
        account_generation: 0,
    }
}

#[cfg(test)]
mod tests {
    // 只操作内存队列、记录键和 UTF-16 缓冲区，不创建系统通知或打开直播间。
    use super::*;
    use crate::ledger::Record;
    const WIN: Kind = Kind::Win(RecordId {
        uid: 1,
        room: 2,
        red: true,
        id: 3,
    });
    #[test]
    fn live_notice_shows_only_stream_title_and_routes_to_canonical_room() {
        let cfg = Config {
            live_notice_rooms: vec![12],
            ..Default::default()
        };
        let mut view = View::default();
        enqueue_live(&mut view, &cfg, 12, 22966160, 7, " 李豆沙_Channel ", "chu");
        let notice = &view.notifications[0];
        assert_eq!(notice.title, "李豆沙_Channel 开播了");
        assert_eq!(notice.body, "chu");
        assert_eq!(notice.kind.target(), Target::Room(22966160));
        enqueue_live(&mut view, &cfg, 12, 22, 8, "", " ");
        assert_eq!(view.notifications[1].title, "未知主播 开播了");
        assert!(view.notifications[1].body.is_empty());
        view.rooms.push(crate::model::RoomSnapshot {
            source: 12,
            id: 22,
            name: "星河".into(),
            ..Default::default()
        });
        enqueue_live(&mut view, &cfg, 12, 22, 8, " ", "直播标题");
        assert_eq!(view.notifications[2].title, "星河 开播了");
        let long = live_title(&"😀".repeat(70));
        assert!(long.ends_with(" 开播了") && long.encode_utf16().count() <= 63);
    }

    #[test]
    fn verification_notice_always_routes_to_its_official_room() {
        let key = RecordId {
            uid: 1,
            room: 22966160,
            red: false,
            id: 3,
        };
        let config = Config {
            notify_failed: false,
            ..Default::default()
        };
        assert!(Kind::Verification(key).enabled(&config));
        assert_eq!(Kind::Verification(key).target(), Target::Room(22966160));
    }
    #[test]
    fn result_click_uses_latest_record_with_all_four_identifiers() {
        let mut row = Record {
            uid: 1,
            room: 2,
            kind: "red".into(),
            id: 3,
            title: "抽奖".into(),
            status: "joined".into(),
            detail: String::new(),
            end: 100,
            updated: 1,
            info: Default::default(),
        };
        let key = RecordId::new(&row);
        for kind in [Kind::Joined(key), Kind::Failed(key), WIN] {
            assert_eq!(kind.target(), Target::Record(key));
        }
        let mut rows = vec![
            Record {
                uid: 2,
                ..row.clone()
            },
            Record {
                room: 3,
                ..row.clone()
            },
            Record {
                kind: "anchor".into(),
                ..row.clone()
            },
            Record {
                id: 4,
                ..row.clone()
            },
        ];
        assert!(key.find(&rows).is_none());
        row.status = "win".into();
        rows.push(row);
        assert_eq!(key.find(&rows).unwrap().status, "win");
    }
    #[test]
    fn alerts_respect_each_room_and_lottery_kind() {
        let cfg = Config {
            notify_discovery: true,
            discovery_kind: "red".into(),
            live_notice_rooms: vec![12],
            ..Default::default()
        };
        let anchor_only = Config {
            discovery_kind: "anchor".into(),
            ..cfg.clone()
        };
        let anchor = RecordId {
            uid: 1,
            room: 2,
            red: false,
            id: 20,
        };
        let red = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 21,
        };
        assert!(!Kind::Discovery(anchor).enabled(&cfg) && Kind::RedDiscovery(red).enabled(&cfg));
        let live = Kind::Live {
            source: 12,
            room: 98765,
            anchor: 7,
        };
        assert!(
            live.enabled(&cfg)
                && !Kind::Live {
                    source: 13,
                    room: 98765,
                    anchor: 7
                }
                .enabled(&cfg)
        );
        assert_eq!(live.target(), Target::Room(98765));
        assert!(!live.enabled(&Config {
            notify_live: false,
            ..cfg
        }));
        assert_eq!(Kind::Stopped(42).target(), Target::Log(42));
        assert_eq!(Kind::Discovery(anchor).target(), Target::Record(anchor));
        assert_eq!(Kind::RedDiscovery(red).target(), Target::Record(red));
        assert!(
            Kind::Discovery(anchor).enabled(&anchor_only)
                && !Kind::RedDiscovery(red).enabled(&anchor_only)
        );
    }
    #[test]
    fn discovery_targets_keep_full_identity_for_same_room_red_packets() {
        let key = RecordId {
            uid: 7,
            room: 42,
            red: true,
            id: 9001,
        };
        let variants = [
            key,
            RecordId { id: 9002, ..key },
            RecordId { uid: 8, ..key },
            RecordId { room: 43, ..key },
            RecordId { red: false, ..key },
        ];
        for (i, left) in variants.iter().enumerate() {
            for (j, right) in variants.iter().enumerate() {
                if i != j {
                    assert_ne!(
                        Kind::RedDiscovery(*left).target(),
                        Kind::RedDiscovery(*right).target()
                    );
                }
            }
        }
        assert_eq!(Kind::RedDiscovery(key).target(), Target::Record(key));
        assert_eq!(
            Kind::Discovery(variants[4]).target(),
            Target::Record(variants[4])
        );
    }
    #[test]
    fn switches_are_independent_of_logs_and_rechecked_before_dispatch() {
        let mut cfg = Config {
            log_discovery: false,
            notify_discovery: true,
            ..Default::default()
        };
        let mut view = View::default();
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        enqueue(&mut view, &cfg, Kind::Discovery(key), "发现", "活动");
        assert_eq!(view.notifications.len(), 1);
        assert_eq!(view.notifications[0].channel(&cfg, false), Channel::System);
        cfg.notification_background_only = true;
        assert_eq!(view.notifications[0].channel(&cfg, false), Channel::InApp);
        assert_eq!(view.notifications[0].channel(&cfg, true), Channel::System);
        cfg.notify_discovery = false;
        assert!(!view.notifications[0].eligible(&cfg));
        cfg.notifications_enabled = false;
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        assert_eq!(view.notifications.len(), 2);
        let win = &view.notifications[0];
        assert!(win.eligible(&cfg));
        assert_eq!(win.channel(&cfg, false), Channel::InApp);
        assert_eq!(win.channel(&cfg, true), Channel::InApp);
        cfg.notify_win = false;
        assert!(!win.eligible(&cfg));
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        assert_eq!(view.notifications.len(), 2);
    }
    #[test]
    fn in_app_fallback_waits_for_a_visible_slot_without_blocking_system_notices() {
        let cfg = Config {
            notify_discovery: true,
            ..Default::default()
        };
        let mut view = View::default();
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        let failed = take_ready(&mut view, &cfg, true, true, false, true).unwrap();
        let created = failed.created;
        failed.defer_in_app(&mut view);
        assert!(take_ready(&mut view, &cfg, true, true, false, true).is_none());
        let key = RecordId {
            uid: 1,
            room: 2,
            red: false,
            id: 9,
        };
        enqueue(&mut view, &cfg, Kind::Discovery(key), "发现", "抽奖");
        let next = take_ready(&mut view, &cfg, true, true, false, true).unwrap();
        assert_eq!(next.kind, Kind::Discovery(key));
        let restored = take_ready(&mut view, &cfg, false, true, true, true).unwrap();
        assert_eq!(restored.channel(&cfg, true), Channel::InApp);
        assert_eq!(restored.kind.target(), WIN.target());
        assert_eq!(restored.created, created);
        assert!(view.notifications.is_empty());
    }
    #[test]
    fn in_app_only_does_not_resend_after_reenable_or_expiry() {
        let mut cfg = Config {
            notifications_enabled: false,
            ..Default::default()
        };
        let mut view = View::default();
        enqueue(&mut view, &cfg, Kind::Stopped(42), "停止", "");
        cfg.notifications_enabled = true;
        assert!(take_ready(&mut view, &cfg, true, true, false, true).is_none());
        let mut notice = take_ready(&mut view, &cfg, false, false, true, true).unwrap();
        assert_eq!(notice.channel(&cfg, true), Channel::InApp);
        notice.created = Instant::now() - MAX_AGE;
        notice.defer_in_app(&mut view);
        assert!(view.notifications.is_empty());
    }
    #[test]
    fn priority_queue_is_bounded_and_discovery_cannot_displace_wins() {
        let cfg = Config {
            notify_discovery: true,
            ..Default::default()
        };
        let mut view = View::default();
        let key = |id| RecordId {
            uid: 1,
            room: 2,
            red: false,
            id,
        };
        for i in 1..=40 {
            enqueue(&mut view, &cfg, Kind::Discovery(key(i)), "发现", "活动");
        }
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        enqueue(&mut view, &cfg, WIN, "中奖", "证据");
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        assert_eq!(view.notifications[0].kind, WIN);
        assert_eq!(view.notifications[1].kind.target(), Target::Record(key(10)));
        view.notifications.clear();
        for i in 0..QUEUE_LIMIT {
            enqueue(&mut view, &cfg, WIN, format!("中奖{i}"), "证据");
        }
        enqueue(&mut view, &cfg, Kind::Discovery(key(2)), "发现", "活动");
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        assert!(view.notifications.iter().all(|n| n.kind == WIN));
        view.notifications[0].created = Instant::now() - Duration::from_secs(301);
        assert!(!view.notifications[0].eligible(&cfg));
    }
    #[test]
    fn failure_precedes_and_survives_a_full_discovery_queue() {
        let cfg = Config {
            notify_discovery: true,
            notify_failed: true,
            ..Default::default()
        };
        let mut view = View::default();
        let failed = Kind::Failed(RecordId {
            uid: 1,
            room: 2,
            red: false,
            id: 3,
        });
        let key = |id| RecordId {
            uid: 1,
            room: 2,
            red: false,
            id,
        };
        enqueue(&mut view, &cfg, Kind::Discovery(key(1)), "发现", "");
        enqueue(&mut view, &cfg, failed, "异常", "");
        for i in 0..QUEUE_LIMIT {
            enqueue(&mut view, &cfg, Kind::Discovery(key(i as u64)), "发现", "");
        }
        assert_eq!(view.notifications.len(), QUEUE_LIMIT);
        assert_eq!(view.notifications[0].kind, failed);
    }
    #[test]
    fn optional_image_source_survives_queue_and_in_app_fallback() {
        let cfg = Config::default();
        let mut view = View::default();
        let source = "https://i0.hdslb.com/bfs/live/prize.png".to_string();
        enqueue_with_image(&mut view, &cfg, WIN, "中奖", "奖品", Some(source.clone()));
        let notice = take_ready(&mut view, &cfg, false, true, false, true).unwrap();
        assert_eq!(notice.image_url.as_deref(), Some(source.as_str()));
        notice.defer_in_app(&mut view);
        let restored = take_ready(&mut view, &cfg, false, false, true, true).unwrap();
        assert_eq!(restored.image_url.as_deref(), Some(source.as_str()));
    }
    #[test]
    fn old_account_notice_cannot_return_from_in_app_fallback() {
        let cfg = Config::default();
        let mut view = View::default();
        enqueue(&mut view, &cfg, WIN, "旧账号中奖", "");
        let stale = take_ready(&mut view, &cfg, true, true, false, true).unwrap();
        view.account_generation = view.account_generation.wrapping_add(1);
        stale.defer_in_app(&mut view);
        assert!(view.notifications.is_empty());
        enqueue(&mut view, &cfg, WIN, "新账号中奖", "");
        assert_eq!(view.notifications.len(), 1);
        assert_eq!(view.notifications[0].title, "新账号中奖");
    }
    #[test]
    fn queued_notice_is_discarded_when_account_generation_changes() {
        let cfg = Config::default();
        let mut view = View::default();
        enqueue(&mut view, &cfg, WIN, "旧账号中奖", "");
        view.account_generation += 1;
        assert!(take_ready(&mut view, &cfg, true, true, true, true).is_none());
        assert!(view.notifications.is_empty());
    }
    #[test]
    fn optional_resource_budget_skips_decorated_notices_without_blocking_plain_ones() {
        let cfg = Config {
            notify_failed: true,
            ..Default::default()
        };
        let mut view = View::default();
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        enqueue_with_image(
            &mut view,
            &cfg,
            Kind::Win(key),
            "中奖",
            "奖品",
            Some("https://i0.hdslb.com/bfs/live/prize.png".into()),
        );
        enqueue(&mut view, &cfg, Kind::Failed(key), "异常", "证据");
        // 资源槽位占满：带图中奖暂缓出队，失败提醒照常派发。
        let failed = take_ready(&mut view, &cfg, true, true, false, false).unwrap();
        assert_eq!(failed.kind, Kind::Failed(key));
        // 预算恢复后，带图中奖按优先级先出队且保留图片地址。
        let win = take_ready(&mut view, &cfg, true, true, false, true).unwrap();
        assert_eq!(win.kind, Kind::Win(key));
        assert!(win.image_url.is_some());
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
