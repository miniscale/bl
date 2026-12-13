//! 只保存活动身份和定时时间。唤醒后从当前房间领取新数据，不重用等待前的资格或费用。
use super::*;
use std::hash::{BuildHasher, RandomState};

pub(super) fn published_at(value: &Value, received: u64) -> u64 {
    let first = |names: &[&str]| names.iter().map(|key| num(&value[*key])).find(|&n| n > 0);
    let Some(start) = first(&["start_time", "startTime"]) else { return received };
    let clock = first(&["current_time", "currentTime", "current_timestamp"]).unwrap_or(received);
    received.saturating_sub(clock.saturating_sub(start))
}

pub(super) fn enabled(config: &Config, red: bool) -> bool {
    if red { config.auto_red } else { config.auto_anchor }
}

fn latest(cfg: &Config, published: u64, end: u64) -> u64 {
    published.saturating_add(cfg.join_window_seconds).min(end.saturating_sub(
        cfg.urgent_join_seconds.max(cfg.min_remaining_seconds).max(5),
    ))
}

struct Plan {
    request: ManualJoin,
    published: u64,
    due: u64,
}

#[derive(Default)]
pub(super) struct Waiting {
    plans: HashMap<ResultKey, Plan>,
    random: RandomState,
}

impl Waiting {
    pub(super) fn cancel(&mut self, key: ResultKey) {
        self.plans.remove(&key);
    }

    pub(super) fn pop(&mut self, cfg: &RuntimeState, time: u64) -> Option<ManualJoin> {
        self.plans.retain(|key, plan| {
            let req = &plan.request;
            plan.due = plan.due.min(latest(cfg, plan.published, req.end));
            enabled(cfg, key.2) && req.end > time
                && cfg.room_generations.get(&req.source) == Some(&req.generation)
        });
        let key = self.plans.values().filter(|p| p.due <= time)
            .min_by_key(|p| (p.request.end, p.due, p.request.key))?.request.key;
        self.plans.remove(&key).map(|plan| plan.request)
    }

    /// 等待时只登记发现，不发起关注或参与，不阻塞后面的活动和开奖证据。
    pub(super) fn defer(&mut self, shared: &RuntimeConfig, uid: u64, room: &Room, kind: &str,
        value: &Value, ledger: &mut Ledger, view: &Shared) -> Result<bool> {
        let cfg = shared.lock().unwrap().clone();
        if !room_current(&cfg, room) { return Ok(true); }
        let Ok(Some(id)) = result_identity(kind, room.id, value) else { return Ok(false) };
        let key = (uid, room.id, kind == "red", id);
        let previous = ledger.lookup(uid, room.id, kind, id)?;
        let previous = previous.as_ref();
        let time = now();
        let mut end = policy::end_at_at(value, time);
        if let Some(old) = previous.filter(|row| row.end > 0) { end = end.min(old.end); }
        if !enabled(&cfg, key.2) || cfg.join_window_seconds == 0 || end <= time
            || num(&value["lot_status"]) == 2 || server_joined(kind, value)
            || lottery_result::has_winners(kind, value) || previous.is_some_and(|p| submitted(&p.status)) {
            self.cancel(key);
            return Ok(false);
        }
        let mut published = value["_published"].as_u64().unwrap_or(time).min(time);
        if let Some(old) = previous { published = published.min(old.updated); }
        let prior = self.plans.get(&key).filter(|p| {
            cfg.room_generations.get(&p.request.source) == Some(&p.request.generation)
        });
        if let Some(plan) = prior { published = published.min(plan.published); }
        let until = latest(&cfg, published, end);
        if until <= time { self.cancel(key); return Ok(false); }
        // 同一活动的重发现只可提前唤醒，绝不延长原窗口。
        let due = prior.map_or_else(|| time + self.random.hash_one(key) % (until - time), |p| p.due.min(until));
        if due <= time { self.cancel(key); return Ok(false); }
        if prior.is_some_and(|p| p.request.end == end && p.due == due) { return Ok(true); }
        let mut info = crate::lottery_info::LotteryInfo::capture(kind, &room.name, value);
        if let Some(old) = previous { info.fill_missing(&old.info); }
        let title = if key.2 { "人气红包" } else { text(&value["award_name"]) };
        let row = Record { uid, room: room.id, kind: kind.into(), id, title: title.chars().take(300).collect(),
            status: "found".into(), detail: "已发现，参与前需重新核实活动".into(), end, updated: time, info };
        let new = previous.is_none();
        ledger.put(row.clone())?;
        if new { notify_discovery(&row, shared, view); }
        let request = ManualJoin { key, source: room.source, generation: room.generation, end };
        self.plans.insert(key, Plan { request, published, due });
        Ok(true)
    }
}

pub(super) fn intervals(cfg: &Config) -> (u64, u64, u64, bool, bool, u64, u64) {
    (cfg.poll_seconds, cfg.offline_poll_seconds, cfg.red_poll_seconds, cfg.offline_red,
        cfg.idle_enabled, cfg.idle_after_seconds, cfg.idle_poll_seconds)
}

pub(super) fn running_rooms(rows: &[Record], uid: u64, time: u64) -> HashSet<u64> {
    rows.iter().filter(|r| r.uid == uid && r.end > time
        && matches!(r.status.as_str(), "found" | "skipped" | "joined" | "uncertain"))
        .map(|r| r.room).collect()
}

pub(super) fn update_idle(room: &mut Room, cfg: &Config, time: u64, running: bool) -> bool {
    let idle = cfg.idle_enabled && room.checked && room.live == 1 && !running && !room.urgent
        && time.saturating_sub(room.last_red) >= cfg.idle_after_seconds;
    if room.idle == idle { return false; }
    room.idle = idle;
    let due = if idle { time.saturating_add(cfg.idle_poll_seconds) } else { 0 };
    room.next = due;
    room.red_next = due;
    room.status_next = due;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(source: u64, generation: u64, end: u64, due: u64) -> Plan {
        Plan { request: ManualJoin { key: (1, 2, true, 3), source, generation, end }, published: 100, due }
    }

    #[test]
    fn queue_observes_urgency_permission_generation_and_manual_cancel() {
        let mut cfg = RuntimeState::new(Config { rooms: vec![2], auto_red: true,
            join_window_seconds: 60, ..Default::default() });
        let generation = cfg.room_generations[&2];
        let mut waiting = Waiting::default();
        let key = (1, 2, true, 3);
        waiting.plans.insert(key, plan(2, generation, 170, 155));
        assert!(waiting.pop(&cfg, 139).is_none());
        assert_eq!(waiting.pop(&cfg, 140).unwrap().key, key);
        assert!(waiting.pop(&cfg, 140).is_none());
        waiting.plans.insert(key, plan(2, generation, 300, 155));
        cfg.auto_red = false;
        assert!(waiting.pop(&cfg, 150).is_none());
        cfg.auto_red = true;
        assert!(waiting.pop(&cfg, 155).is_none());
        waiting.plans.insert(key, plan(2, generation + 1, 300, 155));
        assert!(waiting.pop(&cfg, 155).is_none());
        waiting.plans.insert(key, plan(2, generation, 300, 155));
        waiting.cancel(key);
        assert!(waiting.pop(&cfg, 155).is_none());
        waiting.plans.insert(key, plan(2, generation, 300, 155));
        cfg.join_window_seconds = 0;
        assert!(waiting.pop(&cfg, 130).is_some());
    }

    #[test]
    fn publication_uses_server_time_and_limits_remaining_window() {
        let mut raw = json!({"startTime":117, "current_timestamp":160, "lastTime":120});
        freeze_lottery_time(&mut raw, 200);
        assert_eq!(raw["_published"], 157);
        assert_eq!(raw["end_time"], 277);
        let cfg = Config { join_window_seconds: 60, ..Default::default() };
        assert_eq!(latest(&cfg, 157, 277), 217);
        assert_eq!(latest(&cfg, 157, 228), 198);
        assert_eq!(published_at(&json!({}), 200), 200);
        assert_eq!(published_at(&json!({"start_time":222}), 200), 200);
    }

    #[test]
    fn idle_requires_silence_and_no_running_activity_and_releases_socket() {
        let cfg = Config { idle_enabled: true, ..Default::default() };
        let mut room = Room::new(2);
        room.checked = true;
        room.live = 1;
        room.last_red = 100;
        assert!(!update_idle(&mut room, &cfg, 699, false));
        assert!(!update_idle(&mut room, &cfg, 700, true));
        assert!(room.wants_socket());
        assert!(update_idle(&mut room, &cfg, 701, false));
        assert_eq!((room.due(), room.status_next), (941, 941));
        assert!(!room.wants_socket());
        assert!(!update_idle(&mut room, &cfg, 800, false));
        assert_eq!(room.due(), 941);
        room.last_red = 942;
        assert!(update_idle(&mut room, &cfg, 942, false));
        assert_eq!(room.due(), 0);
        assert!(room.wants_socket());
        room.live = 0;
        assert!(!update_idle(&mut room, &cfg, 1900, false));
    }
}
