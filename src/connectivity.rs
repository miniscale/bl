//! 只在已启动的监控循环内工作。Windows 网络提示不是站点可达性证明；
//! 恢复后用原有状态查询和心跳验证连接，不探测外部地址，不重放业务请求。
use super::{Room, RuntimeConfig, RuntimeState, SocketRetry};
use crate::model::{now, ConnectionHealth, RoomConnection, Shared};
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

const GAP: u64 = 45;
const NETWORK_INTERVAL: u64 = 10;
const CHECK_INTERVAL: u64 = 60;
const VERIFY_WINDOW: u64 = 50; // 一次正常心跳周期，另给收发和任务调度留出余量。

fn uptime() -> u64 {
    // GetTickCount64 包含睡眠时间，不随系统校时变化。
    unsafe { GetTickCount64() / 1000 }
}

#[derive(Clone, Copy)]
struct Sample {
    wall: u64,
    tick: u64,
}
impl Sample {
    fn current() -> Self {
        Self {
            wall: now(),
            tick: uptime(),
        }
    }
    fn clock_jump(self, next: Self) -> bool {
        let expected = self
            .wall
            .saturating_add(next.tick.saturating_sub(self.tick));
        next.wall.abs_diff(expected) > 60
    }
    fn interrupted(self, next: Self) -> bool {
        next.tick.saturating_sub(self.tick) >= GAP
    }
}

// 写入前独立检查，不能假定从睡眠返回时监控线程一定比账本消费者先被调度。
#[derive(Clone, Copy)]
pub(super) struct Safety {
    sample: Sample,
    held: bool,
    pub(super) epoch: u64,
}
impl Default for Safety {
    fn default() -> Self {
        Self {
            sample: Sample::current(),
            held: false,
            epoch: 0,
        }
    }
}
impl Safety {
    pub(super) fn ready(&self) -> bool {
        self.ready_at(Sample::current())
    }
    fn ready_at(&self, next: Sample) -> bool {
        !self.held && !self.sample.interrupted(next) && !self.sample.clock_jump(next)
    }
}

// 旧版 Windows 可能没有此入口。只在系统目录动态查找；函数指针与模块引用一起保留到进程结束。
#[cfg(not(test))]
fn local_network() -> Option<bool> {
    use windows_sys::Win32::{Networking::WinSock::*, System::LibraryLoader::*};
    type Query = unsafe extern "system" fn(*mut NL_NETWORK_CONNECTIVITY_HINT) -> u32;
    static QUERY: std::sync::OnceLock<Option<Query>> = std::sync::OnceLock::new();
    let query = (*QUERY.get_or_init(|| unsafe {
        let dll = LoadLibraryExW(
            windows_sys::core::w!("iphlpapi.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dll.is_null() {
            return None;
        }
        let Some(entry) = GetProcAddress(dll, c"GetNetworkConnectivityHint".as_ptr().cast()) else {
            windows_sys::Win32::Foundation::FreeLibrary(dll);
            return None;
        };
        // GetNetworkConnectivityHint(PNL_NETWORK_CONNECTIVITY_HINT) -> WIN32_ERROR。
        Some(std::mem::transmute::<_, Query>(entry))
    }))?;
    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    if unsafe { query(&mut hint) } != 0 {
        return None;
    }
    // 本地网络/受限网络仍可有可用代理，只有明确无连接才暂停。
    if hint.ConnectivityLevel == NetworkConnectivityLevelHintNone {
        Some(false)
    } else if [
        NetworkConnectivityLevelHintInternetAccess,
        NetworkConnectivityLevelHintLocalAccess,
        NetworkConnectivityLevelHintConstrainedInternetAccess,
    ]
    .contains(&hint.ConnectivityLevel)
    {
        Some(true)
    } else {
        None
    }
}

#[cfg(test)]
fn local_network() -> Option<bool> {
    None
}

/// 每个连接代次独占；不把普通聊天内容或心跳挤进抽奖结果队列。
#[derive(Default)]
pub(super) struct Pulse {
    message: AtomicU64,
    heartbeat: AtomicU64,
    proof: AtomicU64,
}
impl Pulse {
    pub(super) fn message(&self) {
        self.message.store(now(), Ordering::Relaxed);
    }
    pub(super) fn heartbeat(&self) {
        self.heartbeat.store(now(), Ordering::Relaxed);
        self.proof.store(uptime(), Ordering::Relaxed);
    }
    fn capture(&self, stats: &mut RoomConnection) {
        let msg = self.message.load(Ordering::Relaxed);
        if msg > 0 {
            stats.last_message = Some(msg);
        }
        let ack = self.heartbeat.load(Ordering::Relaxed);
        if ack > 0 {
            stats.last_heartbeat = Some(ack);
        }
    }
}

#[derive(Default)]
struct Link {
    stats: RoomConnection,
    pulse: Option<Arc<Pulse>>,
    opened: bool,
    verify: Option<u64>,
}
impl Link {
    fn stale(&self, tick: u64) -> bool {
        self.verify
            .is_some_and(|start| tick.saturating_sub(start) >= VERIFY_WINDOW)
    }

    fn capture(&mut self) {
        if let Some(pulse) = &self.pulse {
            pulse.capture(&mut self.stats);
            if self
                .verify
                .is_some_and(|start| pulse.proof.load(Ordering::Relaxed) > start)
            {
                self.verify = None;
            }
        }
    }
    fn state(&self, room: &Room, limit: usize, retry: bool) -> &'static str {
        if self.verify.is_some() {
            "核对心跳"
        } else if self.opened {
            "已连接"
        } else if self.pulse.is_some() {
            "连接中"
        } else if room.status_retry {
            "状态重试"
        } else if !room.checked || room.needs_recheck {
            "待查状态"
        } else if room.idle {
            "闲置降频"
        } else if room.live == 2 && !room.wants_socket() {
            "轮播中"
        } else if !room.wants_socket() {
            "未开播"
        } else if limit == 0 {
            "仅轮询"
        } else if retry {
            "重连退避"
        } else {
            "等待连接"
        }
    }
}

#[derive(Default)]
pub(super) struct Watch {
    summary: ConnectionHealth,
    links: HashMap<u64, Link>,
    next_network: u64,
    settle_until: u64,
    next_check: u64,
    next_connect: u64,
    pending: Option<&'static str>,
    published: Option<u64>,
}

impl Watch {
    /// 只作废未完成的只读任务和等待计划。已发出的写入仍由原消费者等回执。
    fn interrupt(state: &mut RuntimeState, rooms: &mut [Room]) {
        state.safety.epoch = state.safety.epoch.wrapping_add(1);
        let generations = Arc::make_mut(&mut state.room_generations);
        for room in rooms {
            if generations.get(&room.source) != Some(&room.generation) {
                continue;
            }
            state.next_generation += 1;
            room.generation = state.next_generation;
            generations.insert(room.source, room.generation);
            room.anchor_hint = false;
            room.red_hint = false;
            room.needs_recheck = true;
            room.status_next = 0;
        }
        state.revision += 1;
    }

    pub(super) fn tick(
        &mut self,
        config: &RuntimeConfig,
        rooms: &mut [Room],
        view: &Shared,
    ) -> Result<RuntimeState> {
        let at = Sample::current();
        let network = (at.tick >= self.next_network).then(local_network);
        let mut state = config.lock().unwrap();
        let changed = self.observe(&mut state, rooms, at, network)?;
        let cfg = state.clone();
        drop(state);
        if changed {
            super::event_log(
                view,
                crate::logging::LogEvent::Monitor,
                "Windows 提示本机网络已断开，暂停新查询和新连接",
            );
        }
        Ok(cfg)
    }

    fn observe(
        &mut self,
        state: &mut RuntimeState,
        rooms: &mut [Room],
        at: Sample,
        network: Option<Option<bool>>,
    ) -> Result<bool> {
        let previous = state.safety.sample;
        if previous.clock_jump(at) {
            state.safety.held = true;
            anyhow::bail!("系统时间发生明显跳变，已阻止未发送的操作，请校准时间后手动启动监控");
        }
        let gap = previous.interrupted(at);
        let offline = self.summary.network == Some(false);
        if let Some(network) = network {
            self.summary.network = network;
            self.next_network = at.tick + NETWORK_INTERVAL;
        }
        let down = self.summary.network == Some(false);
        if gap || (!offline && down) {
            Self::interrupt(state, rooms);
            self.pending = Some(if gap {
                "睡眠或调度中断"
            } else {
                "本机网络恢复"
            });
        }
        if gap || (offline && !down) {
            // 恢复后至少等三秒；反复掉线时也不重复触发整批房间查询。
            self.settle_until = (at.tick + 3).max(self.next_check);
        }
        if offline && self.summary.network.is_none() {
            self.pending = Some("本机网络提示不可用，恢复常规检查");
        }
        state.safety.sample = at;
        state.safety.held = down || at.tick < self.settle_until;
        Ok(!offline && down)
    }

    pub(super) fn checking(&mut self, view: &Shared, cooling: bool, unverified: bool) -> bool {
        self.checking_at(view, cooling, unverified, uptime())
    }

    fn checking_at(&mut self, view: &Shared, cooling: bool, unverified: bool, tick: u64) -> bool {
        self.summary.blocked = if unverified {
            Some("等待核验登录")
        } else if cooling {
            Some("共享冷却中")
        } else if self.summary.network == Some(false) {
            Some("本机网络已断开")
        } else if tick < self.settle_until {
            Some("等待网络稳定")
        } else {
            None
        };
        if self.summary.blocked.is_some() {
            return false;
        }
        if tick >= self.next_check {
            if let Some(reason) = self.pending.take() {
                self.next_check = tick + CHECK_INTERVAL;
                self.summary.recoveries = self.summary.recoveries.saturating_add(1);
                self.summary.last_check = Some((now(), reason));
                for link in self.links.values_mut().filter(|l| l.opened) {
                    link.verify = Some(tick);
                }
                super::event_log(
                    view,
                    crate::logging::LogEvent::Monitor,
                    format!("{reason}，按限速复查房间和连接，等待现有心跳确认"),
                );
            }
        }
        true
    }

    pub(super) fn can_connect(&self) -> bool {
        uptime() >= self.next_connect
    }
    pub(super) fn start(&mut self, id: u64) -> Arc<Pulse> {
        let tick = uptime();
        if tick < self.next_check {
            self.next_connect = tick + 1;
        }
        let pulse = Arc::new(Pulse::default());
        let link = self.links.entry(id).or_default();
        link.pulse = Some(pulse.clone());
        link.opened = false;
        link.verify = None;
        pulse
    }
    pub(super) fn open(&mut self, id: u64) {
        let link = self.links.entry(id).or_default();
        link.opened = true;
        link.stats.last_open = Some(now());
    }
    pub(super) fn close(&mut self, id: u64) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        if link.pulse.is_none() {
            return;
        }
        self.published = None;
        link.capture();
        let (room, total) = if link.opened {
            (&mut link.stats.disconnects, &mut self.summary.disconnects)
        } else {
            (&mut link.stats.failures, &mut self.summary.failures)
        };
        *room = room.saturating_add(1);
        *total = total.saturating_add(1);
        link.pulse = None;
        link.opened = false;
        link.verify = None;
    }

    // 只检查当前连接代次；主动停止、闲置、下播或收窄额度均不计为意外断线。
    pub(super) fn stale(
        &mut self,
        active: &HashMap<u64, (u64, tokio::task::AbortHandle)>,
        allowed: bool,
    ) -> Vec<u64> {
        let tick = uptime();
        let mut stale = vec![];
        for (&id, link) in &mut self.links {
            if link.pulse.is_none() {
                continue;
            }
            link.capture();
            if !active.contains_key(&id) {
                link.pulse = None;
                link.opened = false;
                link.verify = None;
            } else if allowed && link.stale(tick) {
                stale.push(id);
            }
        }
        stale
    }

    pub(super) fn publish(
        &mut self,
        view: &Shared,
        rooms: &[Room],
        limit: usize,
        retries: &HashMap<u64, SocketRetry>,
    ) {
        let tick = uptime();
        if self.published == Some(tick) {
            return;
        }
        self.published = Some(tick);
        let ids = rooms.iter().map(|r| r.id).collect::<HashSet<_>>();
        self.links.retain(|id, _| ids.contains(id));
        self.summary.connected = self.links.values().filter(|link| link.opened).count();
        self.summary.rooms.clear();
        let empty = Link::default();
        for room in rooms {
            let link = self.links.get(&room.id).unwrap_or(&empty);
            let retry_at = retries.get(&room.id).and_then(SocketRetry::retry_at);
            let state = link.state(room, limit, retry_at.is_some());
            self.summary.rooms.insert(
                room.source,
                RoomConnection {
                    id: room.id,
                    state,
                    retry_at,
                    ..link.stats
                },
            );
        }
        let mut v = view.lock().unwrap();
        self.summary.account_generation = v.account_generation;
        if v.connections != self.summary {
            v.connections.clone_from(&self.summary);
            v.connections_revision = v.connections_revision.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{apply_room_info, next_poll, room_current, sync_rooms, RoomInfo};
    use super::*;
    use crate::model::Config;

    fn sample(tick: u64) -> Sample {
        Sample {
            wall: 1000 + tick,
            tick,
        }
    }

    fn monitored() -> (RuntimeState, Vec<Room>) {
        let mut state = RuntimeState::new(Config {
            rooms: vec![12],
            ..Default::default()
        });
        state.safety.sample = sample(0);
        let mut rooms = Vec::new();
        sync_rooms(&mut rooms, &state);
        rooms[0].checked = true;
        rooms[0].live = 1;
        rooms[0].anchor = 123;
        rooms[0].status_next = u64::MAX;
        (state, rooms)
    }

    #[test]
    fn wall_adjustments_are_not_sleep_or_automatic_submission_triggers() {
        for wall in [939, 1061] {
            let (mut state, mut rooms) = monitored();
            let mut watch = Watch::default();
            let jump = Sample { wall, tick: 0 };
            assert!(!state.safety.ready_at(jump));
            assert!(watch.observe(&mut state, &mut rooms, jump, None).is_err());
            assert!(state.safety.held);
            assert!(watch.pending.is_none());
        }
        let (state, _) = monitored();
        assert!(state.safety.ready_at(Sample {
            wall: 1061,
            tick: 1
        }));
        assert!(state.safety.ready_at(sample(GAP - 1)));
        assert!(!state.safety.ready_at(sample(GAP)));
    }

    #[test]
    fn resume_invalidates_plan_and_requires_fresh_status_before_polling() {
        let (mut state, mut rooms) = monitored();
        let old = rooms[0].clone();
        let mut watch = Watch::default();
        watch
            .observe(&mut state, &mut rooms, sample(7200), Some(Some(true)))
            .unwrap();
        assert!(!room_current(&state, &old));
        assert!(room_current(&state, &rooms[0]));
        assert!(state.safety.held);
        assert_eq!(rooms[0].status_next, 0);
        watch
            .observe(&mut state, &mut rooms, sample(7203), None)
            .unwrap();
        assert!(state.safety.ready_at(sample(7203)));
        assert_eq!(next_poll(&rooms, &HashSet::new(), 8203, &state), None);
        apply_room_info(
            &mut rooms[0],
            RoomInfo {
                id: 12,
                anchor: 123,
                name: String::new(),
                title: None,
                live_time: None,
                live: 1,
            },
            &state,
            8203,
        );
        assert_eq!(next_poll(&rooms, &HashSet::new(), 8203, &state), Some(0));
    }

    #[test]
    fn network_edges_coalesce_and_wait_for_cooldown_and_login() {
        let (mut state, mut rooms) = monitored();
        let mut watch = Watch::default();
        let view = Shared::default();
        assert!(!watch
            .observe(&mut state, &mut rooms, sample(0), Some(None))
            .unwrap());
        assert!(watch.checking_at(&view, false, false, 0));
        assert!(watch
            .observe(&mut state, &mut rooms, sample(10), Some(Some(false)))
            .unwrap());
        assert!(!watch
            .observe(&mut state, &mut rooms, sample(20), Some(Some(false)))
            .unwrap());
        assert_eq!(state.safety.epoch, 1);
        assert!(!watch.checking_at(&view, false, false, 20));
        watch
            .observe(&mut state, &mut rooms, sample(30), Some(Some(true)))
            .unwrap();
        assert!(!watch.checking_at(&view, false, false, 32));
        assert!(!watch.checking_at(&view, true, false, 33));
        assert!(!watch.checking_at(&view, false, true, 34));
        assert_eq!(watch.summary.recoveries, 0);
        assert!(watch.checking_at(&view, false, false, 35));
        assert_eq!(watch.summary.recoveries, 1);
        watch
            .observe(&mut state, &mut rooms, sample(40), Some(Some(false)))
            .unwrap();
        watch
            .observe(&mut state, &mut rooms, sample(50), Some(Some(true)))
            .unwrap();
        assert!(!watch.checking_at(&view, false, false, 53));
        assert!(state.safety.held);
        assert_eq!(watch.summary.recoveries, 1);
        assert!(watch.checking_at(&view, false, false, 95));
        assert_eq!(watch.summary.recoveries, 2);
        assert!(watch.checking_at(&view, false, false, 200));
        assert_eq!(watch.summary.recoveries, 2);
    }

    #[test]
    fn reconnect_uses_current_heartbeat_not_old_frames_and_counts_once_per_socket() {
        let mut watch = Watch::default();
        let pulse = watch.start(12);
        watch.open(12);
        pulse.message.store(1001, Ordering::Relaxed);
        pulse.heartbeat.store(1000, Ordering::Relaxed);
        watch.close(12);
        watch.close(12);
        watch.start(12);
        watch.close(12);
        let fresh = watch.start(12);
        watch.open(12);
        let link = watch.links.get_mut(&12).unwrap();
        link.verify = Some(50);
        pulse.proof.store(55, Ordering::Relaxed);
        fresh.message.store(1020, Ordering::Relaxed);
        link.capture();
        assert!(!link.stale(99));
        assert!(link.stale(100));
        fresh.proof.store(51, Ordering::Relaxed);
        link.capture();
        assert!(!link.stale(100));
        assert!(watch.stale(&HashMap::new(), true).is_empty()); // 主动回收，不计断线
        let mut alias = Room::new(1);
        alias.id = 12;
        let view = Shared::default();
        watch.publish(&view, &[alias, Room::new(12)], 16, &HashMap::new());
        let guard = view.lock().unwrap();
        let health = &guard.connections;
        assert_eq!(
            (health.disconnects, health.failures, health.connected),
            (1, 1, 0)
        );
        assert_eq!(health.rooms[&1], health.rooms[&12]);
        let stats = health.rooms[&1];
        assert_eq!(
            (stats.last_message, stats.last_heartbeat),
            (Some(1020), Some(1000))
        );
        assert_eq!((stats.disconnects, stats.failures), (1, 1));
    }
}
