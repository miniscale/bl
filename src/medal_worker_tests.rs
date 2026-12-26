//! 用本地回环服务记录勋章工作器的请求顺序，覆盖暂停、冷却、整墙过期和写入前后的进度核对。
//! 直接调用工作器可单独验证业务判断。涉及首次加载、保存和账号隔离时，另用临时目录运行完整后台线程。
//! 预定路径和请求数用于发现额外读取、漏查或顺序偏移；控制钩子在请求读完与响应发回之间复现竞态。
use super::*;
use serde_json::json;
use std::io::Write;

// 按预定顺序校验请求路径并返回固定响应，不使用真实账号或在线接口。
fn server(responses: Vec<(&'static str, Value)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    server_with_hook(responses, |_| {})
}
fn server_with_hook(
    responses: Vec<(&'static str, Value)>,
    before_reply: impl Fn(&str) + Send + 'static,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    server_with_headers(responses, before_reply, "")
}
fn server_with_headers(
    responses: Vec<(&'static str, Value)>,
    before_reply: impl Fn(&str) + Send + 'static,
    like_headers: &'static str,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    // 每个响应使用独立连接；有限 accept/读取超时让缺请求或错误请求能明确失败，不无限等待服务线程。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (path, response) in responses {
            let start = std::time::Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(10) =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = crate::test_http::request(&mut stream).unwrap();
            assert!(
                request.lines().next().unwrap().contains(path),
                "unexpected request: {}",
                request.lines().next().unwrap()
            );
            requests.push(request);
            // 服务线程已读完请求，工作器还拿不到响应。此时改变暂停状态或墙的时间戳，可以稳定复现请求在途时的变化。
            before_reply(path);
            let headers = if path.ends_with("likeReportV3") {
                like_headers
            } else {
                ""
            };
            let body = response.to_string();
            let output = format!(
                "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(output.as_bytes()).unwrap();
        }
        requests
    });
    (endpoint, thread)
}
fn worker(endpoint: String) -> Worker {
    let cache = TestCache::new();
    // 默认只放账号和一位主播，不预填在线墙、房间或任务证据；各用例显式补齐自己要验证的前置条件。
    let stop = Arc::new(AtomicBool::new(false));
    // 预置 buvid3/buvid4 模拟登录会话已保存设备指纹，避免点赞前额外触发 SPI 请求打乱各用例的预定请求顺序。
    Worker {
        batch_log: Default::default(),
        api: Api::new(
            "DedeUserID=7; bili_jct=mock; buvid3=mock; buvid4=fixture-buvid4".into(),
            stop.clone(),
        )
        .unwrap()
        .with_test_endpoint(endpoint),
        state: Arc::new(Mutex::new(MedalState {
            uid: 7,
            medals: vec![Medal {
                anchor: 9,
                ..Default::default()
            }],
            ..Default::default()
        })),
        logs: Arc::new(Mutex::new(Default::default())),
        stop,
        paused: Arc::new(AtomicBool::new(false)),
        wake: Default::default(),
        pause_epoch: Default::default(),
        day: beijing_day(now()),
        cache_dir: cache.0.clone(),
        fast_steps: false,
        _test_cache: Some(cache),
    }
}
const ROOM: &str = "/room/v1/Room/getRoomInfoOld";
const DETAIL: &str = "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo";

#[test]
fn auto_danmaku_uses_saved_scope_and_resets_attempts_at_beijing_midnight() {
    let midnight = 40 * 86400 - 8 * 3600;
    let day = beijing_day(midnight);
    assert_eq!(beijing_day(midnight - 1), day - 1);
    let offline = |anchor, last_offline| Medal {
        anchor,
        live: Some(0),
        stream_times: crate::model::StreamTimes {
            last_offline,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut state = MedalState {
        uid: 7,
        auto_danmaku_enabled: true,
        last_message: "晚上好".into(),
        saved_selection: Some(Arc::new([1, 2, 3, 4, 5, 7, 8].into())),
        auto_danmaku_attempt_day: day - 1,
        auto_danmaku_attempted: [1].into(),
        medals: vec![
            offline(1, Some(midnight - 3600)),
            offline(2, Some(midnight - 3599)),
            offline(3, None),
            offline(4, Some(midnight - 5000)),
            offline(5, Some(midnight - 5000)),
            offline(6, Some(midnight - 5000)),
            offline(7, Some(midnight + 1)),
            offline(8, Some(midnight - 5000)),
        ],
        ..Default::default()
    };
    state.medals[3].stream_times.last_live = Some(midnight - 200);
    state.medals[4].live = Some(1);
    state.medals[7].task_day = day;
    state.medals[7].tasks.danmaku = Some(Progress {
        current: 1,
        target: 1,
        done: true,
    });
    assert_eq!(
        state.auto_danmaku_plan(day, midnight).unwrap().1,
        [1].into()
    );
    state.auto_danmaku_offline_seconds = 1800;
    assert_eq!(
        state.auto_danmaku_plan(day, midnight).unwrap().1,
        [1, 2].into()
    );
    state.auto_danmaku_attempt_day = day;
    assert_eq!(
        state.auto_danmaku_plan(day, midnight).unwrap().1,
        [2].into()
    );
}

#[test]
fn automatic_danmaku_stays_due_until_offline_threshold_is_reached() {
    let at = 50 * 86400 - 8 * 3600;
    let day = beijing_day(at);
    let mut state = MedalState {
        uid: 7,
        auto_danmaku_enabled: true,
        auto_danmaku_offline_seconds: 3600,
        last_message: "晚上好".into(),
        saved_selection: Some(Arc::new([9].into())),
        medals: vec![Medal {
            anchor: 9,
            live: Some(0),
            stream_times: crate::model::StreamTimes {
                last_offline: Some(at - 3599),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(state.auto_danmaku_plan(day, at).is_none());
    assert!(!state.danmaku_due(day, at));
    assert!(state.danmaku_due(day, at + 1));
    let mut ready = state.medals[0].clone();
    ready.anchor = 10;
    ready.stream_times.last_offline = Some(at - 3600);
    state.medals.push(ready);
    state.saved_selection = Some(Arc::new([9, 10].into()));
    assert_eq!(state.auto_danmaku_plan(day, at).unwrap().1, [10].into());
    state.auto_danmaku_attempt_day = day;
    state.auto_danmaku_attempted.insert(10);
    assert!(state.danmaku_due(day, at + 1));
    assert_eq!(state.auto_danmaku_plan(day, at + 1).unwrap().1, [9].into());
    assert!(!state.danmaku_due(day, at + 2));
    assert!(state.danmaku_due(day + 1, at + 86400));
}

#[test]
fn monitor_auto_like_queues_only_new_saved_live_observations() {
    let (endpoint, server) = server(vec![]);
    let api = worker(endpoint).api;
    let at = Instant::now();
    let row = |anchor, room| Medal {
        anchor,
        room,
        live: Some(0),
        live_at: Some(at - Duration::from_secs(1)),
        ..Default::default()
    };
    let day = beijing_day(now());
    let mut state = MedalState {
        uid: 7,
        refreshed_at: now(),
        auto_like: true,
        saved_selection: Some(Arc::new([9, 11].into())),
        medals: vec![row(9, 8), row(10, 20), row(11, 21)],
        ..Default::default()
    };
    state.medals[2].task_day = day;
    state.medals[2].tasks.like = Some(Progress {
        current: 1,
        target: 1,
        done: true,
    });
    for (room, anchor) in [(8, 9), (20, 10), (21, 11)] {
        api.record_room(room, anchor, 1, at);
    }
    state.merge_monitor(&api);
    assert_eq!(state.take_auto_likes(day), [9].into());
    state.merge_monitor(&api);
    assert!(state.take_auto_likes(day).is_empty());
    assert!(server.join().unwrap().is_empty());
}

#[tokio::test]
async fn monitor_auto_like_remembers_room_and_skips_preflight_wall() {
    // 过期墙上只有旧跳转号。监控已经给出本场直播证据，不逐人查房，也不为补号查墙。
    let (endpoint, server) = server(vec![
        nav(7),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/10"}]}}),
        ),
        ("webHeartBeat", json!({"code":0})),
        ("likeReportV3", json!({"code":0})),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":true}]}}),
        ),
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":9,"live_status":1}]}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    worker.fast_steps = true;
    let monitor = worker.api.clone();
    worker.api = monitor.for_medals(Default::default()).unwrap();
    let targets = {
        let mut state = worker.state.lock().unwrap();
        let today = beijing_day(now()) * 86400 - 8 * 3600;
        state.refreshed_at = (now() - 3600).max(today);
        state.auto_like = true;
        state.saved_selection = Some(Arc::new([9].into()));
        let at = Instant::now();
        let row = &mut state.medals[0];
        row.live = Some(2);
        row.live_at = Some(at - Duration::from_secs(1));
        row.cached_room = Some(99);
        monitor.record_room(8, 9, 1, at);
        assert!(state.merge_monitor(&monitor), "首次获得规范房号需要保存");
        assert_eq!(state.medals[0].task_room(), 8);
        assert!(!state.merge_monitor(&monitor));
        state.take_auto_likes(worker.day)
    };
    assert_eq!(targets, [9].into());
    worker.run(Action::AutoLike, 7, targets).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests[3].contains("room_id=8&") && requests[3].contains("anchor_id=9&"));
    assert_eq!(requests.iter().filter(|r| r.contains(WALL)).count(), 1);
    let mut state = worker.state.lock().unwrap();
    assert_eq!((state.stats.sent, state.stats.confirmed), (1, 1));
    assert_eq!(state.medals[0].task_room(), 8, "收尾墙缺号不能清除绑定");
    assert!(state.take_auto_likes(worker.day).is_empty());
    save_cache_to(&state, &worker.cache_dir).unwrap();
    let saved = load_cache(&worker.cache_dir, 7).unwrap().unwrap();
    assert_eq!(saved.medals[0].task_room(), 8);
    assert_eq!(saved.medals[0].live, None, "重启只恢复号码，不恢复开播状态");
}

#[tokio::test]
async fn monitor_auto_like_reuses_saved_room_after_restart_without_learning_live_from_disk() {
    // 重启后墙只给开播状态，期间没有新的监控读数。已核实号码足以定位，旧跳转号不行。
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[
            {"target_id":10,"live_status":1}, {"target_id":9,"live_status":1}
        ]}}),
    );
    let (endpoint, server) = server(vec![
        nav(7),
        wall,
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":true}]}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    let mut saved = MedalState {
        uid: 7,
        refreshed_at: now(),
        auto_like: true,
        saved_selection: Some(Arc::new([9, 10].into())),
        medals: parse_wall(
            &json!({"list":[
                {"target_id":9,"room_id":8,"live_status":0},
                {"target_id":10,"link":"//live.bilibili.com/99","live_status":1}
            ]}),
            worker.day,
        )
        .unwrap(),
        ..Default::default()
    };
    saved.medals[1].cached_room = Some(99);
    save_cache_to(&saved, &worker.cache_dir).unwrap();
    worker.restore_cache(7);
    assert!(worker
        .state
        .lock()
        .unwrap()
        .take_auto_likes(worker.day)
        .is_empty());
    worker
        .run(Action::Refresh, 7, Default::default())
        .await
        .unwrap();
    let targets = worker.state.lock().unwrap().take_auto_likes(worker.day);
    assert_eq!(targets, [9].into());
    worker.run(Action::AutoLike, 7, targets).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].contains("target_id=9&"));
    assert_eq!(worker.state.lock().unwrap().stats.already_done, 1);
}

#[test]
fn monitor_auto_like_rejects_expired_or_conflicting_observations() {
    for (room, anchor, live, age) in [(8, 9, 1, 61), (88, 9, 1, 0), (8, 19, 1, 0), (8, 9, 0, 0)] {
        let (endpoint, server) = server(vec![]);
        let worker = worker(endpoint);
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = now() - 3600;
        state.auto_like = true;
        state.saved_selection = Some(Arc::new([9].into()));
        let row = &mut state.medals[0];
        row.live = Some(0);
        row.cached_room = Some(8);
        row.room_verified = true;
        worker.api.record_room(
            room,
            anchor,
            live,
            Instant::now() - Duration::from_secs(age),
        );
        state.merge_monitor(&worker.api);
        assert_eq!(state.medals[0].task_room(), 8);
        assert!(state.take_auto_likes(worker.day).is_empty());
        assert!(!state.like_status_fresh(&worker.api, 9, 8, true));
        assert!(server.join().unwrap().is_empty());
    }
}

#[tokio::test]
async fn stream_history_medal_wall_and_single_room_persist_without_monitor() -> Result<()> {
    let cache = TestCache::new();
    let wall = |live| {
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":9,"room_id":8,"live_status":live},
                {"target_id":11,"link":"//live.bilibili.com/15","live_status":live}
            ]}}),
        )
    };
    let (endpoint, server) = server(vec![
        wall(0),
        wall(1),
        wall(1),
        (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":2}})),
    ]);
    let mut worker = worker(endpoint);
    worker.cache_dir = cache.0.clone();
    for _ in 0..3 {
        worker.refresh(7).await?;
    }
    worker.room(9).await?;
    assert_eq!(server.join().unwrap().len(), 4);
    let page = crate::database::stream_history(&cache.0, 8, Some(9), 0, 10)?;
    assert_eq!(
        page.rows.iter().map(|event| event.live).collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(
        crate::database::stream_history(&cache.0, 15, None, 0, 10)?.total,
        0
    );
    let times = crate::database::stream_times(&cache.0, &[9])?[&9];
    assert_eq!(times.last_live, Some(page.rows[1].observed_at));
    assert_eq!(times.last_offline, Some(page.rows[0].observed_at));
    Ok(())
}

#[tokio::test]
async fn early_failure_freezes_elapsed_and_next_direct_run_restarts_timer() {
    let (endpoint, server) = server(vec![]);
    let mut worker = worker(endpoint);
    worker.stop.store(true, Ordering::Relaxed);
    // 模拟线程入口已发布的旧批次计时；ready 立即失败时也必须冻结。
    worker
        .state
        .lock()
        .unwrap()
        .batch_timer
        .start(Instant::now() - Duration::from_secs(300));
    assert!(worker.run(Action::Like, 7, [9].into()).await.is_err());
    let first = worker.state.lock().unwrap().batch_timer;
    assert_eq!(
        first.sample(Instant::now() + Duration::from_secs(600)),
        first,
        "早期错误后计时冻结"
    );
    // Worker 直接被多次调用时，前一轮冻结值不得沿用为新批次起点。
    assert!(worker.run(Action::Progress, 7, [9].into()).await.is_err());
    let second = worker.state.lock().unwrap().batch_timer;
    assert_ne!(first, second, "后续批次应从零重新计时");
    assert_eq!(
        second.sample(Instant::now() + Duration::from_secs(600)),
        second
    );
    assert!(
        server.join().unwrap().is_empty(),
        "ready 早期失败不应发送请求"
    );
}

#[tokio::test]
async fn medal_waits_for_a_workbench_login_in_flight() {
    // 固定监控先轮询，勋章后等待同一次登录结果；服务器仅允许一次 nav，证明并发核验没有重复请求。
    let (endpoint, server) = server(vec![nav(7)]);
    let monitor = worker(endpoint).api;
    let medal = monitor.for_medals(Default::default()).unwrap();
    let (nav, identity) = tokio::join!(biased; monitor.nav(), medal.medal_identity());
    assert_eq!(nav.unwrap()["mid"], 7);
    assert_eq!(identity.unwrap(), (7, "测试账号".into()));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn fresh_monitor_room_verifies_binding_but_link_alone_cannot_authorize_writes() {
    let (endpoint, server) = server(vec![]);
    let monitor = worker(endpoint).api;
    let api = monitor.for_medals(Default::default()).unwrap();
    let mut wall = MedalState {
        uid: 7,
        refreshed_at: now(),
        medals: vec![Medal {
            anchor: 9,
            ..Default::default()
        }],
        ..Default::default()
    };
    let at = Instant::now();
    wall.medals[0].cached_room = Some(8);
    wall.medals[0].live = Some(1);
    wall.medals[0].live_at = Some(at - Duration::from_secs(1));
    assert!(!wall.reuse_wall(&api, 7, &[9].into(), &Action::Like));
    monitor.record_room(8, 9, 1, at);
    let revision = api.room_revision();
    monitor.record_room(88, 9, 0, at - Duration::from_secs(1));
    assert_eq!(api.room_revision(), revision);
    assert_eq!(lookup_link_room(&api, 9).await.unwrap(), 8);
    wall.merge_monitor(&api);
    assert_eq!((wall.medals[0].live, wall.medals[0].room), (Some(1), 0));
    assert_eq!(wall.medals[0].task_room(), 8);
    assert!(wall.reuse_wall(&api, 7, &[9].into(), &Action::AutoLike));
    assert!(!wall.reuse_wall(&api, 7, &[9].into(), &Action::Danmaku("测试".into())));
    assert!(server.join().unwrap().is_empty());
}

#[tokio::test]
async fn offline_while_waiting_skips_next_like_detail_and_heartbeat() {
    // 第一位详情返回前记录第二位已下播，第二位应在逐人查询前就退出，既不查详情也不发心跳或点赞。
    let api = Arc::new(std::sync::OnceLock::<Api>::new());
    let monitor = api.clone();
    let (endpoint, server) = server_with_hook(
        vec![
            nav(7),
            (
                WALL,
                json!({"code":0,"data":{"list":[
                    {"target_id":9,"room_id":8,"live_status":1}, {"target_id":10,"room_id":11,"live_status":1}
                ]}}),
            ),
            (
                DETAIL,
                json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
            ),
        ],
        move |path| {
            if path == DETAIL {
                monitor
                    .get()
                    .unwrap()
                    .record_room(11, 10, 0, Instant::now());
            }
        },
    );
    let mut worker = worker(endpoint);
    api.get_or_init(|| worker.api.clone());
    worker.run(Action::Like, 7, [9, 10].into()).await.unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.total, state.stats.skipped, state.stats.failed),
        (2, 2, 0)
    );
    assert!(state.medals[1].note.contains("状态或房间已变化"));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn monitor_login_and_newer_offline_observation_avoid_both_batch_reads() {
    // 先取得监控登录和在线墙，再发布更新的下播读数；后续点赞无需重核登录或整墙，仍须剔除目标并撤销旧标题。
    let (endpoint, server) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":9,"room_id":8,"live_status":1,"title":"上一场"}
            ]}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    let monitor = worker.api.with_stop(Default::default()).unwrap();
    monitor.nav().await.unwrap();
    worker.api = worker.api.for_medals(Default::default()).unwrap();
    worker
        .run(Action::Refresh, 7, Default::default())
        .await
        .unwrap();
    monitor.record_room(8, 9, 0, Instant::now());
    worker.run(Action::Like, 7, [9].into()).await.unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!(state.medals[0].live, Some(0));
    assert!(state.medals[0].room_title.is_empty());
    assert_eq!((state.stats.total, state.stats.sent), (0, 0));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn only_matching_fresh_monitor_reads_replace_the_danmaku_room_request() {
    // 用时间过期、主播冲突和房间冲突对照可复用读数；只有五秒内且身份完全匹配时可省掉单房间查询。
    for (room, anchor, age, reuse) in [
        (8, 9, 0, true),
        (8, 9, 6, false),
        (8, 10, 0, false),
        (7, 9, 0, false),
    ] {
        let mut replies = vec![danmaku_detail(2)];
        if !reuse {
            replies.push((ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})));
        }
        replies.extend([
            ("/msg/send", json!({"code":0,"data":{}})),
            danmaku_detail(3),
        ]);
        let (endpoint, server) = server(replies);
        let worker = worker(endpoint);
        let monitor = worker.api.with_stop(Default::default()).unwrap();
        monitor.record_room(room, anchor, 0, Instant::now() - Duration::from_secs(age));
        let medal = Medal {
            anchor: 9,
            room: 8,
            live: Some(0),
            ..Default::default()
        };
        assert!(worker.send(&medal, "晚上好", true).await.unwrap());
        let requests = server.join().unwrap();
        assert_eq!(
            requests.iter().filter(|r| r.contains(ROOM)).count(),
            usize::from(!reuse)
        );
        assert_eq!(
            requests.iter().filter(|r| r.starts_with("POST ")).count(),
            1
        );
    }
}

#[tokio::test]
async fn queued_danmaku_observes_monitor_transition_before_post() {
    // 在最后写保护阶段发布开播状态，证明先前的离线详情不能越过发送前检查，取消也不能计成已发送。
    let (endpoint, server) = server(vec![danmaku_detail(2)]);
    let mut worker = worker(endpoint);
    let monitor = worker.api.clone();
    monitor.record_room(8, 9, 0, Instant::now());
    worker.api = worker.api.with_write_guard(Arc::new(move || {
        monitor.record_room(8, 9, 1, Instant::now());
        Ok(())
    }));
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    let error = worker.send(&medal, "晚上好", true).await.unwrap_err();
    assert!(format!("{error:#}").contains("开播或换房"));
    let state = worker.state.lock().unwrap();
    assert_eq!(state.stats.sent, 0);
    assert_eq!(state.medals[0].task_day, worker.day);
    assert_eq!(
        (
            state.medals[0].tasks.danmaku.as_ref().unwrap().current,
            state.medals[0].intimacy,
            state.medals[0].today_feed
        ),
        (2, 0, 0)
    );
    assert!(state.medals[0].local_danmaku_day.is_none());
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn queued_like_cancelled_before_post_keeps_the_verified_detail() {
    // 详情和心跳均已完成，再模拟下播；尚未开始 POST 时不能撤销已核实详情或消耗一次写入计数。
    let (endpoint, server) = server(vec![
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"1/10"}]}}),
        ),
        ("webHeartBeat", json!({"code":0})),
    ]);
    let mut worker = worker(endpoint);
    let monitor = worker.api.clone();
    worker.api = worker.api.with_write_guard(Arc::new(move || {
        monitor.record_room(8, 9, 0, Instant::now());
        Ok(())
    }));
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(1),
        live_at: Some(Instant::now()),
        ..Default::default()
    };
    let error = worker.like(7, &medal, &mut None, false).await.unwrap_err();
    assert!(format!("{error:#}").contains("下播或换房"));
    let state = worker.state.lock().unwrap();
    assert_eq!(state.stats.sent, 0);
    assert_eq!(state.medals[0].task_day, worker.day);
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn stale_partial_or_conflicting_wall_falls_back_once() {
    // 墙在五分钟内也可能缺少一分钟内的目标身份读数；过期、换房或主播冲突都应退回一次整墙刷新。
    for (age, room, anchor) in [(61, 8, 9), (0, 7, 9), (0, 8, 10)] {
        let (endpoint, server) = server(vec![
            nav(7),
            (
                WALL,
                json!({"code":0,"data":{"list":[
                    {"target_id":9,"room_id":8,"live_status":0}
                ]}}),
            ),
        ]);
        let mut worker = worker(endpoint);
        let at = Instant::now() - Duration::from_secs(age);
        {
            let mut state = worker.state.lock().unwrap();
            state.refreshed_at = now();
            state.medals[0] = Medal {
                anchor: 9,
                room: 8,
                live: Some(1),
                live_at: Some(at - Duration::from_secs(1)),
                ..Default::default()
            };
        }
        worker.api.record_room(room, anchor, 1, at);
        worker.run(Action::Like, 7, [9].into()).await.unwrap();
        assert_eq!(worker.state.lock().unwrap().stats.total, 0);
        assert_eq!(server.join().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn expired_login_discards_shared_reads_and_requires_new_verification() {
    // 详情返回账号过期后，旧房间观测必须清空，后续勋章登录需重新请求而非复用过期前身份。
    let (endpoint, server) = server(vec![nav(7), (DETAIL, json!({"code":-101})), nav(7)]);
    let worker = worker(endpoint);
    worker.api.nav().await.unwrap();
    worker.api.record_room(8, 9, 1, Instant::now());
    let medal = worker.api.for_medals(Default::default()).unwrap();
    assert!(medal.medal_detail(9).await.is_err());
    assert!(medal.recent_room(9, 8).is_none());
    assert_eq!(medal.medal_identity().await.unwrap().0, 7);
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn progress_keeps_failure_detail_until_a_successful_query() {
    // 两次查询共用同一行。先验证警告包含主播和失败原因，再验证恢复后旧提示被进度条替代。
    let nav = (
        "/x/web-interface/nav",
        json!({"code":0,"data":{"mid":7,"isLogin":true}}),
    );
    let (endpoint, thread) = server(vec![
        nav,
        (DETAIL, json!({"code":-400})),
        (
            DETAIL,
            json!({"code":0,"data":{"free_intimacy":5,"task_info":[
                {"jump_type":"watchLive","sub_title":"4/10"}
            ]}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    worker.state.lock().unwrap().medals[0].name = "示例主播".into();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Progress, 7, [9].into()))
        .unwrap();
    let warning = worker.logs.lock().unwrap().logs.take_warning().unwrap();
    assert!(warning.contains("示例主播") && warning.contains("获取任务进度失败"));
    assert!(worker.state.lock().unwrap().medals[0].note.contains("-400"));
    worker.state.lock().unwrap().stats = Stats::default();
    runtime
        .block_on(worker.run(Action::Progress, 7, [9].into()))
        .unwrap();
    let state = worker.state.lock().unwrap();
    let medal = &state.medals[0];
    assert!(medal.note.is_empty());
    assert_eq!(medal.free, Some(5));
    assert_eq!(medal.tasks.watch.as_ref().unwrap().current, 4);
    assert!(worker.logs.lock().unwrap().logs.take_warning().is_none());
    assert_eq!(thread.join().unwrap().len(), 3);
}

#[test]
fn completed_like_and_danmaku_tasks_never_submit_posts() {
    // 只提供达标详情响应，任何心跳、查房或 POST 都会超出预定请求序列；两种任务都应直接跳过。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (task, live) in [("like", 1), ("sendDanmu", 0)] {
        let (endpoint, thread) = server(vec![(
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":task,"sub_title":"3/3"}]}}),
        )]);
        let worker = worker(endpoint);
        let medal = Medal {
            anchor: 9,
            room: 8,
            live: Some(live),
            ..Default::default()
        };
        let result = runtime
            .block_on(async {
                if task == "like" {
                    worker
                        .like(7, &medal, &mut None, false)
                        .await
                        .map(|p| p.is_some())
                } else {
                    worker.send(&medal, "晚上好", true).await
                }
            })
            .unwrap();
        assert!(!result);
        let requests = thread.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests.iter().all(|r| r.starts_with("GET ")));
    }
}
#[test]
fn rejected_danmaku_stops_remaining_deficit_without_retry() {
    // 拒绝后的详情仍显示缺三条，复查只能更新展示，不能再次提交剩余额度。
    let detail =
        json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":"0/3"}]}});
    let room = json!({"code":0,"data":{"roomid":8,"liveStatus":0}});
    let (endpoint, thread) = server(vec![
        (DETAIL, detail.clone()),
        (ROOM, room),
        ("/msg/send", json!({"code":-400,"data":{}})),
        (DETAIL, detail),
    ]);
    let worker = worker(endpoint);
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert!(runtime
        .block_on(worker.send(&medal, "晚上好", true))
        .is_err());
    let requests = thread.join().unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.starts_with("POST ")).count(),
        1
    );
    let state = worker.state.lock().unwrap();
    assert_eq!(state.stats.sent, 1);
    assert_eq!(
        (
            state.medals[0].tasks.danmaku.as_ref().unwrap().current,
            state.medals[0].intimacy,
            state.medals[0].today_feed
        ),
        (0, 0, 0)
    );
    assert!(state.medals[0].local_danmaku_day.is_none());
}
#[test]
fn accepted_danmaku_publishes_three_increments_without_confirming_the_task() {
    // 每条成功弹幕在一次版本发布中推进三项；点赞和观看不动，本地达标也不能成为官方完成证据。
    let worker = worker(String::new());
    {
        let mut state = worker.state.lock().unwrap();
        let row = &mut state.medals[0];
        row.intimacy = 50;
        row.next_intimacy = 100;
        row.today_feed = 8;
        row.wall_day = worker.day;
    }
    for current in 8..=10 {
        let before = {
            let mut state = worker.state.lock().unwrap();
            let row = &mut state.medals[0];
            let detail = json!({"task_info":[
                {"jump_type":"like","sub_title":"10/10"},
                {"jump_type":"watchLive","sub_title":"0/10"},
                {"jump_type":"sendDanmu","sub_title":format!("{current}/10")}
            ]});
            let tasks = row.apply_detail(&detail, worker.day).unwrap();
            assert!(row.detail_verified);
            let danmaku = row.tasks.danmaku.as_ref().unwrap();
            assert_eq!((danmaku.current, danmaku.done), (current, current == 10));
            tasks
        };
        if current == 10 {
            break;
        }
        let revision = worker.state.lock().unwrap().revision;
        worker.count_write(9, &Ok(()), true);
        let state = worker.state.lock().unwrap();
        let row = &state.medals[0];
        assert_eq!(row.task_day, worker.day);
        assert_eq!(row.tasks.like, before.like);
        assert_eq!(row.tasks.watch, before.watch);
        let task = row.tasks.danmaku.as_ref().unwrap();
        assert_eq!((task.current, task.done), (current + 1, current == 9));
        assert_eq!(
            (row.intimacy, row.today_feed),
            (51 + current - 8, current + 1)
        );
        assert_eq!(row.confirmed_danmaku(worker.day), before.danmaku.as_ref());
        assert!(!Action::Danmaku("晚上好".into()).completed(row, worker.day));
        assert!(!row.detail_verified);
        assert_eq!(state.revision, revision + 1);
    }
}

#[test]
fn accepted_danmaku_merges_lagging_missing_and_caught_up_detail_once() {
    let detail = |n, info| json!({"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/10")}],"medal_info":info});
    let mut row = Medal {
        anchor: 9,
        level: 7,
        intimacy: 40,
        next_intimacy: 100,
        today_feed: 4,
        wall_day: 10,
        ..Default::default()
    };
    row.apply_detail(&detail(4, json!({})), 10).unwrap();
    row.accept_danmaku(10);
    row.accept_danmaku(10);
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (6, 42, 6)
    );
    // 返回原始官方读数供调度与确认；保留本地三项展示下限，即使整类任务或奖励字段暂时缺失。
    let official = row
        .apply_detail(&detail(4, json!({"intimacy":40,"today_feed":4})), 10)
        .unwrap();
    assert_eq!(official.danmaku.unwrap().current, 4);
    row.apply_detail(&json!({"task_info":[]}), 10).unwrap();
    assert!(row.confirmed_danmaku(10).is_none());
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (6, 42, 6)
    );
    for _ in 0..2 {
        row.apply_detail(&detail(6, json!({"intimacy":42,"today_feed":6})), 10)
            .unwrap();
    }
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (6, 42, 6)
    );
    row.accept_danmaku(10);
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (7, 43, 7)
    );
    // 次日任务和每日奖励重置；永久亲密度保留，但不能把昨天的本地任务下限带到今天。
    row.apply_detail(&detail(0, json!({"today_feed":0})), 11)
        .unwrap();
    row.accept_danmaku(11);
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (1, 44, 1)
    );
    assert!(!row.got_feed_today(10));
}

#[test]
fn accepted_danmaku_respects_caps_upgrade_targets_and_saturation() {
    let detail = |target, info| json!({"task_info":[{"jump_type":"sendDanmu","sub_title":format!("0/{target}")}],"medal_info":info});
    let mut row = Medal {
        level: 7,
        intimacy: 99,
        next_intimacy: 100,
        today_feed: 1,
        day_limit: 2,
        wall_day: 10,
        ..Default::default()
    };
    row.apply_detail(&detail(3, json!({})), 10).unwrap();
    row.accept_danmaku(10);
    row.accept_danmaku(10);
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.level,
            row.intimacy,
            row.today_feed
        ),
        (2, 7, 100, 2)
    );
    row.apply_detail(
        &detail(3, json!({"level":8,"intimacy":0,"next_intimacy":150})),
        10,
    )
    .unwrap();
    assert_eq!((row.level, row.intimacy, row.next_intimacy), (8, 0, 150));
    row.apply_detail(&detail(1, json!({"level":7,"intimacy":99})), 10)
        .unwrap();
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.level,
            row.intimacy
        ),
        (1, 8, 0)
    );
    let mut maximum = Medal {
        intimacy: u64::MAX,
        today_feed: u64::MAX,
        wall_day: 10,
        task_day: 10,
        tasks: Tasks {
            danmaku: Some(Progress {
                current: u64::MAX,
                target: u64::MAX,
                done: true,
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    maximum.accept_danmaku(10);
    assert_eq!(
        (
            maximum.tasks.danmaku.unwrap().current,
            maximum.intimacy,
            maximum.today_feed
        ),
        (u64::MAX, u64::MAX, u64::MAX)
    );
    let mut missing = Medal {
        task_day: 10,
        intimacy: 40,
        today_feed: 6,
        wall_day: 10,
        ..Default::default()
    };
    let before = missing.clone();
    missing.accept_danmaku(10);
    assert_eq!(missing, before);
}

#[test]
fn unknown_like_other_account_and_old_day_writes_do_not_add_danmaku_rewards() {
    let worker = worker(String::new());
    {
        let mut state = worker.state.lock().unwrap();
        let row = &mut state.medals[0];
        row.intimacy = 40;
        row.today_feed = 4;
        row.wall_day = worker.day;
        row.apply_detail(
            &json!({"task_info":[{"jump_type":"sendDanmu","sub_title":"1/3"}]}),
            worker.day,
        )
        .unwrap();
    }
    worker.count_write(9, &Err(anyhow::anyhow!("response unknown")), true);
    worker.count_sent(9, &Ok(())); // 点赞成功仍沿用原行为。
    worker.state.lock().unwrap().uid = 8;
    worker.count_write(9, &Ok(()), true);
    worker.state.lock().unwrap().uid = 7;
    let mut worker = worker;
    worker.day -= 1;
    worker.count_write(9, &Ok(()), true);
    let state = worker.state.lock().unwrap();
    let row = &state.medals[0];
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (1, 40, 4)
    );
    assert!(row.local_danmaku_day.is_none());
}

#[tokio::test]
async fn consecutive_accepted_danmaku_each_publish_once_with_lagging_official_reads() {
    // 每次下一份详情到达前观察真实 POST 结果的发布状态；滞后详情不能让三项回退或补发第四条。
    let shared = Arc::new(std::sync::OnceLock::<SharedMedals>::new());
    let observed = shared.clone();
    let mut replies = Vec::new();
    for n in [0, 0, 1] {
        replies.extend([
            danmaku_detail(n),
            (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
            ("/msg/send", json!({"code":0,"data":{}})),
        ]);
    }
    replies.push(danmaku_detail(2));
    let (endpoint, server) = server_with_hook(replies, move |path| {
        if path == DETAIL {
            let state = observed.get().unwrap().lock().unwrap();
            let n = state.stats.accepted as u64;
            if n > 0 {
                let task = state.task_progress().unwrap();
                assert_eq!((task.done, task.total), (n, Some(3)));
                let row = &state.medals[0];
                assert_eq!(
                    (
                        row.tasks.danmaku.as_ref().unwrap().current,
                        row.intimacy,
                        row.today_feed
                    ),
                    (n, 40 + n, 4 + n)
                );
                assert!(!row.detail_verified);
                assert_eq!(state.stats.confirmed, 0);
            }
        }
    });
    let worker = worker(endpoint);
    shared.get_or_init(|| worker.state.clone());
    {
        let mut state = worker.state.lock().unwrap();
        state.begin_task(&Action::Danmaku("晚上好".into()));
        publish_danmaku_plan(state.task.as_mut().unwrap(), (0, 1));
        let row = &mut state.medals[0];
        row.intimacy = 40;
        row.next_intimacy = 100;
        row.today_feed = 4;
        row.wall_day = worker.day;
    }
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    assert!(worker.send(&medal, "晚上好", true).await.unwrap());
    let requests = server.join().unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.starts_with("POST ")).count(),
        3
    );
    assert_eq!(requests.iter().filter(|r| r.contains(DETAIL)).count(), 4);
    let state = worker.state.lock().unwrap();
    let row = &state.medals[0];
    assert_eq!((state.stats.accepted, state.stats.confirmed), (3, 0));
    assert_eq!(
        (
            row.tasks.danmaku.as_ref().unwrap().current,
            row.intimacy,
            row.today_feed
        ),
        (3, 43, 7)
    );
    assert_eq!(row.confirmed_danmaku(worker.day).unwrap().current, 2);
}

#[tokio::test]
async fn locally_completed_danmaku_rechecks_after_cache_roundtrip_without_an_extra_post() {
    let (endpoint, server) = server(vec![
        danmaku_detail(2),
        (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
        ("/msg/send", json!({"code":0,"data":{}})),
        danmaku_detail(2),
        danmaku_detail(2),
    ]);
    let worker = worker(endpoint);
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    assert!(worker.send(&medal, "晚上好", true).await.unwrap());
    let cached: Medal = {
        let state = worker.state.lock().unwrap();
        serde_json::from_slice(&serde_json::to_vec(&state.medals[0]).unwrap()).unwrap()
    };
    assert!(cached.tasks.danmaku.as_ref().unwrap().done);
    assert!(!Action::Danmaku("晚上好".into()).completed(&cached, worker.day));
    assert!(!worker.send(&cached, "晚上好", true).await.unwrap());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(
        requests.iter().filter(|r| r.starts_with("POST ")).count(),
        1
    );
    assert_eq!(worker.state.lock().unwrap().stats.accepted, 1);
}

#[test]
fn final_danmaku_checks_progress_without_a_trailing_interval() {
    // 超时上限短于两次弹幕间的等待。再检查最后一次详情，避免跳过复查也能通过耗时断言。
    let detail = |n| {
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/3")}]}}),
        )
    };
    let (endpoint, thread) = server(vec![
        detail(2),
        (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
        ("/msg/send", json!({"code":0,"data":{}})),
        detail(3),
    ]);
    let worker = worker(endpoint);
    let medal = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_secs(3), worker.send(&medal, "晚上好", true))
                .await
                .unwrap()
                .unwrap()
        );
    });
    assert!(
        worker.state.lock().unwrap().medals[0]
            .tasks
            .danmaku
            .as_ref()
            .unwrap()
            .done
    );
    assert_eq!(thread.join().unwrap().len(), 4);
}

#[test]
fn danmaku_batch_filters_live_and_stops_if_stream_starts_before_send() {
    // 主播 10 在墙上已开播，主播 9 在入队后才开播。后者会更新房间标题，但两人都不能收到弹幕。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (endpoint, thread) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":10,"live_status":1,"room_id":11}, {"target_id":9,"live_status":0,"room_id":8}
            ]}}),
        ),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":"0/3"}]}}),
        ),
        (
            ROOM,
            json!({"code":0,"data":{"roomid":8,"liveStatus":1,"title":"  晚间直播  "}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    runtime
        .block_on(worker.run(Action::Danmaku("晚上好".into()), 7, [9, 10].into()))
        .unwrap();
    let requests = thread.join().unwrap();
    assert!(requests[2].contains("target_id=9"));
    let state = worker.state.lock().unwrap();
    assert_eq!((state.stats.total, state.stats.sent), (1, 0));
    assert!(state.medals[1].note.contains("已开播"));
    assert_eq!(state.medals[1].room_title, "晚间直播");
}

fn danmaku_detail(current: u64) -> (&'static str, Value) {
    // 固定三条目标便于精确安排缺口、最后一条及写后进度滞后的请求序列，不替用例猜测完成标记。
    (
        DETAIL,
        json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{current}/3")}]}}),
    )
}

fn pause_handle(worker: &Worker) -> MedalRunner {
    // 复用真实控制原子量和通知但不启动线程；钩子可调用生产 pause/stop，避免测试复制一套暂停实现。
    MedalRunner {
        batch_log: worker.batch_log.clone(),
        stop: worker.stop.clone(),
        paused: worker.paused.clone(),
        pause_epoch: worker.pause_epoch.clone(),
        wake: worker.wake.clone(),
        thread: None,
    }
}

#[tokio::test]
async fn queued_danmaku_rechecks_task_and_room_after_pause_before_any_post() {
    // 恢复后可能已经开播、换房或完成任务。只有仍在原房间且确有缺口的情形允许提交，条数按新进度收紧。
    let room = |id, live| {
        (
            ROOM,
            json!({"code":0,"data":{"roomid":id,"liveStatus":live}}),
        )
    };
    for (current, id, live, error, posts) in [
        (2, 8, 1, Some("已开播"), 0),
        (2, 7, 0, Some("房间号已变化"), 0),
        (3, 8, 0, None, 0),
        (2, 8, 0, None, 1),
    ] {
        let mut responses = vec![danmaku_detail(1), room(8, 0), danmaku_detail(current)];
        if current < 3 {
            responses.push(room(id, live));
        }
        if posts == 1 {
            responses.extend([
                ("/msg/send", json!({"code":0,"data":{}})),
                danmaku_detail(3),
            ]);
        }
        let (endpoint, server) = server(responses);
        let mut worker = worker(endpoint);
        let runner = pause_handle(&worker);
        // 原写保护在限速队列放行后、附加检查前调用。快速暂停再恢复，无需靠睡眠猜测时序。
        let first = AtomicBool::new(true);
        worker.api = worker
            .api
            .with_pause(worker.paused.clone())
            .with_write_guard(Arc::new(move || {
                if first.swap(false, Ordering::Relaxed) {
                    runner.pause(true);
                    runner.pause(false);
                }
                Ok(())
            }));
        let medal = Medal {
            anchor: 9,
            room: 8,
            live: Some(0),
            ..Default::default()
        };
        let result = worker.send(&medal, "晚上好", true).await;
        if let Some(reason) = error {
            assert!(result.unwrap_err().to_string().contains(reason));
        } else {
            assert_eq!(result.unwrap(), posts == 1);
        }
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|req| req.starts_with("POST "))
                .count(),
            posts
        );
        let state = worker.state.lock().unwrap();
        assert_eq!((state.stats.sent, state.stats.accepted), (posts, posts));
    }
}

#[tokio::test]
async fn pause_during_danmaku_response_never_replays_a_started_post() {
    // 这次在服务端收到弹幕后才暂停。即使响应不完整、后续进度也没有变化，本次尝试仍已发生，不能重发。
    for (reply, accepted) in [(json!({"code":0,"data":{}}), 1), (json!({"data":{}}), 0)] {
        let handle = Arc::new(std::sync::OnceLock::<MedalRunner>::new());
        let control = handle.clone();
        let (endpoint, server) = server_with_hook(
            vec![
                danmaku_detail(2),
                (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
                ("/msg/send", reply),
                danmaku_detail(2),
            ],
            move |path| {
                if path == "/msg/send" {
                    let runner = control.get().unwrap();
                    runner.pause(true);
                    runner.pause(false);
                }
            },
        );
        let mut worker = worker(endpoint);
        handle.get_or_init(|| pause_handle(&worker));
        worker.api = worker.api.with_pause(worker.paused.clone());
        let medal = Medal {
            anchor: 9,
            room: 8,
            live: Some(0),
            ..Default::default()
        };
        assert_eq!(
            worker.send(&medal, "晚上好", true).await.is_ok(),
            accepted == 1
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|req| req.starts_with("POST "))
                .count(),
            1
        );
        let state = worker.state.lock().unwrap();
        assert_eq!(
            (state.stats.sent, state.stats.accepted, state.stats.rejected),
            (1, accepted, 0)
        );
    }
}

#[test]
fn like_requires_confirmed_live_room_snapshot_and_never_rechecks_each_room() {
    // 离线和未知直播状态均不得产生请求，已开播但缺当前房间号则明确报错，不能回退成逐主播查房。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (endpoint, thread) = server(vec![]);
    let offline_worker = worker(endpoint);
    let offline = Medal {
        anchor: 9,
        room: 8,
        live: Some(0),
        ..Default::default()
    };
    assert!(runtime
        .block_on(offline_worker.like(7, &offline, &mut None, false))
        .unwrap()
        .is_none());
    assert!(thread.join().unwrap().is_empty());
    let (endpoint, thread) = server(vec![]);
    let unknown_worker = worker(endpoint);
    let unknown = Medal {
        anchor: 9,
        room: 8,
        live: None,
        ..Default::default()
    };
    assert!(runtime
        .block_on(unknown_worker.like(7, &unknown, &mut None, false))
        .unwrap()
        .is_none());
    assert!(thread.join().unwrap().is_empty());
    let (endpoint, thread) = server(vec![]);
    let worker = worker(endpoint);
    let missing_room = Medal {
        anchor: 9,
        live: Some(1),
        ..Default::default()
    };
    assert!(runtime
        .block_on(worker.like(7, &missing_room, &mut None, false))
        .unwrap_err()
        .to_string()
        .contains("未提供有效房间号"));
    assert!(thread.join().unwrap().is_empty());
}

#[test]
fn paused_delay_resumes_the_same_wait_without_consuming_paused_time() {
    let (endpoint, thread) = server(vec![]);
    let worker = worker(endpoint);
    let handle = pause_handle(&worker);
    handle.pause(true);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let delay = worker.delay(150);
        tokio::pin!(delay);
        // 暂停时间刻意长于整个间隔，恢复后继续等待同一个任务，验证暂停期间没有消耗剩余时间。
        assert!(tokio::time::timeout(Duration::from_millis(200), &mut delay)
            .await
            .is_err());
        let resumed = std::time::Instant::now();
        handle.pause(false);
        tokio::time::timeout(Duration::from_secs(3), &mut delay)
            .await
            .unwrap()
            .unwrap();
        assert!(resumed.elapsed() >= Duration::from_millis(140));
        // 用极长的等待排除自然到期，确认停止通知能主动唤醒工作器。
        let long_delay = worker.delay(u64::MAX);
        tokio::pin!(long_delay);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut long_delay)
                .await
                .is_err()
        );
        handle.stop();
        assert!(tokio::time::timeout(Duration::from_millis(300), long_delay)
            .await
            .unwrap()
            .is_err());
    });
    assert!(thread.join().unwrap().is_empty());
}

#[test]
fn like_batch_filters_from_one_wall_and_refreshes_once_after_submission() {
    // 同一主播用两个房间号重复出现，另混入离线、轮播、状态未知和未选中的主播。只应向首条有效记录对应的房间提交一次。
    let nav = (
        "/x/web-interface/nav",
        json!({"code":0,"data":{"mid":7,"uname":"测试","isLogin":true}}),
    );
    let wall = (
        "/xlive/web-ucenter/user/MedalWall",
        json!({"code":0,"data":{"list":[
            {"target_id":9,"target_name":"开播主播","link":"//live.bilibili.com/8?from=wall","live_status":"1"},
            {"target_id":10,"target_name":"离线主播","room_id":11,"live_status":0},
            {"target_id":11,"room_id":12,"live_status":2}, {"target_id":12,"room_id":13},
            {"target_id":13,"room_id":14,"live_status":1}, {"target_id":9,"room_id":15,"live_status":1}
        ]}}),
    );
    let detail = json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}});
    let (endpoint, thread) = server(vec![
        nav,
        wall.clone(),
        (DETAIL, detail.clone()),
        (
            "/xlive/rdata-interface/v1/heartbeat/webHeartBeat",
            json!({"code":0,"data":{}}),
        ),
        (
            "/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3",
            json!({"code":0,"data":{}}),
        ),
        (DETAIL, detail),
        wall,
    ]);
    let mut worker = worker(endpoint);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, [9, 10, 11, 12].into()))
        .unwrap();
    let requests = thread.join().unwrap();
    assert_eq!(requests.len(), 7);
    assert_eq!(requests.iter().filter(|r| r.contains(WALL)).count(), 2);
    assert!(requests[1].contains(WALL) && requests[6].contains(WALL));
    assert!(requests
        .iter()
        .all(|r| !r.contains(ROOM) && !r.contains("room_init")));
    assert!(requests[2].contains("target_id=9") && requests[5].contains("target_id=9"));
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.contains("likeReportV3"))
            .count(),
        1
    );
    assert!(requests[4].contains("click_time=300&"));
    assert!(requests
        .iter()
        .any(|r| r.contains("room_id=8") && r.contains("anchor_id=9")));
    assert!(!requests.iter().any(|r| r.contains("anchor_id=10")));
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (
            state.stats.total,
            state.stats.done,
            state.stats.ok,
            state.stats.skipped,
            state.stats.sent
        ),
        (1, 1, 1, 0, 1)
    );
    assert!(!state.medals[0].tasks.like.as_ref().unwrap().done);
    assert!(state.status.contains("整墙已刷新"));
    assert!(state.medals[0].note.contains("请求已接受"));
    assert!(state.status_text().contains("已耗时") && state.status.contains("本轮结束"));
    assert!(!state.status.contains("正在刷新整墙"));
}

#[tokio::test]
async fn mixed_like_batch_skips_today_and_rechecks_stale_or_uncertain_progress() {
    // 同日完成可沿用，未完成则分别制造过期、换房和写后待确认；序列化往返同时覆盖跨重启确认状态。
    let wall: Vec<_> = (9..=13)
        .map(|id| json!({"target_id":id,"room_id":id,"live_status":1}))
        .collect();
    let detail = (
        DETAIL,
        json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
    );
    let (endpoint, server) = server(vec![
        nav(7),
        (WALL, json!({"code":0,"data":{"list":wall}})),
        detail.clone(),
        detail.clone(),
        detail.clone(),
        detail,
    ]);
    let mut worker = worker(endpoint);
    let mut rows = Vec::new();
    // 9、12 已完成。10 昨日完成，11 未完成但换房，13 写后待确认，三者均须先查详情。
    for anchor in 9..=13 {
        let mut row = Medal {
            anchor,
            room: anchor,
            ..Default::default()
        };
        let day = if anchor == 10 {
            worker.day - 1
        } else {
            worker.day
        };
        row.apply_detail(
            &json!({"task_info":[{"jump_type":"like","is_done":anchor != 11 && anchor != 13}]}),
            day,
        )
        .unwrap();
        if anchor == 11 {
            row.room = 999;
        }
        if anchor == 13 {
            row.detail_verified = false;
        }
        if anchor >= 12 {
            row = serde_json::from_value(serde_json::to_value(row).unwrap()).unwrap();
        }
        rows.push(row);
    }
    worker.state.lock().unwrap().medals = rows;
    worker
        .run(Action::Like, 7, (9..=13).collect())
        .await
        .unwrap();
    {
        let mut state = worker.state.lock().unwrap();
        assert_eq!(
            (
                state.stats.already_done,
                state.stats.skipped,
                state.stats.sent
            ),
            (5, 5, 0)
        );
        assert!(state.medals[0].note.contains("本地跳过"));
        assert!(state.medals[3].note.contains("本地跳过"));
        state.stats = Stats::default();
    }
    // 用户主动查询进度时，即使刚才复用过完成记录，也必须重新读取主播 9 的详情。
    worker.run(Action::Progress, 7, [9].into()).await.unwrap();
    let requests = server.join().unwrap();
    let details: Vec<_> = requests.iter().filter(|req| req.contains(DETAIL)).collect();
    assert_eq!(details.len(), 4);
    for (request, anchor) in details.iter().zip([10, 11, 13, 9]) {
        assert!(request.contains(&format!("target_id={anchor}&")));
    }
}

#[tokio::test]
async fn completed_legacy_tasks_require_no_wall_or_individual_reads() {
    // 旧版缓存没有 detail_verified，也能按同日 done 阻止重复操作；整墙过期不应迫使已全部完成名单再查房。
    for action in [
        Action::Like,
        Action::LikeSaved,
        Action::Danmaku("晚上好".into()),
    ] {
        let (endpoint, server) = server(vec![nav(7)]);
        let mut worker = worker(endpoint);
        let row: Medal = serde_json::from_value(json!({"anchor":9,"task_day":worker.day,"tasks":{
            "like":{"current":1,"target":1,"done":true}, "watch":null,
            "danmaku":{"current":3,"target":3,"done":true}
        }}))
        .unwrap();
        assert!(row.daily_tasks(worker.day).is_none());
        {
            let mut state = worker.state.lock().unwrap();
            state.medals = vec![row];
            state.refreshed_at = now() - 301;
            state.saved_selection = Some(Arc::new([9].into()));
        }
        worker.api.nav().await.unwrap();
        worker.run(action, 7, [9].into()).await.unwrap();
        assert_eq!(server.join().unwrap().len(), 1);
        let state = worker.state.lock().unwrap();
        let s = &state.stats;
        assert_eq!(
            (s.total, s.done, s.skipped, s.already_done, s.sent, s.failed),
            (1, 1, 1, 1, 0, 0)
        );
        assert!(state.medals[0].note.contains("本地跳过"));
    }
}

#[tokio::test]
async fn danmaku_preview_only_rechecks_before_sending_and_never_revives_pending_writes() {
    let (endpoint, server) = server(vec![
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":9,"room_id":11,"live_status":2}]}}),
        ),
        danmaku_detail(3),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        let row = &mut state.medals[0];
        row.room = 10;
        row.apply_detail(&danmaku_detail(0).1["data"], worker.day)
            .unwrap();
    }
    worker.count_sent(9, &Ok(()));
    assert!(worker.state.lock().unwrap().medals[0].danmaku_preview_only);
    worker.refresh(7).await.unwrap();
    let row = worker.state.lock().unwrap().medals[0].clone();
    assert!(row.danmaku_preview_only && row.daily_tasks(worker.day).is_none());
    assert!(!worker.send(&row, "比心", true).await.unwrap());
    assert_eq!(server.join().unwrap().len(), 2);
    assert!(!worker.state.lock().unwrap().medals[0].danmaku_preview_only);
    worker.count_write(9, &Err(anyhow::anyhow!("unknown")), true);
    worker.count_sent(9, &Ok(()));
    assert!(!worker.state.lock().unwrap().medals[0].danmaku_preview_only);
}

#[tokio::test]
async fn auto_danmaku_checks_official_deficit_and_remembers_attempt_on_restart() -> Result<()> {
    let (endpoint, mock) = server(vec![
        nav(7),
        danmaku_detail(2),
        (ROOM, json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
        ("/msg/send", json!({"code":0})),
        danmaku_detail(3),
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":9,"room_id":8,"live_status":0}]}}),
        ),
    ]);
    let mut runner = worker(endpoint.clone());
    let (message, targets) = {
        let mut state = runner.state.lock().unwrap();
        state.auto_danmaku_enabled = true;
        state.auto_danmaku_offline_seconds = 900;
        state.last_message = "晚上好".into();
        state.saved_selection = Some(Arc::new([9].into()));
        state.refreshed_at = now();
        let row = &mut state.medals[0];
        row.room = 8;
        row.live = Some(0);
        row.live_at = Some(Instant::now());
        row.stream_times.last_offline = Some(now() - 901);
        state.auto_danmaku_plan(runner.day, now()).unwrap()
    };
    let action = Action::AutoDanmaku(message);
    runner.state.lock().unwrap().begin_task(&action);
    runner.run(action, 7, targets).await?;
    assert_eq!(mock.join().unwrap().len(), 6);
    let snapshot = runner.state.lock().unwrap().clone();
    assert_eq!(snapshot.stats.accepted, 1);
    let task = snapshot.task_progress().unwrap();
    assert_eq!(
        (task.done, task.total, task.partial_plan),
        (1, Some(1), None)
    );
    save_cache_to(&snapshot, &runner.cache_dir)?;
    let mut restarted = worker(endpoint);
    restarted.cache_dir = runner.cache_dir.clone();
    restarted.restore_cache(7);
    let mut state = restarted.state.lock().unwrap();
    assert!(state.auto_danmaku_enabled);
    assert_eq!(state.auto_danmaku_offline_seconds, 900);
    assert_eq!(state.auto_danmaku_attempted, [9].into());
    state.clear_observations();
    state.medals[0].live = Some(0);
    assert!(state.auto_danmaku_plan(runner.day, now()).is_none());
    assert!(state
        .auto_danmaku_plan(runner.day + 1, now() + 86400)
        .is_some());
    Ok(())
}

#[tokio::test]
async fn danmaku_skips_sixteen_locally_and_only_rechecks_the_one_write() {
    // 唯一待处理的主播在队列中间。其余 16 位不占请求，也不能导致最后一条额外等待。
    let list: Vec<_> = (9..=25)
        .map(|id| json!({"target_id":id,"room_id":id,"live_status":0}))
        .collect();
    let (endpoint, server) = server(vec![
        nav(7),
        (ROOM, json!({"code":0,"data":{"roomid":12,"liveStatus":0}})),
        ("/msg/send", json!({"code":0})),
        danmaku_detail(3),
        (WALL, json!({"code":0,"data":{"list":list}})),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = now();
        state.medals = (9..=25)
            .map(|anchor| {
                let mut row = Medal {
                    anchor,
                    room: anchor,
                    live: Some(0),
                    ..Default::default()
                };
                if anchor == 12 {
                    row.live_at = Some(Instant::now());
                }
                row.apply_detail(&json!({"today_feed":10,"task_info":[
                {"jump_type":"like","is_done":true},
                {"jump_type":"sendDanmu","sub_title":if anchor == 12 { "2/3" } else { "3/3" }}
            ]}), worker.day).unwrap();
                row
            })
            .collect();
    }
    tokio::time::timeout(
        Duration::from_secs(4),
        worker.run(Action::Danmaku("晚上好".into()), 7, (9..=25).collect()),
    )
    .await
    .unwrap()
    .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(requests[1].contains("mid=12") && requests[3].contains("target_id=12&"));
    let state = worker.state.lock().unwrap();
    let s = &state.stats;
    assert_eq!(
        (
            s.total,
            s.done,
            s.skipped,
            s.already_done,
            s.ok,
            s.confirmed,
            s.sent
        ),
        (17, 17, 16, 16, 1, 1, 1)
    );
    assert_eq!(
        state
            .medals
            .iter()
            .filter(|m| m.note.contains("本地跳过"))
            .count(),
        16
    );
    assert!(state.status.contains("未入队 0"));
}

#[tokio::test]
async fn cold_quick_like_uses_saved_deficit_and_skips_completed_hosts() {
    // 从数据库恢复一位已完成和一位已确认缺两次的主播，缺口应折为 60 点击，不能重查/重做已完成者。
    let cache = TestCache::new();
    let (endpoint, server) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":9,"room_id":8,"live_status":1},{"target_id":10,"room_id":11,"live_status":1}]}}),
        ),
        ("webHeartBeat", json!({"code":0})),
        ("likeReportV3", json!({"code":0})),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":true}]}}),
        ),
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":9,"room_id":8,"live_status":1},{"target_id":10,"room_id":11,"live_status":1}]}}),
        ),
    ]);
    let mut worker = worker(endpoint);
    worker.cache_dir = cache.0.clone();
    worker.state = SharedMedals::default();
    let mut saved = MedalState {
        uid: 7,
        refreshed_at: now(),
        auto_like: true,
        sync_details: true,
        saved_selection: Some(Arc::new([9, 10].into())),
        ..Default::default()
    };
    for (anchor, room, value) in [(9, 8, "10/10"), (10, 11, "8/10")] {
        let mut row = Medal {
            anchor,
            room,
            ..Default::default()
        };
        row.apply_detail(
            &json!({"free_intimacy":5,"task_info":[{"jump_type":"like","sub_title":value}]}),
            worker.day,
        )
        .unwrap();
        saved.medals.push(row);
    }
    save_cache_to(&saved, &cache.0).unwrap();
    worker
        .run(Action::Enter, 0, Default::default())
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert!(requests[3].contains("anchor_id=10") && requests[3].contains("click_time=60&"));
    assert!(requests[4].contains("target_id=10&"));
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (
            state.stats.done,
            state.stats.already_done,
            state.stats.confirmed
        ),
        (2, 1, 1)
    );
    assert!(state.medals[0].note.contains("本地跳过"));
}

#[test]
fn batch_log_keeps_local_skips_and_exclusions_separate_from_other_runs() {
    let cache = TestCache::new();
    let state = SharedMedals::default();
    let logs = Shared::default();
    logs.lock()
        .unwrap()
        .configure_logs(Arc::new(crate::model::Config {
            log_medal: false,
            ..Default::default()
        }));
    logs.lock().unwrap().log("无关监控日志");
    {
        let mut wall = state.lock().unwrap();
        wall.uid = 7;
        wall.refreshed_at = now();
        wall.selected.insert(1);
        wall.saved_selection = Some(Arc::new((1..=18).collect()));
        wall.medals = (1..=18)
            .map(|anchor| Medal {
                anchor,
                name: format!("主播{anchor}"),
                room: anchor,
                live: Some(u64::from(anchor <= 12)),
                live_at: Some(Instant::now()),
                task_day: beijing_day(now()),
                tasks: Tasks {
                    like: (anchor <= 12).then_some(Progress {
                        current: 1,
                        target: 1,
                        done: true,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
    }
    let run = |action, responses| {
        let (endpoint, server) = server(responses);
        let mut runner = MedalRunner::start_in(
            worker(endpoint).api,
            state.clone(),
            logs.clone(),
            action,
            cache.0.clone(),
        )
        .unwrap();
        runner.thread.take().unwrap().join().unwrap();
        server.join().unwrap();
        runner.batch_log.clone()
    };
    let text = |log: &BatchLog| {
        log.range()
            .map(|id| log.line(id).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    };
    // 全部在本地判断，只核验登录；不依赖常规日志开关或全局队列。
    let first = run(Action::LikeSaved, vec![nav(7)]);
    let summary = text(&first);
    assert!(
        summary.contains("快捷点赞 12/12 位") && summary.contains("未入队 6 · 本轮结束 · 已耗时"),
        "{summary}"
    );
    assert_eq!(summary.matches("已在本地跳过").count(), 12);
    assert_eq!(summary.matches("未入队 · 未开播或轮播").count(), 6);
    assert!(!summary.contains("无关监控日志"));
    let second = run(
        Action::Progress,
        vec![nav(7), (DETAIL, json!({"code":-400}))],
    );
    let next = text(&second);
    assert!(
        next.contains("主播1：获取任务进度失败") && next.contains("异常 1"),
        "{next}"
    );
    assert!(!next.contains("快捷点赞") && !next.contains("未开播或轮播"));
    assert_eq!(text(&first), summary, "已打开的上轮日志不随新任务改变");
}

#[test]
fn batch_log_redacts_before_truncating_and_keeps_stable_ids() {
    let log = BatchLog::default();
    log.push(&format!("{} Cookie: private", "长".repeat(500)));
    assert!(log.line(0).unwrap().contains("已隐藏"));
    log.push(&"长".repeat(500));
    assert!(log.line(1).unwrap().ends_with('…'));
    for _ in 1..crate::logging::MAX_LOG_LIMIT {
        log.push("新日志");
    }
    assert_eq!(log.range(), 1..crate::logging::MAX_LOG_LIMIT + 1);
    assert!(log.line(0).is_none());
    assert!(log.line(1).unwrap().ends_with('…'));
}

#[test]
fn no_live_targets_never_reuse_stale_rooms_or_query_individual_hosts() {
    // 历史房间号可保留供链接，但在线墙缺号的直播项仍不能入队；其余离线项也不得触发逐人回退请求。
    let mut list: Vec<_> = (10..=26)
        .map(|id| json!({"target_id":id,"live_status":0,"room_id":id}))
        .collect();
    list.push(json!({"target_id":9,"live_status":1}));
    let (endpoint, thread) = server(vec![nav(7), (WALL, json!({"code":0,"data":{"list":list}}))]);
    let mut worker = worker(endpoint);
    worker.state.lock().unwrap().medals[0].room = 123;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, (9..=26).collect()))
        .unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (
            state.stats.total,
            state.stats.sent,
            state.medals.last().unwrap().room
        ),
        (0, 0, 0)
    );
    assert_eq!(state.medals.last().unwrap().link_room(), 123);
    assert!(state.status.contains("未入队 18"));
    assert_eq!(thread.join().unwrap().len(), 2);
}

#[test]
fn like_batch_waits_after_a_rejected_post_before_the_next_submission() {
    // 延迟首个拒绝响应，记录即将回复的时刻。下一位主播的提交间隔应从上次返回起算，不能扣掉在途时间。
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[
            {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":1,"room_id":11}
        ]}}),
    );
    let detail = (
        DETAIL,
        json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}}),
    );
    let heartbeat = ("webHeartBeat", json!({"code":0}));
    let times = Arc::new(Mutex::new(Vec::new()));
    let seen = times.clone();
    let (endpoint, server) = server_with_hook(
        vec![
            nav(7),
            wall.clone(),
            detail.clone(),
            heartbeat.clone(),
            ("likeReportV3", json!({"code":-400})),
            detail.clone(),
            detail.clone(),
            heartbeat,
            ("likeReportV3", json!({"code":0})),
            detail,
            wall,
        ],
        move |path| {
            if path == "likeReportV3" {
                let mut posts = seen.lock().unwrap();
                if posts.is_empty() {
                    std::thread::sleep(Duration::from_millis(250));
                }
                posts.push(std::time::Instant::now());
            }
        },
    );
    let mut worker = worker(endpoint);
    worker.api.medal_like_gap_ms = 2000;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(worker.run(Action::Like, 7, [9, 10].into()))
        .unwrap();
    let requests = server.join().unwrap();
    assert!(requests[4].contains("anchor_id=9") && requests[8].contains("anchor_id=10"));
    let posts = times.lock().unwrap();
    assert_eq!(posts.len(), 2);
    assert!(posts[1].duration_since(posts[0]) >= Duration::from_millis(2000));
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.sent, state.stats.rejected, state.stats.accepted),
        (2, 1, 1)
    );
}

#[test]
fn successful_like_with_rid_header_checks_progress_and_continues_batch() {
    // 同样的成功码和响应头，对照复查后已完成与进度不变两种结果。两次都被接受，只有一位能够确认完成。
    // 每位成功后的复查只读该主播详情；更新的奖励、等级从收尾整墙取得，不能靠逐人重取整墙拼出结果。
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[
            {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":1,"room_id":11}
        ]}}),
    );
    let detail = |n, target| {
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{
                "jump_type":"like", "sub_title":format!("每日上限 {n}/{target}"), "is_done":n == target
            }]}}),
        )
    };
    let heartbeat = ("webHeartBeat", json!({"code":0}));
    let accepted = (
        "likeReportV3",
        json!({"code":0,"message":"OK","ttl":1,"data":{}}),
    );
    let final_wall = (
        WALL,
        json!({"code":0,"data":{"list":[
            {"target_id":9,"live_status":1,"room_id":8,"medal_info":{
                "today_feed":5,"intimacy":25,"next_intimacy":100,"level":2,"day_limit":1500
            }},
            {"target_id":10,"live_status":1,"room_id":11,"medal_info":{"today_feed":2,"intimacy":30}}
        ]}}),
    );
    let (endpoint, server) = server_with_headers(
        vec![
            nav(7),
            wall.clone(),
            detail(5, 10),
            heartbeat.clone(),
            accepted.clone(),
            detail(10, 10),
            detail(0, 5),
            heartbeat,
            accepted,
            detail(0, 5),
            final_wall,
        ],
        |_| {},
        "x-rid-result: 2\r\n",
    );
    let mut worker = worker(endpoint);
    worker.api.medal_like_gap_ms = crate::model::MIN_LIKE_GAP_MS;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, [9, 10].into()))
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 11);
    // 初始墙与收尾墙各一次；成功点赞后的复查只取该主播详情，不再插入整墙读取。
    assert_eq!(requests.iter().filter(|r| r.contains(WALL)).count(), 2);
    assert!(requests[1].contains(WALL) && requests[10].contains(WALL));
    assert!(requests[2..10].iter().all(|r| !r.contains(WALL)));
    assert!(requests[4].contains("anchor_id=9") && requests[5].contains("target_id=9"));
    assert!(requests[6].contains("target_id=10"));
    assert!(requests[8].contains("anchor_id=10") && requests[9].contains("target_id=10"));
    for index in [4, 8] {
        assert!(requests[index].contains("click_time=150&"));
    }
    assert_eq!(worker.api.cooldown_seconds(), 0);
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.done, state.stats.failed, state.stats.sent),
        (2, 0, 2)
    );
    assert_eq!((state.stats.accepted, state.stats.confirmed), (2, 1));
    assert_eq!(
        (
            state.medals[0].today_feed,
            state.medals[0].intimacy,
            state.medals[0].next_intimacy,
            state.medals[0].level,
            state.medals[0].day_limit
        ),
        (5, 25, 100, 2, 1500)
    );
    assert_eq!(
        (state.medals[1].today_feed, state.medals[1].intimacy),
        (2, 30)
    );
    assert!(state.medals[0].note.contains("已确认任务完成"));
    assert!(state.medals[1]
        .note
        .contains("点赞进度未变，可能已达当日点赞上限"));
}

// 用本地回环桩跑真实工作器批次；仅关闭测试专用等待，HTTP 排队、点赞、详情复查与收尾墙全部保留。
fn run_fast_success_batch(anchors: &[u64]) -> (usize, usize, usize, MedalState) {
    let initial_wall: Vec<_> = anchors
        .iter()
        .map(|&anchor| {
            json!({
                "target_id": anchor, "room_id": anchor, "live_status": 1
            })
        })
        .collect();
    let mut responses = vec![
        nav(7),
        (WALL, json!({"code":0,"data":{"list":initial_wall}})),
    ];
    for _ in anchors {
        responses.push((
            DETAIL,
            json!({"code":0,"data":{"task_info":[{
                "jump_type":"like", "sub_title":"0/300", "is_done":false
            }]}}),
        ));
        responses.push(("webHeartBeat", json!({"code":0})));
        responses.push(("likeReportV3", json!({"code":0,"data":{}})));
        responses.push((
            DETAIL,
            json!({"code":0,"data":{"task_info":[{
                "jump_type":"like", "sub_title":"300/300", "is_done":true
            }]}}),
        ));
    }
    let final_wall: Vec<_> = anchors
        .iter()
        .enumerate()
        .map(|(index, &anchor)| {
            let index = index as u64;
            json!({"target_id":anchor,"room_id":anchor,"live_status":1,"medal_info":{
                "today_feed":index+1,"day_limit":1500,"level":2+index%3,
                "intimacy":10+index,"next_intimacy":1000+index
            }})
        })
        .collect();
    responses.push((WALL, json!({"code":0,"data":{"list":final_wall}})));
    let expected_total = responses.len();
    let (endpoint, thread) = server(responses);
    let mut worker = worker(endpoint);
    worker.fast_steps = true;
    worker.api.medal_like_gap_ms = 0;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, anchors.iter().copied().collect()))
        .unwrap();
    let requests = thread.join().unwrap();
    assert_eq!(requests.len(), expected_total);
    let wall_reads = requests
        .iter()
        .filter(|request| request.contains(WALL))
        .count();
    let posts = requests
        .iter()
        .filter(|request| request.starts_with("POST ") && request.contains("likeReportV3"))
        .count();
    let state = worker.state.lock().unwrap().clone();
    (expected_total, wall_reads, posts, state)
}

fn assert_final_batch_rewards(anchors: &[u64], state: &MedalState) {
    // 预算断言之外，还逐主播核对收尾墙奖励、日期和详情完成记录，防止通过省略同步来减少请求数。
    let day = state.medals[0].task_day;
    assert_eq!(state.medals.len(), anchors.len());
    for (index, &anchor) in anchors.iter().enumerate() {
        let index = index as u64;
        let row = state
            .medals
            .iter()
            .find(|row| row.anchor == anchor)
            .unwrap();
        assert_eq!(
            (
                row.today_feed,
                row.day_limit,
                row.level,
                row.intimacy,
                row.next_intimacy
            ),
            (index + 1, 1500, 2 + index % 3, 10 + index, 1000 + index),
            "收尾整墙的今日奖励、等级与亲密度必须完整写回主播 {anchor}"
        );
        assert_eq!((row.wall_day, row.feed_day), (day, day));
        assert_eq!(row.tasks.like.as_ref().map(|like| like.done), Some(true));
        assert!(row.note.contains("已确认任务完成"), "{}", row.note);
    }
    let stats = &state.stats;
    assert_eq!(stats.total, anchors.len());
    assert_eq!(
        (stats.done, stats.ok, stats.failed, stats.skipped),
        (anchors.len(), anchors.len(), 0, 0)
    );
    assert_eq!(
        (stats.sent, stats.accepted, stats.rejected, stats.confirmed),
        (anchors.len(), anchors.len(), 0, anchors.len())
    );
    assert!(state.status.contains("整墙已刷新") && state.status.contains("本轮结束"));
    assert!(!state.status.contains("正在刷新整墙"));
}

#[test]
fn three_successful_likes_use_at_most_two_wall_reads_and_keep_final_rewards() {
    let anchors = [101_u64, 102, 103];
    let (total, wall_reads, posts, state) = run_fast_success_batch(&anchors);
    // 账号核验、初始墙与唯一收尾墙，加每位的两次详情、一次心跳、一次成功提交；旧实现对前两位各额外取一次整墙。
    assert_eq!((total, wall_reads, posts), (15, 2, 3));
    assert!(
        wall_reads <= 2,
        "3 位成功最多读取初始与收尾两次整墙，实际 {wall_reads}"
    );
    assert_final_batch_rewards(&anchors, &state);
}

#[test]
fn hundred_successful_likes_keep_wall_reads_constant_and_finish_with_final_rewards() {
    let anchors: Vec<u64> = (2000..2100).collect();
    let (total, wall_reads, posts, state) = run_fast_success_batch(&anchors);
    // 初始 + 收尾各一次，不随成功人数增长；每位仅保留轻量的两次详情、心跳和提交。
    assert_eq!(wall_reads, 2);
    // 固定成本为账号核验 1 次、初始与收尾墙各 1 次；增量成本每成功主播 4 次，不包含额外整墙请求。
    assert_eq!((total, posts), (4 * anchors.len() + 3, anchors.len()));
    assert_final_batch_rewards(&anchors, &state);
}

#[tokio::test]
async fn quick_like_distinguishes_partial_progress_and_failed_recheck_from_unchanged() {
    // 缓存故意写成 8/10，提交前实查为 7/10。复查到 8/10 是有进展，复查失败则待确认，两者都不能提示进度未变。
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[
            {"target_id":9,"live_status":1,"room_id":8}
        ]}}),
    );
    let detail = |progress| json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":progress}]}});
    for (recheck, expected) in [
        (detail("8/10"), "官方进度尚未完成"),
        (json!({"code":-400}), "任务进度待确认"),
    ] {
        let (endpoint, server) = server(vec![
            nav(7),
            wall.clone(),
            (DETAIL, detail("7/10")),
            ("webHeartBeat", json!({"code":0})),
            ("likeReportV3", json!({"code":0})),
            (DETAIL, recheck),
            wall.clone(),
        ]);
        let mut worker = worker(endpoint);
        {
            let mut state = worker.state.lock().unwrap();
            state.refreshed_at = now();
            state.saved_selection = Some(Arc::new([9].into()));
            state.medals[0].task_day = worker.day;
            state.medals[0].tasks.like = Some(Progress {
                current: 8,
                target: 10,
                done: false,
            });
        }
        worker
            .run(Action::LikeSaved, 7, Default::default())
            .await
            .unwrap();
        let requests = server.join().unwrap();
        assert!(requests[4].contains("click_time=90&"));
        let state = worker.state.lock().unwrap();
        assert_eq!(
            (
                state.stats.sent,
                state.stats.accepted,
                state.stats.confirmed
            ),
            (1, 1, 0)
        );
        assert!(
            state.medals[0].note.contains(expected),
            "{}",
            state.medals[0].note
        );
        assert!(!state.medals[0].note.contains("上限"));
    }
}

#[test]
fn like_limit_stops_batch_without_sync_or_failing_unattempted_hosts() {
    // 首次提交触发账号冷却后，不允许详情复查或收尾墙；剩余主播记为未执行，不能虚增失败数或留下错误备注。
    let (endpoint, thread) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":1,"room_id":11}
            ]}}),
        ),
        (
            DETAIL,
            json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}}),
        ),
        ("webHeartBeat", json!({"code":0})),
        ("likeReportV3", json!({"code":-412})),
    ]);
    let mut worker = worker(endpoint);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, [9, 10].into()))
        .unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.done, state.stats.failed, state.stats.sent),
        (1, 1, 1)
    );
    assert_eq!((state.stats.accepted, state.stats.rejected), (0, 1));
    assert!(state.status.contains("保护性冷却"));
    assert!(state.medals[0].note.contains("-412"));
    assert!(state.status.contains("1 位未执行") && state.medals[1].note.is_empty());
    assert!(worker
        .logs
        .lock()
        .unwrap()
        .logs
        .iter()
        .all(|line| !line.contains("进度刷新失败")));
    assert_eq!(thread.join().unwrap().len(), 5);
}

#[test]
fn like_gap_crossing_wall_expiry_refreshes_before_next_host() {
    // 等待后新墙显示第二位主播已下播，已覆盖最后一次提交，收尾无需再次刷新。
    let state = SharedMedals::default();
    let elapsed = state.clone();
    let wall = |live| {
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":live,"room_id":11}
            ]}}),
        )
    };
    let detail = (
        DETAIL,
        json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}}),
    );
    let (endpoint, thread) = server_with_hook(
        vec![
            nav(7),
            wall(1),
            detail.clone(),
            ("webHeartBeat", json!({"code":0})),
            ("likeReportV3", json!({"code":0})),
            detail,
            wall(0),
        ],
        move |path| {
            if path == "likeReportV3" {
                elapsed.lock().unwrap().refreshed_at = now() - 299;
            }
        },
    );
    let mut worker = worker(endpoint);
    worker.api.medal_like_gap_ms = 1500;
    worker.state = state;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(worker.run(Action::Like, 7, [9, 10].into()))
        .unwrap();
    assert_eq!(thread.join().unwrap().len(), 7);
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (state.stats.sent, state.stats.skipped, state.stats.failed),
        (1, 1, 0)
    );
}

#[test]
fn expired_wall_rechecks_remaining_hosts_together_without_expanding_the_queue() {
    // 第一位查完详情时让墙过期。一次刷新应同时发现第二位下播、第三位换房，第四位始终不在原名单中。
    let state = SharedMedals::default();
    let elapsed = state.clone();
    let wall = |live, room| {
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":live,"room_id":11},
                {"target_id":11,"live_status":1,"room_id":room}, {"target_id":12,"live_status":1,"room_id":13}
            ]}}),
        )
    };
    let (endpoint, thread) = server_with_hook(
        vec![
            nav(7),
            wall(1, 12),
            (
                DETAIL,
                json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}}),
            ),
            wall(0, 14),
        ],
        move |path| {
            if path == DETAIL {
                elapsed.lock().unwrap().refreshed_at = now() - 301;
            }
        },
    );
    let mut worker = worker(endpoint);
    worker.state = state;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(worker.run(Action::Like, 7, [9, 10, 11].into()))
        .unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!(
        (
            state.stats.total,
            state.stats.skipped,
            state.stats.sent,
            state.stats.failed
        ),
        (3, 3, 0, 0)
    );
    assert_eq!(state.medals[1].live, Some(0));
    assert_eq!(state.medals[2].room, 14);
    assert_eq!(thread.join().unwrap().len(), 4);
}

#[test]
fn refresh_reads_live_titles_from_the_wall_without_extra_requests() {
    // 逐次移除优先级较高的标题字段，最后一个也没有时要清空旧标题，悬停提示无需额外查房。
    let wall = |fields: Value| {
        let mut row = json!({"target_id":9, "room_id":8, "live_status":1});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        (WALL, json!({"code":0,"data":{"list":[row]}}))
    };
    let (endpoint, thread) = server(vec![
        wall(json!({"room_title":"  本场直播  ","title":"备用"})),
        wall(json!({"room_title":" ","live_title":"新标题"})),
        wall(json!({"live_title":null,"title":"改名后"})),
        wall(json!({})),
    ]);
    let mut worker = worker(endpoint);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for expected in ["本场直播", "新标题", "改名后", ""] {
        runtime.block_on(worker.refresh(7)).unwrap();
        assert_eq!(worker.state.lock().unwrap().medals[0].room_title, expected);
    }
    assert_eq!(thread.join().unwrap().len(), 4);
}

#[test]
fn refresh_preserves_unsaved_selection_and_same_day_feed_evidence() {
    // 同日整墙零读数可替换展示总量但不能抹去正向获得证据；草稿只裁掉已离墙主播，不顺带保存。
    let wall = |feed| {
        json!({"code":0,"data":{"list":[
            {"target_id":9,"live_status":1,"medal_info":{"today_feed":feed}},
            {"target_id":10,"live_status":0,"medal_info":{}}
        ]}})
    };
    let path = "/xlive/web-ucenter/user/MedalWall";
    let (endpoint, thread) = server(vec![
        (path, wall(10)),
        (path, wall(0)),
        (path, wall(0)),
        (path, json!({"code":0,"data":{"list":[]}})),
        (path, wall(0)),
    ]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = 1;
        state.selected = [10, 99].into_iter().collect();
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(worker.refresh(7)).unwrap();
    {
        let state = worker.state.lock().unwrap();
        assert!(state.saved_selection.is_none());
        assert_eq!(state.selected, [10].into_iter().collect());
        assert!(state.medals[0].got_feed_today(worker.day));
    }
    runtime.block_on(worker.refresh(7)).unwrap();
    {
        let state = worker.state.lock().unwrap();
        assert_eq!(state.selected, [10].into_iter().collect());
        assert_eq!(state.medals[0].today_feed, 0);
        assert!(state.medals[0].got_feed_today(worker.day));
    }
    // 更早日期的正向观测不能证明本批次当天已经获得亲密度。
    {
        let mut state = worker.state.lock().unwrap();
        state.medals[0].feed_day = worker.day - 1;
        state.medals[0].wall_day = worker.day - 1;
        state.medals[0].today_feed = 10;
    }
    runtime.block_on(worker.refresh(7)).unwrap();
    assert!(!worker.state.lock().unwrap().medals[0].got_feed_today(worker.day));
    // 空墙不应使同账号下次刷新被误判为首次初始化，更不能重新自动选中主播。
    runtime.block_on(worker.refresh(7)).unwrap();
    assert!(worker.state.lock().unwrap().selected.is_empty());
    runtime.block_on(worker.refresh(7)).unwrap();
    assert!(worker.state.lock().unwrap().selected.is_empty());
    let requests = thread.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(requests.iter().all(|request| request.starts_with("GET ")));
}

const NAV: &str = "/x/web-interface/nav";
const WALL: &str = "/xlive/web-ucenter/user/MedalWall";

fn nav(uid: u64) -> (&'static str, Value) {
    (
        NAV,
        json!({"code":0,"data":{"mid":uid,"isLogin":true,"uname":"测试账号"}}),
    )
}

// 每个用例独享数据库和旧版文件目录。进程号、时间戳和递增序号共同避免并行用例误用彼此的账号数据。
pub(super) struct TestCache(PathBuf);
impl TestCache {
    fn new() -> Self {
        static NEXT_CACHE: AtomicU64 = AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let index = NEXT_CACHE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("medal-wall-{}-{stamp}-{index}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn legacy(&self) -> PathBuf {
        let path = cache_path(&self.0, 7);
        fs::write(
            &path,
            json!({"uid":7,"medals":[{"anchor":9,"name":"缓存主播","live":1,"note":"昨天"}],
            "selected":[9,99],"selection_saved":true,"last_message":"上次输入"})
            .to_string(),
        )
        .unwrap();
        path
    }
    fn run_refresh(&self, state: &SharedMedals, api: Api) {
        let mut runner = MedalRunner::start_in(
            api,
            state.clone(),
            Default::default(),
            Action::Refresh,
            self.0.clone(),
        )
        .unwrap();
        runner.thread.take().unwrap().join().unwrap();
        assert!(!state.lock().unwrap().running);
    }
    fn hide_preferences(&self) -> rusqlite::Connection {
        let saved = MedalState {
            uid: 7,
            refreshed_at: 123,
            saved_selection: Some(Arc::new([9].into())),
            medals: vec![Medal {
                anchor: 9,
                name: "旧墙".into(),
                ..Default::default()
            }],
            last_message: "上次输入".into(),
            auto_like: true,
            sync_details: true,
            ..Default::default()
        };
        save_cache_to(&saved, &self.0).unwrap();
        // 仅改名测试库的正文列：可写打开会补建缺表，不能通过隐藏整表模拟读取失败。
        let db = crate::database::open(&self.0).unwrap();
        db.execute_batch("ALTER TABLE medal_cache RENAME COLUMN payload TO hidden_payload")
            .unwrap();
        db
    }
}
impl Drop for TestCache {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn manual_task_targets_require_current_account_revision_day_and_selection() {
    // 目标同时绑定账号、完整修订、北京时间日期和勾选子集，任何一项变化及空范围都必须重新核对。
    let mut view = MedalState {
        uid: 7,
        refreshed_at: 1,
        revision: 9,
        selected: [42, 43].into(),
        ..Default::default()
    };
    let targets = TaskTargets::new(&view, 10, [42].into());
    assert!(targets.check(&view, 10).is_ok());
    assert!(targets.check(&view, 11).is_err());
    assert!(TaskTargets::new(&view, 10, BTreeSet::new())
        .check(&view, 10)
        .is_err());
    assert!(TaskTargets::new(&view, 10, [42, 44].into())
        .check(&view, 10)
        .is_err());
    view.uid = 8;
    assert!(targets.check(&view, 10).is_err());
    view.uid = 7;
    view.revision += 1;
    assert!(targets.check(&view, 10).is_err());
}

#[test]
fn scoped_danmaku_never_expands_after_refresh_or_saves_the_filtered_list() {
    let cache = TestCache::new();
    // 新墙调换了顺序，原先直播中的 10 已下播。只有预览中出现的 9 可以收到详情查询。
    let (endpoint, server) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[
                {"target_id":10,"live_status":0,"room_id":11}, {"target_id":9,"live_status":0,"room_id":8}
            ]}}),
        ),
        danmaku_detail(3),
    ]);
    let worker = worker(endpoint);
    let targets = {
        let mut view = worker.state.lock().unwrap();
        view.refreshed_at = 1;
        view.medals[0].live = Some(0);
        view.medals.push(Medal {
            anchor: 10,
            live: Some(1),
            ..Default::default()
        });
        view.selected = [9, 10].into();
        view.saved_selection = Some(Arc::new([10].into()));
        TaskTargets::new(&view, beijing_day(now()), [9].into())
    };
    let run = |targets| {
        MedalRunner::start_batch(
            worker.api.clone(),
            worker.state.clone(),
            Default::default(),
            Action::Danmaku("晚上好".into()),
            targets,
            cache.0.clone(),
        )
    };
    assert!(run(None).is_err());
    let mut runner = run(Some(targets)).unwrap();
    runner.thread.take().unwrap().join().unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].contains("target_id=9&"));
    let view = worker.state.lock().unwrap();
    assert_eq!(
        (view.stats.total, view.stats.already_done, view.stats.sent),
        (1, 1, 0)
    );
    assert_eq!(view.selected, BTreeSet::from([9, 10]));
    assert_eq!(
        load_cache(&cache.0, 7).unwrap().unwrap().selected,
        BTreeSet::from([10])
    );
}

#[test]
fn offline_link_room_survives_restarts_and_tracks_new_numbers_by_anchor() {
    // 多次新建共享状态模拟重启并调换墙顺序，验证链接号码按主播保留与更新，读取后仍撤销直播状态且账号隔离。
    let cache = TestCache::new();
    for (live, room, expected) in [(1, 88, 88), (0, 0, 88), (0, 0, 88), (0, 99, 99), (0, 0, 99)] {
        let state = SharedMedals::default();
        let wall = json!({"code":0,"data":{"list":[
            {"target_id":10,"live_status":0},
            {"target_id":9,"live_status":live,"room_id":room}
        ]}});
        let (endpoint, server) = server(vec![nav(7), (WALL, wall)]);
        cache.run_refresh(&state, worker(endpoint).api);
        assert_eq!(server.join().unwrap().len(), 2);
        let snapshot = state.lock().unwrap();
        assert_eq!(snapshot.medals[0].link_room(), 0);
        let row = &snapshot.medals[1];
        assert_eq!(row.task_room(), expected, "按 UID 复用已核实的号码");
        assert_eq!(
            (row.live, row.room, row.link_room()),
            (Some(live), room, expected)
        );
        let saved = load_cache(&cache.0, 7).unwrap().unwrap();
        assert_eq!(
            (saved.medals[1].live, saved.medals[1].link_room()),
            (None, expected)
        );
    }
    assert!(load_cache(&cache.0, 8).unwrap().is_none());
}

#[tokio::test]
async fn link_room_lookup_accepts_an_offline_room_and_rejects_zero() {
    // 点击跳转不要求开播；无主播 UID 在本地拒绝，接口返回零房间则报缺号，均不能伪造可用链接。
    let (endpoint, server) = server(vec![
        (
            ROOM,
            json!({"code":0,"data":{"roomid":"88","liveStatus":0}}),
        ),
        (ROOM, json!({"code":0,"data":{"roomid":0}})),
    ]);
    let api = worker(endpoint).api.for_medals(Default::default()).unwrap();
    assert!(lookup_link_room(&api, 0).await.is_err());
    assert_eq!(lookup_link_room(&api, 9).await.unwrap(), 88);
    assert!(lookup_link_room(&api, 10).await.is_err());
    let requests = server.join().unwrap();
    assert!(requests[0].starts_with("GET ") && requests[0].contains("mid=9"));
    assert!(requests[1].starts_with("GET ") && requests[1].contains("mid=10"));
}

#[test]
fn refresh_publishes_legacy_cache_before_nav_and_preserves_it_on_failure() {
    let cache = TestCache::new();
    let file = cache.legacy();
    let original = fs::read(&file).unwrap();
    let state = SharedMedals::default();
    let visible = state.clone();
    let (endpoint, server) = server_with_hook(vec![(NAV, json!({"code":-500}))], move |_| {
        // 登录接口尚未返回，缓存应已发布，且不可作为本轮授权或当前开播状态。
        let snapshot = visible.lock().unwrap().clone();
        assert!(snapshot.running && snapshot.revision > 0);
        assert_eq!(snapshot.cached_at, Some(0));
        assert_eq!(snapshot.refreshed_at, 0);
        assert_eq!(snapshot.medals[0].name, "缓存主播");
        assert_eq!(snapshot.medals[0].live, None);
        assert!(snapshot.medals[0].note.is_empty());
        assert_eq!(snapshot.selected, [9].into());
        assert_eq!(snapshot.last_message, "上次输入");
    });
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!(fs::read(&file).unwrap(), original);
    let snapshot = state.lock().unwrap().clone();
    assert!(snapshot.status.contains("刷新失败") && snapshot.status.contains("重试"));
    assert_eq!(snapshot.medals.len(), 1);
    assert!(MedalRunner::start_in(
        api,
        state,
        Default::default(),
        Action::Progress,
        cache.0.clone()
    )
    .is_err());
}

#[test]
fn refresh_recovers_corrupt_cache_and_empty_wall_is_a_success() {
    // 旧文件只有半截 JSON。在线结果应写入数据库并保留旧文件，下一次返回空墙也要替换刚恢复的非空数据。
    let cache = TestCache::new();
    let path = cache_path(&cache.0, 7);
    fs::write(&path, "{").unwrap();
    let state = SharedMedals::default();
    let (endpoint, server) = server(vec![
        nav(7),
        (
            WALL,
            json!({"code":0,"data":{"list":[{"target_id":11,"live_status":1}]}}),
        ),
        (WALL, json!({"code":0,"data":{"list":[]}})),
    ]);
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    let saved = load_cache(&cache.0, 7).unwrap().unwrap();
    assert!(saved.refreshed_at > 0);
    assert_eq!(saved.medals[0].anchor, 11);
    assert_eq!(state.lock().unwrap().selected, [11].into());
    let raw = crate::database::medal(&cache.0, 7).unwrap().unwrap();
    assert!(!String::from_utf8(raw).unwrap().contains("bili_jct"));
    assert_eq!(fs::read(&path).unwrap(), b"{");
    cache.run_refresh(&state, api);
    let snapshot = state.lock().unwrap();
    assert!(snapshot.medals.is_empty() && snapshot.selected.is_empty());
    assert!(snapshot.refreshed_at > 0 && snapshot.cached_at.is_none());
    assert!(!snapshot.needs_refresh(snapshot.refreshed_at));
    assert!(load_cache(&cache.0, 7).unwrap().unwrap().medals.is_empty());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|r| r.starts_with("GET ")));
}

#[test]
fn refresh_retries_unreadable_preferences_and_merges_them_with_the_online_wall() {
    // 登录请求在途时恢复正文列，让同一次刷新有机会补读偏好。主播名称与开播状态则以随后到达的线上墙为准。
    let cache = TestCache::new();
    let db = cache.hide_preferences();
    let state = SharedMedals::default();
    let visible = state.clone();
    let (endpoint, server) = server_with_hook(
        vec![
            nav(7),
            (
                WALL,
                json!({"code":0,"data":{"list":[
                    {"target_id":9,"target_name":"新墙","live_status":0}, {"target_id":10,"live_status":1}
                ]}}),
            ),
        ],
        move |path| {
            if path == NAV {
                assert!(visible.lock().unwrap().cache_read_failed);
                db.execute_batch("ALTER TABLE medal_cache RENAME COLUMN hidden_payload TO payload")
                    .unwrap();
            }
        },
    );
    cache.run_refresh(&state, worker(endpoint).api);
    assert_eq!(server.join().unwrap().len(), 2);
    let snapshot = state.lock().unwrap();
    assert!(!snapshot.cache_read_failed && snapshot.sync_details && snapshot.auto_like_enabled());
    assert_eq!(snapshot.selected, [9].into());
    assert_eq!(snapshot.medals[0].live, Some(0));
    let saved = load_cache(&cache.0, 7).unwrap().unwrap();
    assert!(saved.selection_saved && saved.auto_like && saved.sync_details);
    assert_eq!(saved.selected, [9].into());
    assert_eq!(saved.last_message, "上次输入");
    assert_eq!(saved.medals[0].name, "新墙");
}

#[test]
fn failed_restore_blocks_later_batches_and_old_snapshots_until_preferences_are_recovered() {
    // 设置暂时读不到时仍能展示在线墙、手动查询。验证批次自动保存以及稍后提交的旧副本都不能覆盖原设置。
    let cache = TestCache::new();
    let db = cache.hide_preferences();
    let state = SharedMedals::default();
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[{"target_id":9,"live_status":0},{"target_id":10,"live_status":1}]}}),
    );
    let (endpoint, server) = server(vec![
        nav(7),
        wall.clone(),
        (DETAIL, json!({"code":0,"data":{"task_info":[]}})),
        wall,
    ]);
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    let stale = state.lock().unwrap().clone();
    assert!(
        stale.cache_read_failed && stale.refreshed_at > 0 && stale.status.contains("设置读取失败")
    );
    assert_eq!(stale.medals.len(), 2);
    assert!(stale.selected.is_empty() && !stale.auto_like_enabled());
    db.execute_batch("ALTER TABLE medal_cache RENAME COLUMN hidden_payload TO payload")
        .unwrap();
    let original = crate::database::medal(&cache.0, 7).unwrap().unwrap();
    state.lock().unwrap().selected = [10].into();
    let mut runner = MedalRunner::start_in(
        api.clone(),
        state.clone(),
        Default::default(),
        Action::Progress,
        cache.0.clone(),
    )
    .unwrap();
    runner.thread.take().unwrap().join().unwrap();
    assert_eq!(state.lock().unwrap().stats.ok, 1);
    assert_eq!(
        crate::database::medal(&cache.0, 7).unwrap().unwrap(),
        original
    );
    cache.run_refresh(&state, api);
    assert_eq!(server.join().unwrap().len(), 4);
    let snapshot = state.lock().unwrap();
    assert!(!snapshot.cache_read_failed && snapshot.auto_like_enabled() && snapshot.sync_details);
    assert_eq!(snapshot.selected, [10].into());
    assert_eq!(
        snapshot.saved_selection.as_deref().unwrap(),
        &BTreeSet::from([9])
    );
    assert!(save_cache_to(&stale, &cache.0)
        .unwrap_err()
        .to_string()
        .contains("设置读取失败"));
    let recovered = load_cache(&cache.0, 7).unwrap().unwrap();
    assert!(recovered.auto_like && recovered.sync_details);
    assert_eq!(recovered.selected, [9].into());
    assert_eq!(recovered.last_message, "上次输入");
}

#[test]
fn unreadable_database_payload_stays_intact_even_when_writes_are_possible() {
    // 同样的残缺 JSON 放在数据库中，无法确认它能否安全重建，即使在线刷新成功也要逐字节保留原记录。
    let cache = TestCache::new();
    crate::database::save_medal(&cache.0, 7, b"{", None).unwrap();
    let state = SharedMedals::default();
    let (endpoint, server) = server(vec![
        nav(7),
        (WALL, json!({"code":0,"data":{"list":[{"target_id":9}]}})),
    ]);
    cache.run_refresh(&state, worker(endpoint).api);
    assert_eq!(server.join().unwrap().len(), 2);
    assert!(state.lock().unwrap().cache_read_failed);
    assert_eq!(crate::database::medal(&cache.0, 7).unwrap().unwrap(), b"{");
}

#[test]
fn refresh_missing_local_uid_waits_for_nav_and_keeps_explicit_empty_selection() {
    // 分别在登录和墙请求返回前取快照，核对本地缺少账号标识时恢复缓存的时机，以及空选择是否会被默认勾选覆盖。
    let cache = TestCache::new();
    let saved = MedalState {
        uid: 7,
        refreshed_at: 123,
        saved_selection: Some(Default::default()),
        medals: vec![Medal {
            anchor: 9,
            ..Default::default()
        }],
        ..Default::default()
    };
    save_cache_to(&saved, &cache.0).unwrap();
    let state = SharedMedals::default();
    let visible = state.clone();
    let (endpoint, server) = server_with_hook(
        vec![
            nav(7),
            (
                WALL,
                json!({"code":0,"data":{"list":[{"target_id":9,"live_status":1}]}}),
            ),
        ],
        move |path| {
            let snapshot = visible.lock().unwrap().clone();
            if path == NAV {
                assert!(snapshot.medals.is_empty() && snapshot.cached_at.is_none());
            } else {
                assert_eq!(snapshot.cached_at, Some(123));
                assert_eq!(snapshot.medals[0].anchor, 9);
            }
        },
    );
    let api = Api::new("mock=1".into(), Default::default())
        .unwrap()
        .with_test_endpoint(endpoint);
    cache.run_refresh(&state, api);
    assert_eq!(server.join().unwrap().len(), 2);
    let state = state.lock().unwrap();
    assert!(state.refreshed_at > 0 && state.cached_at.is_none());
    assert_eq!(state.medals[0].live, Some(1));
    assert!(state.saved_selection.is_some() && state.selected.is_empty());
}

#[test]
fn background_refresh_preserves_draft_without_committing_it_on_restart() {
    // 重用临时目录并换一份空白内存状态模拟重启，区分当前会话应保留的草稿和下次启动应恢复的名单。
    let cache = TestCache::new();
    cache.legacy();
    let state = SharedMedals::default();
    let wall = (
        WALL,
        json!({"code":0,"data":{"list":[{"target_id":9},{"target_id":10,"live_status":1}]}}),
    );
    let (endpoint, server) = server(vec![nav(7), wall.clone(), wall.clone(), wall]);
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    assert_eq!(state.lock().unwrap().selected, [9].into());
    state.lock().unwrap().selected = [10].into();
    cache.run_refresh(&state, api.clone());
    assert_eq!(state.lock().unwrap().selected, [10].into());
    let restarted = SharedMedals::default();
    cache.run_refresh(&restarted, api);
    assert_eq!(restarted.lock().unwrap().selected, [9].into());
    assert_eq!(server.join().unwrap().len(), 4);
}

#[test]
fn refresh_rejects_mismatched_account_and_never_writes_a_foreign_cache() {
    // 刻意把账号 7 的旧文件放到账号 8 路径，并让在线身份与 Cookie 冲突；恢复和刷新都不得覆盖任一原文件。
    let cache = TestCache::new();
    let path = cache.legacy();
    let original = fs::read(&path).unwrap();
    fs::write(cache_path(&cache.0, 8), &original).unwrap();
    assert!(load_cache(&cache.0, 8).is_err());
    let state = SharedMedals::default();
    let (endpoint, server) = server(vec![nav(8)]);
    cache.run_refresh(&state, worker(endpoint).api);
    assert_eq!(server.join().unwrap().len(), 1);
    let state = state.lock().unwrap();
    assert!(state.status.contains("不一致"));
    assert!(state.cached_at.is_none() && state.uid == 0 && state.medals.is_empty());
    assert!(state.selected.is_empty() && state.last_message.is_empty());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(cache_path(&cache.0, 8)).unwrap(), original);
}

#[path = "medal_adapt_tests.rs"]
mod adapt_tests;
