//! 开关播观测与 SQLite 提交回归；只使用临时目录，不读真实账号。
use super::{load_cache, save_cache_to, Medal, MedalState};
use crate::{api::Api, database, model::{StreamEvent, StreamTimes}};
use std::{path::PathBuf, time::{Duration, Instant}, sync::atomic::{AtomicU64, Ordering}};

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!("bili-stream-times-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Sandbox { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

#[test]
fn stream_times_only_record_confirmed_transitions() {
    let mut times = StreamTimes::default();
    for (old, new) in [(None, Some(1)), (None, Some(0)), (Some(1), None), (Some(1), Some(1)), (Some(0), Some(2)), (Some(2), Some(0)), (Some(3), Some(1))] {
        assert!(!times.observe(old, new, 100));
    }
    assert_eq!(times, StreamTimes::default());
    assert!(times.observe(Some(0), Some(1), 110));
    assert!(times.observe(Some(1), Some(2), 120));
    assert!(!times.observe(Some(1), Some(0), 119));
    assert!(!times.observe(Some(0), Some(1), 0));
    assert_eq!(times, StreamTimes { last_live: Some(110), last_offline: Some(120) });
}

#[test]
fn stream_times_ignore_first_stale_unknown_and_changed_room() {
    let at = Instant::now();
    let mut row = Medal { anchor: 9, room: 8, ..Default::default() };
    row.observe_live(8, Some(1), at, 100);
    assert_eq!(row.stream_times, StreamTimes::default());
    row.observe_live(8, Some(0), at + Duration::from_secs(1), 101);
    assert_eq!(row.stream_times.last_offline, Some(101));
    row.observe_live(8, Some(1), at, 200);
    assert_eq!(row.live, Some(0));
    row.observe_live(8, None, at + Duration::from_secs(2), 102);
    row.observe_live(8, Some(1), at + Duration::from_secs(3), 103);
    assert_eq!(row.stream_times.last_live, None);
    row.observe_live(88, Some(0), at + Duration::from_secs(4), 104);
    assert_eq!(row.stream_times.last_offline, Some(101));
}

#[test]
fn stream_times_wall_refresh_preserves_history_without_reviving_cached_live() {
    let at = Instant::now();
    let old = Medal { anchor: 9, room: 8, live: Some(1), live_at: Some(at), ..Default::default() };
    let mut wall = Medal { anchor: 9, room: 8, live: Some(0), ..Default::default() };
    wall.merge_stream_times(&old, at + Duration::from_secs(1), 101);
    assert_eq!(wall.stream_times.last_offline, Some(101));
    let newer = wall.clone();
    let mut late = Medal { anchor: 9, room: 8, live: Some(1), ..Default::default() };
    late.merge_stream_times(&newer, at, 102);
    assert_eq!(late.live, Some(0));
    assert_eq!(late.stream_times, newer.stream_times);
    let cached: Medal = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(cached.live_at.is_none());
    let mut offline = Medal { anchor: 9, room: 8, live: Some(0), ..Default::default() };
    offline.merge_stream_times(&cached, at + Duration::from_secs(2), 103);
    assert_eq!(offline.stream_times, StreamTimes::default());
    let mut moved = Medal { anchor: 9, room: 88, live: Some(0), ..Default::default() };
    moved.merge_stream_times(&old, at + Duration::from_secs(3), 104);
    assert_eq!(moved.stream_times, StreamTimes::default());
}

#[test]
fn stream_times_survive_reopen_and_stale_cache_save() -> anyhow::Result<()> {
    let dir = Sandbox::new();
    let mut state = MedalState { uid: 7, refreshed_at: 100, medals: vec![Medal {
        anchor: 9, room: 8, live: Some(1), stream_times: StreamTimes { last_live: Some(90), last_offline: Some(95) }, ..Default::default()
    }], ..Default::default() };
    save_cache_to(&state, &dir.0)?;
    state.medals[0].stream_times.last_offline = Some(150);
    save_cache_to(&state, &dir.0)?;
    state.medals[0].stream_times = StreamTimes::default();
    save_cache_to(&state, &dir.0)?;
    let restored = load_cache(&dir.0, 7)?.unwrap();
    assert_eq!(restored.medals[0].stream_times, StreamTimes { last_live: Some(90), last_offline: Some(150) });
    assert!(restored.medals[0].live.is_none() && restored.medals[0].live_at.is_none());
    let legacy: Medal = serde_json::from_str(r#"{"anchor":9,"room":8,"live":1}"#)?;
    assert_eq!(legacy.stream_times, StreamTimes::default());
    Ok(())
}

#[test]
fn stream_times_upgrade_old_database_and_roll_back_failed_transaction() -> anyhow::Result<()> {
    let dir = Sandbox::new();
    let db = database::open(&dir.0)?;
    db.execute("INSERT INTO medal_cache(uid,payload) VALUES('99',?1)", [b"retained".as_slice()])?;
    db.execute_batch("DROP TABLE stream_times;")?;
    drop(db);
    let db = database::open(&dir.0)?;
    assert_eq!(db.query_row("PRAGMA user_version", [], |row| row.get::<_, u64>(0))?, 1);
    assert_eq!(db.query_row("SELECT payload FROM medal_cache WHERE uid='99'", [], |row| row.get::<_, Vec<u8>>(0))?, b"retained");
    drop(db);
    let original = StreamTimes { last_live: Some(90), last_offline: Some(95) };
    database::save_medal_observations(&dir.0, 7, b"old", None, &[(9, original)])?;
    let db = database::open(&dir.0)?;
    db.execute_batch("CREATE TRIGGER fail_stream BEFORE INSERT ON stream_times WHEN new.anchor='10' BEGIN SELECT raise(ABORT,'test failure'); END;")?;
    drop(db);
    assert!(database::save_medal_observations(&dir.0, 7, b"new", Some(("test", "{}".into())), &[
        (9, StreamTimes { last_live: Some(100), last_offline: Some(110) }), (10, original)
    ]).is_err());
    assert_eq!(database::medal(&dir.0, 7)?.unwrap(), b"old");
    assert_eq!(database::stream_times(&dir.0, &[9])?[&9], original);
    let db = database::open(&dir.0)?;
    assert_eq!(db.query_row("SELECT count(*) FROM medal_tasks", [], |row| row.get::<_, u64>(0))?, 0);
    Ok(())
}

#[test]
fn stream_history_upgrade_never_invents_events_from_last_times() -> anyhow::Result<()> {
    let dir = Sandbox::new();
    let db = database::open(&dir.0)?;
    db.execute_batch("DROP TABLE stream_events; INSERT INTO stream_times VALUES ('9',100,110);")?;
    drop(db);
    // 只读详情即使先于首次写库，也不会尝试迁移或从摘要构造事件。
    assert_eq!(database::stream_history(&dir.0, 8, Some(9), 0, 10)?.total, 0);
    let times = StreamTimes { last_live: Some(100), last_offline: Some(110) };
    assert_eq!(database::stream_times_for_anchor(&dir.0, 9)?, Some(times));
    assert_eq!(database::stream_times_for_anchor(&dir.0, 10)?, None);
    let db = database::open_existing(&dir.0)?;
    assert_eq!(db.query_row("PRAGMA user_version", [], |row| row.get::<_, u64>(0))?, 1);
    assert_eq!(database::stream_times(&dir.0, &[9])?[&9], times);
    database::save_medal_observations(&dir.0, 7, b"{}", None, &[(9, times)])?;
    assert_eq!(db.query_row("SELECT count(*) FROM stream_events", [], |row| row.get::<_, usize>(0))?, 0);
    Ok(())
}

#[test]
fn stream_history_orders_ties_and_isolates_room_anchor_and_retention() -> anyhow::Result<()> {
    let dir = Sandbox::new();
    let mut db = database::open(&dir.0)?;
    let event = |anchor, room, live, observed_at| StreamEvent { seq: 0, anchor, room, live, observed_at };
    database::save_stream_events(&mut db, &[
        event(9, 8, true, 110), event(9, 8, false, 110), event(9, 8, true, 110),
        event(9, 8, false, 100), event(u64::MAX, 8, true, 120), event(9, u64::MAX, false, 130),
    ])?;
    // 抽奖和运行日志清理不会截断独立的开关播历史。
    database::maintenance(&mut db, 1, 1, 1_000_000)?;
    drop(db);
    let first = database::stream_history(&dir.0, 8, Some(9), 0, 2)?;
    assert_eq!((first.total, first.page), (4, 0));
    let last = database::stream_history(&dir.0, 8, Some(9), usize::MAX, 2)?;
    assert_eq!((last.total, last.page), (4, 1));
    let rows = first.rows.iter().chain(&last.rows).collect::<Vec<_>>();
    assert!(rows.iter().all(|e| (e.room, e.anchor) == (8, 9)));
    assert_eq!(rows.iter().map(|e| (e.observed_at, e.live)).collect::<Vec<_>>(),
        [(110, true), (110, false), (110, true), (100, false)]);
    assert!(rows[0].seq > rows[1].seq && rows[1].seq > rows[2].seq);
    let all = database::stream_history(&dir.0, 8, None, 0, 0)?;
    assert_eq!((all.total, all.rows.len(), all.rows[0].anchor), (5, 1, u64::MAX));
    assert_eq!(database::stream_history(&dir.0, u64::MAX, Some(9), 0, 10)?.total, 1);
    assert_eq!(database::stream_times(&dir.0, &[9])?[&9], StreamTimes { last_live: Some(110), last_offline: Some(130) });
    Ok(())
}

#[test]
fn stream_history_shared_observers_ignore_stale_unknown_and_changed_identity_and_retry_atomically() -> anyhow::Result<()> {
    let dir = Sandbox::new();
    let mut db = database::open(&dir.0)?;
    let api = Api::new(String::new(), Default::default())?;
    let wall = api.for_medals(Default::default())?;
    let start = Instant::now();
    let at = |i| start + Duration::from_millis(i);
    api.record_room(8, 9, 1, at(0)); // 首次已在直播
    wall.observe_stream(8, 9, Some(0), at(2), 100);
    api.record_room(8, 9, 1, at(1)); // 早于墙的迟到响应
    api.record_room(8, 9, 2, at(3)); // 轮播仍是离线
    api.record_room(8, 9, 1, at(4));
    api.record_room(8, 9, 1, at(4)); // 别名复用同一响应
    wall.observe_stream(8, 9, None, at(5), 110);
    wall.observe_stream(8, 9, Some(0), at(6), 120);
    wall.observe_stream(8, 10, Some(1), at(7), 130);
    wall.observe_stream(88, 10, Some(0), at(8), 140);
    wall.observe_stream(8, 9, Some(0), at(5), 145); // 换过主播后不能复活过期基线
    wall.observe_stream(8, 9, Some(1), at(9), 150);
    db.execute_batch("CREATE TRIGGER fail_summary BEFORE INSERT ON stream_times BEGIN SELECT raise(ABORT,'test failure'); END;")?;
    assert!(api.flush_stream_events(|events| database::save_stream_events(&mut db, events)).is_err());
    assert_eq!(database::stream_history(&dir.0, 8, None, 0, 10)?.total, 0);
    db.execute_batch("DROP TRIGGER fail_summary;")?;
    wall.flush_stream_events(|events| {
        assert_eq!(events.iter().map(|e| e.live).collect::<Vec<_>>(), [false, true]);
        api.record_room(8, 9, 0, at(10)); // 正在提交时仍可接收新事件
        database::save_stream_events(&mut db, events)
    })?;
    api.flush_stream_events(|events| database::save_stream_events(&mut db, events))?;
    wall.flush_stream_events(|_| panic!("不应重复提交"))?;
    let history = database::stream_history(&dir.0, 8, None, 0, 10)?;
    assert_eq!(history.rows.iter().map(|e| e.live).collect::<Vec<_>>(), [false, true, false]);
    assert_eq!(database::stream_history(&dir.0, 88, Some(10), 0, 10)?.total, 0);
    Ok(())
}
