use super::{Config, LogBuffer, LogEvent::*, RequestKind::*, View, BYTE_BUDGET};
use crate::settings::{self, SettingKind, LOG_SECTIONS, SETTINGS};
use std::{sync::Arc, time::{Duration, Instant}};

#[test]
fn settings_cover_each_section_and_roundtrip_legacy_choices() {
    let old = r#"{"rooms":[8],"log_discovery":false,"log_skipped":false,"log_room_events":false,"log_auto_scroll":false,"log_limit":88}"#;
    let mut cfg = crate::store::import(old).unwrap();
    assert!(!cfg.log_discovery && !cfg.log_skipped && !cfg.log_room_events && !cfg.log_auto_scroll);
    assert_eq!(cfg.log_limit, 88);
    assert_eq!(cfg.db_log_retention_days, 30);
    assert!(!cfg.log_requests && !cfg.log_queue && !cfg.log_responses);
    let defs = settings::group_indices("日志");
    assert_eq!(SETTINGS[defs[0]].key, "log_level");
    for &section in LOG_SECTIONS {
        assert!(defs.iter().any(|&i| SETTINGS[i].section == Some(section)));
    }
    for &i in &defs {
        let def = &SETTINGS[i];
        if def.key != "log_level" { assert!(LOG_SECTIONS.contains(&def.section.unwrap())); }
        let input = match def.kind {
            SettingKind::Bool if def.default == "true" => "false",
            SettingKind::Bool => "true",
            SettingKind::Choice { .. } => "important",
            SettingKind::Number { .. } => "500",
            _ => unreachable!(),
        };
        settings::set(&mut cfg, def.key, input).unwrap();
        assert_eq!(settings::get(&cfg, def.key).unwrap(), input);
    }
    let wrapped = serde_json::json!({"config": &cfg});
    let read = crate::store::import(&wrapped.to_string()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), wrapped["config"]);
    for field in [r#""log_level":"off""#, r#""log_join":0"#, r#""log_detail_limit":255"#, r#""log_detail_limit":32769"#] {
        assert!(crate::store::import(&format!(r#"{{"rooms":[],{field}}}"#)).is_err());
    }
}

#[test]
fn retention_limits_validate_old_and_new_configs() {
    let mut cfg = crate::store::import(r#"{"rooms":[],"log_limit":2000}"#).unwrap();
    assert_eq!((cfg.log_limit, cfg.db_log_retention_days, cfg.history_retention_days), (2000, 30, 0));
    settings::set(&mut cfg, "log_limit", "10000").unwrap();
    for days in [3650, 0] {
        settings::set(&mut cfg, "db_log_retention_days", &days.to_string()).unwrap();
        let read = crate::store::import(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!((read.log_limit, read.db_log_retention_days), (10000, days));
    }
    for (key, value) in [("log_limit", 10001), ("log_limit", 19), ("db_log_retention_days", 3651), ("db_log_retention_days", -1)] {
        assert!(settings::set(&mut cfg, key, &value.to_string()).is_err());
        let invalid = serde_json::json!({"rooms":[], (key): value});
        assert!(crate::store::import(&invalid.to_string()).is_err());
    }
    assert_eq!((cfg.log_limit, cfg.db_log_retention_days), (10000, 0));
}

#[test]
fn bulk_trim_preserves_priority_order_and_byte_count() {
    let mut view = View::default();
    let mut cfg = Config { log_limit: 10000, log_requests: true, log_smart_retention: true, ..Default::default() };
    view.configure_logs(Arc::new(cfg.clone()));
    for n in 0..10001 {
        let event = match n % 3 { 0 => Win, 1 => Start(Poll), _ => Monitor };
        view.event(event, n.to_string());
    }
    assert_eq!(view.logs.len(), 10000);
    assert!(view.logs[0].ends_with("] 0") && view.logs[1].ends_with("] 2"));
    cfg.log_limit = 20;
    view.configure_logs(Arc::new(cfg));
    assert_eq!(view.logs.len(), 20);
    for (entry, n) in view.logs.iter().zip((9942..=9999).step_by(3)) {
        assert_eq!(entry.event, Win);
        assert!(entry.ends_with(&format!("] {n}")));
    }
    assert_eq!(view.logs.bytes, view.logs.iter().map(|e| e.len()).sum::<usize>());
}

#[test]
fn editor_dependencies_explain_disabled_controls_without_changing_their_values() {
    let inactive = |key, level, active: &[&str]| {
        let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
        settings::log_inactive_reason(def, level, |k| active.contains(&k)).is_some()
    };
    assert!(inactive("log_discovery", "important", &["log_running"]));
    assert!(!inactive("log_join", "important", &["log_running"]));
    assert!(inactive("log_join", "all", &[]));
    assert!(inactive("log_requests", "normal", &[]));
    assert!(inactive("log_request_end", "all", &["log_responses"]));
    assert!(!inactive("log_network_result", "all", &["log_queue"]));
    assert!(inactive("log_response_summary", "all", &[]));
    assert!(inactive("log_detail_limit", "all", &[]));
    assert!(!inactive("log_detail_limit", "important", &["log_detail_limit_enabled"]));
}

#[test]
fn levels_filter_future_events_without_touching_warnings_wins_or_follow_results() {
    let mut view = View::default();
    view.event(Discovery, "before");
    let mut cfg = Config { log_requests: true, log_responses: true, log_queue: true, log_level: "normal".into(), ..Default::default() };
    assert!(Discovery.enabled(&cfg));
    assert!(!Start(Poll).enabled(&cfg) && !Response(Result).enabled(&cfg) && !Queue(Write).enabled(&cfg));
    cfg.log_level = "important".into();
    assert!(Join.enabled(&cfg) && !Discovery.enabled(&cfg));
    cfg.log_running = false;
    view.configure_logs(Arc::new(cfg));
    let revision = view.revision;
    for event in [Monitor, Discovery, Join, Skipped, Room, RoomStatus, Ended, Medal, End(Write)] {
        view.event_with(event, |_| -> String { panic!("filtered messages should stay lazy") });
    }
    assert_eq!(view.revision, revision);
    for event in [Win, Follow, Always] { view.event(event, "相同正文"); }
    assert_eq!(view.logs.len(), 4);
    assert!(view.logs[0].ends_with("before"));
    assert_eq!(view.records_revision, 0);
}

#[test]
fn event_switches_and_request_stages_are_independent() {
    let mut cfg = Config { log_requests: true, log_request_start: false, log_network_poll: false,
        log_queue: true, log_responses: true, log_room_status: true, log_room_events: false,
        log_join: false, log_medal: false, log_ended: true, ..Default::default() };
    for event in [Room, Join, Medal, Start(Write), Queue(Poll), End(Poll), Response(Poll)] {
        assert!(!event.enabled(&cfg), "{event:?}");
    }
    for event in [RoomStatus, Ended, Discovery, End(Write), Queue(Result), Response(Result)] {
        assert!(event.enabled(&cfg), "{event:?}");
    }
    cfg.log_running = false;
    cfg.log_requests = false;
    assert!(Response(Write).enabled(&cfg) && !End(Write).enabled(&cfg));
    cfg.log_network_result = false;
    assert!(!Response(Result).enabled(&cfg) && !Queue(Result).enabled(&cfg));
}

#[test]
fn merge_preserves_anchor_and_counts_only_consecutive_diagnostics_in_window() {
    let mut logs = LogBuffer::default();
    let now = Instant::now();
    for (id, at) in [(1, 0), (2, 30), (3, 45), (4, 76)] {
        logs.push(Start(Poll), "A] B", id, now + Duration::from_secs(at), None);
    }
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].id, 1);
    assert!(logs[0].ends_with("A] B  ×3"));
    for (id, event) in [(5, Start(Result)), (6, Always), (7, Always), (8, Start(Poll))] {
        logs.push(event, "A] B", id, now + Duration::from_secs(77), None);
    }
    assert_eq!(logs.len(), 6);
    assert_eq!(logs.bytes, logs.iter().map(|e| e.len()).sum::<usize>());
}

#[test]
fn priority_keeps_important_rows_under_load_and_respects_hot_limit_changes() {
    let mut view = View::default();
    let mut cfg = Config { log_smart_retention: true, log_requests: true, ..Default::default() };
    view.configure_logs(Arc::new(cfg.clone()));
    view.event(Win, "keep");
    for n in 0..20 { view.event(Start(Poll), n.to_string()); }
    for n in 0..19 { view.event(Join, n.to_string()); }
    cfg.log_limit = 20;
    view.configure_logs(Arc::new(cfg.clone()));
    view.event(Start(Poll), "extra");
    assert_eq!(view.logs.len(), 20);
    assert!(view.logs[0].ends_with("keep"));
    assert!(view.logs.iter().all(|e| matches!(e.event, Win | Join)));
    cfg.log_smart_retention = false;
    view.configure_logs(Arc::new(cfg));
    view.event(Discovery, "latest");
    assert_eq!(view.logs[0].event, Join);
    assert!(view.logs.back().unwrap().ends_with("latest"));
}

#[test]
fn unicode_limit_applies_to_new_rows_and_total_bytes_stay_bounded() {
    let mut view = View::default();
    let mut cfg = Config { log_detail_limit: 256, ..Default::default() };
    view.configure_logs(Arc::new(cfg.clone()));
    let body = "字🙂".repeat(128);
    view.event(Monitor, &body);
    view.event(Monitor, format!("{body}后"));
    assert!(view.logs[0].ends_with(&body));
    assert_eq!(view.logs[1].split_once("] ").unwrap().1.chars().count(), 256);
    assert!(view.logs[1].ends_with("字…"));
    cfg.log_detail_limit_enabled = false;
    view.configure_logs(Arc::new(cfg));
    view.event(Monitor, format!("{body}后"));
    assert!(view.logs[2].ends_with('后'));
    let long = "a".repeat(BYTE_BUDGET / 8);
    for _ in 0..9 { view.event(Monitor, &long); }
    assert_eq!(view.logs.len(), 7);
    assert!(view.logs.bytes <= BYTE_BUDGET);
}
