//! 验证日志配置兼容、事件筛选、增量同步和内存边界。用可控时间检查重复诊断的合并条件。
use super::{Config, LogBuffer, LogEvent::*, RequestKind::*, View, BYTE_BUDGET};
use crate::settings::{self, SettingKind, LOG_SECTIONS, SETTINGS};
use std::{sync::Arc, time::{Duration, Instant}};

// 老配置缺少新增字段时沿用默认值；日志设置的每个分区都能读写，并拒绝非法类型或选项。
#[test]
fn settings_cover_each_section_and_roundtrip_legacy_choices() {
    let old = r#"{"rooms":[8],"log_discovery":false,"log_skipped":false,"log_room_events":false,"log_auto_scroll":false,"log_limit":88}"#;
    let mut cfg = crate::store::import(old).unwrap();
    assert!(!cfg.log_discovery && !cfg.log_skipped && !cfg.log_room_events && !cfg.log_auto_scroll);
    assert_eq!(cfg.log_limit, 88);
    assert_eq!(cfg.db_log_retention_days, 30);
    assert!(!cfg.log_requests && !cfg.log_queue && !cfg.log_responses);
    assert!(!cfg.log_response_persist);
    let defs = settings::group_indices("日志");
    assert_eq!(SETTINGS[defs[0]].key, "log_level");
    for &section in LOG_SECTIONS {
        assert!(defs.iter().any(|&i| SETTINGS[i].section == Some(section)));
    }
    for &i in &defs {
        let def = &SETTINGS[i];
        if def.key != "log_level" { assert!(LOG_SECTIONS.contains(&def.section.unwrap())); }
        let input = match def.kind {
            SettingKind::Bool => (def.default != "true").to_string(),
            SettingKind::Choice { .. } => "important".to_owned(),
            SettingKind::Number { max, .. } => max.to_string(),
            _ => unreachable!(),
        };
        settings::set(&mut cfg, def.key, &input).unwrap();
        assert_eq!(settings::get(&cfg, def.key).unwrap(), input);
    }
    let wrapped = serde_json::json!({"config": &cfg});
    let read = crate::store::import(&wrapped.to_string()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), wrapped["config"]);
    for field in [r#""log_level":"off""#, r#""log_join":0"#, r#""log_detail_limit":255"#, r#""log_detail_limit":32769"#] {
        assert!(crate::store::import(&format!(r#"{{"rooms":[],{field}}}"#)).is_err());
    }
}

// 兼容低于旧界面常用选项的合法行数，保存、导入、来回切换后仍保留用户原值。
#[test]
fn small_workbench_limits_can_be_saved_and_reselected() {
    for limit in [20, 88, 99] {
        let old = serde_json::json!({"rooms":[], "log_limit":limit, "db_log_retention_days":7});
        let mut cfg = crate::store::import(&old.to_string()).unwrap();
        assert_eq!(cfg.log_limit, limit);
        assert_eq!((cfg.db_log_retention_days, cfg.log_regular_days), (7, 30));
        for def in SETTINGS {
            let input = settings::get(&cfg, def.key).unwrap();
            settings::set(&mut cfg, def.key, &input).unwrap();
        }
        settings::set(&mut cfg, "log_space_mb", "250").unwrap();
        let mut saved = crate::store::import(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!((saved.log_limit, saved.log_space_mb), (limit, 250));
        assert!(settings::set(&mut saved, "log_limit", "19").is_err());
        assert_eq!(saved.log_limit, limit);
        settings::set(&mut saved, "log_limit", "100").unwrap();
        settings::set(&mut saved, "log_limit", &limit.to_string()).unwrap();
        assert_eq!(saved.log_limit, limit);
    }
}

// 关闭自动清理只改变行为，不放宽配置校验；越界设置失败后还要检查原值未被部分覆盖。
#[test]
fn runtime_log_settings_enforce_bounds_even_when_cleanup_is_off() {
    let mut cfg = Config { log_auto_clean: false, ..Default::default() };
    for (key, min, max) in [
        ("log_page_size", 50, 1000),
        ("log_regular_days", 0, u64::MAX as i128),
        ("log_important_days", 0, u64::MAX as i128),
        ("log_network_days", 1, u64::MAX as i128),
        ("log_space_mb", 50, 5000),
    ] {
        for value in [min, max, min - 1, max + 1] {
            let valid = (min..=max).contains(&value);
            let before = settings::get(&cfg, key).unwrap();
            let input = format!(r#"{{"rooms":[], "{key}":{value}, "log_auto_clean":false}}"#);
            assert_eq!(crate::store::import(&input).is_ok(), valid, "{input}");
            assert_eq!(settings::set(&mut cfg, key, &value.to_string()).is_ok(), valid, "{input}");
            assert_eq!(settings::get(&cfg, key).unwrap(), if valid { value.to_string() } else { before });
        }
    }
    assert!(!cfg.log_auto_clean);
    assert_eq!(cfg.db_log_retention_days, 30);
    for key in ["log_persist", "log_restore", "log_network_persist", "log_response_persist", "log_auto_clean"] {
        let input = serde_json::json!({"rooms":[], (key):1});
        assert!(crate::store::import(&input.to_string()).is_err());
        assert!(settings::set(&mut cfg, key, "1").is_err());
    }
}

// 运行时 validate 对存储参数做边界归一化；这里与设置入口直接拒绝非法输入的规则分开验证。
#[test]
fn runtime_log_config_normalizes_out_of_bounds_storage_values() {
    let mut cfg = Config {
        log_page_size: 0, log_regular_days: u64::MAX, log_important_days: u64::MAX,
        log_network_days: 0, log_space_mb: 0, ..Default::default()
    };
    cfg.validate().unwrap();
    assert_eq!((cfg.log_regular_days, cfg.log_important_days), (u64::MAX, u64::MAX));
    assert_eq!((cfg.log_page_size, cfg.log_network_days, cfg.log_space_mb), (50, 1, 50));
    cfg.log_page_size = usize::MAX;
    cfg.log_network_days = u64::MAX;
    cfg.log_space_mb = u64::MAX;
    cfg.validate().unwrap();
    assert_eq!((cfg.log_page_size, cfg.log_network_days, cfg.log_space_mb), (1000, u64::MAX, 5000));
}

// 同一字符上限须同时作用于单条日志、名单分段预算和配置归一化；关闭限长后名单仍有内部上界。
#[test]
fn detail_limits_match_settings_legacy_config_and_winner_segments() {
    use crate::model::{MAX_LOG_DETAIL_LIMIT, MIN_LOG_DETAIL_LIMIT};
    let mut view = View::default();
    for (value, expected) in [(0, MIN_LOG_DETAIL_LIMIT), (usize::MAX, MAX_LOG_DETAIL_LIMIT)] {
        let mut cfg = Config { log_detail_limit: value, ..Default::default() };
        assert!(settings::set(&mut cfg, "log_detail_limit", &value.to_string()).is_err());
        view.configure_logs(Arc::new(cfg.clone()));
        assert_eq!(view.winner_log_limit(), Some(expected));
        view.event(Monitor, "字".repeat(expected + 1));
        let body = view.logs.back().unwrap().split_once("] ").unwrap().1;
        assert_eq!(body.chars().count(), expected);
        assert!(body.ends_with('…'));
        cfg.validate().unwrap();
        assert_eq!(cfg.log_detail_limit, expected);
        settings::set(&mut cfg, "log_detail_limit", &expected.to_string()).unwrap();
        cfg.log_detail_limit_enabled = false;
        view.configure_logs(Arc::new(cfg));
        assert_eq!(view.winner_log_limit(), Some(MAX_LOG_DETAIL_LIMIT));
    }
}

// 日志内存行数、参与账本保留天数与历史保留天数是不同字段，旧配置迁移不能将它们混为一谈。
#[test]
fn retention_limits_validate_old_and_new_configs() {
    let mut cfg = crate::store::import(r#"{"rooms":[],"log_limit":2000}"#).unwrap();
    assert_eq!((cfg.log_limit, cfg.db_log_retention_days, cfg.history_retention_days), (2000, 30, 0));
    settings::set(&mut cfg, "log_limit", "10000").unwrap();
    for days in [3650, 3651, u64::MAX, 0] {
        settings::set(&mut cfg, "db_log_retention_days", &days.to_string()).unwrap();
        let read = crate::store::import(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!((read.log_limit, read.db_log_retention_days), (10000, days));
    }
    for (key, value) in [("log_limit", 10001), ("log_limit", 19), ("db_log_retention_days", -1)] {
        assert!(settings::set(&mut cfg, key, &value.to_string()).is_err());
        let invalid = serde_json::json!({"rooms":[], (key): value});
        assert!(crate::store::import(&invalid.to_string()).is_err());
    }
    assert_eq!((cfg.log_limit, cfg.db_log_retention_days), (10000, 0));
}

#[test]
fn reclaim_excess_capacity_preserves_log_content_and_sync_state() {
    let mut view = View::default();
    view.event(Win, "保留该记录");
    view.logs.entries.reserve(4096);
    let entries = view.logs.entries.clone();
    let version = view.logs.revision();
    let bytes = view.logs.retained_bytes();
    let capacity = view.logs.capacity();
    assert!(view.logs.reclaim_capacity());
    assert!(view.logs.capacity() < capacity);
    assert!(!view.logs.reclaim_capacity());
    assert_eq!(view.logs.entries, entries);
    assert_eq!(view.logs.revision(), version);
    assert_eq!(view.logs.retained_bytes(), bytes);
}

#[test]
fn incremental_log_rows_match_full_copy_after_merge_trim_and_restore() {
    let mut view = View::default();
    let mut cfg = Config { log_limit: 10000, log_requests: true, ..Default::default() };
    view.configure_logs(Arc::new(cfg.clone()));
    view.revision += super::MAX_LOG_LIMIT as u64;
    let mut rows = Vec::new();
    let mut previous = None;
    // 每次都以完整队列为基准，可同时发现旧行未删除、末行未刷新和恢复顺序颠倒。
    let mut check = |logs: &LogBuffer| {
        logs.sync_rows(&mut rows, previous);
        assert!(logs.iter().eq(rows.iter()));
        previous = Some(logs.revision());
    };
    view.event(Win, "keep");
    check(&view.logs);
    view.restore_logs(vec![super::Row { line: "old".into(), ..Default::default() }]);
    check(&view.logs);
    for n in 0..9998 { view.event(Monitor, n.to_string()); }
    check(&view.logs);
    view.event(Start(Poll), "same");
    check(&view.logs);
    view.event(Start(Poll), "same");
    view.event(Win, "new");
    check(&view.logs);
    cfg.log_smart_retention = true;
    cfg.log_limit = 20;
    view.configure_logs(Arc::new(cfg.clone()));
    check(&view.logs);
    cfg.log_smart_retention = false;
    view.configure_logs(Arc::new(cfg));
    for n in 0..25 { view.event(Monitor, n.to_string()); }
    check(&view.logs);
}

// 手动比较全量复制与增量刷新，同时对照逐项设置读写与批量草稿；一致性断言先于耗时输出。
#[test]
#[ignore = "离线性能对照，单独运行 --ignored --nocapture"]
fn compare_refresh_costs() {
    use std::hint::black_box;
    let cfg = Config { rooms: (1..=1000).collect(), log_limit: 10_000, ..Default::default() };
    let mut view = View::default();
    view.configure_logs(Arc::new(cfg.clone()));
    for n in 0..cfg.log_limit { view.event(Monitor, n.to_string()); }
    let mut full = view.logs.iter().cloned().collect::<Vec<_>>();
    let mut delta = full.clone();
    let mut totals = [Duration::ZERO; 4];
    for n in 0..200 {
        let previous = view.logs.revision();
        view.event(Monitor, format!("追加 {n}"));
        let start = Instant::now();
        if !full.iter().eq(view.logs.iter()) {
            full.clear();
            full.extend(view.logs.iter().cloned());
        }
        totals[0] += start.elapsed();
        let start = Instant::now();
        view.logs.sync_rows(&mut delta, Some(previous));
        totals[1] += start.elapsed();
        assert_eq!(full, delta);
    }
    for _ in 0..20 {
        let start = Instant::now();
        let mut old = cfg.clone();
        for def in SETTINGS {
            let value = settings::get(&cfg, def.key).unwrap();
            settings::set(&mut old, def.key, &value).unwrap();
        }
        totals[2] += start.elapsed();
        let start = Instant::now();
        let next = settings::draft(&cfg, settings::editor_values(&cfg)).unwrap();
        totals[3] += start.elapsed();
        assert_eq!(black_box(old), black_box(next));
    }
    eprintln!("10000 行更新 200 次，完整 {:?}，增量 {:?}。1000 间表单读写 20 次，逐项 {:?}，批量 {:?}",
        totals[0], totals[1], totals[2], totals[3]);
}

// 在满载队列里重复模拟单行溢出，隔离比较两条裁剪路径的锁内成本，不把准备数据计入耗时。
#[test]
#[ignore = "离线对照智能保留的锁内裁剪耗时，单独运行 --ignored --nocapture"]
fn compare_smart_trim_costs() {
    let limit = super::MAX_LOG_LIMIT;
    for bulk in [true, false] {
        let mut view = View::default();
        view.configure_logs(Arc::new(Config { log_limit: limit, log_smart_retention: true, ..Default::default() }));
        for n in 0..limit { view.event(Monitor, n.to_string()); }
        let shared = std::sync::Mutex::new(view);
        let mut elapsed = Duration::ZERO;
        for _ in 0..100 {
            let mut guard = shared.lock().unwrap();
            let logs = &mut guard.logs;
            let mut entry = logs.back().unwrap().clone();
            entry.id += 1;
            logs.bytes += entry.bytes();
            logs.entries.push_back(entry);
            let start = Instant::now();
            if bulk { logs.trim_smart_bulk(limit); } else { logs.trim_smart_one(); }
            elapsed += start.elapsed();
            assert_eq!(logs.len(), limit);
        }
        eprintln!("10000 行满载后单条淘汰 100 次，批量路径={bulk}，锁内裁剪合计 {elapsed:?}");
    }
}

// 用独立的“最早最低优先级”序列作基准，穿插策略切换和历史前插，联查裁剪、增量展示及字节记账。
#[test]
fn smart_overflow_matches_oldest_lowest_priority_after_restore_and_policy_changes() {
    let mut view = View::default();
    view.revision += super::MAX_LOG_LIMIT as u64;
    let mut cfg = Config { log_limit: 20, log_requests: true, log_smart_retention: true, ..Default::default() };
    view.configure_logs(Arc::new(cfg.clone()));
    let mut expected = Vec::new();
    let mut rows = Vec::new();
    let mut previous = None;
    for n in 0..160 {
        if n == 60 || n == 70 {
            cfg.log_smart_retention = n == 70;
            view.configure_logs(Arc::new(cfg.clone()));
        }
        if n == 120 {
            cfg.log_limit += 1;
            view.configure_logs(Arc::new(cfg.clone()));
            view.restore_logs(vec![super::Row { category: "网络".into(), line: "old".into(), ..Default::default() }]);
            expected.insert(0, (super::MAX_LOG_LIMIT as u64, End(Poll)));
        }
        let event = match n {
            0..=24 | 80..=119 => Win,
            _ if n % 5 == 0 => Start(Poll),
            _ if n % 3 == 0 => Win,
            _ => Monitor,
        };
        view.event(event, n.to_string());
        expected.push((view.revision, event));
        if expected.len() > cfg.log_limit {
            let oldest = if cfg.log_smart_retention {
                expected.iter().enumerate().min_by_key(|(_, (_, e))| e.priority()).unwrap().0
            } else { 0 };
            expected.remove(oldest);
        }
        view.logs.sync_rows(&mut rows, previous);
        previous = Some(view.logs.revision());
        assert!(view.logs.iter().eq(rows.iter()));
        assert!(rows.iter().map(|row| (row.id, row.event)).eq(expected.iter().copied()));
        assert_eq!(view.logs.bytes, rows.iter().map(|row| row.bytes()).sum::<usize>());
    }
}

// 一次缩小到最低行数时，应先按优先级淘汰，保留下来的行仍按原顺序排列，累计字节也要同步扣减。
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

// 核对界面依赖说明的布尔判定，涵盖请求阶段、用途、摘要与落盘开关；不在此用例修改配置值。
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
    assert!(inactive("log_network_persist", "all", &[]));
    assert!(!inactive("log_network_persist", "all", &["log_persist"]));
    let required = ["log_persist", "log_network_persist", "log_responses"];
    assert!(!inactive("log_response_persist", "all", &required));
    assert!(inactive("log_response_persist", "normal", &required));
    assert!(inactive("log_response_persist", "all", &required[..2]));
    assert!(inactive("log_response_persist", "all", &required[1..]));
    assert!(inactive("log_response_persist", "all", &["log_persist", "log_network_persist", "log_responses", "log_response_summary"]));
    assert!(!inactive("log_space_mb", "important", &[]));
    assert!(!inactive("db_log_retention_days", "important", &[]));
}

// 配置只影响未来事件；被过滤时连消息闭包和版本递增都跳过，警告、中奖、关注结果始终可写。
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

// 运行日志总开关不能替代网络用途与阶段开关，关闭请求开始也不能连带关闭独立的响应诊断。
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
fn merge_preserves_anchor_and_counts_consecutive_diagnostics_in_window() {
    let mut logs = LogBuffer::default();
    let now = Instant::now();
    // 第二条恰好命中 30 秒边界。第三条距第一条已超时，但距第二条只有 15 秒。第四条才另起一行。
    for (id, at) in [(1, 0), (2, 30), (3, 45), (4, 76)] {
        logs.push_template(
            Start(Poll),
            "A] B",
            id,
            now + Duration::from_secs(at),
            None,
            None,
            None,
        );
    }
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].id, 1);
    assert!(logs[0].ends_with("A] B  ×3"));
    for (id, event) in [
        (5, Start(Result)),
        (6, Always),
        (7, Always),
        (8, Start(Poll)),
    ] {
        logs.push_template(
            event,
            "A] B",
            id,
            now + Duration::from_secs(77),
            None,
            None,
            None,
        );
    }
    assert_eq!(logs.len(), 6);
    assert_eq!(
        logs.bytes,
        logs.iter().map(|entry| entry.bytes()).sum::<usize>()
    );
}

#[test]
fn merge_requires_equal_request_templates() {
    let mut logs = LogBuffer::default();
    let now = Instant::now();
    for (id, template) in [(1, Some("GET ?a")), (2, Some("GET ?b")), (3, Some("GET ?b")), (4, None)] {
        let request = super::RequestInfo { id, encoding: "GET", endpoint: None, kind: Poll, fields: 1, lookup: Default::default() };
        logs.push_template(Start(Poll), "准备请求", id, now, Some(request), None, template.map(Arc::from));
    }
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0].request_template.as_deref(), Some("GET ?a"));
    assert_eq!(logs[1].request_template.as_deref(), Some("GET ?b"));
    assert_eq!(logs[1].id, 2);
    assert_eq!(logs[1].request.unwrap().id, 3);
    assert!(logs[1].ends_with("×2"));
    assert!(logs[2].request_template.is_none());
}

// 缩小容量后先淘汰网络诊断，重要行也受总额度约束；切回普通保留后恢复队首淘汰。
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

// 混合嵌套对象、数组、键名变体和敏感字符串，检查脱敏副本仍是合法 JSON，业务原值及安全字段不变。
#[test]
fn response_redaction_is_recursive_and_does_not_modify_the_original() {
    let original = serde_json::json!({"code":0,"data":[{"room_id":123,"title":"中文标题",
        "Access-Key":"private", "wbi_img":{"img_url":"private"}, "refreshToken":"private",
        "extra":["SESSDATA=private", "https://a.test/?sign=private", {"bili_jct":"private"}],
        "cookie":"private", "Authorization":"private", "CsRf":"private", "w_rid":"private"}]});
    let body = super::ResponseBody::sanitized(&original);
    assert!(!body.json().contains("private"));
    assert!(!format!("{body:?}").contains("中文标题"));
    assert_eq!(original["data"][0]["refreshToken"], "private");
    let clean: serde_json::Value = serde_json::from_str(body.json()).unwrap();
    assert_eq!(clean["data"][0]["room_id"], 123);
    assert_eq!(clean["data"][0]["title"], "中文标题");
}

// 在两种裁剪策略下反复合并与淘汰响应，校验共享正文仍逐行计费，切回摘要时立即丢弃新行正文。
#[test]
fn response_budget_includes_merges_eviction_and_live_settings() {
    // 每份正文已超过预算的八分之一，最多保留七条。共享同一份正文的多行也要分别计入预算。
    let body = super::ResponseBody::sanitized(&serde_json::json!({"text":"a".repeat(BYTE_BUDGET / 8)}));
    for smart in [true, false] {
        let mut view = View::default();
        let mut cfg = Config { log_responses: true, log_response_summary: false, log_smart_retention: smart, ..Default::default() };
        view.configure_logs(Arc::new(cfg.clone()));
        let mut req = super::RequestInfo { id: 1, encoding: "GET", endpoint: None, kind: Poll, fields: 1, lookup: Default::default() };
        assert!(view.wants_response_body(Poll));
        for id in 1..=10 {
            req.id = id;
            view.log_response(req, Some(body.clone()), |_| format!("响应 {}", id / 2));
            view.log_response(req, Some(body.clone()), |_| format!("响应 {}", id / 2));
        }
        assert_eq!(view.logs.len(), 6);
        for id in 11..=14 {
            req.id = id;
            view.log_response(req, Some(body.clone()), |_| format!("响应 {id}"));
        }
        assert_eq!(view.logs.len(), 7);
        assert!(view.logs.bytes <= BYTE_BUDGET);
        assert_eq!(view.logs.bytes, view.logs.iter().map(|row| row.len() + body.json().len()).sum::<usize>());
        cfg.log_response_summary = true;
        view.configure_logs(Arc::new(cfg));
        assert!(!view.wants_response_body(Poll));
        view.log_response(req, Some(body.clone()), |_| "仅摘要".into());
        assert!(view.logs.back().unwrap().response.is_none());
    }
}

#[test]
fn lottery_and_room_identifiers_make_only_their_request_rows_searchable() {
    use super::RequestInfo;
    let mut view = View::default();
    view.configure_logs(Arc::new(Config { log_requests: true, ..Default::default() }));
    let request = RequestInfo {
        id: 71, encoding: "POST · 表单", endpoint: Some("/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw"),
        kind: Write, fields: 8,
        lookup: super::RequestLookup { room_id: Some(41682), lottery_id: Some(29212676) },
    };
    view.event_with_request(Start(Write), Some(request), |_| "POST 红包参与 · 准备请求");
    let row = view.logs.front().unwrap();
    assert!(row.matches_keyword("29212676"));
    assert!(row.matches_keyword("41682"));
    assert!(!row.matches_keyword("SESSDATA"));
    assert!(row.matches_keyword("参数 8 项"));
    assert!(row.matches_keyword("redpocketdraw"));
    assert!(row.matches_keyword("post · 表单"));
    assert!(row.matches_keyword("请求 #71"));
    assert!(!row.contains("29212676") && !row.contains("41682"), "IDs are search metadata, not log message text");
}

// 用中文和表情区分字符上限与 UTF-8 字节预算，覆盖恰好等长、超出一字符和关闭限长三个分支。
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
