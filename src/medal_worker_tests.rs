//! 勋章工作器的回环接口测试：任务完成不提交、失败不重试、写入前复查及刷新合并。
use super::*;
use serde_json::json;
use std::io::{Read, Write};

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
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(5)),
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();let mut buffer = [0;4096];
            let header = loop {
                if let Some(index)=request.windows(4).position(|part|part==b"\r\n\r\n") {break index+4;}
                let count=stream.read(&mut buffer).unwrap();assert!(count>0 && request.len()<65536);request.extend_from_slice(&buffer[..count]);
            };
            let length:usize=String::from_utf8_lossy(&request[..header]).lines().find_map(|line| {
                let (key,value)=line.split_once(':')?;key.eq_ignore_ascii_case("content-length").then(||value.trim().parse().unwrap())
            }).unwrap_or(0);
            while request.len()<header+length {let count=stream.read(&mut buffer).unwrap();assert!(count>0);request.extend_from_slice(&buffer[..count]);}
            let request=String::from_utf8(request).unwrap();assert!(request.lines().next().unwrap().contains(path),"unexpected request: {}",request.lines().next().unwrap());
            requests.push(request);
            before_reply(path);
            let headers = if path.ends_with("likeReportV3") { like_headers } else { "" };
            let body=response.to_string();let output=format!("HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());stream.write_all(output.as_bytes()).unwrap();
        }
        requests
    });
    (endpoint,thread)
}
fn worker(endpoint:String) -> Worker {
    let stop=Arc::new(AtomicBool::new(false));
    Worker{api:Api::new("DedeUserID=7; bili_jct=mock".into(),stop.clone()).unwrap().with_test_endpoint(endpoint),
        state:Arc::new(Mutex::new(MedalState{uid:7,medals:vec![Medal{anchor:9,..Default::default()}],..Default::default()})),
        logs:Arc::new(Mutex::new(Default::default())),stop,paused:Arc::new(AtomicBool::new(false)),day:beijing_day(now()),cache_dir:std::env::temp_dir()}
}
const ROOM:&str="/room/v1/Room/getRoomInfoOld";
const DETAIL:&str="/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo";
#[test]
fn progress_keeps_failure_detail_until_a_successful_query() {
    let nav = ("/x/web-interface/nav", json!({"code":0,"data":{"mid":7,"isLogin":true}}));
    let (endpoint, thread) = server(vec![
        nav.clone(), (DETAIL, json!({"code":-400})),
        nav, (DETAIL, json!({"code":0,"data":{"free_intimacy":5,"task_info":[
            {"jump_type":"watchLive","sub_title":"4/10"}
        ]}})),
    ]);
    let mut worker = worker(endpoint);
    worker.state.lock().unwrap().medals[0].name = "示例主播".into();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(worker.run(Action::Progress, 7, [9].into())).unwrap();
    let warning = worker.logs.lock().unwrap().logs.take_warning().unwrap();
    assert!(warning.contains("示例主播") && warning.contains("获取任务进度失败"));
    assert!(worker.state.lock().unwrap().medals[0].note.contains("-400"));
    worker.state.lock().unwrap().stats = Stats::default();
    runtime.block_on(worker.run(Action::Progress, 7, [9].into())).unwrap();
    let state = worker.state.lock().unwrap();
    let medal = &state.medals[0];
    assert!(medal.note.is_empty());
    assert_eq!(medal.free, Some(5));
    assert_eq!(medal.tasks.watch.as_ref().unwrap().current, 4);
    assert!(worker.logs.lock().unwrap().logs.take_warning().is_none());
    assert_eq!(thread.join().unwrap().len(), 4);
}

#[test]
fn completed_like_and_danmaku_tasks_never_submit_posts() {
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (task,live) in [("like",1),("sendDanmu",0)] {
        let (endpoint,thread)=server(vec![(DETAIL,json!({"code":0,"data":{"task_info":[{"jump_type":task,"sub_title":"3/3"}]}}))]);
        let worker=worker(endpoint);let medal=Medal{anchor:9,room:8,live:Some(live),..Default::default()};
        let result=runtime.block_on(async {if task=="like" {worker.like(7,&medal).await} else {worker.send(&medal,"晚上好",true).await}}).unwrap();
        assert!(!result);let requests=thread.join().unwrap();
        assert_eq!(requests.len(),1);
        assert!(requests.iter().all(|r|r.starts_with("GET ")));
    }
}
#[test]
fn rejected_danmaku_stops_remaining_deficit_without_retry() {
    let detail=json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":"0/3"}]}});
    let room=json!({"code":0,"data":{"roomid":8,"liveStatus":0}});
    let (endpoint,thread)=server(vec![(DETAIL,detail.clone()),(ROOM,room),
        ("/msg/send",json!({"code":-400,"data":{}})),(DETAIL,detail)]);
    let worker=worker(endpoint);let medal=Medal{anchor:9,room:8,live:Some(0),..Default::default()};
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    assert!(runtime.block_on(worker.send(&medal,"晚上好",true)).is_err());
    let requests=thread.join().unwrap();assert_eq!(requests.iter().filter(|r|r.starts_with("POST ")).count(),1);
    assert_eq!(worker.state.lock().unwrap().stats.sent,1);
}
#[test]
fn final_danmaku_checks_progress_without_a_trailing_interval() {
    let detail = |n| (DETAIL,json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{n}/3")}]}}));
    let (endpoint, thread) = server(vec![detail(2), (ROOM,json!({"code":0,"data":{"roomid":8,"liveStatus":0}})),
        ("/msg/send",json!({"code":0,"data":{}})),detail(3)]);
    let worker = worker(endpoint);
    let medal = Medal {anchor:9,room:8,live:Some(0),..Default::default()};
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        assert!(tokio::time::timeout(Duration::from_secs(3),worker.send(&medal,"晚上好",true)).await.unwrap().unwrap());
    });
    assert!(worker.state.lock().unwrap().medals[0].tasks.danmaku.as_ref().unwrap().done);
    assert_eq!(thread.join().unwrap().len(),4);
}

#[test]
fn danmaku_batch_filters_live_and_stops_if_stream_starts_before_send() {
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (endpoint,thread)=server(vec![nav(7), (WALL,json!({"code":0,"data":{"list":[
        {"target_id":10,"live_status":1,"room_id":11}, {"target_id":9,"live_status":0,"room_id":8}
    ]}})), (DETAIL,json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":"0/3"}]}})),
        (ROOM,json!({"code":0,"data":{"roomid":8,"liveStatus":1}}))]);
    let mut worker=worker(endpoint);
    runtime.block_on(worker.run(Action::Danmaku("晚上好".into()),7,[9,10].into())).unwrap();
    let requests=thread.join().unwrap();
    assert!(requests[2].contains("target_id=9"));
    let state=worker.state.lock().unwrap();
    assert_eq!((state.stats.total,state.stats.sent),(1,0));
    assert!(state.medals[1].note.contains("已开播"));
}

#[test]
fn like_requires_confirmed_live_room_snapshot_and_never_rechecks_each_room() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (endpoint,thread)=server(vec![]);
    let offline_worker=worker(endpoint);let offline=Medal{anchor:9,room:8,live:Some(0),..Default::default()};
    assert!(!runtime.block_on(offline_worker.like(7,&offline)).unwrap());
    assert!(thread.join().unwrap().is_empty());
    let (endpoint,thread)=server(vec![]);
    let unknown_worker=worker(endpoint);let unknown=Medal{anchor:9,room:8,live:None,..Default::default()};
    assert!(!runtime.block_on(unknown_worker.like(7,&unknown)).unwrap());
    assert!(thread.join().unwrap().is_empty());
    let (endpoint,thread)=server(vec![]);
    let worker=worker(endpoint);let missing_room=Medal{anchor:9,live:Some(1),..Default::default()};
    assert!(runtime.block_on(worker.like(7,&missing_room)).unwrap_err().to_string().contains("未提供有效房间号"));
    assert!(thread.join().unwrap().is_empty());
}

#[test]
fn paused_delay_resumes_the_same_wait_without_consuming_paused_time() {
    let (endpoint, thread) = server(vec![]);
    let worker = worker(endpoint);
    worker.paused.store(true, Ordering::Relaxed);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let delay = worker.delay(150);
        tokio::pin!(delay);
        assert!(tokio::time::timeout(Duration::from_millis(200), &mut delay).await.is_err());
        let resumed = std::time::Instant::now();
        worker.paused.store(false, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(3), &mut delay).await.unwrap().unwrap();
        assert!(resumed.elapsed() >= Duration::from_millis(140));
    });
    assert!(thread.join().unwrap().is_empty());
}

#[test]
fn like_batch_filters_from_one_wall_and_refreshes_once_after_submission() {
    let nav=("/x/web-interface/nav",json!({"code":0,"data":{"mid":7,"uname":"测试","isLogin":true}}));
    let wall=("/xlive/web-ucenter/user/MedalWall",json!({"code":0,"data":{"list":[
        {"target_id":9,"target_name":"开播主播","link":"//live.bilibili.com/8?from=wall","live_status":"1"},
        {"target_id":10,"target_name":"离线主播","room_id":11,"live_status":0},
        {"target_id":11,"room_id":12,"live_status":2}, {"target_id":12,"room_id":13},
        {"target_id":13,"room_id":14,"live_status":1}, {"target_id":9,"room_id":15,"live_status":1}
    ]}}));
    let detail=json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}});
    let (endpoint,thread)=server(vec![nav,wall.clone(),(DETAIL,detail.clone()),
        ("/xlive/rdata-interface/v1/heartbeat/webHeartBeat",json!({"code":0,"data":{}})),
        ("/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3",json!({"code":0,"data":{}})),
        (DETAIL,detail),wall]);
    let mut worker=worker(endpoint);let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(worker.run(Action::Like,7,[9,10,11,12].into())).unwrap();
    let requests=thread.join().unwrap();
    assert_eq!(requests.len(),7);
    assert_eq!(requests.iter().filter(|r|r.contains(WALL)).count(),2);
    assert!(requests[1].contains(WALL) && requests[6].contains(WALL));
    assert!(requests.iter().all(|r| !r.contains(ROOM) && !r.contains("room_init")));
    assert!(requests[2].contains("target_id=9") && requests[5].contains("target_id=9"));
    assert_eq!(requests.iter().filter(|r|r.contains("likeReportV3")).count(),1);
    assert!(requests.iter().any(|r|r.contains("room_id=8")&&r.contains("anchor_id=9")));
    assert!(!requests.iter().any(|r|r.contains("anchor_id=10")));
    let state=worker.state.lock().unwrap();
    assert_eq!((state.stats.total,state.stats.done,state.stats.ok,state.stats.skipped,state.stats.sent),(1,1,1,0,1));
    assert!(!state.medals[0].tasks.like.as_ref().unwrap().done);
    assert!(state.status.contains("整墙已刷新"));
    assert!(state.medals[0].note.contains("请求已接受"));
    assert!(state.status.contains("已耗时")&&state.status.contains("本轮结束"));
}

#[test]
fn no_live_targets_never_reuse_stale_rooms_or_query_individual_hosts() {
    let mut list: Vec<_> = (10..=26).map(|id| json!({"target_id":id,"live_status":0,"room_id":id})).collect();
    list.push(json!({"target_id":9,"live_status":1}));
    let (endpoint,thread) = server(vec![nav(7), (WALL,json!({"code":0,"data":{"list":list}}))]);
    let mut worker = worker(endpoint);
    worker.state.lock().unwrap().medals[0].room = 123;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(worker.run(Action::Like,7,(9..=26).collect())).unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!((state.stats.total,state.stats.sent,state.medals.last().unwrap().room),(0,0,0));
    assert!(state.status.contains("未入队 18"));
    assert_eq!(thread.join().unwrap().len(),2);
}

#[test]
fn like_risk_stops_batch_without_sync_or_failing_unattempted_hosts() {
    check_like_cooldown(-352, "");
}

#[test]
fn like_http_success_with_risk_header_also_stops_the_batch() {
    check_like_cooldown(0, "x-rid-result: 2\r\n");
}

fn check_like_cooldown(code: i64, headers: &'static str) {
    let (endpoint,thread) = server_with_headers(vec![nav(7), (WALL,json!({"code":0,"data":{"list":[
        {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":1,"room_id":11}
    ]}})), (DETAIL,json!({"code":0,"data":{"task_info":[{"jump_type":"like","sub_title":"0/300"}]}})),
        ("webHeartBeat",json!({"code":0})), ("likeReportV3",json!({"code":code}))], |_| {}, headers);
    let mut worker = worker(endpoint);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(worker.run(Action::Like,7,[9,10].into())).unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!((state.stats.done,state.stats.failed,state.stats.sent),(1,1,1));
    assert!(state.status.contains("1 位未执行") && state.medals[1].note.is_empty());
    assert!(worker.logs.lock().unwrap().logs.iter().all(|line| !line.contains("进度刷新失败")));
    assert_eq!(thread.join().unwrap().len(),5);
}

#[test]
fn expired_wall_rechecks_remaining_hosts_together_without_expanding_the_queue() {
    let state = SharedMedals::default();
    let elapsed = state.clone();
    let wall = |live, room| (WALL,json!({"code":0,"data":{"list":[
        {"target_id":9,"live_status":1,"room_id":8}, {"target_id":10,"live_status":live,"room_id":11},
        {"target_id":11,"live_status":1,"room_id":room}, {"target_id":12,"live_status":1,"room_id":13}
    ]}}));
    let (endpoint,thread) = server_with_hook(vec![nav(7),wall(1,12),
        (DETAIL,json!({"code":0,"data":{"task_info":[{"jump_type":"like","is_done":1}]}})),wall(0,14)],
        move |path| if path == DETAIL { elapsed.lock().unwrap().refreshed_at = now() - 301; });
    let mut worker = worker(endpoint);
    worker.state = state;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(worker.run(Action::Like,7,[9,10,11].into())).unwrap();
    let state = worker.state.lock().unwrap();
    assert_eq!((state.stats.total,state.stats.skipped,state.stats.sent,state.stats.failed),(3,3,0,0));
    assert_eq!(state.medals[1].live,Some(0));
    assert_eq!(state.medals[2].room,14);
    assert_eq!(thread.join().unwrap().len(),4);
}

#[test]
fn refresh_preserves_unsaved_selection_and_same_day_feed_evidence() {
    let wall = |feed| json!({"code":0,"data":{"list":[
        {"target_id":9,"live_status":1,"medal_info":{"today_feed":feed}},
        {"target_id":10,"live_status":0,"medal_info":{}}
    ]}});
    let path = "/xlive/web-ucenter/user/MedalWall";
    let (endpoint, thread) = server(vec![(path,wall(10)),(path,wall(0)),(path,wall(0)),
        (path,json!({"code":0,"data":{"list":[]}})),(path,wall(0))]);
    let mut worker = worker(endpoint);
    {
        let mut state = worker.state.lock().unwrap();
        state.refreshed_at = 1;
        state.selected = [10,99].into_iter().collect();
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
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
    (NAV, json!({"code":0,"data":{"mid":uid,"isLogin":true,"uname":"测试账号"}}))
}

struct TestCache(PathBuf);
impl TestCache {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("medal-wall-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn legacy(&self) -> PathBuf {
        let path = cache_path(&self.0, 7);
        fs::write(&path, json!({"uid":7,"medals":[{"anchor":9,"name":"缓存主播","live":1,"note":"昨天"}],
            "selected":[9,99],"selection_saved":true,"last_message":"上次输入"}).to_string()).unwrap();
        path
    }
    fn run_refresh(&self, state: &SharedMedals, api: Api) {
        let mut runner = MedalRunner::start_in(api, state.clone(), Default::default(), Action::Refresh, self.0.clone()).unwrap();
        runner.thread.take().unwrap().join().unwrap();
        assert!(!state.lock().unwrap().running);
    }
}
impl Drop for TestCache {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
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
    assert!(MedalRunner::start_in(api, state, Default::default(), Action::Progress, cache.0.clone()).is_err());
}

#[test]
fn refresh_recovers_corrupt_cache_and_empty_wall_is_a_success() {
    let cache = TestCache::new();
    let path = cache_path(&cache.0, 7);
    fs::write(&path, "{").unwrap();
    let state = SharedMedals::default();
    let (endpoint, server) = server(vec![
        nav(7), (WALL, json!({"code":0,"data":{"list":[{"target_id":11,"live_status":1}]}})),
        nav(7), (WALL, json!({"code":0,"data":{"list":[]}})),
    ]);
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    let saved = load_cache(&cache.0, 7).unwrap().unwrap();
    assert!(saved.refreshed_at > 0);
    assert_eq!(saved.medals[0].anchor, 11);
    assert_eq!(state.lock().unwrap().selected, [11].into());
    assert!(!String::from_utf8(fs::read(&path).unwrap()).unwrap().contains("bili_jct"));
    cache.run_refresh(&state, api);
    let snapshot = state.lock().unwrap();
    assert!(snapshot.medals.is_empty() && snapshot.selected.is_empty());
    assert!(snapshot.refreshed_at > 0 && snapshot.cached_at.is_none());
    assert!(!snapshot.needs_refresh(snapshot.refreshed_at));
    assert!(load_cache(&cache.0, 7).unwrap().unwrap().medals.is_empty());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|r| r.starts_with("GET ")));
}

#[test]
fn refresh_missing_local_uid_waits_for_nav_and_keeps_explicit_empty_selection() {
    let cache = TestCache::new();
    let saved = MedalState { uid:7, refreshed_at:123, saved_selection:Some(Default::default()),
        medals:vec![Medal { anchor:9, ..Default::default() }], ..Default::default() };
    save_cache_to(&saved, &cache.0).unwrap();
    let state = SharedMedals::default();
    let visible = state.clone();
    let (endpoint, server) = server_with_hook(vec![
        nav(7), (WALL, json!({"code":0,"data":{"list":[{"target_id":9,"live_status":1}]}})),
    ], move |path| {
        let snapshot = visible.lock().unwrap().clone();
        if path == NAV {
            assert!(snapshot.medals.is_empty() && snapshot.cached_at.is_none());
        } else {
            assert_eq!(snapshot.cached_at, Some(123));
            assert_eq!(snapshot.medals[0].anchor, 9);
        }
    });
    let api = Api::new("mock=1".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
    cache.run_refresh(&state, api);
    assert_eq!(server.join().unwrap().len(), 2);
    let state = state.lock().unwrap();
    assert!(state.refreshed_at > 0 && state.cached_at.is_none());
    assert_eq!(state.medals[0].live, Some(1));
    assert!(state.saved_selection.is_some() && state.selected.is_empty());
}

#[test]
fn background_refresh_preserves_draft_without_committing_it_on_restart() {
    let cache = TestCache::new();
    cache.legacy();
    let state = SharedMedals::default();
    let wall = (WALL, json!({"code":0,"data":{"list":[{"target_id":9},{"target_id":10,"live_status":1}]}}));
    let (endpoint, server) = server(vec![nav(7), wall.clone(), nav(7), wall.clone(), nav(7), wall]);
    let api = worker(endpoint).api;
    cache.run_refresh(&state, api.clone());
    assert_eq!(state.lock().unwrap().selected, [9].into());
    state.lock().unwrap().selected = [10].into();
    cache.run_refresh(&state, api.clone());
    assert_eq!(state.lock().unwrap().selected, [10].into());
    let restarted = SharedMedals::default();
    cache.run_refresh(&restarted, api);
    assert_eq!(restarted.lock().unwrap().selected, [9].into());
    assert_eq!(server.join().unwrap().len(), 6);
}

#[test]
fn refresh_rejects_mismatched_account_and_never_writes_a_foreign_cache() {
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
