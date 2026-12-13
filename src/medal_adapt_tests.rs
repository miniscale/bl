//! 复用工作器回环服务，验证快捷入口、明细同步及批次统计。
use super::*;

fn wall(list: Value) -> (&'static str, Value) {
    (WALL, json!({"code":0,"data":{"list":list}}))
}

#[tokio::test]
async fn quick_like_ignores_draft_and_distinguishes_reasons_for_skipping() {
    let (endpoint, server) = server(vec![
        nav(7),
        wall(json!([
            {"target_id":9,"live_status":1,"room_id":8},
            {"target_id":10,"live_status":1,"room_id":11},
            {"target_id":11,"live_status":1},
            {"target_id":12,"live_status":1,"room_id":13}
        ])),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
        ),
        (DETAIL, json!({"code":0,"data":{"task_info":[]}})),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = now();
        state.selected = [12].into();
        state.saved_selection = Some(Arc::new([9, 10, 11].into()));
    }
    worker.run(Action::LikeSaved, 7, [12].into()).await.unwrap();
    let requests = server.join().unwrap();
    assert!(requests[2].contains("target_id=9&") && requests[3].contains("target_id=10&"));
    let state = worker.state.lock().unwrap();
    assert_eq!(state.selected, [12].into());
    assert!(state.medals[3].note.is_empty());
    assert!(state.medals[2].note.contains("缺少房间号"));
    let s = &state.stats;
    assert_eq!((s.total, s.skipped, s.failed, s.sent), (2, 2, 0, 0));
    assert_eq!((s.already_done, s.missing_task, s.missing_room), (1, 1, 1));
    assert!(s.summary().contains("缺房间号 1 位"));
}

#[tokio::test]
async fn quick_like_never_uses_live_defaults_or_draft_as_saved_selection() {
    for saved in [None, Some(Arc::new(BTreeSet::new()))] {
        let (endpoint, server) = server(vec![
            nav(7),
            wall(json!([
                {"target_id":9,"live_status":1,"room_id":8}
            ])),
        ]);
        let mut worker = worker(endpoint);
        {
            let mut state = worker.state.lock().unwrap();
            state.cached_at = Some(1);
            state.selected = [9].into();
            state.saved_selection = saved;
        }
        let error = worker
            .run(Action::LikeSaved, 7, [9].into())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("保存"));
        assert_eq!(server.join().unwrap().len(), 2);
        let state = worker.state.lock().unwrap();
        assert_eq!((state.stats.total, state.stats.sent), (0, 0));
    }
}

#[test]
fn cold_quick_like_restores_only_the_verified_accounts_saved_hosts_and_options() {
    let cache = TestCache::new();
    let saved = MedalState {
        uid: 7,
        refreshed_at: 123,
        sync_details: true,
        auto_like: true,
        medals: vec![Medal {
            anchor: 9,
            ..Default::default()
        }],
        saved_selection: Some(Arc::new([9].into())),
        ..Default::default()
    };
    save_cache_to(&saved, &cache.0).unwrap();
    let (endpoint, server) = server(vec![
        nav(7),
        wall(json!([
            {"target_id":9,"live_status":1,"room_id":8},
            {"target_id":10,"live_status":1,"room_id":11}
        ])),
        (DETAIL, json!({"code":0,"data":{"task_info":[]}})),
    ]);
    let mut worker = worker(endpoint);
    worker.cache_dir = cache.0.clone();
    worker.state = SharedMedals::default();
    let mut runner = MedalRunner::start_in(
        worker.api.clone(),
        worker.state.clone(),
        Default::default(),
        Action::LikeSaved,
        cache.0.clone(),
    )
    .unwrap();
    runner.thread.take().unwrap().join().unwrap();
    assert!(server.join().unwrap()[2].contains("target_id=9&"));
    {
        let state = worker.state.lock().unwrap();
        assert_eq!((state.uid, state.stats.missing_task), (7, 1));
        assert!(state.sync_details && state.auto_like_enabled() && !state.running);
    }
    // 无缓存账号必须清空前一个账号的开关和选择，切回后按原账号恢复。
    worker.restore_cache(8);
    {
        let state = worker.state.lock().unwrap();
        assert!(!state.sync_details && !state.auto_like);
        assert!(state.saved_selection.is_none() && state.selected.is_empty());
    }
    worker.restore_cache(7);
    let state = worker.state.lock().unwrap();
    assert_eq!(state.uid, 7);
    assert!(state.sync_details && state.auto_like_enabled());
    assert_eq!(state.selected, [9].into());
}

#[tokio::test]
async fn refresh_syncs_only_selected_positive_free_rows_and_keeps_going_after_failure() {
    let snapshot = wall(json!([
        {"target_id":9}, {"target_id":10}, {"target_id":11}, {"target_id":12}, {"target_id":13}
    ]));
    let (endpoint, server) = server(vec![
        nav(7),
        snapshot.clone(),
        nav(7),
        snapshot,
        (DETAIL, json!({"code":-400})),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[],"free_intimacy":6}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = now();
        state.selected = [9, 10, 11, 12].into();
        state.medals = [Some(3), Some(0), None, Some(5), Some(7)]
            .into_iter()
            .enumerate()
            .map(|(index, free)| Medal {
                anchor: 9 + index as u64,
                free,
                ..Default::default()
            })
            .collect();
    }
    worker
        .run(Action::Refresh, 7, Default::default())
        .await
        .unwrap();
    worker.state.lock().unwrap().sync_details = true;
    worker
        .run(Action::Refresh, 7, Default::default())
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert!(requests[4].contains("target_id=9&") && requests[5].contains("target_id=12&"));
    let state = worker.state.lock().unwrap();
    assert!(state.medals[0].note.contains("-400"));
    assert_eq!(state.medals[0].free, Some(3));
    assert_eq!(state.medals[3].free, Some(6));
    assert!(state.status.contains("成功 1 / 失败 1 / 未执行 0"));
}

#[tokio::test]
async fn detail_cooldown_leaves_remaining_hosts_unattempted() {
    let (endpoint, server) = server(vec![(DETAIL, json!({"code":-352}))]);
    let worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.sync_details = true;
        state.selected = [9, 10].into();
        state.medals = [9, 10]
            .map(|anchor| Medal {
                anchor,
                free: Some(1),
                ..Default::default()
            })
            .into();
    }
    worker.sync_selected_details().await.unwrap();
    assert_eq!(server.join().unwrap().len(), 1);
    let state = worker.state.lock().unwrap();
    assert!(state.status.contains("失败 1 / 未执行 1") && state.status.contains("冷却"));
    assert!(state.medals[0].note.contains("-352") && state.medals[1].note.is_empty());
}

#[tokio::test]
async fn danmaku_acceptance_and_confirmation_require_separate_evidence() {
    // 仅剩最后一条，写入后立即核对详情，不进入多条弹幕的等待分支。
    let detail = |n| json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/3")}]}});
    for (code, after, accepted, confirmed, note) in [
        (0, detail(3), 1, 1, "已确认任务完成"),
        (0, detail(2), 1, 0, "尚未完成"),
        (0, json!({"code":-400}), 1, 0, "待确认"),
        (-400, detail(3), 0, 0, "失败"),
    ] {
        let (endpoint, server) = server(vec![
            nav(7),
            wall(json!([{"target_id":9,"live_status":0,"room_id":8}])),
            (DETAIL, detail(2)),
            (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
            ("/msg/send", json!({"code":code,"data":{}})),
            (DETAIL, after),
        ]);
        let mut worker = worker(endpoint);
        worker
            .run(Action::Danmaku("晚上好".into()), 7, [9].into())
            .await
            .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(
            requests.iter().filter(|r| r.starts_with("POST ")).count(),
            1
        );
        let state = worker.state.lock().unwrap();
        let s = &state.stats;
        assert_eq!((s.sent, s.accepted, s.confirmed), (1, accepted, confirmed));
        assert_eq!(s.rejected, usize::from(code != 0));
        assert_eq!((s.ok, s.failed), (accepted, 1 - accepted));
        assert!(
            state.medals[0].note.contains(note),
            "{}",
            state.medals[0].note
        );
    }
}

#[tokio::test]
async fn unknown_write_response_is_not_a_rejection_or_a_reason_to_retry() {
    let (endpoint, server) = server(vec![
        nav(7),
        wall(json!([{"target_id":9,"live_status":0,"room_id":8}])),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":"0/2"}]}}),
        ),
        (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
        ("/msg/send", json!({"data":{}})),
        (DETAIL, json!({"code":0,"data":{"task_info":[]}})),
    ]);
    let mut worker = worker(endpoint);
    worker
        .run(Action::Danmaku("早上好".into()), 7, [9].into())
        .await
        .unwrap();
    assert_eq!(
        server
            .join()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("POST "))
            .count(),
        1
    );
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.sent, state.stats.accepted, state.stats.rejected),
        (1, 0, 0)
    );
    assert!(state.stats.summary().contains("结果未知 1条"));
}

#[test]
fn cold_entry_checks_opt_in_but_manual_refresh_never_starts_a_like() {
    for (action, enabled, saved, should_check) in [
        (Action::Enter, false, true, false),
        (Action::Enter, true, false, false),
        (Action::Enter, true, true, true),
        (Action::Refresh, true, true, false),
    ] {
        let cache = TestCache::new();
        let state = MedalState {
            uid: 7,
            refreshed_at: 111,
            auto_like: enabled,
            saved_selection: Some(Arc::new(if saved { [9].into() } else { BTreeSet::new() })),
            medals: vec![Medal {
                anchor: 9,
                ..Default::default()
            }],
            ..Default::default()
        };
        save_cache_to(&state, &cache.0).unwrap();
        let mut responses = vec![
            nav(7),
            wall(json!([{"target_id":9,"live_status":1,"room_id":8}])),
        ];
        if should_check {
            responses.push((
                DETAIL,
                json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
            ));
        }
        let (endpoint, server) = server(responses);
        let shared = SharedMedals::default();
        let mut runner = MedalRunner::start_in(
            worker(endpoint).api,
            shared.clone(),
            Default::default(),
            action,
            cache.0.clone(),
        )
        .unwrap();
        runner.thread.take().unwrap().join().unwrap();
        assert_eq!(
            server.join().unwrap().len(),
            if should_check { 3 } else { 2 }
        );
        let snapshot = shared.lock().unwrap();
        assert_eq!(snapshot.stats.already_done, usize::from(should_check));
        assert_eq!(snapshot.stats.write_kind == "点赞", should_check);
        assert_eq!(snapshot.stats.sent, 0);
        assert_eq!(snapshot.auto_like_enabled(), enabled && saved);
    }
}

#[test]
fn malformed_known_tasks_do_not_replace_previous_detail_or_invent_a_deficit() {
    let mut medal = Medal {
        free: Some(3),
        task_day: 4,
        ..Default::default()
    };
    for task in [
        json!({"jump_type":"like"}),
        json!({"jump_type":"sendDanmu","sub_title":"进度未知","is_done":"?"}),
        json!({"jump_type":"watchLive","is_done":null}),
    ] {
        let data = json!({"free_intimacy":99,"today_feed":10,"task_info":[
            {"jump_type":"like","sub_title":"2/3"}, task
        ]});
        assert!(medal.apply_detail(&data, 5).is_err(), "{data}");
        assert_eq!(
            (medal.free, medal.feed_day, medal.task_day),
            (Some(3), 0, 4)
        );
        assert_eq!(medal.tasks, Tasks::default());
    }
    let tasks = parse_tasks(&json!({"task_info":[
        {"jump_type":"sendDanmu","is_done":0}, {"jump_type":"other"}
    ]}))
    .unwrap();
    assert_eq!(
        tasks.danmaku,
        Some(Progress {
            current: 0,
            target: 1,
            done: false
        })
    );
}

#[tokio::test]
async fn opted_in_entry_syncs_other_selected_hosts_without_repeating_like_details() {
    let (endpoint, server) = server(vec![
        nav(7),
        wall(json!([
            {"target_id":9,"room_id":8,"live_status":1,"medal_info":{"wearing_status":1}},
            {"target_id":10,"room_id":11,"live_status":0}
        ])),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
        ),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[],"free_intimacy":6}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = now();
        state.selected = [9, 10].into();
        state.saved_selection = Some(Arc::new([9].into()));
        state.auto_like = true;
        state.sync_details = true;
        state.medals = [9, 10]
            .map(|anchor| Medal {
                anchor,
                free: Some(4),
                lit: Some(true),
                ..Default::default()
            })
            .into();
    }
    worker
        .run(Action::Enter, 7, Default::default())
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert!(requests[2].contains("target_id=9&") && requests[3].contains("target_id=10&"));
    let state = worker.state.lock().unwrap();
    assert!(state.medals[0].wearing && state.medals[0].note.contains("已完成"));
    assert_eq!(state.medals[0].light_label(), "点亮·无法升级");
    assert_eq!(state.medals[1].free, Some(6));
    assert_eq!(state.stats.already_done, 1);
}
