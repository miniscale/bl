//! 复用工作器的回环服务，核对进页、手动刷新和快捷点赞如何使用账号偏好、已保存名单与勾选草稿。
//! 同时检查请求顺序、逐行提示和批次统计，以区分未入队、已跳过、写入被接受和已确认完成。
//! 这些用例承接工作器测试的账号、日期与回环桩；断言同时核对内存、磁盘和实际请求名单，防止只看汇总掩盖误提交。
use super::*;

fn wall(list: Value) -> (&'static str, Value) {
    // 只包装整墙接口外层结构，各用例显式给出主播状态和房间，避免桩默认值替真实逻辑补齐前置条件。
    (WALL, json!({"code":0,"data":{"list":list}}))
}

#[tokio::test]
async fn quick_like_ignores_draft_and_distinguishes_reasons_for_skipping() {
    // 保存的三人分别已完成、缺少任务、缺少房间号。前两人查完详情再跳过，第三人不入队，草稿中的第四人不参与。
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
    // 从未保存与明确保存空选择会影响初次勾选，但都不能让快捷入口使用当前草稿发起点赞。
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
    // 真实后台线程从空白内存恢复账号 7，随后切到无缓存账号再切回，验证偏好与名单不会串号。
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
    // 清空测试工作器自带的账号和墙，走真实线程的冷启动路径。等待线程结束后再检查账号偏好和收尾状态。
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
    // 两轮使用同一面墙，第二轮才开启同步。已选的零值、未知值以及未选的正值都不应引发额外查询。
    let snapshot = wall(json!([
        {"target_id":9}, {"target_id":10}, {"target_id":11}, {"target_id":12}, {"target_id":13}
    ]));
    let (endpoint, server) = server(vec![
        nav(7),
        snapshot.clone(),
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
    assert!(requests[3].contains("target_id=9&") && requests[4].contains("target_id=12&"));
    let state = worker.state.lock().unwrap();
    assert!(state.medals[0].note.contains("-400"));
    assert_eq!(state.medals[0].free, Some(3));
    assert_eq!(state.medals[3].free, Some(6));
    assert!(state.status.contains("成功 1 / 失败 1 / 未执行 0"));
}

#[tokio::test]
async fn detail_cooldown_leaves_remaining_hosts_unattempted() {
    // 与单个主播的普通查询错误区分开来。账号进入冷却后，后续主播没有发起请求，也不应留下失败提示。
    let (endpoint, server) = server(vec![(DETAIL, json!({"code":-412}))]);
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
    assert!(state.medals[0].note.contains("-412") && state.medals[1].note.is_empty());
}

#[tokio::test]
async fn danmaku_acceptance_and_confirmation_require_separate_evidence() {
    // 只留最后一条，排除多条间隔的影响。写入成功后详情可能滞后或查不到，写入被拒后看到满进度也不能归功于本次提交。
    let detail = |n| json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/3")}]}});
    for (code, after, accepted, confirmed, note) in [
        (0, detail(3), 1, 1, "已确认任务完成"),
        (0, detail(2), 1, 0, "尚未完成"),
        (0, json!({"code":-400}), 1, 0, "待确认"),
        (-400, detail(3), 0, 0, "失败"),
    ] {
        let mut replies = vec![
            nav(7),
            wall(json!([{"target_id":9,"live_status":0,"room_id":8}])),
            (DETAIL, detail(2)),
            (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
            ("/msg/send", json!({"code":code,"data":{}})),
            (DETAIL, after),
        ];
        if accepted == 1 {
            replies.push(wall(json!([{"target_id":9,"live_status":0,"room_id":8,
                "medal_info":{"level":8,"intimacy":42,"next_intimacy":100,"today_feed":12,"day_limit":20000}}])));
        }
        let (endpoint, server) = server(replies);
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
        assert_eq!(
            requests.iter().filter(|r| r.contains(WALL)).count(),
            1 + accepted
        );
        if accepted == 1 {
            let row = &state.medals[0];
            assert_eq!(
                (row.intimacy, row.today_feed, row.day_limit),
                (42, 12, 20000)
            );
            assert!(row.tasks.danmaku.as_ref().unwrap().done);
            assert_eq!(
                row.confirmed_danmaku(worker.day).is_some_and(|p| p.done),
                confirmed == 1
            );
        }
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
async fn intermediate_detail_updates_only_the_current_host_without_wall_and_never_regresses_rewards(
) {
    // 中间每次只读当前主播详情：同日同等级的奖励只增不减，字段缺失时保留已有值；跨日和升级由其他用例覆盖。
    // 此处用调用轨迹锁定只查当前主播，防止恢复为每次进度变化都额外补查整墙。
    let detail = |n, info| {
        (
            DETAIL,
            json!({"code":0,"data":{"medal_info":info,
        "task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/10")}]}}),
        )
    };
    let (endpoint, server) = server(vec![
        detail(
            7,
            json!({"level":7,"intimacy":97,"next_intimacy":100,"today_feed":7}),
        ),
        detail(8, json!({"today_feed":8})),
        detail(9, json!({"level":7,"intimacy":98,"today_feed":9})),
        detail(10, json!({})),
    ]);
    let worker = worker(endpoint);
    worker.detail(9).await.unwrap();
    {
        let state = worker.state.lock().unwrap();
        let row = &state.medals[0];
        assert_eq!(
            (
                row.anchor,
                row.level,
                row.intimacy,
                row.next_intimacy,
                row.today_feed
            ),
            (9, 7, 97, 100, 7)
        );
    }
    for (n, intimacy, feed) in [(8, 98, 8), (9, 99, 9), (10, 100, 10)] {
        worker.count_write(9, &Ok(()), true);
        let tasks = worker.read_detail(9).await.unwrap();
        assert_eq!(tasks.danmaku.unwrap().current, n);
        let state = worker.state.lock().unwrap();
        assert_eq!(state.medals.len(), 1);
        let row = &state.medals[0];
        assert_eq!(
            (
                row.anchor,
                row.level,
                row.intimacy,
                row.next_intimacy,
                row.today_feed
            ),
            (9, 7, intimacy, 100, feed)
        );
        assert_eq!((row.wall_day, row.task_day), (worker.day, worker.day));
        assert!(row.detail_verified);
    }
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests
        .iter()
        .all(|request| request.contains(DETAIL) && request.contains("target_id=9&")));
    assert!(requests.iter().all(|request| !request.contains(WALL)));
}

#[tokio::test]
async fn danmaku_floor_survives_stale_manual_wall_and_adopts_authoritative_reward_jump_once() {
    // 视频中今日获得可从6直接追到8：本地先显示7，权威读数8替换下限，不得再额外叠加成本地9。
    let info = |intimacy, feed| json!({"level":7,"intimacy":intimacy,"next_intimacy":100,"today_feed":feed,"day_limit":100000});
    let snapshot = |intimacy, feed| {
        wall(json!([{"target_id":9,"room_id":8,"live_status":0,"medal_info":info(intimacy, feed)}]))
    };
    let detail = |n, intimacy, feed| {
        (
            DETAIL,
            json!({"code":0,"data":{"medal_info":info(intimacy, feed),
        "task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/10")}]}}),
        )
    };
    let (endpoint, server) = server(vec![
        detail(3, 40, 6),
        snapshot(40, 6),
        snapshot(42, 8),
        detail(4, 42, 8),
    ]);
    let mut worker = worker(endpoint);
    worker.detail(9).await.unwrap();
    worker.count_write(9, &Ok(()), true);
    {
        let state = worker.state.lock().unwrap();
        let row = &state.medals[0];
        assert_eq!(
            (
                row.tasks.danmaku.as_ref().unwrap().current,
                row.intimacy,
                row.today_feed
            ),
            (4, 41, 7)
        );
    }
    worker.load_wall(7, false).await.unwrap();
    {
        let state = worker.state.lock().unwrap();
        let row = &state.medals[0];
        assert_eq!(
            (
                row.tasks.danmaku.as_ref().unwrap().current,
                row.intimacy,
                row.today_feed
            ),
            (4, 41, 7)
        );
        assert_eq!(row.confirmed_danmaku(worker.day).unwrap().current, 3);
    }
    worker.load_wall(7, false).await.unwrap();
    worker.detail(9).await.unwrap();
    let state = worker.state.lock().unwrap();
    let row = &state.medals[0];
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (4, 42, 8)
    );
    assert_eq!(row.confirmed_danmaku(worker.day).unwrap().current, 4);
    assert_eq!((state.stats.accepted, state.stats.confirmed), (1, 0));
    assert_eq!(server.join().unwrap().len(), 4);
}

#[tokio::test]
async fn like_upgrade_survives_delayed_wall_and_danmaku_upgrade_uses_wall() {
    // 点赞先在详情取得升级再遇旧墙，弹幕则仅在收尾墙取得升级；二者最终都必须保留新等级的完整进度。
    for like in [true, false] {
        let task = if like { "like" } else { "sendDanmu" };
        let before =
            json!({"level":7,"intimacy":99,"next_intimacy":100,"today_feed":10,"day_limit":20000});
        let after =
            json!({"level":8,"intimacy":2,"next_intimacy":150,"today_feed":13,"day_limit":20000});
        let snapshot = |info: &Value| {
            wall(
                json!([{"target_id":9,"live_status":u8::from(like),"room_id":8,"medal_info":info}]),
            )
        };
        let mut replies = vec![
            nav(7),
            snapshot(&before),
            (
                DETAIL,
                json!({"code":0,"data":{"task_info":[{"jump_type":task,"sub_title":"9/10"}]}}),
            ),
        ];
        let mut recheck = json!({"task_info":[{"jump_type":task,"sub_title":"10/10"}]});
        let action = if like {
            replies.extend([
                ("webHeartBeat", json!({"code":0})),
                ("likeReportV3", json!({"code":0})),
            ]);
            recheck["medal_info"] = after.clone();
            Action::Like
        } else {
            replies.extend([
                (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
                ("/msg/send", json!({"code":0,"data":{}})),
            ]);
            Action::Danmaku("晚上好".into())
        };
        replies.push((DETAIL, json!({"code":0,"data":recheck})));
        replies.push(snapshot(if like { &before } else { &after }));
        let (endpoint, server) = server(replies);
        let mut worker = worker(endpoint);
        worker.run(action, 7, [9].into()).await.unwrap();
        assert_eq!(server.join().unwrap().len(), 7);
        let state = worker.state.lock().unwrap();
        let row = &state.medals[0];
        assert_eq!((row.level, row.intimacy, row.next_intimacy), (8, 2, 150));
        assert_eq!((row.today_feed, row.day_limit), (13, 20000));
        assert!(row.got_feed_today(worker.day));
        assert_eq!(state.stats.confirmed, 1);
        assert!(row.note.contains("已确认任务完成"));
    }
}

#[tokio::test]
async fn unknown_write_response_is_not_a_rejection_or_a_reason_to_retry() {
    // 故意保留两条缺口并让首次响应缺少业务码。只允许一次提交和一次详情复查，汇总应保留这一条未知结果。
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
    assert_eq!(
        (state.medals[0].intimacy, state.medals[0].today_feed),
        (0, 0)
    );
    assert!(state.medals[0].local_danmaku_day.is_none());
}

#[test]
fn cold_entry_checks_opt_in_but_manual_refresh_never_starts_a_like() {
    // 用是否发生第三个请求（查询详情）判断是否进入点赞流程。详情统一返回已完成，避免把启动流程与实际写入混为一谈。
    let today = beijing_day(now());
    for (action, enabled, saved, completed_on, should_check) in [
        (Action::Enter, false, true, None, false),
        (Action::Enter, true, false, None, false),
        (Action::Enter, true, true, None, true),
        (Action::Enter, true, true, Some(today), false),
        (Action::Enter, true, true, Some(today - 1), true),
        (Action::Refresh, true, true, None, false),
    ] {
        let cache = TestCache::new();
        let state = MedalState {
            uid: 7,
            refreshed_at: 111,
            auto_like: enabled,
            saved_selection: Some(Arc::new(if saved { [9].into() } else { BTreeSet::new() })),
            medals: vec![Medal {
                anchor: 9,
                task_day: completed_on.unwrap_or_default(),
                tasks: Tasks {
                    like: completed_on.map(|_| Progress {
                        current: 1,
                        target: 1,
                        done: true,
                    }),
                    ..Default::default()
                },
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
    // 先放一个有效任务，再插入格式异常的已知类型。解析失败时连前面的任务、储存值和获得日期也要保持原样。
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
    // 主播 9 同时命中保存名单与当前勾选，只查一次。主播 10 只在草稿里，收尾补查其储存值即可。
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
