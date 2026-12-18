//! 开播时间只使用服务端场次时间，时区测试不依赖测试机器的区域设置。
use super::{apply_room_info, batch_room_info, changed_rooms, refresh_rooms, room_info, room_live_time_in, Room, RoomInfo};
use crate::model::{Config, View};
use serde_json::json;
use std::{collections::HashMap, sync::{Arc, Mutex}};

#[test]
fn live_time_cst_and_unix_seconds_follow_explicit_local_zone() {
    for (zone, expected) in [
        ("UTC", "2024-01-01 00:00:00"),
        ("Asia/Shanghai", "2024-01-01 08:00:00"),
        ("America/New_York", "2023-12-31 19:00:00"),
    ] {
        let zone = jiff::tz::TimeZone::get(zone).unwrap();
        for value in [json!("2024-01-01 08:00:00"), json!(1704067200), json!(" 1704067200 ")] {
            assert_eq!(room_live_time_in(&value, &zone).as_deref(), Some(expected), "{value}");
        }
    }
    let new_york = jiff::tz::TimeZone::get("America/New_York").unwrap();
    assert_eq!(room_live_time_in(&json!("2024-07-01 08:00:00"), &new_york).as_deref(), Some("2024-06-30 20:00:00"));
}

#[test]
fn live_time_rejects_missing_zero_invalid_and_out_of_range_values() {
    let zone = jiff::tz::TimeZone::UTC;
    for value in [
        json!(null), json!(false), json!({}), json!([]), json!(0), json!(-1), json!(1.5),
        json!(""), json!(" "), json!("0"), json!("-1"), json!("1704067200ms"),
        json!("0000-00-00 00:00:00"), json!("0000-01-01 00:00:00"),
        json!("2023-02-29 08:00:00"), json!("2024-01-01 24:00:00"),
        json!("2024-1-01 08:00:00"), json!("2024-01-01T08:00:00"),
        json!("2024-01-01 08:00:00+08:00"), json!(i64::MAX), json!(u64::MAX),
    ] {
        assert_eq!(room_live_time_in(&value, &zone), None, "must reject {value}");
    }
    assert_eq!(room_live_time_in(&json!("2024-02-29 08:00:00"), &zone).as_deref(), Some("2024-02-29 00:00:00"));
}

fn info(id: u64, anchor: u64, live: u64, time: Option<&str>) -> RoomInfo {
    RoomInfo { id, anchor, live, name: "主播".into(), title: None, live_time: time.map(str::to_owned) }
}

#[test]
fn live_time_initial_refresh_offline_and_identity_transitions() {
    let cfg = Config::default();
    let mut room = Room::new(631);
    assert_eq!(room.live_time, None);
    apply_room_info(&mut room, info(41682, 77, 1, Some("2024-01-01 08:00:00")), &cfg, 100);
    assert_eq!(room.live_time.as_deref(), Some("2024-01-01 08:00:00"), "首次查询已开播也显示场次时间");
    apply_room_info(&mut room, info(41682, 77, 1, None), &cfg, 101);
    assert_eq!(room.live_time.as_deref(), Some("2024-01-01 08:00:00"), "同场次缺字段不抹掉已知时间");
    apply_room_info(&mut room, info(41682, 77, 1, Some("2024-01-02 09:00:00")), &cfg, 102);
    assert_eq!(room.live_time.as_deref(), Some("2024-01-02 09:00:00"));
    for live in [0, 2] {
        apply_room_info(&mut room, info(41682, 77, live, Some("2024-01-02 09:00:00")), &cfg, 103);
        assert_eq!(room.live_time, None, "下播/轮播不能显示旧场次");
        apply_room_info(&mut room, info(41682, 77, 1, None), &cfg, 104);
        assert_eq!(room.live_time, None, "重开无时间不能继承上场或本机发现时间");
    }
    for (id, anchor) in [(41682, 78), (999, 78)] {
        let previous = info(room.id, room.anchor, 1, Some("2024-01-03 10:00:00"));
        apply_room_info(&mut room, previous, &cfg, 105);
        apply_room_info(&mut room, info(id, anchor, 1, None), &cfg, 106);
        assert_eq!(room.live_time, None, "换主播/换房必须清空旧时间");
    }
}

#[test]
fn live_time_batch_fallback_and_time_only_snapshot_revision() {
    let cfg = Config::default();
    let mut room = Room::new(631);
    let batch = json!({"by_room_ids":{"41682":{"room_id":41682,"short_id":631,"uid":77,"live_status":1,"live_time":"2024-01-01 08:00:00"}}});
    let batch_info = batch_room_info(&batch, &room).unwrap();
    let fallback = room_info(&json!({"room_id":41682,"uid":77,"live_status":1,"live_time":1704067200})).unwrap();
    assert!(batch_info.live_time.is_some());
    assert_eq!(batch_info.live_time, fallback.live_time, "批量CST和room_init秒时间应一致");
    apply_room_info(&mut room, batch_info, &cfg, 100);
    let shared = Arc::new(Mutex::new(View::default()));
    refresh_rooms(&shared, &[room.clone()]);
    let (before_rooms, before_revision, before_rooms_revision) = {
        let view = shared.lock().unwrap();
        (view.rooms.clone(), view.revision, view.rooms_revision)
    };
    let saved = before_rooms.iter().map(|row| (row.source, row.clone())).collect::<HashMap<_, _>>();
    refresh_rooms(&shared, &[room.clone()]);
    assert_eq!(shared.lock().unwrap().rooms_revision, before_rooms_revision);
    room.live_time = Some("2024-01-02 09:00:00".into());
    refresh_rooms(&shared, &[room]);
    let after = shared.lock().unwrap();
    assert_eq!(after.rooms_revision, before_rooms_revision + 1);
    assert_eq!(after.revision, before_revision + 1);
    assert_eq!(after.rooms[0].live_time.as_deref(), Some("2024-01-02 09:00:00"));
    assert!(changed_rooms(&after.rooms, &saved).is_empty(), "时间变化不重复持久化主播资料");
}
