//! 自动参与的等待队列只保存活动身份、房间配置代次和时间，发现摘要另存账本。
//! 到点后由引擎重新查询房间和活动，再检查参与条件。这里也负责调整轮询时间和判断闲置状态。
use super::*;
use std::hash::{BuildHasher, RandomState};

/// 用服务端已过的秒数从本机收包时间倒推发布时间，减小两端时钟偏差对等待窗口的影响。
/// 缺少开始时间或开始时间晚于参考时钟时，按刚收到活动处理。
pub(super) fn published_at(value: &Value, received: u64) -> u64 {
    let first = |names: &[&str]| names.iter().map(|key| num(&value[*key])).find(|&n| n > 0);
    let Some(start) = first(&["start_time", "startTime"]) else { return received };
    let clock = first(&["current_time", "currentTime", "current_timestamp"]).unwrap_or(received);
    received.saturating_sub(clock.saturating_sub(start))
}

pub(super) fn enabled(config: &Config, red: bool) -> bool {
    if red { config.auto_red } else { config.auto_anchor }
}

// 发布窗口结束或进入开奖前的预留时段，任一条件满足就停止等待。
// 预留时间取紧急参与和剩余时间门槛中的较大值，且至少五秒。
fn latest(cfg: &Config, published: u64, end: u64) -> u64 {
    published.saturating_add(cfg.join_window_seconds).min(end.saturating_sub(
        cfg.urgent_join_seconds.max(cfg.min_remaining_seconds).max(5),
    ))
}

// published 固定等待窗口起点，due 是本地选择的唤醒秒；request.end 仍是原开奖秒，出队后用于查账。
struct Plan {
    request: ManualJoin,
    published: u64,
    due: u64,
}

// 每个活动键最多一个计划。随机种子随本队列保留，有效计划再次发现时沿用原唤醒时间或提前。
#[derive(Default)]
pub(super) struct Waiting {
    plans: HashMap<ResultKey, Plan>,
    random: RandomState,
}

impl Waiting {
    pub(super) fn is_empty(&self) -> bool { self.plans.is_empty() }

    pub(super) fn cancel(&mut self, key: ResultKey) {
        self.plans.remove(&key);
        crate::record::set_planned_time(key, None);
    }

    /// 按当前设置缩短等待，移除已关闭自动参与、已结束或房间状态不再允许的计划。
    /// 每轮只取一项。已到点的活动先比开奖时间，再比唤醒时间，最后按活动键确定顺序。
    pub(super) fn pop(&mut self, cfg: &RuntimeState, time: u64) -> Option<ManualJoin> {
        let mut next = None;
        self.plans.retain(|key, plan| {
            let req = &plan.request;
            if !enabled(cfg, key.red) || req.end <= time || !cfg.live_allows(key.room, None, key.red)
                || cfg.room_generations.get(&req.source) != Some(&req.generation) {
                crate::record::set_planned_time(*key, None);
                return false;
            }
            let due = plan.due.min(latest(cfg, plan.published, req.end));
            if plan.due != due {
                plan.due = due;
                crate::record::set_planned_time(*key, Some(due));
            }
            if due <= time {
                let candidate = (req.end, due, *key);
                if next.is_none_or(|best| candidate < best) {
                    next = Some(candidate);
                }
            }
            true
        });
        let (_, _, key) = next?;
        let plan = self.plans.remove(&key)?;
        crate::record::set_planned_time(key, None);
        Some(plan.request)
    }

    /// 返回真表示消费循环可以跳过本次即时处理，房间已失效或计划未变化时也会返回真。
    /// 返回假时由引擎接着检查参与或开奖证据，此时尚未决定是否提交。
    pub(super) fn defer(&mut self, shared: &RuntimeConfig, uid: u64, room: &Room, kind: &str, id: u64,
        value: &Value, ledger: &mut LedgerEntry<'_>, view: &Shared) -> Result<bool> {
        let cfg = shared.lock().unwrap().clone();
        let key = ResultKey::from_parts(uid, room.id, kind, id);
        if !lottery_current(&cfg, room, kind, value) { self.cancel(key); return Ok(true); }
        let previous = ledger.previous();
        let time = now();
        let mut end = policy::end_at_at(value, time);
        if let Some(old) = previous.filter(|row| row.end > 0) { end = end.min(old.end); }
        // 已参与、已提交或带开奖名单的消息必须立即交给引擎，不能被随机等待窗口延后处理证据。
        if !enabled(&cfg, key.red) || cfg.join_window_seconds == 0 || end <= time
            || (key.red && red_scope_block(&cfg, room).is_some())
            || num(&value["lot_status"]) == 2 || server_joined(kind, value)
            || lottery_result::has_winners(kind, value) || previous.is_some_and(|p| submitted(&p.status)) {
            self.cancel(key);
            return Ok(false);
        }
        // 入队前已折算发布时间。旧记录的更新时间和仍有效的原计划可进一步限制窗口，避免反复发现时重新起算。
        let mut published = value["_published"].as_u64().unwrap_or(time).min(time);
        if let Some(old) = previous { published = published.min(old.updated); }
        let prior = self.plans.get(&key).filter(|p| {
            cfg.room_generations.get(&p.request.source) == Some(&p.request.generation)
        });
        if let Some(plan) = prior { published = published.min(plan.published); }
        let until = latest(&cfg, published, end);
        if until <= time { self.cancel(key); return Ok(false); }
        // 新计划在当前秒至窗口上界之前选一个时刻，选中当前秒就立即处理。有效旧计划只可提前唤醒。
        let due = prior.map_or_else(|| time + self.random.hash_one(key) % (until - time), |p| p.due.min(until));
        if due <= time { self.cancel(key); return Ok(false); }
        if prior.is_some_and(|p| p.request.end == end && p.due == due) {
            // The plan is already persisted in the queue. Reassert the view mapping in case a
            // previous display snapshot was rebuilt while the queue was being resumed.
            crate::record::set_planned_time(key, Some(due));
            return Ok(true);
        }
        let mut info = crate::lottery_info::LotteryInfo::capture(kind, &room.name, value);
        if let Some(old) = previous { info.fill_missing(&old.info); }
        let title = if key.red { "人气红包" } else { text(&value["award_name"]) };
        let row = Record { uid, room: room.id, kind: kind.into(), id, title: title.chars().take(300).collect(),
            status: "found".into(), detail: "已发现，参与前需重新核实活动".into(), end, updated: time, info };
        let new = previous.is_none();
        // 先保存发现记录，再安排内存定时任务。唤醒时还要用同一身份和开奖时刻核对账本。
        ledger.put(row.clone())?;
        if new { notify_discovery(&row, shared, view); }
        // Do not publish a plan before the ledger write succeeds: an I/O error must not leave a
        // view-only schedule with no corresponding record.
        crate::record::set_planned_time(key, Some(due));
        let request = ManualJoin { key, source: room.source, generation: room.generation, end };
        self.plans.insert(key, Plan { request, published, due });
        Ok(true)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        for key in self.plans.keys().copied() {
            crate::record::set_planned_time(key, None);
        }
    }
}

/// 调整已排好的周期时保留已等待的时间，避免修改无关设置触发整批请求。
pub(super) fn reschedule(room: &mut Room, old: &Config, cfg: &Config, time: u64) {
    if !room.checked { return; }
    if !cfg.offline_red { room.red_active = false; }
    // 只有普通状态周期和进入闲置时新建的计时器需要反推起点。提示、到期项和停用哨兵不改期。
    let adjust = |due: &mut u64, poll: Option<PollCompletion>, before: u64, after: u64| {
        if before != after && *due > time && *due != u64::MAX {
            let start = poll.unwrap_or_else(|| PollCompletion { time: due.saturating_sub(before), failed: false });
            *due = start.due(after).max(time);
        }
    };
    // 状态请求失败后的固定 30 秒重试不随周期变化。
    if room.idle {
        if !cfg.idle_enabled {
            update_idle(room, cfg, time, false);
        } else {
            let idle = |due: &mut u64, poll| adjust(due, poll, old.idle_poll_seconds, cfg.idle_poll_seconds);
            if !room.status_retry { idle(&mut room.status_next, None); }
            idle(&mut room.next, room.anchor_poll);
            idle(&mut room.red_next, room.red_poll);
        }
        return;
    }
    if !room.status_retry { adjust(&mut room.status_next, None, poll_interval(old, room.live), poll_interval(cfg, room.live)); }
    if room.live == 1 {
        adjust(&mut room.next, room.anchor_poll, old.poll_seconds, cfg.poll_seconds);
        adjust(&mut room.red_next, room.red_poll, old.red_poll_seconds, cfg.red_poll_seconds);
    } else if !cfg.offline_red {
        room.red_hint = false;
        room.red_next = u64::MAX;
    } else if !old.offline_red {
        room.red_next = 0;
    } else {
        let (before, after) = (room.red_interval(old), room.red_interval(cfg));
        adjust(&mut room.red_next, room.red_poll, before, after);
    }
}

// 同一账号和账本版本下，每个房间只需保留相关活动中最晚的开奖时间。
// 每次查询再和当前秒比较，跨秒或时钟回拨都无需重扫账本。发现和跳过的活动也可阻止降频。
#[derive(Default)]
pub(super) struct RunningRooms {
    version: Option<(u64, u64)>,
    ends: HashMap<u64, u64>,
}

impl RunningRooms {
    pub(super) fn update(&mut self, rows: &[Record], uid: u64, revision: u64) {
        if self.version == Some((uid, revision)) { return; }
        self.ends.clear();
        for row in rows.iter().filter(|r| r.uid == uid && r.end > 0
            && matches!(r.status.as_str(), "found" | "skipped" | "joined" | "uncertain")) {
            let end = self.ends.entry(row.room).or_default();
            *end = (*end).max(row.end);
        }
        self.version = Some((uid, revision));
    }

    pub(super) fn active(&self, room: u64, time: u64) -> bool {
        self.ends.get(&room).is_some_and(|&end| end > time)
    }
}

/// 只在进出闲置状态时重设三类轮询时间，避免每轮扫描都推迟下一次查询。
/// 进入闲置后监控循环会按房间状态回收弹幕连接，退出时将轮询设为立即到期。
pub(super) fn update_idle(room: &mut Room, cfg: &Config, time: u64, running: bool) -> bool {
    let idle = cfg.idle_enabled && room.checked && room.live == 1 && !running && !room.urgent()
        && time.saturating_sub(room.last_red) >= cfg.idle_after_seconds;
    if room.idle == idle { return false; }
    room.idle = idle;
    room.anchor_poll = None;
    room.red_poll = None;
    room.status_retry = false;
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
        Plan { request: ManualJoin { key: ResultKey::from_parts(1, 2, "red", 3), source, generation, end }, published: 100, due }
    }

    // 缩短窗口会让已有任务提前到期，关闭自动参与则直接移除。重新开启时不能恢复旧任务。
    #[test]
    fn queue_observes_urgency_permission_generation_and_manual_cancel() {
        let mut cfg = RuntimeState::new(Config { rooms: vec![2], auto_red: true,
            join_window_seconds: 60, ..Default::default() });
        let generation = cfg.room_generations[&2];
        let mut waiting = Waiting::default();
        let key = ResultKey::from_parts(1, 2, "red", 3);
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
    fn offline_room_drops_waiting_plans_except_permitted_red() {
        let cfg = runtime_config(Config { rooms: vec![42], auto_anchor: true, auto_red: true,
            offline_red: true, join_window_seconds: 60, ..Default::default() });
        let mut room = Room::new(42);
        room.generation = cfg.lock().unwrap().room_generations[&42];
        let mut waiting = Waiting::default();
        for kind in ["red", "anchor"] {
            let key = ResultKey::from_parts(9013, 42, kind, 7714);
            let mut pending = plan(42, room.generation, 300, 155);
            pending.request.key = key;
            waiting.plans.insert(key, pending);
        }
        let offline = room_info(&json!({"room_id":42,"uid":7,"live_status":0})).unwrap();
        assert!(publish_room_identity(&cfg, &mut room, &offline));
        assert!(waiting.pop(&cfg.lock().unwrap(), 110).is_none());
        assert_eq!(waiting.plans.len(), 1);
        assert!(waiting.plans.keys().next().unwrap().red);
        cfg.lock().unwrap().offline_red = false;
        assert!(waiting.pop(&cfg.lock().unwrap(), 155).is_none());
        assert!(waiting.is_empty());
    }

    #[test]
    fn pop_prioritizes_end_then_due_then_key_and_clears_invalid_plans() {
        let cfg = RuntimeState::new(Config {
            rooms: vec![42], auto_red: true, auto_anchor: false,
            join_window_seconds: 60, ..Default::default()
        });
        let generation = cfg.room_generations[&42];
        let mut waiting = Waiting::default();
        for (id, kind, end, due, gen) in [
            (4, "red", 1010, 110, generation),
            (3, "red", 1000, 115, generation),
            (2, "red", 1000, 115, generation),
            (1, "red", 1000, 116, generation),
            (5, "red", 120, 110, generation),
            (6, "red", 1000, 110, generation + 1),
            (7, "anchor", 1000, 110, generation),
        ] {
            let key = ResultKey::from_parts(9012, 42, kind, id);
            waiting.plans.insert(key, Plan {
                request: ManualJoin { key, source: 42, generation: gen, end },
                published: 100, due,
            });
            crate::record::set_planned_time(key, Some(due));
        }
        assert_eq!(waiting.pop(&cfg, 120).unwrap().key.id, 2);
        for (id, kind) in [(2, "red"), (5, "red"), (6, "red"), (7, "anchor")] {
            let row = Record { uid: 9012, room: 42, kind: kind.into(), id,
                title: String::new(), status: "found".into(), detail: String::new(),
                end: 1000, updated: 100, info: Default::default() };
            assert_eq!(row.planned_time(), None);
        }
        for id in [3, 1, 4] {
            assert_eq!(waiting.pop(&cfg, 120).unwrap().key.id, id);
        }
        assert!(waiting.is_empty());
    }

    #[test]
    fn planned_time_mapping_follows_shortening_pop_cancel_and_drop() {
        let cfg = RuntimeState::new(Config {
            rooms: vec![42],
            auto_red: true,
            join_window_seconds: 20,
            ..Default::default()
        });
        let generation = cfg.room_generations[&42];
        let key = ResultKey::from_parts(9011, 42, "red", 7711);
        let mut waiting = Waiting::default();
        waiting.plans.insert(key, Plan {
            request: ManualJoin { key, source: 42, generation, end: 1000 },
            published: 100,
            due: 500,
        });
        crate::record::set_planned_time(key, Some(500));
        assert!(waiting.pop(&cfg, 110).is_none());
        assert_eq!(crate::record::Record {
            uid: key.uid, room: key.room, kind: "red".into(), id: key.id,
            title: String::new(), status: "found".into(), detail: String::new(), end: 1000,
            updated: 0, info: Default::default(),
        }.planned_time(), Some(120));
        let request = waiting.pop(&cfg, 120).expect("shortened plan should be due");
        assert_eq!(request.key, key);
        assert_eq!(crate::record::RecordId::from_parts(key.uid, key.room, "red", key.id), key);
        let lookup = crate::record::Record {
            uid: key.uid, room: key.room, kind: "red".into(), id: key.id,
            title: String::new(), status: "found".into(), detail: String::new(), end: 1000,
            updated: 0, info: Default::default(),
        };
        assert_eq!(lookup.planned_time(), None);

        let cancel_key = ResultKey::from_parts(9011, 42, "red", 7712);
        waiting.plans.insert(cancel_key, Plan {
            request: ManualJoin { key: cancel_key, source: 42, generation, end: 1000 },
            published: 100,
            due: 500,
        });
        crate::record::set_planned_time(cancel_key, Some(500));
        waiting.cancel(cancel_key);
        let cancel_row = crate::record::Record {
            uid: cancel_key.uid, room: cancel_key.room, kind: "red".into(), id: cancel_key.id,
            title: String::new(), status: "found".into(), detail: String::new(), end: 1000,
            updated: 0, info: Default::default(),
        };
        assert_eq!(cancel_row.planned_time(), None);

        let drop_key = ResultKey::from_parts(9011, 42, "red", 7713);
        waiting.plans.insert(drop_key, Plan {
            request: ManualJoin { key: drop_key, source: 42, generation, end: 1000 },
            published: 100,
            due: 500,
        });
        crate::record::set_planned_time(drop_key, Some(500));
        drop(waiting);
        let drop_row = crate::record::Record {
            uid: drop_key.uid, room: drop_key.room, kind: "red".into(), id: drop_key.id,
            title: String::new(), status: "found".into(), detail: String::new(), end: 1000,
            updated: 0, info: Default::default(),
        };
        assert_eq!(drop_row.planned_time(), None);
    }

    // 服务端已发布 43 秒，本地也必须扣除这段时间；参与窗口与开奖前预留时间两种上界分别取更早者。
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
    fn interval_edits_recompute_failed_polls_from_completion_in_both_directions() {
        let long = Config { poll_seconds: 60, red_poll_seconds: 60, ..Default::default() };
        let short = Config { poll_seconds: 10, red_poll_seconds: 10, ..long.clone() };
        for (old, new, expected) in [(&long, &short, 130), (&short, &long, 160)] {
            let mut room = Room::new(7);
            room.checked = true;
            room.live = 1;
            room.retry_status(100);
            PollOutcome { anchor: Some(Err(anyhow::anyhow!("anchor"))), red: None }.schedule(&mut room, old, 100);
            PollOutcome { anchor: None, red: Some(Err(anyhow::anyhow!("red"))) }.schedule(&mut room, old, 102);
            reschedule(&mut room, old, new, 105);
            assert_eq!((room.next, room.red_next, room.status_next), (expected, expected + 2, 130));
            room.hint(false, 106);
            reschedule(&mut room, new, old, expected + 2);
            assert_eq!((room.next, room.red_next), (0, expected + 2));
        }
    }

    #[test]
    fn interval_edits_keep_disabled_red_and_clear_backoff_after_success() {
        let old = Config { poll_seconds: 60, red_poll_seconds: 60, ..Default::default() };
        let new = Config { poll_seconds: 10, red_poll_seconds: 10, ..old.clone() };
        let mut room = Room::new(7);
        room.checked = true;
        room.live = 1;
        PollOutcome { anchor: Some(Err(anyhow::anyhow!("anchor"))), red: None }.schedule(&mut room, &old, 100);
        PollOutcome { anchor: Some(Ok(false)), red: None }.schedule(&mut room, &old, 160);
        reschedule(&mut room, &old, &new, 165);
        assert_eq!((room.next, room.red_next), (170, u64::MAX));
    }

    // 先只改无关设置，再缩短红包周期和增加天选周期，验证已等待时长、紧急提示与离线开关互不覆盖。
    #[test]
    fn interval_edits_preserve_unrelated_timers_and_pending_hints() {
        let mut room = Room::new(7);
        room.checked = true;
        room.live = 1;
        room.next = 160;
        room.status_next = 165;
        room.red_next = 170;
        let old = Config::default();
        let mut cfg = Config { idle_enabled: true, offline_red: true, ..old.clone() };
        reschedule(&mut room, &old, &cfg, 120);
        assert_eq!((room.next, room.status_next, room.red_next), (160, 165, 170));
        cfg.red_poll_seconds = 30;
        reschedule(&mut room, &old, &cfg, 120);
        assert_eq!((room.next, room.status_next, room.red_next), (160, 165, 140));
        room.hint(false, 120);
        cfg.poll_seconds = 120;
        reschedule(&mut room, &old, &cfg, 120);
        assert_eq!(room.next, 0);
        room.live = 0;
        reschedule(&mut room, &cfg, &old, 120);
        assert_eq!(room.red_next, u64::MAX);
        reschedule(&mut room, &old, &cfg, 120);
        assert_eq!(room.red_next, 0);
    }

    // 同账本版本下先越过截止再回拨时间，缓存仍应可用；切账号或版本则重建，中奖终态不阻止闲置。
    #[test]
    fn running_rooms_expire_without_rescanning_and_follow_account_changes() {
        let row = |uid, end, status: &str| Record { uid, room: 7, end, status: status.into(),
            kind: "red".into(), id: end, title: String::new(), detail: String::new(), updated: 1, info: Default::default() };
        let rows = [row(1, 20, "joined"), row(1, 10, "skipped"), row(1, 40, "win"), row(2, 50, "found")];
        let mut running = RunningRooms::default();
        running.update(&rows, 1, 0);
        assert!(running.active(7, 19));
        assert!(!running.active(7, 20));
        assert!(running.active(7, 12));
        running.update(&rows, 2, 0);
        assert!(running.active(7, 40));
        running.update(&[], 2, 1);
        assert!(!running.active(7, 40));
    }

    // 无红包静默时长和无进行中活动须同时成立。重复扫描不推迟已排好的低频查询，重新活跃则立即唤醒。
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
