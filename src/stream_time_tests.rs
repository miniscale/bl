//! 开关播观测与 SQLite 提交回归；只使用临时目录，不读真实账号。
use super::{load_cache, save_cache_to, Medal, MedalState};
use crate::{database, model::StreamTimes};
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
